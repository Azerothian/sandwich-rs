#![allow(unused_imports)]
use sandwich::{Jam, Loaf};

fn configure() -> Jam {
    Jam::new("t")
}

#[sandwich::test]
async fn no_jam(_loaf: Loaf) {}

#[sandwich::test(jam = configure)]
async fn no_param() {}

#[sandwich::test(jam = configure)]
fn not_async(_loaf: Loaf) {}

#[sandwich::test(jam = configure)]
async fn generic<T>(_loaf: Loaf) {}

#[sandwich::test(jam = configure)]
async fn with_where(_loaf: Loaf)
where
    u8: Copy,
{
}

fn main() {}
