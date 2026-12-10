//! # sandwich
//!
//! A tokio-based async port of the execution model of
//! [Azerothian/sandwich](https://github.com/Azerothian/sandwich): named
//! lifecycle events, **slices** that handle them, per-event dependency rules
//! that order the handlers, and chained execution where each handler gets the
//! previous handler's result.
//!
//! Every handler runs as a tokio task on the current runtime, so `all` and
//! `emit_all` run their handlers in parallel on a multi-thread runtime.
//! Outside a runtime, calls return [`Error::NoRuntime`]. Slices are ordinary
//! Rust crates compiled in. See the repository README for
//! how to write one, and `docs/sandwich-rs.md` for the design.
//!
//! ```
//! use std::sync::Arc;
//! use sandwich::{events, Jam, Registrar, Slice};
//!
//! struct Hello;
//! impl Slice for Hello {
//!     fn name(&self) -> &str { "hello" }
//!     fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
//!         r.on_signal(events::INITIALIZE, |_me, _cx| async { Ok(()) });
//!     }
//! }
//!
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
//! let (loaf, report) = Jam::new("app").slice(Hello).load().await?;
//! assert_eq!(report.loaded, ["hello"]);
//! loaf.start().await?;
//! loaf.shutdown().await?;
//! # Ok::<(), sandwich::Error>(())
//! # }).unwrap();
//! ```

mod chains;
pub mod config;
pub mod deps;
#[cfg(feature = "dotenv")]
mod dotenv;
mod error;
mod event;
pub mod graph;
mod handler;
mod health;
mod lifecycle;
mod loaf;
mod slice;
#[cfg(feature = "testing")]
pub mod testing;

pub use chains::BoxFuture;
pub use config::{Env, FromEnv, Secret, Section, SectionError};
pub use deps::{Dependency, DependencyInfo, Rules};
pub use error::{CycleError, Error, LoadError, ResultExt, Source};
pub use event::{events, Event, Key, Signal};
pub use handler::{Context, Dep, EventHandler, FromCall, Handles, SignalHandler};
pub use health::{CheckFuture, CheckResult, HealthReport, Probe};
pub use lifecycle::{CutShort, Degraded, DegradedReason, Phase, ShutdownFailure, ShutdownReport};
pub use loaf::{Jam, LoadReport, Loaf, SliceFailure, MAX_DEPTH};
pub use slice::{Ctx, Registrar, Slice};

/// Write a slice as an `impl` block with `#[on(KEY)]` handlers.
///
/// Needs the `macros` feature. See the `sandwich-macros` crate docs.
#[cfg(feature = "macros")]
pub use sandwich_macros::slice;

/// Derive [`FromEnv`] for a config section struct, with `#[env("NAME")]`
/// fields.
///
/// Needs the `macros` feature. See the `sandwich-macros` crate docs.
#[cfg(feature = "macros")]
pub use sandwich_macros::Section;

/// Run an async test against a fresh app: `#[sandwich::test(jam = configure)]`.
///
/// Needs the `macros` and `testing` features; see [`testing`].
#[cfg(all(feature = "macros", feature = "testing"))]
pub use sandwich_macros::test;
