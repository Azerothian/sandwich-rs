#![allow(unused_imports, unused_variables)]
use std::sync::Arc;
use sandwich::{events, slice, Ctx, Error};

struct S;

#[slice(name = "s")]
impl Clone for S {
    fn clone(&self) -> Self {
        S
    }
}

fn main() {}
