//! Shared helpers for the ported jest tests.
#![allow(dead_code)]

use std::future::Future;
use std::sync::{Arc, Mutex};

use sandwich::{Dependency, Error, Event, Loaf, Registrar, Slice};

/// Declare async tests that run under both tokio flavours:
/// `name::current_thread` and `name::multi_thread`.
#[macro_export]
macro_rules! dual {
    ($(async fn $name:ident() $body:block)*) => {$(
        mod $name {
            #[allow(unused_imports)]
            use super::*;
            #[tokio::test(flavor = "current_thread")]
            async fn current_thread() $body
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn multi_thread() $body
        }
    )*};
}

type Reg = Box<dyn Fn(&mut Registrar<TestSlice>) + Send + Sync>;

/// A slice built from closures, the Rust stand-in for a TS object slice.
pub struct TestSlice {
    pub name: String,
    deps: Vec<Dependency>,
    allow: Vec<&'static str>,
    ignore: Vec<&'static str>,
    regs: Vec<Reg>,
}

impl TestSlice {
    pub fn new(name: &str) -> Self {
        TestSlice {
            name: name.to_string(),
            deps: Vec::new(),
            allow: Vec::new(),
            ignore: Vec::new(),
            regs: Vec::new(),
        }
    }

    pub fn dep(mut self, d: impl Into<Dependency>) -> Self {
        self.deps.push(d.into());
        self
    }

    pub fn allow(mut self, names: &[&'static str]) -> Self {
        self.allow.extend_from_slice(names);
        self
    }

    pub fn ignore(mut self, names: &[&'static str]) -> Self {
        self.ignore.extend_from_slice(names);
        self
    }

    /// Handle `ev` with a closure that does not need the slice.
    pub fn on<T, A, F, Fut>(self, ev: Event<T, A>, f: F) -> Self
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Loaf, T, Arc<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        self.on_slice(ev, move |_s, l, t, a| f(l, t, a))
    }

    /// Handle `ev` with a closure that gets the slice too.
    pub fn on_slice<T, A, F, Fut>(mut self, ev: Event<T, A>, f: F) -> Self
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Arc<TestSlice>, Loaf, T, Arc<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let f = Arc::new(f);
        self.regs
            .push(Box::new(move |r: &mut Registrar<TestSlice>| {
                let f = f.clone();
                r.on(ev, move |s, l, t, a| f(s, l, t, a));
            }));
        self
    }

    /// Push `entry` to `log` when `ev` runs.
    pub fn log<A: Send + Sync + 'static>(self, ev: Event<(), A>, log: &Log, entry: &str) -> Self {
        let log = log.clone();
        let entry = entry.to_string();
        self.on(ev, move |_l, (), _a: Arc<A>| {
            log.push(&entry);
            async { Ok(()) }
        })
    }
}

impl Slice for TestSlice {
    fn name(&self) -> &str {
        &self.name
    }
    fn dependencies(&self) -> Vec<Dependency> {
        self.deps.clone()
    }
    fn allow(&self) -> Vec<&'static str> {
        self.allow.clone()
    }
    fn ignore(&self) -> Vec<&'static str> {
        self.ignore.clone()
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        for reg in &self.regs {
            reg(r);
        }
    }
}

/// A shared, ordered log of strings.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn push(&self, s: &str) {
        self.0.lock().unwrap().push(s.to_string());
    }
    pub fn get(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
    pub fn index(&self, s: &str) -> usize {
        self.get()
            .iter()
            .position(|x| x == s)
            .unwrap_or_else(|| panic!("`{s}` not in log"))
    }
    pub fn contains(&self, s: &str) -> bool {
        self.get().iter().any(|x| x == s)
    }
}

/// Strings → owned vec, for `assert_eq!`.
pub fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

pub fn idx(list: &[String], s: &str) -> usize {
    list.iter()
        .position(|x| x == s)
        .unwrap_or_else(|| panic!("`{s}` not in {list:?}"))
}
