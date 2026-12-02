//! The engine: `Jam` (config) and `Loaf` (lifecycle, crumbs, execution).

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::chains::{
    cloner, erase, AnyArgs, AnyValue, CatchUnwind, ChainOptions, Chains, EventType, Handler,
    Snapshot, StoredOptions,
};
use crate::deps::{check_normalised, normalise, sort_by_dependency_info, Normalised};
use crate::error::Error;
use crate::event::{events, Event};
use crate::slice::{DynSlice, Slice};

/// A type-erased `condition` predicate.
type ErasedPred<'a> = dyn FnMut(&(dyn Any + Send)) -> bool + Send + 'a;

/// Maximum nesting of re-entrant `execute` / `condition` / `all` calls.
pub const MAX_DEPTH: usize = 64;

tokio::task_local! {
    static DEPTH: usize;
}

/// The config passed to [`Loaf::new`] (sandwich's `Jam`).
///
/// ```
/// # use sandwich::Jam;
/// let jam = Jam::new("app").crumbs(["my:event"]);
/// ```
pub struct Jam {
    name: String,
    slices: Vec<Arc<dyn DynSlice>>,
    crumb_names: Vec<&'static str>,
}

impl Jam {
    pub fn new(name: impl Into<String>) -> Self {
        Jam {
            name: name.into(),
            slices: Vec::new(),
            crumb_names: Vec::new(),
        }
    }

    /// Add a slice. Input order matters: `Load` runs in it, and it breaks
    /// ties in the dependency sort.
    pub fn slice<S: Slice>(self, slice: S) -> Self {
        self.slice_arc(Arc::new(slice))
    }

    /// Add a slice you keep a handle to.
    pub fn slice_arc<S: Slice>(mut self, slice: Arc<S>) -> Self {
        self.slices.push(slice);
        self
    }

    /// Extra crumb names to allow (sandwich's `crumbNames`).
    pub fn crumbs<I: IntoIterator<Item = &'static str>>(mut self, names: I) -> Self {
        self.crumb_names.extend(names);
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// The result of [`Loaf::load`].
#[derive(Debug, Clone, Default)]
pub struct LoadReport {
    /// Loaded slices, in input order.
    pub loaded: Vec<String>,
    /// Slices that failed to load, in the order they failed.
    pub failures: Vec<SliceFailure>,
}

impl LoadReport {
    /// The failure for `slice`, if it failed.
    pub fn failure(&self, slice: &str) -> Option<&Error> {
        self.failures
            .iter()
            .find(|f| f.slice == slice)
            .map(|f| &f.error)
    }
}

/// One slice that did not load, and why.
#[derive(Debug, Clone)]
pub struct SliceFailure {
    pub slice: String,
    pub error: Error,
}

struct LoadedSlice {
    name: String,
    any: Arc<dyn Any + Send + Sync>,
}

struct Toast {
    name: String,
    slice: Arc<dyn DynSlice>,
    handlers: Vec<(&'static str, Arc<Handler>)>,
    deps: Normalised,
}

impl Toast {
    fn handler(&self, event: &str) -> Option<&Arc<Handler>> {
        self.handlers
            .iter()
            .find(|(e, _)| *e == event)
            .map(|(_, h)| h)
    }
}

#[derive(Default)]
struct State {
    allow: Vec<&'static str>,
    restricted: Vec<&'static str>,
    loaded: Vec<LoadedSlice>,
    crumbs: BTreeMap<&'static str, Vec<String>>,
    sorted: Vec<String>,
    chains: Chains,
    types: HashMap<&'static str, EventType>,
}

struct Inner {
    name: String,
    pending: Mutex<Option<Vec<Arc<dyn DynSlice>>>>,
    state: RwLock<State>,
}

/// The engine. Cheap to clone (an `Arc` inside), `Send + Sync`.
#[derive(Clone)]
pub struct Loaf {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Loaf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loaf")
            .field("name", &self.inner.name)
            .finish()
    }
}

fn push_unique(list: &mut Vec<&'static str>, names: &[&'static str]) {
    for n in names {
        if !list.contains(n) {
            list.push(n);
        }
    }
}

