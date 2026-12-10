//! Health checks: named readiness and liveness checks that slices declare,
//! and the reports [`Loaf::readiness`](crate::Loaf::readiness) and
//! [`Loaf::liveness`](crate::Loaf::liveness) build from them.
//!
//! A slice declares its checks in `register`
//! ([`Registrar::readiness`](crate::Registrar::readiness) and friends), or
//! adds them at runtime with [`Loaf::add_check`](crate::Loaf::add_check).
//! A health endpoint (one slice, or `main`) evaluates them all with
//! `loaf.readiness().await` and answers 200 or 503 with the report.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use crate::chains::BoxFuture;
use crate::lifecycle::Phase;

/// What a check returns: `Err` carries why it fails.
pub type CheckFuture = BoxFuture<Result<(), String>>;

pub(crate) type CheckFn = Arc<dyn Fn() -> CheckFuture + Send + Sync>;

pub(crate) fn check_fn<F, Fut>(f: F) -> CheckFn
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), String>> + Send + 'static,
{
    Arc::new(move || Box::pin(f()) as CheckFuture)
}

pub(crate) fn check_fn_sync<F>(f: F) -> CheckFn
where
    F: Fn() -> Result<(), String> + Send + Sync + 'static,
{
    let f = Arc::new(f);
    // called inside the future, so a panic in `f` is caught with the task
    Arc::new(move || {
        let f = f.clone();
        Box::pin(async move { f() }) as CheckFuture
    })
}

/// Which question a check answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Probe {
    /// Can the app take work now? (Kubernetes `readinessProbe`, `/readyz`.)
    Readiness,
    /// Is the process healthy, or should it be restarted? (`livenessProbe`,
    /// `/livez`.)
    Liveness,
}

/// One registered check.
#[derive(Clone)]
pub(crate) struct CheckEntry {
    pub probe: Probe,
    pub name: String,
    pub slice: Option<String>,
    pub f: CheckFn,
}

/// The outcome of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    /// The check's name.
    pub name: String,
    /// The slice that declared it, if a slice did.
    pub slice: Option<String>,
    /// `Err` says why it failed (an error, a panic or a timeout).
    pub result: Result<(), String>,
}

impl CheckResult {
    pub fn is_ok(&self) -> bool {
        self.result.is_ok()
    }
}

/// The answer to a readiness or liveness probe: the loaf's [`Phase`] and
/// each check's result, in registration order.
///
/// It `Display`s as one line per check (`name: ok` or `name: reason`),
/// after a `phase` line, ready for a probe's response body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthReport {
    pub probe: Probe,
    pub phase: Phase,
    pub checks: Vec<CheckResult>,
}

impl HealthReport {
    /// Whether the probe passes:
    ///
    /// - readiness: the loaf is [`Phase::Running`] and every check passes;
    /// - liveness: the loaf is not stopping and every check passes.
    ///
    /// No checks at all is not a failure here; a stricter policy (core's
    /// "no readiness check is not ready") is
    /// `report.is_ok() && !report.checks.is_empty()`.
    pub fn is_ok(&self) -> bool {
        self.phase_ok() && self.checks.iter().all(CheckResult::is_ok)
    }

    fn phase_ok(&self) -> bool {
        match self.probe {
            Probe::Readiness => self.phase == Phase::Running,
            Probe::Liveness => !self.phase.is_stopping(),
        }
    }

    /// The checks that failed.
    pub fn failures(&self) -> impl Iterator<Item = &CheckResult> {
        self.checks.iter().filter(|c| !c.is_ok())
    }
}

impl fmt::Display for HealthReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let phase = match self.phase {
            Phase::Loaded => "loaded",
            Phase::Starting => "starting",
            Phase::Running => "running",
            Phase::Stopping => "stopping",
            Phase::Stopped => "stopped",
        };
        let mark = if self.phase_ok() { "ok" } else { "not ok" };
        write!(f, "phase: {phase} ({mark})")?;
        for c in &self.checks {
            match &c.result {
                Ok(()) => write!(f, "\n{}: ok", c.name)?,
                Err(why) => write!(f, "\n{}: {why}", c.name)?,
            }
        }
        Ok(())
    }
}
