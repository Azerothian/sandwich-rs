//! `module3` from the sandwich README complex example.

use std::sync::Arc;

use sandwich::{slice, Ctx, Error};
use sw_module1::{stdout, Output, NEW_INITIALIZE, RANDOM_FUNCTION};

pub struct Module3 {
    out: Output,
}

impl Default for Module3 {
    fn default() -> Self {
        Self::new()
    }
}

#[slice(name = "module3")]
impl Module3 {
    pub fn new() -> Self {
        Self::with_output(stdout())
    }

    pub fn with_output(out: Output) -> Self {
        Module3 { out }
    }

    #[on(NEW_INITIALIZE)]
    async fn new_initialize(self: Arc<Self>, _cx: Ctx) -> Result<(), Error> {
        (self.out)("[module3](NewEvents.Initialize)".into());
        Ok(())
    }

    #[on(RANDOM_FUNCTION)]
    async fn random_function(self: Arc<Self>, _cx: Ctx, prev: String) -> Result<String, Error> {
        (self.out)(format!(
            "  [module3](NewEvents.RandomFunction) - prevResult {prev}"
        ));
        Ok("module3".to_string())
    }
}
