//! Shared helpers for the ported jest tests.
#![allow(dead_code)]

use std::future::Future;
use std::sync::{Arc, Mutex};

use sandwich::{
    Ctx, Dependency, Error, Event, Jam, Key, LoadReport, Loaf, Registrar, Signal, Slice,
};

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
/// Every declaration is replayed inside `register`.
pub struct TestSlice {
    pub name: String,
    regs: Vec<Reg>,
}

impl TestSlice {
    pub fn new(name: &str) -> Self {
        TestSlice {
            name: name.to_string(),
            regs: Vec::new(),
        }
    }

    fn reg(mut self, f: impl Fn(&mut Registrar<TestSlice>) + Send + Sync + 'static) -> Self {
        self.regs.push(Box::new(f));
        self
    }

    /// Any other declaration, replayed inside `register`.
    pub fn with_reg(self, f: impl Fn(&mut Registrar<TestSlice>) + Send + Sync + 'static) -> Self {
        self.reg(f)
    }

    pub fn dep(self, d: impl Into<Dependency>) -> Self {
        let d = d.into();
        self.reg(move |r| {
            r.depends(d.clone());
        })
    }

    pub fn allow(self, key: impl Key) -> Self {
        self.reg(move |r| {
            r.allow(key);
        })
    }

    pub fn ignore(self, key: impl Key) -> Self {
        self.reg(move |r| {
            r.ignore(key);
        })
    }

    /// Handle a waterfall event with a closure that does not need the slice.
    pub fn on<T, A, F, Fut>(self, ev: Event<T, A>, f: F) -> Self
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Ctx<A>, T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        self.on_slice(ev, move |_s, cx, t| f(cx, t))
    }

    /// Handle a waterfall event with a closure that gets the slice too.
    pub fn on_slice<T, A, F, Fut>(self, ev: Event<T, A>, f: F) -> Self
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Arc<TestSlice>, Ctx<A>, T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let f = Arc::new(f);
        self.reg(move |r| {
            let f = f.clone();
            r.on(ev, move |s, cx, t| f(s, cx, t));
        })
    }

    /// Handle a signal with a closure that does not need the slice.
    pub fn on_signal<A, F, Fut>(self, sig: Signal<A>, f: F) -> Self
    where
        A: Send + Sync + 'static,
        F: Fn(Ctx<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), Error>> + Send + 'static,
    {
        self.on_signal_slice(sig, move |_s, cx| f(cx))
    }

    /// Handle a signal with a closure that gets the slice too.
    pub fn on_signal_slice<A, F, Fut>(self, sig: Signal<A>, f: F) -> Self
    where
        A: Send + Sync + 'static,
        F: Fn(Arc<TestSlice>, Ctx<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), Error>> + Send + 'static,
    {
        let f = Arc::new(f);
        self.reg(move |r| {
            let f = f.clone();
            r.on_signal(sig, move |s, cx| f(s, cx));
        })
    }

    /// Push `entry` to `log` when `sig` runs.
    pub fn log<A: Send + Sync + 'static>(self, sig: Signal<A>, log: &Log, entry: &str) -> Self {
        let log = log.clone();
        let entry = entry.to_string();
        self.on_signal(sig, move |_cx: Ctx<A>| {
            log.push(&entry);
            async { Ok(()) }
        })
    }
}

impl Slice for TestSlice {
    fn name(&self) -> &str {
        &self.name
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        for reg in &self.regs {
            reg(r);
        }
    }
}

/// `jam.load()`, which must succeed (no cycle).
pub async fn load(jam: Jam) -> (Loaf, LoadReport) {
    jam.load().await.expect("load")
}

/// A loaded `Loaf` with no slices.
pub async fn empty() -> Loaf {
    load(Jam::new("empty")).await.0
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

/// Run the compiled example `name` and return its stdout lines, or `None`
/// if it isn't built (plain `cargo test` builds examples; `--test x` does
/// not). The test binary's location differs between cargo versions, so look
/// upward for the profile directory that holds `examples/`.
pub fn run_example(name: &str) -> Option<Vec<String>> {
    let exe = std::env::current_exe().ok()?;
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let bin = exe
        .ancestors()
        .map(|d| d.join("examples").join(&file))
        .find(|p| p.is_file());
    let Some(bin) = bin else {
        eprintln!("skipping: examples/{file} not built (run plain `cargo test`)");
        return None;
    };
    let out = std::process::Command::new(&bin).output().ok()?;
    assert!(
        out.status.success(),
        "{name} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(
        String::from_utf8(out.stdout)
            .expect("utf-8 output")
            .lines()
            .map(str::to_string)
            .collect(),
    )
}
