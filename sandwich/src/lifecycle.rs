//! Lifecycle state: the [`Phase`] a loaf is in, the [`ShutdownReport`] of a
//! shutdown with a deadline, and the small timer and trigger behind it.
//!
//! The timer runs on tokio's blocking pool rather than tokio's time driver,
//! so a deadline works on any runtime, including one built without
//! `enable_time` (where `tokio::time` would panic).

use std::future::Future;
use std::pin::Pin;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::error::Error;

/// Where a [`Loaf`](crate::Loaf) is in its lifecycle.
///
/// ```text
/// Loaded ──initialize()──▶ Starting ──ready() ok──▶ Running
///    any ──shutdown*()──▶ Stopping ──done──▶ Stopped
/// ```
///
/// A failed `initialize()` / `ready()` leaves the loaf in `Starting`.
/// Starting again after a shutdown is allowed and moves it back to
/// `Starting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Phase {
    /// Loaded; `initialize()` has not run.
    Loaded,
    /// `initialize()` or `ready()` is running, or one of them failed.
    Starting,
    /// `ready()` finished.
    Running,
    /// A shutdown is running.
    Stopping,
    /// A shutdown finished (cleanly or not).
    Stopped,
}

impl Phase {
    pub(crate) fn to_u8(self) -> u8 {
        match self {
            Phase::Loaded => 0,
            Phase::Starting => 1,
            Phase::Running => 2,
            Phase::Stopping => 3,
            Phase::Stopped => 4,
        }
    }

    pub(crate) fn from_u8(v: u8) -> Phase {
        match v {
            0 => Phase::Loaded,
            1 => Phase::Starting,
            2 => Phase::Running,
            3 => Phase::Stopping,
            _ => Phase::Stopped,
        }
    }

    /// `Stopping` or `Stopped`.
    pub fn is_stopping(self) -> bool {
        matches!(self, Phase::Stopping | Phase::Stopped)
    }
}

/// Why a shutdown stopped before every handler finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CutShort {
    /// The deadline of [`Loaf::shutdown_with_timeout`](crate::Loaf::shutdown_with_timeout)
    /// passed.
    Deadline(Duration),
    /// The `stop` future given to [`Loaf::shutdown_until`](crate::Loaf::shutdown_until)
    /// finished.
    Stopped,
    /// [`Loaf::abort_shutdown`](crate::Loaf::abort_shutdown) was called.
    Aborted,
}

/// A `SHUTDOWN` handler that returned an error or panicked.
#[derive(Debug, Clone)]
pub struct ShutdownFailure {
    /// The slice (or the label of a free-standing handler).
    pub slice: String,
    pub error: Error,
}

/// What [`Loaf::shutdown_with_timeout`](crate::Loaf::shutdown_with_timeout)
/// and [`Loaf::shutdown_until`](crate::Loaf::shutdown_until) did, per
/// `SHUTDOWN` handler, in the order they were due to run (reverse
/// dependency order).
#[derive(Debug, Clone, Default)]
#[must_use = "a ShutdownReport lists the slices that did not shut down"]
pub struct ShutdownReport {
    /// Handlers that finished without error.
    pub stopped: Vec<String>,
    /// Handlers that returned an error or panicked. The next handler still
    /// ran.
    pub failed: Vec<ShutdownFailure>,
    /// Handlers that did not finish: first the one that was running when
    /// the shutdown was cut short (its task is aborted), then those that
    /// never started.
    pub unfinished: Vec<String>,
    /// Why the shutdown was cut short, if it was.
    pub cut_short: Option<CutShort>,
}

impl ShutdownReport {
    /// Every handler finished, none failed.
    pub fn is_clean(&self) -> bool {
        self.failed.is_empty() && self.unfinished.is_empty()
    }
}

// ----- degraded slices ----------------------------------------------------------

/// A slice that `start()` let go on without (see
/// [`Loaf::degraded`](crate::Loaf::degraded)).
#[derive(Debug, Clone)]
pub struct Degraded {
    /// The slice (or the label of a free-standing handler).
    pub slice: String,
    /// The event during which it was degraded (`INITIALIZE` or `READY`).
    pub event: &'static str,
    pub reason: DegradedReason,
}

/// Why a slice is degraded.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum DegradedReason {
    /// Its handler returned [`Error::Degraded`], or the slice is
    /// [degradable](crate::Registrar::degradable) and its handler failed
    /// or panicked.
    Failed(Error),
    /// It requires this slice, which is degraded. Its handler was not run.
    Dependency(String),
}

impl std::fmt::Display for DegradedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DegradedReason::Failed(e) => write!(f, "{e}"),
            DegradedReason::Dependency(d) => write!(f, "requires `{d}`, which is degraded"),
        }
    }
}

// ----- trigger ----------------------------------------------------------------

/// A one-way flag a future can wait on. Firing wakes every waiter; once
/// fired, it stays fired until [`Trigger::reset`].
#[derive(Default)]
pub(crate) struct Trigger {
    state: Mutex<TriggerState>,
}

#[derive(Default)]
struct TriggerState {
    fired: bool,
    wakers: Vec<Waker>,
}

impl Trigger {
    pub fn fire(&self) {
        let wakers = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.fired = true;
            std::mem::take(&mut s.wakers)
        };
        for w in wakers {
            w.wake();
        }
    }

    pub fn reset(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).fired = false;
    }

    fn poll_fired(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.fired {
            return Poll::Ready(());
        }
        if !s.wakers.iter().any(|w| w.will_wake(cx.waker())) {
            s.wakers.push(cx.waker().clone());
        }
        Poll::Pending
    }

    /// A future that finishes once the trigger has fired.
    pub fn fired(self: &Arc<Self>) -> Fired {
        Fired(self.clone())
    }
}

pub(crate) struct Fired(Arc<Trigger>);

impl Future for Fired {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.0.poll_fired(cx)
    }
}

// ----- deadline ---------------------------------------------------------------

/// A future that finishes after `after`. Dropping it early ends its timer
/// at once. Needs a tokio runtime (it uses the blocking pool), but not
/// tokio's time driver.
pub(crate) struct Deadline {
    trigger: Arc<Trigger>,
    _cancel: mpsc::Sender<()>,
}

impl Deadline {
    pub fn after(after: Duration) -> Result<Self, Error> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| Error::NoRuntime)?;
        let trigger = Arc::new(Trigger::default());
        let (cancel, cancelled) = mpsc::channel::<()>();
        let t = trigger.clone();
        // the handle is dropped: the timer is detached, and ends early when
        // the `Deadline` (holding the sender) is dropped
        drop(runtime.spawn_blocking(move || {
            if let Err(RecvTimeoutError::Timeout) = cancelled.recv_timeout(after) {
                t.fire();
            }
        }));
        Ok(Deadline {
            trigger,
            _cancel: cancel,
        })
    }
}

impl Future for Deadline {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.trigger.poll_fired(cx)
    }
}

/// Poll `a` and `b` together; whichever finishes first wins. `a` is polled
/// first, so if both are ready `a` wins.
pub(crate) async fn first<A, B>(a: A, b: B) -> Either<A::Output, B::Output>
where
    A: Future,
    B: Future,
{
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    std::future::poll_fn(move |cx| {
        if let Poll::Ready(v) = a.as_mut().poll(cx) {
            return Poll::Ready(Either::Left(v));
        }
        if let Poll::Ready(v) = b.as_mut().poll(cx) {
            return Poll::Ready(Either::Right(v));
        }
        Poll::Pending
    })
    .await
}

pub(crate) enum Either<L, R> {
    Left(L),
    Right(R),
}
