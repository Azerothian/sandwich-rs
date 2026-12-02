//! The sandwich README "basic example": one slice, three lifecycle events.
//!
//! ```text
//! cargo run -p sandwich --example basic
//! ```

use std::sync::Arc;

use sandwich::{events, Jam, Loaf, Registrar, Slice};

struct Module1;

impl Slice for Module1 {
    fn name(&self) -> &str {
        "module1"
    }

    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(events::INITIALIZE, |_s, _loaf, (), _| async {
            println!("Initialize");
            Ok(())
        });
        r.on(events::READY, |_s, _loaf, (), _| async {
            println!("Ready");
            Ok(())
        });
        r.on(events::SHUTDOWN, |_s, _loaf, (), _| async {
            println!("Shutdown");
            Ok(())
        });
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), sandwich::Error> {
    let loaf = Loaf::new(Jam::new("projectName").slice(Module1));
    loaf.start().await?;
    loaf.shutdown().await
}
