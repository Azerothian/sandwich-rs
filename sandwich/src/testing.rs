//! A test harness for slices (the `testing` feature).
//!
//! Write one `fn configure() -> Jam` that lists the slices under test, and
//! give each test a fresh app built from it. [`run`] loads the jam, fails
//! the test with every [`LoadReport`] failure listed if a slice didn't load,
//! starts it, runs the test body with the [`Loaf`], and **always** shuts it
//! down afterwards, even when the body panics (the panic is then raised
//! again, so the test still fails with its own message).
//!
//! ```
//! use sandwich::{testing, Jam, Loaf};
//!
//! fn configure() -> Jam {
//!     Jam::new("test").isolated_env()   // .slice(MySlice::new()) ...
//! }
//!
//! # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
//! // in a #[tokio::test]:
//! let crumbs = testing::run(configure().with_env("HTTP_PORT", "0"), |loaf: Loaf| async move {
//!     loaf.crumbs().len()
//! })
//! .await;
//! # let _ = crumbs;
//! # });
//! ```
//!
//! With the `macros` feature too, `#[sandwich::test(jam = configure)]` writes
//! the `#[tokio::test]` and the `run` call for you.
//!
//! For tests where booting must fail, use [`start_fails`] (a slice's
//! `INITIALIZE` / `READY` handler fails) or [`load_fails`] (a slice doesn't
//! load: a missing dependency, a bad config value, …).

use std::fmt::Write as _;
use std::future::Future;

use crate::chains::AbortOnDrop;
use crate::error::Error;
use crate::loaf::{Jam, LoadReport, Loaf, SliceFailure};

/// Load `jam` and panic, listing every failure, unless every slice loaded.
pub async fn load(jam: Jam) -> Loaf {
    let name = jam.name().to_string();
    let (loaf, report) = match jam.load().await {
        Ok(r) => r,
        Err(e) => panic!("sandwich::testing: `{name}` failed to load: {e}"),
    };
    if !report.failures.is_empty() {
        panic!("{}", describe_failures(&name, &report));
    }
    loaf
}

/// Build a fresh app from `jam`, start it, run `body` with it, then shut it
/// down. Returns what `body` returns.
///
/// - A slice that fails to load fails the test, listing every failure.
/// - If `start()` fails, the app is shut down and the test fails with the
///   error.
/// - `body` runs as its own tokio task. If it panics, the app is shut down
///   first, then the panic is raised again. A shutdown error after a panic is
///   printed to stderr; after a normal body, it fails the test.
///
/// Call it inside a tokio runtime (for example a `#[tokio::test]`).
///
/// Two cases don't shut down: if the future `run` returns is dropped (for
/// example by a `tokio::time::timeout` around it), the body task is aborted
/// but shutdown never runs; and a body that never finishes keeps the test
/// waiting. Put a timeout **inside** the body if it can hang.
pub async fn run<F, Fut, T>(jam: Jam, body: F) -> T
where
    F: FnOnce(Loaf) -> Fut + Send + 'static,
    Fut: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let loaf = load(jam).await;
    if let Err(e) = loaf.start().await {
        let down = loaf.shutdown().await;
        let mut msg = format!("sandwich::testing: `{}` failed to start: {e}", loaf.name());
        if let Err(d) = down {
            let _ = write!(msg, " (and shutdown failed: {d})");
        }
        panic!("{msg}");
    }
    // call `body` inside the task too, so a panic while it builds its
    // future is caught and the app still shuts down
    let handle = loaf.clone();
    let joined = AbortOnDrop(tokio::spawn(async move { body(handle).await })).await;
    let down = loaf.shutdown().await;
    match joined {
        Ok(value) => {
            if let Err(e) = down {
                panic!(
                    "sandwich::testing: `{}` failed to shut down: {e}",
                    loaf.name()
                );
            }
            value
        }
        Err(join) => {
            if let Err(e) = down {
                eprintln!(
                    "sandwich::testing: `{}` failed to shut down after the test body failed: {e}",
                    loaf.name()
                );
            }
            match join.try_into_panic() {
                Ok(payload) => std::panic::resume_unwind(payload),
                Err(join) => panic!("sandwich::testing: the test body was cancelled: {join}"),
            }
        }
    }
}

/// Load `jam` (every slice must load), start it and expect the start to
/// fail. Shuts the app down, then returns the start error. Panics if start
/// succeeds.
///
/// ```ignore
/// let err = testing::start_fails(configure().with_env("DB_URL", "nope://")).await;
/// assert!(err.to_string().contains("DB_URL"));
/// ```
pub async fn start_fails(jam: Jam) -> Error {
    let loaf = load(jam).await;
    let started = loaf.start().await;
    let down = loaf.shutdown().await;
    match started {
        Err(e) => e,
        Ok(()) => panic!(
            "sandwich::testing: expected `{}` to fail to start, but it started{}",
            loaf.name(),
            match down {
                Ok(()) => String::new(),
                Err(d) => format!(" (and shutdown failed: {d})"),
            }
        ),
    }
}

/// Load `jam` and expect at least one slice to fail. Returns the failures.
/// Panics if every slice loaded, or if `load()` itself failed (a dependency
/// cycle).
pub async fn load_fails(jam: Jam) -> Vec<SliceFailure> {
    let name = jam.name().to_string();
    match jam.load().await {
        Err(e) => panic!("sandwich::testing: `{name}` failed to load at all: {e}"),
        Ok((_, report)) if report.failures.is_empty() => panic!(
            "sandwich::testing: expected a slice of `{name}` to fail to load, but all loaded: {:?}",
            report.loaded
        ),
        Ok((_, report)) => report.failures,
    }
}

/// The panic message [`load`] and [`run`] use: every failed slice, one per
/// line.
pub fn describe_failures(name: &str, report: &LoadReport) -> String {
    let mut msg = format!(
        "sandwich::testing: {} slice(s) of `{name}` failed to load:",
        report.failures.len()
    );
    for f in &report.failures {
        let _ = write!(msg, "\n  - {}: {}", f.slice, f.error);
    }
    msg
}
