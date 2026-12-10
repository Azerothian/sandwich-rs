//! The `Slice` trait, the handler context and the `Registrar` slices declare
//! everything with.

use std::any::{Any, TypeId};
use std::future::Future;
use std::sync::Arc;

use crate::chains::{AnyHandler, BoxFuture, EventType, Handler};
use crate::config::{self, FromEnv, SectionDecl};
use crate::deps::Dependency;
use crate::error::{Error, LoadError};
use crate::event::{Event, Key, Signal};
use crate::health::{check_fn, check_fn_sync, CheckEntry, Probe};
use crate::loaf::Loaf;

/// A module: a name plus everything it declares in [`Slice::register`].
///
/// A slice is usually one type per crate. Its handlers get an owned
/// `Arc<Self>`; keep mutable state behind the slice's own interior
/// mutability (`Mutex`, atomics, `OnceLock`).
pub trait Slice: Any + Send + Sync + 'static {
    /// The slice's unique name (sandwich's `name`, used as its id).
    fn name(&self) -> &str;

    /// Declare handlers, dependencies and crumb rules. Called once during
    /// `load()`, in input order.
    fn register(self: Arc<Self>, r: &mut Registrar<Self>)
    where
        Self: Sized;
}

/// What every handler gets besides its slice and value: a handle to the
/// running [`Loaf`] and the shared args of the call.
pub struct Ctx<A = ()> {
    pub loaf: Loaf,
    pub args: Arc<A>,
}

/// Collects one slice's declarations during `load()`.
pub struct Registrar<S: Slice> {
    slice: Arc<S>,
    pub(crate) name: Arc<str>,
    pub(crate) handlers: Vec<(&'static str, Arc<dyn AnyHandler>)>,
    pub(crate) deps: Vec<Dependency>,
    pub(crate) allow: Vec<&'static str>,
    pub(crate) ignore: Vec<&'static str>,
    pub(crate) sections: Vec<SectionDecl>,
    pub(crate) checks: Vec<CheckEntry>,
    pub(crate) degradable: bool,
    pub(crate) errors: Vec<LoadError>,
}

/// Build a typed handler from a closure that is called inside the returned
/// future, so a panic while creating the future is caught like any other.
pub(crate) fn handler<T, A, F, Fut>(label: Arc<str>, f: F) -> Arc<dyn AnyHandler>
where
    T: Send + 'static,
    A: Send + Sync + 'static,
    F: Fn(Ctx<A>, T) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<T, Error>> + Send + 'static,
{
    let f = Arc::new(f);
    Arc::new(Handler::<T, A> {
        slice: label,
        f: Box::new(move |loaf, t, args| {
            let f = f.clone();
            Box::pin(async move { f(Ctx { loaf, args }, t).await }) as BoxFuture<_>
        }),
    })
}

impl<S: Slice> Registrar<S> {
    pub(crate) fn add(&mut self, event: &'static str, h: Arc<dyn AnyHandler>) -> &mut Self {
        if self.handlers.iter().any(|(e, _)| *e == event) {
            self.errors.push(LoadError::DuplicateHandler {
                slice: self.name.to_string(),
                event,
            });
        } else {
            self.handlers.push((event, h));
        }
        self
    }

    /// Handle a waterfall event. The closure gets this slice, the context and
    /// the previous handler's value (or the start value), and returns the
    /// value for the next handler.
    pub fn on<T, A, F, Fut>(&mut self, ev: Event<T, A>, f: F) -> &mut Self
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Arc<S>, Ctx<A>, T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let slice = self.slice.clone();
        let h = handler(self.name.clone(), move |cx: Ctx<A>, t: T| {
            f(slice.clone(), cx, t)
        });
        self.add(ev.name(), h)
    }

    /// Handle a signal. The closure gets this slice and the context.
    pub fn on_signal<A, F, Fut>(&mut self, sig: Signal<A>, f: F) -> &mut Self
    where
        A: Send + Sync + 'static,
        F: Fn(Arc<S>, Ctx<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), Error>> + Send + 'static,
    {
        let slice = self.slice.clone();
        let h = handler(self.name.clone(), move |cx: Ctx<A>, (): ()| {
            f(slice.clone(), cx)
        });
        self.add(sig.name(), h)
    }

