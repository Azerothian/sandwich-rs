//! `module3` from the sandwich README complex example.

use std::sync::Arc;

use sandwich::{Registrar, Slice};
use sw_module1::{stdout, Output, NEW_INITIALIZE, RANDOM_FUNCTION};

pub struct Module3 {
    out: Output,
}

impl Module3 {
    pub fn new() -> Self {
        Self::with_output(stdout())
    }
    pub fn with_output(out: Output) -> Self {
        Module3 { out }
    }
}

impl Default for Module3 {
    fn default() -> Self {
        Self::new()
    }
}

impl Slice for Module3 {
    fn name(&self) -> &str {
        "module3"
    }

    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(NEW_INITIALIZE, |s, _loaf, (), _| async move {
            (s.out)("[module3](NewEvents.Initialize)".into());
            Ok(())
        });
        r.on(RANDOM_FUNCTION, |s, _loaf, prev: String, _| async move {
            (s.out)(format!(
                "  [module3](NewEvents.RandomFunction) - prevResult {prev}"
            ));
            Ok("module3".to_string())
        });
    }
}
