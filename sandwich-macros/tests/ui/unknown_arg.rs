#![allow(unused_imports, unused_variables)]
use std::sync::Arc;
use sandwich::{events, slice, Ctx, Error};

struct S;

#[slice(name = "s", requires("x"))]
impl S {
    #[on(events::INITIALIZE)]
    async fn init(self: Arc<Self>, _cx: Ctx) -> Result<(), Error> {
        Ok(())
    }
}

fn main() {}
