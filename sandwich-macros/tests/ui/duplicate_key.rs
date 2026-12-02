#![allow(unused_imports, unused_variables)]
use std::sync::Arc;
use sandwich::{events, slice, Ctx, Error};

struct S;

#[slice(name = "s")]
impl S {
    #[on(events::INITIALIZE)]
    async fn a(self: Arc<Self>, _cx: Ctx) -> Result<(), Error> {
        Ok(())
    }

    #[on(events::INITIALIZE)]
    async fn b(self: Arc<Self>, _cx: Ctx) -> Result<(), Error> {
        Ok(())
    }
}

fn main() {}
