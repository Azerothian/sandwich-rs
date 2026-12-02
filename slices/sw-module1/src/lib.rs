//! `module1` from the sandwich README complex example.
//!
//! It owns the two custom events, so their value types live here. Under
//! deny-by-default crumbs it `allow`s them, which allows them for every slice.

use std::sync::Arc;

use sandwich::{events, ChainOptions, Event, Loaf, Registrar, Slice};

/// Fired (with `ignore_return`) from module1's `INITIALIZE` handler.
pub const NEW_INITIALIZE: Event<()> = Event::new("module1:initialize");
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

    fn allow(&self) -> Vec<&'static str> {
        vec![NEW_INITIALIZE.name(), RANDOM_FUNCTION.name()]
    }

    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(events::INITIALIZE, |_s, loaf: Loaf, (), _| async move {
            // every handler receives the start value instead of the previous result
            loaf.set_options(
                NEW_INITIALIZE,
                ChainOptions {
                    ignore_return: true,
                },
            );
            loaf.execute(NEW_INITIALIZE, (), ()).await
        });
        r.on(NEW_INITIALIZE, |s, loaf: Loaf, (), _| async move {
            (s.out)("[module1](NewEvents.Initialize) - start".into());
            let result = loaf.execute(RANDOM_FUNCTION, "start".into(), ()).await?;
            (s.out)(format!(
                "[module1](NewEvents.Initialize) - execute(NewEvents.RandomFunction) - result {result}"
            ));
            Ok(())
        });
        r.on(RANDOM_FUNCTION, |s, _loaf, prev: String, _| async move {
            (s.out)(format!(
                "  [module1](NewEvents.RandomFunction) - prevResult {prev}"
            ));
            Ok("module1".to_string())
        });
    }
}
