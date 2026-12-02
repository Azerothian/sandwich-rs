//! `module1` from the sandwich README complex example.
//!
//! It owns the two custom events, so their value types live here. Under
//! deny-by-default crumbs it `allow`s them, which allows them for every slice.

use std::sync::Arc;

use sandwich::{events, Event, Registrar, Signal, Slice};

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

impl Module1 {
    pub fn new() -> Self {
        Self::with_output(stdout())
    }
    pub fn with_output(out: Output) -> Self {
        Module1 { out }
    }
}

impl Default for Module1 {
    fn default() -> Self {
        Self::new()
    }
}

impl Slice for Module1 {
    fn name(&self) -> &str {
        "module1"
    }

    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        // under deny-by-default crumbs, the owner allows its events for all slices
        r.allow(NEW_INITIALIZE).allow(RANDOM_FUNCTION);
        r.on_signal(events::INITIALIZE, |_s, cx| async move {
            cx.loaf.emit(NEW_INITIALIZE, ()).await
        });
        r.on_signal(NEW_INITIALIZE, |s, cx| async move {
            (s.out)("[module1](NewEvents.Initialize) - start".into());
            let result = cx.loaf.execute(RANDOM_FUNCTION, "start".into(), ()).await?;
            (s.out)(format!(
                "[module1](NewEvents.Initialize) - execute(NewEvents.RandomFunction) - result {result}"
            ));
            Ok(())
        });
        r.on(RANDOM_FUNCTION, |s, _cx, prev: String| async move {
            (s.out)(format!(
                "  [module1](NewEvents.RandomFunction) - prevResult {prev}"
            ));
            Ok("module1".to_string())
        });
    }
}
