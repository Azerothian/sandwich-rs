//! `module1` from the sandwich README complex example.
//!
//! It owns the two custom events, so their value types live here. Under
//! deny-by-default crumbs it `allow`s them, which allows them for every slice.

use std::sync::Arc;

use sandwich::{events, slice, Ctx, Error, Event, Signal};

/// Emitted from module1's `INITIALIZE` handler.
pub const NEW_INITIALIZE: Signal = Signal::new("module1:initialize");
/// A waterfall of slice names.
pub const RANDOM_FUNCTION: Event<String> = Event::new("module1:random-func");

/// Where the example slices print. Defaults to stdout; tests capture it.
pub type Output = Arc<dyn Fn(String) + Send + Sync>;

/// An [`Output`] that prints to stdout.
pub fn stdout() -> Output {
    Arc::new(|line| println!("{line}"))
}

pub struct Module1 {
    out: Output,
}

impl Default for Module1 {
    fn default() -> Self {
        Self::new()
    }
}

#[slice(name = "module1", allow(NEW_INITIALIZE, RANDOM_FUNCTION))]
impl Module1 {
    pub fn new() -> Self {
        Self::with_output(stdout())
    }

    pub fn with_output(out: Output) -> Self {
        Module1 { out }
    }

    #[on(events::INITIALIZE)]
    async fn initialize(self: Arc<Self>, cx: Ctx) -> Result<(), Error> {
        cx.loaf.emit(NEW_INITIALIZE, ()).await
    }

    #[on(NEW_INITIALIZE)]
    async fn new_initialize(self: Arc<Self>, cx: Ctx) -> Result<(), Error> {
        (self.out)("[module1](NewEvents.Initialize) - start".into());
        let result = cx.loaf.execute(RANDOM_FUNCTION, "start".into(), ()).await?;
        (self.out)(format!(
            "[module1](NewEvents.Initialize) - execute(NewEvents.RandomFunction) - result {result}"
        ));
        Ok(())
    }

    #[on(RANDOM_FUNCTION)]
    async fn random_function(self: Arc<Self>, _cx: Ctx, prev: String) -> Result<String, Error> {
        (self.out)(format!(
            "  [module1](NewEvents.RandomFunction) - prevResult {prev}"
        ));
        Ok("module1".to_string())
    }
}
