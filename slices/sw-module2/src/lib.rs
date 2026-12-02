//! `module2` from the sandwich README complex example.
//!
//! For `RANDOM_FUNCTION` it runs after `module1`; for every event it runs
//! after `module3`. `module3` is named by string, like the TS original, so
//! this crate does not need to depend on `sw-module3`.

use std::sync::Arc;

use sandwich::{slice, Ctx, Error};
use sw_module1::{stdout, Output, NEW_INITIALIZE, RANDOM_FUNCTION};

pub struct Module2 {
    out: Output,
}

impl Default for Module2 {
    fn default() -> Self {
        Self::new()
    }
}

#[slice(
    name = "module2",
    depends(on(RANDOM_FUNCTION).required_before(["module1"])),
    depends("module3"),
)]
impl Module2 {
    pub fn new() -> Self {
        Self::with_output(stdout())
    }

    pub fn with_output(out: Output) -> Self {
        Module2 { out }
    }

    #[on(NEW_INITIALIZE)]
    async fn new_initialize(self: Arc<Self>, _cx: Ctx) -> Result<(), Error> {
        (self.out)("[module2](NewEvents.Initialize)".into());
        Ok(())
    }

    #[on(RANDOM_FUNCTION)]
    async fn random_function(self: Arc<Self>, _cx: Ctx, prev: String) -> Result<String, Error> {
        (self.out)(format!(
            "  [module2](NewEvents.RandomFunction) - prevResult {prev}"
        ));
        Ok("module2".to_string())
    }
}
