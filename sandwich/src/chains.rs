//! Type-erased handler chains (sandwich's `utils/chains.ts`).
//!
//! The chains live inside the [`crate::Loaf`]. This module holds the erased
//! handler type, the per-event bookkeeping and the panic-catching wrapper.
//! Nothing here holds a lock across an `.await`: callers snapshot a chain
//! (`Arc<[Arc<Handler>]>`) and release the lock before running it.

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

pub(crate) type AnyValue = Box<dyn Any + Send>;
pub(crate) type AnyArgs = Arc<dyn Any + Send + Sync>;
pub(crate) type ErasedFn =
    Arc<dyn Fn(Loaf, AnyValue, AnyArgs) -> BoxFuture<Result<AnyValue, Error>> + Send + Sync>;
pub(crate) type Cloner = Arc<dyn Fn(&(dyn Any + Send)) -> Option<AnyValue> + Send + Sync>;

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

/// One handler in a chain.
pub(crate) struct Handler {
    pub slice: Arc<str>,
    pub ty: EventType,
    pub f: ErasedFn,
}

/// Per-event options (sandwich's `setOptions`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChainOptions {
    /// Every handler gets the start value, and `execute` returns the start
    /// value. Needs `T: Clone` (enforced by [`crate::Loaf::set_options`]).
    pub ignore_return: bool,
}

#[derive(Clone)]
pub(crate) struct StoredOptions {
    pub opts: ChainOptions,
    pub cloner: Cloner,
}

pub(crate) type Snapshot = Arc<[Arc<Handler>]>;

#[derive(Default)]
pub(crate) struct Chains {
    pub funcs: HashMap<&'static str, Snapshot>,
    pub locks: HashSet<&'static str>,
    pub options: HashMap<&'static str, StoredOptions>,
}

impl Chains {
    /// Append handlers. A no-op while `event` is locked.
    pub fn push(&mut self, event: &'static str, hs: Vec<Arc<Handler>>) {
        if self.locks.contains(event) {
            return;
        }
        let mut v: Vec<Arc<Handler>> = self
            .funcs
            .get(event)
            .map(|s| s.to_vec())
            .unwrap_or_default();
        v.extend(hs);
        self.funcs.insert(event, v.into());
    }

    /// Prepend a handler. A no-op while `event` is locked.
    pub fn unshift(&mut self, event: &'static str, h: Arc<Handler>) {
        if self.locks.contains(event) {
            return;
        }
        let mut v = vec![h];
        if let Some(s) = self.funcs.get(event) {
            v.extend(s.iter().cloned());
        }
        self.funcs.insert(event, v.into());
    }

    /// Remove every handler. A no-op while `event` is locked.
    pub fn clear(&mut self, event: &'static str) {
        if !self.locks.contains(event) {
            self.funcs.remove(event);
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

/// Wrap a typed closure as an erased handler function.
pub(crate) fn erase<T, A, F, Fut>(event: &'static str, f: F) -> ErasedFn
where
    T: Send + 'static,
    A: Send + Sync + 'static,
    F: Fn(Loaf, T, Arc<A>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<T, Error>> + Send + 'static,
{
    let f = Arc::new(f);
    Arc::new(move |loaf: Loaf, input: AnyValue, args: AnyArgs| {
        let f = f.clone();
        Box::pin(async move {
            let mismatch = || Error::EventTypeMismatch {
                event,
                expected: std::any::type_name::<(T, A)>(),
                found: "a different type",
            };
            let t = *input.downcast::<T>().map_err(|_| mismatch())?;
            let a = args.downcast::<A>().map_err(|_| mismatch())?;
            let out = f(loaf, t, a).await?;
            Ok(Box::new(out) as AnyValue)
        }) as BoxFuture<Result<AnyValue, Error>>
    })
}

pub(crate) fn cloner<T: Clone + Send + 'static>() -> Cloner {
    Arc::new(|v: &(dyn Any + Send)| {
        v.downcast_ref::<T>()
            .map(|t| Box::new(t.clone()) as AnyValue)
    })
}
