#![allow(unused_imports, unused_variables)]
use std::sync::Arc;
use sandwich::{events, slice, Ctx, Error, Event, Signal};

struct S;

#[slice(name = "s")]
impl S {
    #[on(events::INITIALIZE)]
    async fn init(self: Arc<Self>, a: Ctx, b: Ctx) -> Result<(), Error> {
        Ok(())
    }
}

fn main() {}
