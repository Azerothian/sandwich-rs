#![allow(unused_imports, unused_variables)]
use std::sync::Arc;
use sandwich::{events, slice, Ctx, Error, Event, Signal};

pub struct Order;
const ORDER: Signal<Order> = Signal::new("order");

struct S;

#[slice(name = "s")]
impl S {
    // the signal carries Order, not String
    #[on(ORDER)]
    async fn placed(self: Arc<Self>, name: Arc<String>) -> Result<(), Error> {
        Ok(())
    }
}

fn main() {}