impl Loaf {
    pub fn new(jam: Jam) -> Self {
        let mut state = State::default();
        push_unique(&mut state.allow, &events::ALL);
        push_unique(&mut state.allow, &jam.crumb_names);
        for name in events::ALL {
            state.chains.options.insert(
                name,
                StoredOptions {
                    opts: ChainOptions {
                        ignore_return: true,
                    },
                    cloner: cloner::<()>(),
                },
            );
        }
        for ty in [
            (events::LOAD.name(), EventType::of::<(), ()>()),
            (events::INITIALIZE.name(), EventType::of::<(), ()>()),
            (events::READY.name(), EventType::of::<(), ()>()),
            (events::SHUTDOWN.name(), EventType::of::<(), ()>()),
            (events::UNCAUGHT_ERROR.name(), EventType::of::<(), Error>()),
            (
                events::UNHANDLED_REJECTION.name(),
                EventType::of::<(), Error>(),
            ),
        ] {
            state.types.insert(ty.0, ty.1);
        }
        Loaf {
            inner: Arc::new(Inner {
                name: jam.name,
                pending: Mutex::new(Some(jam.slices)),
                state: RwLock::new(state),
            }),
        }
    }

    /// The jam's name.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.inner.state.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.inner.state.write().unwrap_or_else(|e| e.into_inner())
    }

    // ----- crumb allow-listing ------------------------------------------

    /// Allow crumb names. Call before `load()`.
    pub fn allow_crumb(&self, names: &[&'static str]) {
        push_unique(&mut self.write().allow, names);
    }

    /// Remove crumb names from the allow list (built-in events included).
    pub fn disallow_crumb(&self, names: &[&'static str]) {
        self.write().allow.retain(|n| !names.contains(n));
    }

    /// Never build these crumbs, even when allowed.
    pub fn restrict_crumb(&self, names: &[&'static str]) {
        push_unique(&mut self.write().restricted, names);
    }

    /// Undo [`Loaf::restrict_crumb`].
    pub fn unrestrict_crumb(&self, names: &[&'static str]) {
        self.write().restricted.retain(|n| !names.contains(n));
    }

    // ----- lifecycle ---------------------------------------------------------

    /// `load()` + `initialize()` + `ready()`.
    pub async fn start(&self) -> Result<LoadReport, Error> {
        let report = self.load().await?;
        self.initialize().await?;
        self.ready().await?;
        Ok(report)
    }

    /// Build every slice, run each `Load` handler in input order, and build
    /// one dependency-sorted chain per allowed crumb.
    ///
    /// A bad slice (duplicate name, conflicting event type, missing required
    /// dependency, failing `Load`) goes into [`LoadReport::failures`], and
    /// slices that require it fail in turn. Only a dependency cycle (a
    /// configuration error) makes `load()` return `Err`.
    pub async fn load(&self) -> Result<LoadReport, Error> {
        let slices = {
            let mut pending = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.take().ok_or(Error::AlreadyLoaded)?
        };
        let mut failures: Vec<SliceFailure> = Vec::new();
        let mut toasts: Vec<Toast> = Vec::new();

        // build the toasts
        let mut types = self.read().types.clone();
        for slice in slices {
            let name = slice.name();
            let fail = |error| SliceFailure {
                slice: name.clone(),
                error,
            };
            if toasts.iter().any(|t| t.name == name) {
                failures.push(fail(Error::DuplicateSlice(name.clone())));
                continue;
            }
            let registered =
                match std::panic::catch_unwind(AssertUnwindSafe(|| slice.clone().register_dyn())) {
                    Ok(r) => r,
                    Err(p) => {
                        failures.push(fail(Error::HandlerPanicked {
                            event: "register",
                            slice: name.clone(),
                            message: crate::chains::panic_message(p.as_ref()),
                        }));
                        continue;
                    }
                };
            if let Some(e) = registered.errors.into_iter().next() {
                failures.push(fail(e));
                continue;
            }
            let mismatch = registered.handlers.iter().find_map(|(event, h)| {
                types
                    .get(event)
                    .filter(|t| t.id != h.ty.id)
                    .map(|t| Error::EventTypeMismatch {
                        event,
                        expected: t.name,
                        found: h.ty.name,
                    })
            });
            if let Some(e) = mismatch {
                failures.push(fail(e));
                continue;
            }
            for (event, h) in &registered.handlers {
                types.insert(event, h.ty);
            }
            let deps = normalise(&name, slice.dependencies());
            toasts.push(Toast {
                name,
                slice,
                handlers: registered.handlers,
                deps,
            });
        }
        self.write().types = types;
        cascade(&mut toasts, &mut failures);

        // `allow` on any slice applies to all slices
        {
            let mut state = self.write();
            for t in &toasts {
                push_unique(&mut state.allow, &t.slice.allow());
            }
        }

        // expose slices to `get()` so Load handlers can see each other
        self.write().loaded = toasts
            .iter()
            .map(|t| LoadedSlice {
                name: t.name.clone(),
                any: t.slice.clone().as_any(),
            })
            .collect();

        // run Load handlers in input order
        let mut i = 0;
        while i < toasts.len() {
            let handler = toasts[i].handler(events::LOAD.name()).cloned();
            if let Some(h) = handler {
                let r = self
                    .run_handler(events::LOAD.name(), &h, Box::new(()), Arc::new(()))
                    .await;
                if let Err(error) = r {
                    let t = toasts.remove(i);
                    failures.push(SliceFailure {
                        slice: t.name,
                        error,
                    });
                    continue;
                }
            }
            i += 1;
        }
        cascade(&mut toasts, &mut failures);

        // crumb names, in first-seen order
        let (allow, restricted) = {
            let s = self.read();
            (s.allow.clone(), s.restricted.clone())
        };
        let mut crumb_names: Vec<&'static str> = Vec::new();
        for t in &toasts {
            for (event, _) in &t.handlers {
                if allow.contains(event) && !restricted.contains(event) {
                    push_unique(&mut crumb_names, &[event]);
                }
            }
        }

        let names: Vec<String> = toasts.iter().map(|t| t.name.clone()).collect();
        let infos: Vec<_> = toasts
            .iter()
            .flat_map(|t| t.deps.infos.iter().cloned())
            .collect();
        let sorted = sort_by_dependency_info(&names, &infos, None)?;
        let mut crumbs = BTreeMap::new();
        let mut chains: Vec<(&'static str, Vec<Arc<Handler>>)> = Vec::new();
        for crumb in crumb_names {
            let order = sort_by_dependency_info(&names, &infos, Some(crumb))?;
            let mut slice_names = Vec::new();
            let mut handlers = Vec::new();
            for n in order {
                let Some(t) = toasts.iter().find(|t| t.name == n) else {
                    continue;
                };
                if t.slice.ignore().contains(&crumb) {
                    continue;
                }
                if let Some(h) = t.handler(crumb) {
                    handlers.push(h.clone());
                    slice_names.push(n);
                }
            }
            crumbs.insert(crumb, slice_names);
            chains.push((crumb, handlers));
        }

        let mut state = self.write();
        state.loaded.retain(|l| names.contains(&l.name));
        state.sorted = sorted;
        state.crumbs = crumbs;
        for (crumb, handlers) in chains {
            state.chains.push(crumb, handlers);
        }
        Ok(LoadReport {
            loaded: names,
            failures,
        })
    }

    /// Run `INITIALIZE`. On error, run `UNCAUGHT_ERROR` with the error and
    /// return it (or the `UNCAUGHT_ERROR` handler's own error).
    pub async fn initialize(&self) -> Result<(), Error> {
        let r = self.execute(events::INITIALIZE, (), ()).await;
        self.route_uncaught(r).await
    }

    /// Run `READY`. Errors are handled like [`Loaf::initialize`].
    pub async fn ready(&self) -> Result<(), Error> {
        let r = self.execute(events::READY, (), ()).await;
        self.route_uncaught(r).await
    }

    /// Run `SHUTDOWN`.
    pub async fn shutdown(&self) -> Result<(), Error> {
        self.execute(events::SHUTDOWN, (), ()).await
    }

    async fn route_uncaught(&self, r: Result<(), Error>) -> Result<(), Error> {
        match r {
            Ok(()) => Ok(()),
            Err(e) => {
                self.execute(events::UNCAUGHT_ERROR, (), e.clone()).await?;
                Err(e)
            }
        }
    }

    // ----- chains -----------------------------------------------------------

    fn check_type(&self, event: &'static str, ty: EventType) -> Result<(), Error> {
        match self.read().types.get(event) {
            Some(t) if t.id != ty.id => Err(Error::EventTypeMismatch {
                event,
                expected: t.name,
                found: ty.name,
            }),
            _ => Ok(()),
        }
    }

    fn bind_type(&self, event: &'static str, ty: EventType) -> Result<(), Error> {
        let mut s = self.write();
        match s.types.get(event) {
            Some(t) if t.id != ty.id => Err(Error::EventTypeMismatch {
                event,
                expected: t.name,
                found: ty.name,
            }),
            _ => {
                s.types.insert(event, ty);
                Ok(())
            }
        }
    }

    fn snapshot(
        &self,
        event: &'static str,
        ty: EventType,
    ) -> Result<(Option<Snapshot>, Option<StoredOptions>), Error> {
        self.check_type(event, ty)?;
        let s = self.read();
        Ok((
            s.chains.funcs.get(event).cloned(),
            s.chains.options.get(event).cloned(),
        ))
    }

    fn make_handler<T, A, F, Fut>(ev: Event<T, A>, label: &str, f: F) -> Arc<Handler>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Loaf, T, Arc<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        Arc::new(Handler {
            slice: label.into(),
            ty: EventType::of::<T, A>(),
            f: erase(ev.name(), f),
        })
    }

    /// Append a free-standing handler to `ev`'s chain (sandwich's `push`).
    /// `label` names it in errors. A no-op while `ev` is locked.
    pub fn push<T, A, F, Fut>(&self, ev: Event<T, A>, label: &str, f: F) -> Result<(), Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Loaf, T, Arc<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        self.bind_type(ev.name(), EventType::of::<T, A>())?;
        let h = Self::make_handler(ev, label, f);
        self.write().chains.push(ev.name(), vec![h]);
        Ok(())
    }

    /// Prepend a free-standing handler (sandwich's `unshift`). A no-op while
    /// `ev` is locked.
    pub fn unshift<T, A, F, Fut>(&self, ev: Event<T, A>, label: &str, f: F) -> Result<(), Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Loaf, T, Arc<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        self.bind_type(ev.name(), EventType::of::<T, A>())?;
        let h = Self::make_handler(ev, label, f);
        self.write().chains.unshift(ev.name(), h);
        Ok(())
    }

    /// Remove every handler of `ev`. A no-op while `ev` is locked.
    pub fn clear<T, A>(&self, ev: Event<T, A>) {
        self.write().chains.clear(ev.name());
    }

    /// Freeze `ev`'s chain: `push` / `unshift` / `clear` become no-ops.
    pub fn lock<T, A>(&self, ev: Event<T, A>) {
        self.write().chains.locks.insert(ev.name());
    }

    pub fn unlock<T, A>(&self, ev: Event<T, A>) {
        self.write().chains.locks.remove(ev.name());
    }

    pub fn is_locked<T, A>(&self, ev: Event<T, A>) -> bool {
        self.read().chains.locks.contains(ev.name())
    }

    /// Set per-event options. `ignore_return` needs `T: Clone`, because each
    /// handler gets its own copy of the start value.
    pub fn set_options<T, A>(&self, ev: Event<T, A>, opts: ChainOptions)
    where
        T: Clone + Send + 'static,
        A: 'static,
    {
        self.write().chains.options.insert(
            ev.name(),
            StoredOptions {
                opts,
                cloner: cloner::<T>(),
            },
        );
    }

    /// The number of handlers in `ev`'s chain.
    pub fn handler_count<T, A>(&self, ev: Event<T, A>) -> usize {
        self.read()
            .chains
            .funcs
            .get(ev.name())
            .map_or(0, |s| s.len())
    }

    // ----- execution --------------------------------------------------------

    /// Run one handler with the depth limit, panic catching and error
    /// attribution. Returns a boxed future so the recursion through
    /// `UNHANDLED_REJECTION` has a nameable `Send` type.
    fn run_handler(
        &self,
        event: &'static str,
        h: &Arc<Handler>,
        input: AnyValue,
        args: AnyArgs,
    ) -> crate::BoxFuture<Result<AnyValue, Error>> {
        let loaf = self.clone();
        let h = h.clone();
        Box::pin(async move {
            let depth = DEPTH.try_with(|d| *d).unwrap_or(0);
            if depth >= MAX_DEPTH {
                return Err(Error::RecursionLimit { event, depth });
            }
            let fut = (h.f)(loaf.clone(), input, args);
            match DEPTH.scope(depth + 1, CatchUnwind(fut)).await {
                Ok(r) => r.map_err(|e| e.attribute(event, &h.slice)),
                Err(message) => {
                    let err = Error::HandlerPanicked {
                        event,
                        slice: h.slice.to_string(),
                        message,
                    };
                    loaf.route_panic(event, &err).await;
                    Err(err)
                }
            }
        })
    }

    /// Route a caught panic to `UNHANDLED_REJECTION` (unless it came from
    /// there). A failing rejection handler must not hide the panic.
    fn route_panic(&self, event: &'static str, err: &Error) -> crate::BoxFuture<()> {
        let loaf = self.clone();
        let err = err.clone();
        Box::pin(async move {
            if event != events::UNHANDLED_REJECTION.name() {
                let _ = loaf.execute(events::UNHANDLED_REJECTION, (), err).await;
            }
        })
    }

    async fn run_chain(
        &self,
        event: &'static str,
        handlers: Snapshot,
        opts: Option<StoredOptions>,
        start: AnyValue,
        args: AnyArgs,
        mut pred: Option<&mut ErasedPred<'_>>,
    ) -> Result<AnyValue, Error> {
        let ignore = opts.as_ref().is_some_and(|o| o.opts.ignore_return);
        let mut start = Some(start);
        let mut value: Option<AnyValue> = None;
        for h in handlers.iter() {
            let input = match (&opts, ignore) {
                (Some(o), true) => {
                    let s = start
                        .as_deref()
                        .ok_or_else(|| Error::msg("start value moved"))?;
                    (o.cloner)(s).ok_or(Error::EventTypeMismatch {
                        event,
                        expected: h.ty.name,
                        found: "the type given to set_options",
                    })?
                }
                _ => value
                    .take()
                    .or_else(|| start.take())
                    .ok_or_else(|| Error::msg("chain value moved"))?,
            };
            let out = self.run_handler(event, h, input, args.clone()).await?;
            if let Some(p) = pred.as_deref_mut() {
                let hit = p(&*out);
                value = Some(out);
                if hit {
                    break;
                }
            } else if !ignore {
                value = Some(out);
            }
        }
        value
            .or(start)
            .ok_or_else(|| Error::msg("chain produced no value"))
    }

    fn unbox<T: 'static>(event: &'static str, v: AnyValue) -> Result<T, Error> {
        v.downcast::<T>()
            .map(|b| *b)
            .map_err(|_| Error::EventTypeMismatch {
                event,
                expected: "the chain's value type",
                found: std::any::type_name::<T>(),
            })
    }

    /// Run `ev`'s handlers in order, each getting the previous result (a
    /// waterfall). Returns `start` when there are no handlers. With
    /// `ignore_return`, every handler gets `start` and the result is `start`.
    pub async fn execute<T, A>(&self, ev: Event<T, A>, start: T, args: A) -> Result<T, Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
    {
        let (funcs, opts) = self.snapshot(ev.name(), EventType::of::<T, A>())?;
        let Some(funcs) = funcs else {
            return Ok(start);
        };
        let out = self
            .run_chain(
                ev.name(),
                funcs,
                opts,
                Box::new(start),
                Arc::new(args),
                None,
            )
            .await?;
        Self::unbox(ev.name(), out)
    }

    /// Like `execute`, but stops after the first result for which `pred` is
    /// true. Every handler's result is carried, even with `ignore_return`
    /// (each handler still gets `start` then).
    pub async fn condition<T, A, P>(
        &self,
        ev: Event<T, A>,
        mut pred: P,
        start: T,
        args: A,
    ) -> Result<T, Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        P: FnMut(&T) -> bool + Send,
    {
        let (funcs, opts) = self.snapshot(ev.name(), EventType::of::<T, A>())?;
        let Some(funcs) = funcs else {
            return Ok(start);
        };
        let mut erased = |v: &(dyn Any + Send)| v.downcast_ref::<T>().is_some_and(&mut pred);
        let out = self
            .run_chain(
                ev.name(),
                funcs,
                opts,
                Box::new(start),
                Arc::new(args),
                Some(&mut erased),
            )
            .await?;
        Self::unbox(ev.name(), out)
    }

    /// Run every handler concurrently (`Promise.all`), each with a clone of
    /// `start`. Results come back in chain order. If any handler fails, the
    /// first error in chain order is returned after all have finished.
    pub async fn all<T, A>(&self, ev: Event<T, A>, start: T, args: A) -> Result<Vec<T>, Error>
    where
        T: Clone + Send + 'static,
        A: Send + Sync + 'static,
    {
        tokio::runtime::Handle::try_current().map_err(|_| Error::NoRuntime)?;
        let event = ev.name();
        let (funcs, _) = self.snapshot(event, EventType::of::<T, A>())?;
        let Some(funcs) = funcs else {
            return Ok(Vec::new());
        };
        let depth = DEPTH.try_with(|d| *d).unwrap_or(0);
        if depth >= MAX_DEPTH {
            return Err(Error::RecursionLimit { event, depth });
        }
        let args: AnyArgs = Arc::new(args);
        let mut set = tokio::task::JoinSet::new();
        for (i, h) in funcs.iter().enumerate() {
            let fut = (h.f)(self.clone(), Box::new(start.clone()), args.clone());
            set.spawn(async move { (i, DEPTH.scope(depth + 1, CatchUnwind(fut)).await) });
        }
        let mut results: Vec<Option<Result<T, Error>>> = (0..funcs.len()).map(|_| None).collect();
        while let Some(joined) = set.join_next().await {
            let (i, r) = match joined {
                Ok(v) => v,
                Err(e) => {
                    // only cancellation is possible: panics are caught in-task
                    if let Some(slot) = results.iter_mut().find(|r| r.is_none()) {
                        *slot = Some(Err(Error::msg(format!("handler task failed: {e}"))));
                    }
                    continue;
                }
            };
            let slice = &funcs[i].slice;
            let r = match r {
                Ok(Ok(v)) => Self::unbox::<T>(event, v),
                Ok(Err(e)) => Err(e.attribute(event, slice)),
                Err(message) => {
                    let err = Error::HandlerPanicked {
                        event,
                        slice: slice.to_string(),
                        message,
                    };
                    self.route_panic(event, &err).await;
                    Err(err)
                }
            };
            results[i] = Some(r);
        }
        results
            .into_iter()
            .map(|r| r.unwrap_or_else(|| Err(Error::msg("handler did not complete"))))
            .collect()
    }

    // ----- introspection ----------------------------------------------------

    /// sandwich's `loaf.get(name)`: typed access to a loaded slice.
    pub fn get<S: Slice>(&self, name: &str) -> Option<Arc<S>> {
        let any = self
            .read()
            .loaded
            .iter()
            .find(|l| l.name == name)
            .map(|l| l.any.clone())?;
        any.downcast::<S>().ok()
    }

    /// Event → ordered slice names, for every built crumb.
    pub fn crumbs(&self) -> BTreeMap<&'static str, Vec<String>> {
        self.read().crumbs.clone()
    }

    /// The ordered slice names of one crumb, if it was built.
    pub fn crumb<T, A>(&self, ev: Event<T, A>) -> Option<Vec<String>> {
        self.read().crumbs.get(ev.name()).cloned()
    }

    /// The ordered slice names of the crumb called `name`, if it was built.
    pub fn crumb_by_name(&self, name: &str) -> Option<Vec<String>> {
        self.read().crumbs.get(name).cloned()
    }

    /// Every loaded slice, sorted by the unscoped dependency rules.
    pub fn sorted_slice_names(&self) -> Vec<String> {
        self.read().sorted.clone()
    }
}

/// Drop slices whose requirements are missing until nothing more fails.
fn cascade(toasts: &mut Vec<Toast>, failures: &mut Vec<SliceFailure>) {
    loop {
        let names: Vec<String> = toasts.iter().map(|t| t.name.clone()).collect();
        let failed = toasts.iter().enumerate().find_map(|(i, t)| {
            check_normalised(&t.name, &names, &t.deps)
                .err()
                .map(|e| (i, e))
        });
        match failed {
            Some((i, error)) => {
                let t = toasts.remove(i);
                failures.push(SliceFailure {
                    slice: t.name,
                    error,
                });
            }
            None => break,
        }
    }
}