    /// Handle `key` with a function whose parameters the engine fills in:
    /// the slice first, then any [`crate::FromCall`] types (`Ctx<A>`,
    /// `Arc<A>`, `Loaf`, `Context<T>`, `Dep<S>`, …), and for an event the
    /// previous value last. Works for both [`Event`]s and [`Signal`]s; the
    /// compiler checks the signature against the key's type.
    ///
    /// ```ignore
    /// r.handle(ORDER_PLACED, Self::placed);   // async fn placed(self: Arc<Self>, order: Arc<Order>)
    /// r.handle(PRICE, Self::discount);        // async fn discount(self: Arc<Self>, price: u32) -> Result<u32, Error>
    /// ```
    ///
    /// Untyped closures can't choose between the shapes; for those, use
    /// [`Registrar::on`] and [`Registrar::on_signal`].
    pub fn handle<K, H, M>(&mut self, key: K, handler: H) -> &mut Self
    where
        K: crate::handler::Handles<S, H, M>,
    {
        key.register_handler(self, handler);
        self
    }

    /// Add a dependency rule. See [`Dependency`].
    pub fn depends(&mut self, dep: impl Into<Dependency>) -> &mut Self {
        self.deps.push(dep.into());
        self
    }

    /// Allow a crumb. Like sandwich, this applies to **all** slices.
    pub fn allow(&mut self, key: impl Key) -> &mut Self {
        self.allow.push(key.name());
        self
    }

    /// Leave this slice's own handler out of a crumb.
    pub fn ignore(&mut self, key: impl Key) -> &mut Self {
        self.ignore.push(key.name());
        self
    }

    /// Declare that this slice needs the config section `T`. `load()` reads
    /// it before any `LOAD` handler runs; if a required variable is unset or
    /// a value doesn't parse, this slice fails with
    /// [`LoadError::Section`](crate::LoadError::Section) (and so does every
    /// other slice that declared `T`). Slices that don't declare it are not
    /// affected.
    pub fn section<T: FromEnv>(&mut self) -> &mut Self {
        self.section_decl::<T>();
        self
    }

    /// Declare the config section `T` (as [`Registrar::section`]) and set
    /// this slice's defaults for it. They override the fields' own defaults;
    /// the environment and [`Jam::configure`](crate::Jam::configure) override
    /// them.
    ///
    /// ```ignore
    /// r.section_defaults::<Http>(|h| h.port = 3000);
    /// ```
    pub fn section_defaults<T: FromEnv>(
        &mut self,
        f: impl Fn(&mut T) + Send + Sync + 'static,
    ) -> &mut Self {
        self.section_decl::<T>().defaults.push(config::edit(f));
        self
    }

    fn section_decl<T: FromEnv>(&mut self) -> &mut SectionDecl {
        let id = TypeId::of::<T>();
        let i = match self.sections.iter().position(|d| d.type_id == id) {
            Some(i) => i,
            None => {
                self.sections.push(SectionDecl::of::<T>());
                self.sections.len() - 1
            }
        };
        &mut self.sections[i]
    }

    /// Add a readiness check named `name`: the app can take work only
    /// while it passes. `f` gets this slice and returns `Err(reason)` when
    /// not ready. Checks run when someone asks
    /// ([`Loaf::readiness`](crate::Loaf::readiness)), each as its own task,
    /// so a panic is a failed check. A slice that fails to load adds none.
    ///
    /// ```ignore
    /// r.readiness("db", |me| async move {
    ///     me.pool.ping().await.map_err(|e| e.to_string())
    /// });
    /// ```
    pub fn readiness<F, Fut>(&mut self, name: impl Into<String>, f: F) -> &mut Self
    where
        F: Fn(Arc<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        self.check(Probe::Readiness, name, f)
    }

