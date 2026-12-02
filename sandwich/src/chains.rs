//! Typed handler chains (sandwich's `utils/chains.ts`).
//!
//! Each event has one chain of `Handler<T, A>`, stored behind `dyn AnyChain`
//! and downcast **once per call** to its typed form. Values flow through a
//! chain unboxed. Callers snapshot a chain (`Arc<[..]>`) and release the lock
//! before running it, so no lock is held across an `.await`.

use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use crate::error::Error;
use crate::loaf::Loaf;

/// A boxed, `Send`, `'static` future.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// The `(T, A)` type an event name is bound to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EventType {
    pub id: TypeId,
    pub name: &'static str,
}

impl EventType {
    pub fn of<T: 'static, A: 'static>() -> Self {
        EventType {
            id: TypeId::of::<(T, A)>(),
            name: std::any::type_name::<(T, A)>(),
        }
    }
}

pub(crate) type HandlerFn<T, A> =
    dyn Fn(Loaf, T, Arc<A>) -> BoxFuture<Result<T, Error>> + Send + Sync;

/// One typed handler.
pub(crate) struct Handler<T, A> {
    pub slice: Arc<str>,
    pub f: Box<HandlerFn<T, A>>,
}

/// A handler whose `(T, A)` is erased, as collected by the `Registrar`.
pub(crate) trait AnyHandler: Send + Sync + 'static {
    fn ty(&self) -> EventType;
    fn empty_chain(&self) -> Box<dyn AnyChain>;
    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}

impl<T: Send + 'static, A: Send + Sync + 'static> AnyHandler for Handler<T, A> {
    fn ty(&self) -> EventType {
        EventType::of::<T, A>()
    }
    fn empty_chain(&self) -> Box<dyn AnyChain> {
        Box::new(Chain::<T, A> {
            handlers: Arc::from(Vec::new()),
        })
    }
    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

/// Recover a typed handler.
pub(crate) fn typed<T: Send + 'static, A: Send + Sync + 'static>(
    h: &Arc<dyn AnyHandler>,
) -> Option<Arc<Handler<T, A>>> {
    h.clone().into_any().downcast::<Handler<T, A>>().ok()
}

pub(crate) type Snapshot<T, A> = Arc<[Arc<Handler<T, A>>]>;

/// One event's chain, typed.
pub(crate) struct Chain<T, A> {
    pub handlers: Snapshot<T, A>,
}

/// A chain whose `(T, A)` is erased.
pub(crate) trait AnyChain: Send + Sync {
    fn as_any(&self) -> &dyn Any;
    /// Add a handler at the back (or front). Handlers of another type are
    /// ignored: types are checked before anything is added.
    fn add(&mut self, h: &Arc<dyn AnyHandler>, front: bool);
    fn len(&self) -> usize;
}

impl<T: Send + 'static, A: Send + Sync + 'static> AnyChain for Chain<T, A> {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn add(&mut self, h: &Arc<dyn AnyHandler>, front: bool) {
        let Some(h) = typed::<T, A>(h) else {
            return;
        };
        let mut v = Vec::with_capacity(self.handlers.len() + 1);
        if front {
            v.push(h.clone());
        }
        v.extend(self.handlers.iter().cloned());
        if !front {
            v.push(h);
        }
        self.handlers = v.into();
    }
    fn len(&self) -> usize {
        self.handlers.len()
    }
}

/// Every chain, plus the lock set.
#[derive(Default)]
pub(crate) struct Chains {
    pub funcs: HashMap<&'static str, Box<dyn AnyChain>>,
    pub locks: HashSet<&'static str>,
}

impl Chains {
    /// Append handlers. A no-op while `event` is locked.
    pub fn push(&mut self, event: &'static str, hs: &[Arc<dyn AnyHandler>]) {
        self.add(event, hs, false);
    }

    /// Prepend a handler. A no-op while `event` is locked.
    pub fn unshift(&mut self, event: &'static str, h: &Arc<dyn AnyHandler>) {
        self.add(event, std::slice::from_ref(h), true);
    }

    fn add(&mut self, event: &'static str, hs: &[Arc<dyn AnyHandler>], front: bool) {
        if self.locks.contains(event) || hs.is_empty() {
            return;
        }
        let chain = self
            .funcs
            .entry(event)
            .or_insert_with(|| hs[0].empty_chain());
        for h in hs {
            chain.add(h, front);
        }
    }

    /// Remove every handler. A no-op while `event` is locked.
    pub fn clear(&mut self, event: &'static str) {
        if !self.locks.contains(event) {
            self.funcs.remove(event);
        }
    }

    /// The typed snapshot of `event`'s chain. `Err(())` if the chain holds
    /// another type.
    pub fn snapshot<T: Send + 'static, A: Send + Sync + 'static>(
        &self,
        event: &str,
    ) -> Result<Option<Snapshot<T, A>>, ()> {
        match self.funcs.get(event) {
            None => Ok(None),
            Some(c) => c
                .as_any()
                .downcast_ref::<Chain<T, A>>()
                .map(|c| Some(c.handlers.clone()))
                .ok_or(()),
        }
    }
}

/// Polls a future inside `catch_unwind`, so a panicking handler becomes an
/// `Err` instead of tearing down the caller.
pub(crate) struct CatchUnwind<F: ?Sized>(pub Pin<Box<F>>);

impl<F: Future + ?Sized> Future for CatchUnwind<F> {
    type Output = Result<F::Output, String>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let fut = self.0.as_mut();
        match std::panic::catch_unwind(AssertUnwindSafe(|| fut.poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(v)) => Poll::Ready(Ok(v)),
            Err(payload) => Poll::Ready(Err(panic_message(payload.as_ref()))),
        }
    }
}

pub(crate) fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

/// Drive several futures concurrently on the current task and collect their
/// outputs in input order. No task is spawned, so no runtime is needed.
pub(crate) struct JoinAll<T> {
    futs: Vec<Option<BoxFuture<T>>>,
    out: Vec<Option<T>>,
}

impl<T> JoinAll<T> {
    pub fn new(futs: Vec<BoxFuture<T>>) -> Self {
        let out = futs.iter().map(|_| None).collect();
        JoinAll {
            futs: futs.into_iter().map(Some).collect(),
            out,
        }
    }
}

// Never pin-projects into `T` or the futures (they are boxed), so moving a
// `JoinAll` is always fine.
impl<T> Unpin for JoinAll<T> {}

impl<T> Future for JoinAll<T> {
    type Output = Vec<T>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Vec<T>> {
        let this = self.get_mut();
        let mut pending = false;
        for (slot, out) in this.futs.iter_mut().zip(this.out.iter_mut()) {
            if let Some(f) = slot {
                match f.as_mut().poll(cx) {
                    Poll::Ready(v) => {
                        *out = Some(v);
                        *slot = None;
                    }
                    Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(this.out.iter_mut().filter_map(Option::take).collect())
        }
    }
}
