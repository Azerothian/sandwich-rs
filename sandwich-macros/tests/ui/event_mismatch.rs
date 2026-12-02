#![allow(unused_imports, unused_variables)]
use std::sync::Arc;
use sandwich::{events, slice, Ctx, Error, Event, Signal};

const PRICE: Event<u32> = Event::new("price");

struct S;

#[slice(name = "s")]
impl S {
    // an Event<u32> handler must return Result<u32, Error>
    #[on(PRICE)]
    async fn price(self: Arc<Self>, prev: u32) -> Result<String, Error> {
        Ok(prev.to_string())
    }
}

fn main() {}
