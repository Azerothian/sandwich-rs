//! The sandwich README "basic example": one slice, three lifecycle events.
//!
//! ```text
//! cargo run -p sandwich --example basic
//! ```

use std::sync::Arc;

use sandwich::{events, Jam, Registrar, Slice};

struct Module1;

impl Slice for Module1 {
    fn name(&self) -> &str {
        "module1"
    }

    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on_signal(events::INITIALIZE, |_s, _cx| async {
            println!("Initialize");
            Ok(())
        });
        r.on_signal(events::READY, |_s, _cx| async {
            println!("Ready");
            Ok(())
        });
        r.on_signal(events::SHUTDOWN, |_s, _cx| async {
            println!("Shutdown");
            Ok(())
        });
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), sandwich::Error> {
    let (loaf, _report) = Jam::new("projectName").slice(Module1).load().await?;
    loaf.start().await?;
    loaf.shutdown().await
}
