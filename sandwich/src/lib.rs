//! # sandwich
//!
//! An async (tokio) port of the execution model of
//! [Azerothian/sandwich](https://github.com/Azerothian/sandwich): named
//! lifecycle events, **slices** that handle them, per-event dependency rules
//! that order the handlers, and chained execution where each handler gets the
//! previous handler's result.
//!
//! Slices are ordinary Rust crates compiled in. See the repository README for
//! how to write one, and `docs/sandwich-rs.md` for the design.
//!
//! ```
//! use std::sync::Arc;
//! use sandwich::{events, Jam, Loaf, Registrar, Slice};
//!
//! struct Hello;
//! impl Slice for Hello {
//!     fn name(&self) -> &str { "hello" }
//!     fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
//!         r.on(events::INITIALIZE, |_s, _loaf, (), _| async { Ok(()) });
//!     }
//! }
//!
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
//! let loaf = Loaf::new(Jam::new("app").slice(Hello));
//! let report = loaf.start().await?;
//! assert_eq!(report.loaded, ["hello"]);
//! loaf.shutdown().await?;
//! # Ok::<(), sandwich::Error>(())
//! # }).unwrap();
//! ```

mod chains;
pub mod deps;
mod error;
mod event;
pub mod graph;
mod loaf;
mod slice;

pub use chains::{BoxFuture, ChainOptions};
pub use deps::{Dependency, DependencyInfo, Rules};
pub use error::{CycleError, Error, Source};
pub use event::{events, Event};
pub use loaf::{Jam, LoadReport, Loaf, SliceFailure, MAX_DEPTH};
pub use slice::{Registrar, Slice};