    /// [`Registrar::readiness`] for a check that doesn't need to wait.
    ///
    /// ```ignore
    /// r.readiness_sync("queue", |me| if me.polling() { Ok(()) } else { Err("not polling".into()) });
    /// ```
    pub fn readiness_sync<F>(&mut self, name: impl Into<String>, f: F) -> &mut Self
    where
        F: Fn(&S) -> Result<(), String> + Send + Sync + 'static,
    {
        self.check_sync(Probe::Readiness, name, f)
    }

    /// Add a liveness check: failing it means the process should be
    /// restarted. See [`Registrar::readiness`].
    pub fn liveness<F, Fut>(&mut self, name: impl Into<String>, f: F) -> &mut Self
    where
        F: Fn(Arc<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        self.check(Probe::Liveness, name, f)
    }

    /// [`Registrar::liveness`] for a check that doesn't need to wait.
    pub fn liveness_sync<F>(&mut self, name: impl Into<String>, f: F) -> &mut Self
    where
        F: Fn(&S) -> Result<(), String> + Send + Sync + 'static,
    {
        self.check_sync(Probe::Liveness, name, f)
    }

    fn check<F, Fut>(&mut self, probe: Probe, name: impl Into<String>, f: F) -> &mut Self
    where
        F: Fn(Arc<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        let slice = self.slice.clone();
        self.checks.push(CheckEntry {
            probe,
            name: name.into(),
            slice: Some(self.name.to_string()),
            f: check_fn(move || f(slice.clone())),
        });
        self
    }

    fn check_sync<F>(&mut self, probe: Probe, name: impl Into<String>, f: F) -> &mut Self
    where
        F: Fn(&S) -> Result<(), String> + Send + Sync + 'static,
    {
        let slice = self.slice.clone();
        self.checks.push(CheckEntry {
            probe,
            name: name.into(),
            slice: Some(self.name.to_string()),
            f: check_fn_sync(move || f(&slice)),
        });
        self
    }

    /// Let the app start without this slice: if its `INITIALIZE` or
    /// `READY` handler fails (an error or a panic), `start()` records the
    /// slice as degraded instead of failing, skips the slices that require
    /// it, and carries on. See [`Loaf::degraded`](crate::Loaf::degraded).
    /// Without this, a handler can still opt in for one failure by
    /// returning [`Error::degraded`].
    pub fn degradable(&mut self) -> &mut Self {
        self.degradable = true;
        self
    }

    /// The slice being registered.
    pub fn slice(&self) -> &Arc<S> {
        &self.slice
    }
}

/// What `load()` needs from a slice, without knowing its type.
pub(crate) trait DynSlice: Send + Sync + 'static {
    fn name(&self) -> String;
    fn type_id_of(&self) -> TypeId;
    fn register_dyn(self: Arc<Self>) -> Registered;
    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}

pub(crate) struct Registered {
    pub handlers: Vec<(&'static str, Arc<dyn AnyHandler>)>,
    pub deps: Vec<Dependency>,
    pub allow: Vec<&'static str>,
    pub ignore: Vec<&'static str>,
    pub sections: Vec<SectionDecl>,
    pub checks: Vec<CheckEntry>,
    pub degradable: bool,
    pub errors: Vec<LoadError>,
}

impl<S: Slice> DynSlice for S {
    fn name(&self) -> String {
        Slice::name(self).to_string()
    }
    fn type_id_of(&self) -> TypeId {
        TypeId::of::<S>()
    }
    fn register_dyn(self: Arc<Self>) -> Registered {
        let mut r = Registrar {
            name: Slice::name(&*self).into(),
            slice: self.clone(),
            handlers: Vec::new(),
            deps: Vec::new(),
            allow: Vec::new(),
            ignore: Vec::new(),
            sections: Vec::new(),
            checks: Vec::new(),
            degradable: false,
            errors: Vec::new(),
        };
        self.register(&mut r);
        Registered {
            handlers: r.handlers,
            deps: r.deps,
            allow: r.allow,
            ignore: r.ignore,
            sections: r.sections,
            checks: r.checks,
            degradable: r.degradable,
            errors: r.errors,
        }
    }
    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

pub(crate) fn event_type_of<K: Key>() -> EventType {
    EventType::of::<K::Value, K::Args>()
}
