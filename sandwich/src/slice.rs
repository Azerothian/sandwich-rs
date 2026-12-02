//! The `Slice` trait and the `Registrar` slices declare their handlers with.

use std::any::Any;
use std::future::Future;
use std::sync::Arc;

use crate::chains::{erase, EventType, Handler};
use crate::deps::Dependency;
use crate::error::Error;
use crate::event::Event;
use crate::loaf::Loaf;

/// A module: a name, dependency rules, crumb allow/ignore lists and handlers.
///
/// A slice is usually one type per crate. Its handlers get an owned
/// `Arc<Self>`; keep mutable state behind the slice's own interior mutability
/// (`Mutex`, atomics, `OnceLock`).
pub trait Slice: Any + Send + Sync + 'static {
    /// The slice's unique name (sandwich's `name`, used as its id).
    fn name(&self) -> &str;

    /// Ordering and requirement rules. See [`Dependency`].
    fn dependencies(&self) -> Vec<Dependency> {
        Vec::new()
    }

    /// Crumb names to allow. This applies to **all** slices, like sandwich.
    fn allow(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Crumb names this slice's own handlers are left out of.
    fn ignore(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Declare handlers. Called once during `load()`, in input order.
    fn register(self: Arc<Self>, r: &mut Registrar<Self>)
    where
        Self: Sized;
}

/// Collects one slice's handlers during `load()`.
pub struct Registrar<S: Slice> {
    slice: Arc<S>,
    pub(crate) name: Arc<str>,
    pub(crate) handlers: Vec<(&'static str, Arc<Handler>)>,
    pub(crate) errors: Vec<Error>,
}

impl<S: Slice> Registrar<S> {
    /// Handle `ev`. The closure gets this slice, a `Loaf` handle, the previous
    /// handler's value (or the start value) and the shared args, and returns
    /// the value for the next handler.
    pub fn on<T, A, F, Fut>(&mut self, ev: Event<T, A>, f: F)
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Arc<S>, Loaf, T, Arc<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let event = ev.name();
        if self.handlers.iter().any(|(e, _)| *e == event) {
            self.errors.push(Error::DuplicateHandler {
                slice: self.name.to_string(),
                event,
            });
            return;
        }
        let slice = self.slice.clone();
        let erased = erase(event, move |loaf: Loaf, t: T, a: Arc<A>| {
            f(slice.clone(), loaf, t, a)
        });
        self.handlers.push((
            event,
            Arc::new(Handler {
                slice: self.name.clone(),
                ty: EventType::of::<T, A>(),
                f: erased,
            }),
        ));
    }

    /// The slice being registered.
    pub fn slice(&self) -> &Arc<S> {
        &self.slice
    }
}

/// What the loaf needs from a slice, without knowing its type.
pub(crate) trait DynSlice: Send + Sync + 'static {
    fn name(&self) -> String;
    fn dependencies(&self) -> Vec<Dependency>;
    fn allow(&self) -> Vec<&'static str>;
    fn ignore(&self) -> Vec<&'static str>;
    fn register_dyn(self: Arc<Self>) -> Registered;
    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}

pub(crate) struct Registered {
    pub handlers: Vec<(&'static str, Arc<Handler>)>,
    pub errors: Vec<Error>,
}

impl<S: Slice> DynSlice for S {
    fn name(&self) -> String {
        Slice::name(self).to_string()
    }
    fn dependencies(&self) -> Vec<Dependency> {
        Slice::dependencies(self)
    }
    fn allow(&self) -> Vec<&'static str> {
        Slice::allow(self)
    }
    fn ignore(&self) -> Vec<&'static str> {
        Slice::ignore(self)
    }
    fn register_dyn(self: Arc<Self>) -> Registered {
        let mut r = Registrar {
            name: Slice::name(&*self).into(),
            slice: self.clone(),
            handlers: Vec::new(),
            errors: Vec::new(),
        };
        self.register(&mut r);
        Registered {
            handlers: r.handlers,
            errors: r.errors,
        }
    }
    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}
