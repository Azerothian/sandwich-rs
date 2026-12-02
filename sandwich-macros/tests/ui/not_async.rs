#![allow(unused_imports, unused_variables)]
use std::sync::Arc;
use sandwich::{events, slice, Ctx, Error, Event, Signal};

struct S;

#[slice(name = "s")]
impl S {
    #[on(events::INITIALIZE)]
    fn init(self: Arc<Self>) -> std::future::Ready<Result<(), Error>> {
        std::future::ready(Ok(()))
    }
}

fn main() {}
