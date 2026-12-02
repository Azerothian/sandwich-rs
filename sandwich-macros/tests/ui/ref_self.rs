#![allow(unused_imports)]
use std::sync::Arc;
use sandwich::{events, slice, Ctx, Error};

struct S;

#[slice(name = "s")]
impl S {
    #[on(events::INITIALIZE)]
    async fn init(&self, _cx: Ctx) -> Result<(), Error> {
        Ok(())
    }
}

fn main() {}
