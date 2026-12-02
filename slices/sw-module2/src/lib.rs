//! `module2` from the sandwich README complex example.
//!
//! For `RANDOM_FUNCTION` it runs after `module1`; for every event it runs
//! after `module3`.

use std::sync::Arc;

use sandwich::{Dependency, Registrar, Slice};
use sw_module1::{stdout, Output, NEW_INITIALIZE, RANDOM_FUNCTION};

pub struct Module2 {
    out: Output,
}

impl Module2 {
    pub fn new() -> Self {
        Self::with_output(stdout())
    }
    pub fn with_output(out: Output) -> Self {
        Module2 { out }
    }
}

impl Default for Module2 {
    fn default() -> Self {
        Self::new()
    }
}

impl Slice for Module2 {
    fn name(&self) -> &str {
        "module2"
    }

    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        // For RANDOM_FUNCTION, run after module1. For every event, run after
        // module3 (named by string, like the TS original, so this crate does
        // not need to depend on sw-module3).
        r.depends(Dependency::on(RANDOM_FUNCTION).required_before(["module1"]))
            .depends("module3");
        r.on_signal(NEW_INITIALIZE, |s, _cx| async move {
            (s.out)("[module2](NewEvents.Initialize)".into());
            Ok(())
        });
        r.on(RANDOM_FUNCTION, |s, _cx, prev: String| async move {
            (s.out)(format!(
                "  [module2](NewEvents.RandomFunction) - prevResult {prev}"
            ));
            Ok("module2".to_string())
        });
    }
}
