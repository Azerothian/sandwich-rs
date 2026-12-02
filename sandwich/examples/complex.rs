//! The sandwich README "complex example": three slice crates, custom events,
//! per-event dependencies and a re-entrant `execute` from inside a handler.
//!
//! ```text
//! cargo run -p sandwich --example complex
//! ```

use sandwich::{Jam, Loaf};
use sw_module1::Module1;
use sw_module2::Module2;
use sw_module3::Module3;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), sandwich::Error> {
    // input order matches the README: module3, module1, module2
    let loaf = Loaf::new(
        Jam::new("projectName")
            .slice(Module3::new())
            .slice(Module1::new())
            .slice(Module2::new()),
    );
    let report = loaf.start().await?;
    for failure in &report.failures {
        eprintln!(
            "slice `{}` failed to load: {}",
            failure.slice, failure.error
        );
    }
    loaf.shutdown().await
}
