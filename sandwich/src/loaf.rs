//! `Jam` (the pre-load builder) and `Loaf` (the loaded engine).
//!
//! The lifecycle is a typestate: crumb configuration lives on [`Jam`], and
//! [`Jam::load`] consumes it and returns a [`Loaf`]. A `Loaf` is always
//! loaded, so "configure after load" and "load twice" cannot be written.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use crate::chains::{
    panic_message, typed, AbortOnDrop, AnyHandler, BoxFuture, Chains, EventType, Handler, Snapshot,
};
use crate::config::{
    build_section, AnyValue, Edit, Env, FromEnv, SectionDecl, SectionError, SectionReport,
};
use crate::deps::{check_normalised, normalise, sort_by_dependency_info, Dependency, Normalised};
use crate::error::{Error, LoadError};
use crate::event::{events, Event, Key, Signal};
use crate::health::{check_fn, check_fn_sync, CheckEntry, CheckResult, HealthReport, Probe};
use crate::lifecycle::{
    first, CutShort, Deadline, Degraded, DegradedReason, Either, Phase, ShutdownFailure,
    ShutdownReport, Trigger,
};
use crate::slice::{event_type_of, handler, Ctx, DynSlice, Slice};

/// Maximum nesting of re-entrant `execute` / `condition` / `all` / `emit`.
///
/// The depth travels with the [`Loaf`] handle: each handler gets a handle one
/// level deeper than its caller's, so the limit holds even when a handler
/// moves its handle into a spawned task.
pub const MAX_DEPTH: usize = 64;

// ----- Jam ------------------------------------------------------------------

/// The pre-load configuration (sandwich's `Jam`): a name, slices in input
/// order, and the crumb allow / restrict lists.
///
/// ```
/// # use sandwich::{Jam, Signal};
/// const MY_EVENT: Signal = Signal::new("my:event");
/// let jam = Jam::new("app").allow(MY_EVENT);
/// ```
pub struct Jam {
    name: String,
    slices: Vec<Arc<dyn DynSlice>>,
    allow: Vec<&'static str>,
    restricted: Vec<&'static str>,
    contexts: Contexts,
    env: Env,
    overrides: Overrides,
}

/// App-provided values, one per type (sandwich's `loaf.jam`).
type Contexts = HashMap<TypeId, Arc<dyn Any + Send + Sync>>;
/// `Jam::configure` closures, per section type, in call order.
type Overrides = HashMap<TypeId, Vec<Edit>>;
/// Section values read so far, per type.
type Sections = HashMap<TypeId, Arc<dyn Any + Send + Sync>>;

fn push_unique(list: &mut Vec<&'static str>, name: &'static str) {
    if !list.contains(&name) {
        list.push(name);
    }
}

impl Jam {
    /// A new jam. The built-in lifecycle events are allowed.
    pub fn new(name: impl Into<String>) -> Self {
        Jam {
            name: name.into(),
            slices: Vec::new(),
            allow: events::ALL.to_vec(),
            restricted: Vec::new(),
            contexts: HashMap::new(),
            env: Env::process(),
            overrides: HashMap::new(),
        }
    }

    /// Set the environment variable `name` for this jam's config sections
    /// only. The process environment is not changed, so tests can run in
    /// parallel with different values.
    ///
    /// ```
    /// # use sandwich::Jam;
    /// let jam = Jam::new("test").with_env("HTTP_PORT", "0");
    /// ```
    pub fn with_env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.set(name, value);
        self
    }

    /// [`Jam::with_env`] for several variables.
    pub fn with_envs<K, V>(mut self, vars: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: Into<String>,
        V: Into<String>,
    {
        for (k, v) in vars {
            self.env.set(k, v);
        }
        self
    }

    /// Treat `name` as unset, even if the process environment has it.
    pub fn without_env(mut self, name: impl Into<String>) -> Self {
        self.env.remove(name);
        self
    }

    /// Stop reading the process environment: config sections see only the
    /// values set with [`Jam::with_env`]. Useful in tests, so a variable set
    /// on the developer's machine can't change the result.
    pub fn isolated_env(mut self) -> Self {
        self.env.set_isolated(true);
        self
    }

    /// Replace the whole environment source.
    pub fn env(mut self, env: Env) -> Self {
        self.env = env;
        self
    }

    /// Read the `.env` file at `path` (the `dotenv` feature) as the lowest
    /// layer of the jam's environment: the process environment and
    /// [`Jam::with_env`] win over it. Several files can be loaded; the first
    /// one loaded wins. The file is read now, so a missing file or a syntax
    /// error fails here, naming the file and line but never the line's
    /// text. See [`Jam::dotenv_optional`] for a file that may be missing.
    ///
    /// `${VAR}` references in the file are resolved by `dotenvy`: against
    /// the process environment, then earlier lines of the same file. They
    /// don't see [`Jam::with_env`] values, and they see the process
    /// environment even in an [isolated](Jam::isolated_env) jam.
    #[cfg(feature = "dotenv")]
    pub fn dotenv(
        mut self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<Self, crate::config::DotEnvError> {
        self.env.dotenv(path)?;
        Ok(self)
    }

    /// [`Jam::dotenv`], but a missing file is fine.
    #[cfg(feature = "dotenv")]
    pub fn dotenv_optional(
        mut self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<Self, crate::config::DotEnvError> {
        self.env.dotenv_optional(path)?;
        Ok(self)
    }

    /// A jam for tests (the `testing` and `dotenv` features): named
    /// `"test"`, [isolated](Jam::isolated_env) from the process
    /// environment, with `dir/.env.testing` loaded if it exists. The dev
    /// `.env` is never read. Pass `env!("CARGO_MANIFEST_DIR")`.
    #[cfg(all(feature = "testing", feature = "dotenv"))]
    pub fn for_testing(
        dir: impl AsRef<std::path::Path>,
    ) -> Result<Self, crate::config::DotEnvError> {
        Jam::new("test")
            .isolated_env()
            .dotenv_optional(dir.as_ref().join(".env.testing"))
    }

    /// Change the config section `T` in code, after its defaults and the
    /// environment have been applied: the app has the last word. Several
    /// calls run in order.
    ///
    /// ```
    /// # use sandwich::Jam;
    /// # use sandwich::config::{Env, FromEnv, SectionError};
    /// # struct Http { port: u16 }
    /// # impl FromEnv for Http {
    /// #     fn from_env(_: &Env) -> Result<Self, SectionError> { Ok(Http { port: 80 }) }
    /// #     fn apply_env(&mut self, _: &Env) -> Result<(), SectionError> { Ok(()) }
    /// # }
    /// let jam = Jam::new("app").configure::<Http>(|h| h.port = 8443);
    /// ```
    pub fn configure<T: FromEnv>(mut self, f: impl Fn(&mut T) + Send + Sync + 'static) -> Self {
        self.overrides
            .entry(TypeId::of::<T>())
            .or_default()
            .push(crate::config::edit(f));
        self
    }

    /// Provide an app-wide value that every slice can read with
    /// [`Loaf::context`] (sandwich slices read the jam through `loaf.jam`).
    /// There is one value per type; providing the same type again replaces
    /// it. Values are read-only: use interior mutability for shared state.
    ///
    /// ```
    /// # use sandwich::Jam;
    /// struct AppConfig { greeting: String }
    /// let jam = Jam::new("app").context(AppConfig { greeting: "hi".into() });
    /// ```
    pub fn context<T: Send + Sync + 'static>(self, value: T) -> Self {
        self.context_arc(Arc::new(value))
    }

    /// [`Jam::context`] for a value the app keeps a handle to.
    pub fn context_arc<T: Send + Sync + 'static>(mut self, value: Arc<T>) -> Self {
        self.contexts.insert(TypeId::of::<T>(), value);
        self
    }

    /// Add a slice. Input order matters: `LOAD` runs in it, and it breaks
    /// ties in the dependency sort.
    pub fn slice<S: Slice>(self, slice: S) -> Self {
        self.slice_arc(Arc::new(slice))
    }

    /// Add a slice you keep a handle to.
    pub fn slice_arc<S: Slice>(mut self, slice: Arc<S>) -> Self {
        self.slices.push(slice);
        self
    }

    /// Allow a crumb (sandwich's `crumbNames` / `allowCrumb`).
    pub fn allow(mut self, key: impl Key) -> Self {
        push_unique(&mut self.allow, key.name());
        self
    }

    /// Remove a crumb from the allow list (built-in events included).
    pub fn disallow(mut self, key: impl Key) -> Self {
        self.allow.retain(|n| *n != key.name());
        self
    }

    /// Never build this crumb, even when allowed.
    pub fn restrict(mut self, key: impl Key) -> Self {
        push_unique(&mut self.restricted, key.name());
        self
    }

    /// Undo [`Jam::restrict`].
    pub fn unrestrict(mut self, key: impl Key) -> Self {
        self.restricted.retain(|n| *n != key.name());
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Build every slice, run each `LOAD` handler in input order, and build
    /// one dependency-sorted chain per allowed crumb.
    ///
    /// A bad slice goes into [`LoadReport::failures`], and slices that
    /// require it fail in turn. Only a dependency cycle (a configuration
    /// error) or calling it outside a tokio runtime returns `Err`.
    pub async fn load(self) -> Result<(Loaf, LoadReport), LoadError> {
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(LoadError::NoRuntime);
        }
        load(self).await
    }
}

// ----- LoadReport -----------------------------------------------------------

/// The result of [`Jam::load`]. Check `failures`.
#[derive(Debug, Clone, Default)]
#[must_use = "a LoadReport lists the slices that failed to load"]
pub struct LoadReport {
    /// Loaded slices, in input order.
    pub loaded: Vec<String>,
    /// Slices that failed to load, in the order they failed.
    pub failures: Vec<SliceFailure>,
}

impl LoadReport {
    /// Every config section error among the failures, once each (several
    /// slices declaring one section fail with the same error). Slices that
    /// failed only because a dependency failed are left out. For every
    /// problem in a section, not only the first, see
    /// [`Loaf::config_errors`].
    pub fn section_errors(&self) -> Vec<&SectionError> {
        let mut out: Vec<&SectionError> = Vec::new();
        for f in &self.failures {
            if let LoadError::Section { error, .. } = &f.error {
                if !out.contains(&error) {
                    out.push(error);
                }
            }
        }
        out
    }

    /// The failure for `slice`, if it failed.
    pub fn failure(&self, slice: &str) -> Option<&LoadError> {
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
    pub error: LoadError,
}

// ----- Loaf -----------------------------------------------------------------

struct LoadedSlice {
    name: String,
    type_id: TypeId,
    any: Arc<dyn Any + Send + Sync>,
}

/// What a slice requires: names that must be up, and `oneOf` groups.
#[derive(Default, Clone)]
struct Requires {
    names: Vec<String>,
    one_of: Vec<Vec<String>>,
}

#[derive(Default)]
struct State {
    /// Per slice name: the slices it requires (for degraded starts).
    requires: HashMap<String, Requires>,
    /// Slices declared `degradable`.
    degradable: HashSet<String>,
    loaded: Vec<LoadedSlice>,
    crumbs: BTreeMap<&'static str, Vec<String>>,
    sorted: Vec<String>,
    chains: Chains,
    types: HashMap<&'static str, EventType>,
}

struct Inner {
    name: String,
    contexts: Contexts,
    env: Env,
    overrides: Overrides,
    sections: RwLock<Sections>,
    /// Every section declared or read, in that order.
    registry: RwLock<Vec<SectionReport>>,
    state: RwLock<State>,
    /// The [`Phase`], as `Phase::to_u8`.
    phase: AtomicU8,
    /// Fired by `abort_shutdown`; reset by `initialize`.
    abort: Arc<Trigger>,
    /// Readiness and liveness checks, in registration order.
    checks: RwLock<Vec<CheckEntry>>,
    /// The `LoadReport`'s failures.
    load_failures: RwLock<Vec<SliceFailure>>,
    /// Slices `start()` went on without, and the slices whose `INITIALIZE`
    /// handler it skipped (so `SHUTDOWN` skips them too).
    degraded: RwLock<DegradedState>,
}

#[derive(Default)]
struct DegradedState {
    list: Vec<Degraded>,
    skipped_init: HashSet<String>,
}

/// The loaded engine. Cheap to clone (an `Arc` inside), `Send + Sync`.
/// Get one from [`Jam::load`].
#[derive(Clone)]
pub struct Loaf {
    inner: Arc<Inner>,
    /// How many handlers deep this handle is (0 for the one `load` returns).
    depth: usize,
}

impl std::fmt::Debug for Loaf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loaf")
            .field("name", &self.inner.name)
            .field("depth", &self.depth)
            .finish()
    }
}

/// A type-erased `condition` predicate.
type Pred<'a, T> = dyn FnMut(&T) -> bool + Send + 'a;

impl Loaf {
    fn empty(name: String, contexts: Contexts, env: Env, overrides: Overrides) -> Self {
        let mut state = State::default();
        for (name, ty) in [
            (events::LOAD.name(), event_type_of::<Signal>()),
            (events::INITIALIZE.name(), event_type_of::<Signal>()),
            (events::READY.name(), event_type_of::<Signal>()),
            (events::SHUTDOWN.name(), event_type_of::<Signal>()),
            (
                events::UNCAUGHT_ERROR.name(),
                event_type_of::<Signal<Error>>(),
            ),
            (
                events::UNHANDLED_REJECTION.name(),
                event_type_of::<Signal<Error>>(),
            ),
        ] {
            state.types.insert(name, ty);
        }
        Loaf {
            inner: Arc::new(Inner {
                name,
                contexts,
                env,
                overrides,
                sections: RwLock::new(HashMap::new()),
                registry: RwLock::new(Vec::new()),
                state: RwLock::new(state),
                phase: AtomicU8::new(Phase::Loaded.to_u8()),
                abort: Arc::new(Trigger::default()),
                checks: RwLock::new(Vec::new()),
                load_failures: RwLock::new(Vec::new()),
                degraded: RwLock::new(DegradedState::default()),
            }),
            depth: 0,
        }
    }

    /// A handle for a handler called from this one: one level deeper.
    fn nested(&self) -> Self {
        Loaf {
            inner: self.inner.clone(),
            depth: self.depth + 1,
        }
    }

    /// The jam's name.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// The app-provided value of type `T` (see [`Jam::context`]), or `None`.
    /// Available from the first `LOAD` handler on; it never changes.
    pub fn context<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.inner
            .contexts
            .get(&TypeId::of::<T>())?
            .clone()
            .downcast::<T>()
            .ok()
    }

    /// Like [`Loaf::context`], but a missing value is an
    /// [`Error::ContextMissing`], ready for `?` in a handler.
    pub fn try_context<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, Error> {
        self.context::<T>()
            .ok_or(Error::ContextMissing(std::any::type_name::<T>()))
    }

    /// The config section `T`. A section a slice declared was read at load
    /// and is returned from the cache; any other is read now from the jam's
    /// environment (field defaults, then the environment, then
    /// [`Jam::configure`]) and cached. A required variable that is unset, or
    /// a value that doesn't parse, is an [`Error::Section`].
    pub fn section<T: FromEnv>(&self) -> Result<Arc<T>, Error> {
        let id = TypeId::of::<T>();
        let cached = self
            .inner
            .sections
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned();
        let any = match cached {
            Some(any) => any,
            None => {
                // a hand-written `section_name` could panic too
                let decl = std::panic::catch_unwind(SectionDecl::of::<T>).map_err(|_| {
                    Error::Section(crate::config::SectionError {
                        section: std::any::type_name::<T>(),
                        variable: None,
                        message: "`FromEnv::section_name` panicked".into(),
                    })
                })?;
                let built = build_section(&decl, &[], self.overrides(id), &self.inner.env, vec![]);
                self.record(built.report);
                let value: Arc<dyn Any + Send + Sync> =
                    Arc::from(built.value.map_err(Error::Section)?);
                self.inner
                    .sections
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .entry(id)
                    .or_insert(value)
                    .clone()
            }
        };
        any.downcast::<T>()
            .map_err(|_| Error::msg("section cache holds the wrong type"))
    }

    /// The environment the jam's config sections read.
    pub fn env(&self) -> &Env {
        &self.inner.env
    }

    /// Every config section the jam declared (read at load) or read since
    /// with [`Loaf::section`], in that order: its fields, each value as
    /// text (secrets as `***`) and where it came from, and its errors.
    pub fn sections(&self) -> Vec<SectionReport> {
        self.registry().clone()
    }

    /// Every problem in every section in [`Loaf::sections`], one entry per
    /// variable, in section order. Print them with
    /// [`ConfigErrors`](crate::config::ConfigErrors).
    pub fn config_errors(&self) -> Vec<SectionError> {
        self.registry()
            .iter()
            .flat_map(|r| r.errors.iter().cloned())
            .collect()
    }

    /// Every variable name set in the jam's environment (all layers),
    /// sorted. Values are never exposed.
    pub fn env_names(&self) -> Vec<String> {
        self.inner.env.names()
    }

    /// Variables that start with `prefix` and are set, but that no field of
    /// any section in [`Loaf::sections`] reads (by its name or an alias):
    /// likely typos or leftovers.
    pub fn unread_env_names(&self, prefix: &str) -> Vec<String> {
        let registry = self.registry();
        self.inner
            .env
            .names()
            .into_iter()
            .filter(|n| n.starts_with(prefix))
            .filter(|n| {
                !registry
                    .iter()
                    .flat_map(|r| &r.fields)
                    .any(|f| f.info.reads(n))
            })
            .collect()
    }

    fn registry(&self) -> RwLockReadGuard<'_, Vec<SectionReport>> {
        self.inner
            .registry
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Add the report for a section, or replace a lazy read's. A report
    /// from `load()` is kept: it has the declaring slices, their defaults
    /// and the failure the `LoadReport` lists.
    fn record(&self, report: SectionReport) {
        let mut registry = self
            .inner
            .registry
            .write()
            .unwrap_or_else(|e| e.into_inner());
        match registry.iter_mut().find(|r| r.type_id == report.type_id) {
            Some(r) if r.from_load => {}
            Some(r) => *r = report,
            None => registry.push(report),
        }
    }

    fn overrides(&self, id: TypeId) -> &[Edit] {
        self.inner.overrides.get(&id).map_or(&[], Vec::as_slice)
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.inner.state.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.inner.state.write().unwrap_or_else(|e| e.into_inner())
    }

    // ----- lifecycle ---------------------------------------------------------

    /// Where the loaf is in its lifecycle. See [`Phase`].
    pub fn phase(&self) -> Phase {
        Phase::from_u8(self.inner.phase.load(Ordering::SeqCst))
    }

    fn set_phase(&self, phase: Phase) {
        self.inner.phase.store(phase.to_u8(), Ordering::SeqCst);
    }

    /// `initialize()` then `ready()`.
    pub async fn start(&self) -> Result<(), Error> {
        self.initialize().await?;
        self.ready().await
    }

    /// Emit `INITIALIZE`. On error, emit `UNCAUGHT_ERROR` with the error and
    /// return it (or the `UNCAUGHT_ERROR` handler's own error).
    ///
    /// A handler that returns [`Error::degraded`], or fails in a
    /// [degradable](crate::Registrar::degradable) slice, doesn't fail it:
    /// the slice is recorded as degraded ([`Loaf::degraded`]), the slices
    /// that require it are skipped and recorded too, and the rest run.
    pub async fn initialize(&self) -> Result<(), Error> {
        self.set_phase(Phase::Starting);
        self.inner.abort.reset();
        *self.degraded_state() = DegradedState::default();
        let r = self.run_start_event(events::INITIALIZE).await;
        self.route_uncaught(r).await
    }

    /// Emit `READY`. Errors are handled like [`Loaf::initialize`], and so
    /// are degraded slices; a slice already degraded doesn't get `READY`.
    /// On success the loaf is [`Phase::Running`].
    pub async fn ready(&self) -> Result<(), Error> {
        let r = self.run_start_event(events::READY).await;
        self.route_uncaught(r).await?;
        self.set_phase(Phase::Running);
        Ok(())
    }

    /// `emit(sig)`, but degraded slices are recorded and skipped instead of
    /// stopping the chain.
    async fn run_start_event(&self, sig: Signal) -> Result<(), Error> {
        let event = sig.name();
        let Some(handlers) = self.snapshot::<(), ()>(event)? else {
            self.propagate_degraded(event);
            return Ok(());
        };
        let degradable = self.read().degradable.clone();
        let args = Arc::new(());
        for h in handlers.iter() {
            let label = h.slice.to_string();
            if self.is_degraded(&label) {
                continue;
            }
            if let Some(dep) = self.degraded_requirement(&label) {
                let mut d = self.degraded_state();
                if event == events::INITIALIZE.name() {
                    d.skipped_init.insert(label.clone());
                }
                d.list.push(Degraded {
                    slice: label,
                    event,
                    reason: DegradedReason::Dependency(dep),
                });
                continue;
            }
            match self.run_handler(event, h.clone(), (), args.clone()).await {
                Ok(()) => {}
                Err(e) if matches!(e, Error::Degraded(_)) || degradable.contains(&label) => {
                    self.degraded_state().list.push(Degraded {
                        slice: label,
                        event,
                        reason: DegradedReason::Failed(e),
                    });
                }
                Err(e) => return Err(e),
            }
        }
        self.propagate_degraded(event);
        Ok(())
    }

    fn degraded_state(&self) -> std::sync::RwLockWriteGuard<'_, DegradedState> {
        self.inner
            .degraded
            .write()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// The first slice `name` requires that is degraded, if any (a `oneOf`
    /// group counts when none of its loaded members is up).
    fn degraded_requirement(&self, name: &str) -> Option<String> {
        let requires = self.read().requires.get(name).cloned()?;
        let degraded = self.degraded_names();
        if let Some(d) = requires.names.iter().find(|n| degraded.contains(*n)) {
            return Some(d.clone());
        }
        let loaded: Vec<String> = self.read().loaded.iter().map(|l| l.name.clone()).collect();
        requires.one_of.iter().find_map(|group| {
            let up = group
                .iter()
                .any(|o| loaded.contains(o) && !degraded.contains(o));
            if up {
                None
            } else {
                group.iter().find(|o| degraded.contains(*o)).cloned()
            }
        })
    }

    /// Mark every loaded slice that requires a degraded one (directly or
    /// not) as degraded too, including slices with no handler for `event`.
    fn propagate_degraded(&self, event: &'static str) {
        loop {
            let names: Vec<String> = self.read().loaded.iter().map(|l| l.name.clone()).collect();
            let next = names.into_iter().find_map(|n| {
                if self.is_degraded(&n) {
                    return None;
                }
                self.degraded_requirement(&n).map(|d| (n, d))
            });
            match next {
                Some((slice, dep)) => self.degraded_state().list.push(Degraded {
                    slice,
                    event,
                    reason: DegradedReason::Dependency(dep),
                }),
                None => break,
            }
        }
    }

    fn degraded_names(&self) -> HashSet<String> {
        self.inner
            .degraded
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .list
            .iter()
            .map(|d| d.slice.clone())
            .collect()
    }

    /// The slices the last `start()` went on without, in the order they
    /// were degraded: those whose handler reported [`Error::degraded`] or
    /// that are [degradable](crate::Registrar::degradable) and failed, and
    /// those that require one of them (their handlers were skipped).
    /// Cleared by the next `initialize()`. [`Loaf::readiness`] reports each
    /// as a failed check.
    pub fn degraded(&self) -> Vec<Degraded> {
        self.inner
            .degraded
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .list
            .clone()
    }

    /// Whether the slice called `name` is degraded (see [`Loaf::degraded`]).
    pub fn is_degraded(&self, name: &str) -> bool {
        self.inner
            .degraded
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .list
            .iter()
            .any(|d| d.slice == name)
    }

    /// The slices that failed to load (the `LoadReport`'s `failures`), kept
    /// on the loaf so a health endpoint can report them.
    /// [`Loaf::readiness`] reports each as a failed check.
    pub fn load_failures(&self) -> Vec<SliceFailure> {
        self.inner
            .load_failures
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Emit `SHUTDOWN`, in **reverse** dependency order: a slice shuts down
    /// before the slices it depends on. The first error stops the chain.
    /// See [`Loaf::shutdown_with_timeout`] for a shutdown with a deadline
    /// that runs every handler and reports each one.
    pub async fn shutdown(&self) -> Result<(), Error> {
        self.set_phase(Phase::Stopping);
        let skipped = self.skipped_init();
        let r = if skipped.is_empty() {
            self.emit(events::SHUTDOWN, ()).await
        } else {
            self.shutdown_skipping(&skipped).await
        };
        self.set_phase(Phase::Stopped);
        r
    }

    /// Slices whose `INITIALIZE` handler a degraded start skipped: they
    /// never started, so their `SHUTDOWN` handler doesn't run either.
    fn skipped_init(&self) -> HashSet<String> {
        self.inner
            .degraded
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .skipped_init
            .clone()
    }

    async fn shutdown_skipping(&self, skipped: &HashSet<String>) -> Result<(), Error> {
        let event = events::SHUTDOWN.name();
        let Some(handlers) = self.snapshot::<(), ()>(event)? else {
            return Ok(());
        };
        let args = Arc::new(());
        for h in handlers.iter().filter(|h| !skipped.contains(&*h.slice)) {
            self.run_handler(event, h.clone(), (), args.clone()).await?;
        }
        Ok(())
    }

    /// Run `SHUTDOWN` (in reverse dependency order, one handler at a time,
    /// as [`Loaf::shutdown`]) but give up after `grace`: the handler still
    /// running then is aborted, and the rest are not started. A failing
    /// handler doesn't stop the others. The [`ShutdownReport`] says which
    /// handlers stopped, failed, or didn't finish.
    ///
    /// [`Loaf::abort_shutdown`] (for example on a second SIGTERM) cuts it
    /// short at once. The timer doesn't need tokio's time driver.
    ///
    /// ```ignore
    /// let report = loaf.shutdown_with_timeout(Duration::from_secs(25)).await?;
    /// if !report.is_clean() {
    ///     eprintln!("did not stop: {:?}, failed: {:?}", report.unfinished, report.failed);
    /// }
    /// ```
    ///
    /// Returns `Err` only outside a tokio runtime.
    pub async fn shutdown_with_timeout(&self, grace: Duration) -> Result<ShutdownReport, Error> {
        let deadline = Deadline::after(grace)?;
        self.shutdown_cut_by(deadline, CutShort::Deadline(grace))
            .await
    }

    /// [`Loaf::shutdown_with_timeout`], cut short when `stop` finishes
    /// instead of after a fixed time: for example a timeout or a second
    /// signal, whichever comes first.
    ///
    /// ```ignore
    /// let report = loaf
    ///     .shutdown_until(async move {
    ///         tokio::select! {
    ///             _ = tokio::time::sleep(Duration::from_secs(25)) => {}
    ///             _ = signals.next() => {}
    ///         }
    ///     })
    ///     .await?;
    /// ```
    pub async fn shutdown_until<F>(&self, stop: F) -> Result<ShutdownReport, Error>
    where
        F: Future<Output = ()> + Send,
    {
        self.shutdown_cut_by(stop, CutShort::Stopped).await
    }

    /// Cut a running [`Loaf::shutdown_with_timeout`] /
    /// [`Loaf::shutdown_until`] short now: the handler running is aborted
    /// and the rest are not started. Call it from another task (a second
    /// SIGTERM). If no such shutdown is running, the next one stops at
    /// once; the next `initialize()` clears it. Plain [`Loaf::shutdown`]
    /// is not affected.
    pub fn abort_shutdown(&self) {
        self.inner.abort.fire();
    }

    async fn shutdown_cut_by<F>(&self, stop: F, why: CutShort) -> Result<ShutdownReport, Error>
    where
        F: Future<Output = ()> + Send,
    {
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(Error::NoRuntime);
        }
        let event = events::SHUTDOWN.name();
        let handlers = self.snapshot::<(), ()>(event)?;
        self.set_phase(Phase::Stopping);
        let abort = self.inner.abort.fired();
        let stop = async move {
            match first(abort, stop).await {
                Either::Left(()) => CutShort::Aborted,
                Either::Right(()) => why,
            }
        };
        let mut stop = std::pin::pin!(stop);
        let mut report = ShutdownReport::default();
        let args = Arc::new(());
        let skipped = self.skipped_init();
        let handlers: Vec<_> = handlers
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|h| !skipped.contains(&*h.slice))
            .cloned()
            .collect();
        for (i, h) in handlers.iter().enumerate() {
            let label = h.slice.to_string();
            let run = async {
                let task = self.spawn_handler(event, h, (), args.clone())?;
                self.finish_handler(event, h, task).await
            };
            // the stop future goes first, so a fired abort or a passed
            // deadline wins over starting the next handler
            match first(stop.as_mut(), run).await {
                Either::Right(Ok(())) => report.stopped.push(label),
                Either::Right(Err(error)) => report.failed.push(ShutdownFailure {
                    slice: label,
                    error,
                }),
                Either::Left(why) => {
                    report.unfinished = handlers[i..].iter().map(|h| h.slice.to_string()).collect();
                    report.cut_short = Some(why);
                    break;
                }
            }
        }
        self.set_phase(Phase::Stopped);
        Ok(report)
    }

    async fn route_uncaught(&self, r: Result<(), Error>) -> Result<(), Error> {
        match r {
            Ok(()) => Ok(()),
            Err(e) => {
                self.emit(events::UNCAUGHT_ERROR, e.clone()).await?;
                Err(e)
            }
        }
    }

    // ----- health checks -------------------------------------------------------

    /// Add a readiness or liveness check at runtime, for something a
    /// handler created (a connection, a worker). Slices usually declare
    /// theirs in `register` ([`Registrar::readiness`](crate::Registrar::readiness)).
    /// `name` labels it in reports.
    ///
    /// ```ignore
    /// let probes = worker.probes();
    /// loaf.add_check(Probe::Readiness, "engine-worker", move || {
    ///     let ready = probes.ready();
    ///     async move { ready }
    /// });
    /// ```
    pub fn add_check<F, Fut>(&self, probe: Probe, name: impl Into<String>, f: F)
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        self.push_check(probe, name.into(), check_fn(f));
    }

    /// [`Loaf::add_check`] for a check that doesn't need to wait.
    pub fn add_check_sync<F>(&self, probe: Probe, name: impl Into<String>, f: F)
    where
        F: Fn() -> Result<(), String> + Send + Sync + 'static,
    {
        self.push_check(probe, name.into(), check_fn_sync(f));
    }

    fn push_check(&self, probe: Probe, name: String, f: crate::health::CheckFn) {
        self.inner
            .checks
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(CheckEntry {
                probe,
                name,
                slice: None,
                f,
            });
    }

    /// The names of the registered checks for `probe`, in order.
    pub fn check_names(&self, probe: Probe) -> Vec<String> {
        self.inner
            .checks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|c| c.probe == probe)
            .map(|c| c.name.clone())
            .collect()
    }

    /// Run every readiness check, concurrently, and report each result with
    /// the loaf's [`Phase`]. [`HealthReport::is_ok`] is the answer for a
    /// `/readyz` endpoint. No check has a time limit here; see
    /// [`Loaf::probe_within`].
    pub async fn readiness(&self) -> HealthReport {
        self.run_checks(Probe::Readiness, None).await
    }

    /// Run every liveness check. See [`Loaf::readiness`].
    pub async fn liveness(&self) -> HealthReport {
        self.run_checks(Probe::Liveness, None).await
    }

    /// Run `probe`'s checks, failing any that hasn't finished within
    /// `limit` (its task is aborted). The timer doesn't need tokio's time
    /// driver.
    pub async fn probe_within(&self, probe: Probe, limit: Duration) -> HealthReport {
        self.run_checks(probe, Some(limit)).await
    }

    async fn run_checks(&self, probe: Probe, limit: Option<Duration>) -> HealthReport {
        let phase = self.phase();
        let entries: Vec<CheckEntry> = self
            .inner
            .checks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|c| c.probe == probe)
            .cloned()
            .collect();
        let runtime = tokio::runtime::Handle::try_current();
        let mut deadline = match (limit, &runtime) {
            (Some(d), Ok(_)) => Deadline::after(d).ok(),
            _ => None,
        };
        // start every check before waiting on any
        let tasks: Vec<_> = entries
            .iter()
            .map(|c| {
                let f = c.f.clone();
                runtime
                    .as_ref()
                    .map(|rt| AbortOnDrop(rt.spawn(async move { f().await })))
                    .map_err(|_| Error::NoRuntime.to_string())
            })
            .collect();
        let mut checks = Vec::with_capacity(entries.len());
        for (c, task) in entries.into_iter().zip(tasks) {
            let result = match task {
                Err(e) => Err(e),
                Ok(task) => {
                    let joined = match deadline.as_mut() {
                        None => Some(task.await),
                        // the check first: one that has finished passes
                        // even if the deadline has passed since
                        Some(d) => match first(task, std::pin::Pin::new(d)).await {
                            Either::Left(r) => Some(r),
                            Either::Right(()) => None,
                        },
                    };
                    match joined {
                        None => Err(format!(
                            "timed out after {}",
                            crate::config::format_duration(limit.unwrap_or_default())
                        )),
                        Some(Ok(r)) => r,
                        Some(Err(j)) if j.is_panic() => Err(format!(
                            "check panicked: {}",
                            panic_message(j.into_panic().as_ref())
                        )),
                        Some(Err(_)) => Err("check was cancelled".to_string()),
                    }
                }
            };
            checks.push(CheckResult {
                name: c.name,
                slice: c.slice,
                result,
            });
        }
        if probe == Probe::Readiness {
            let mut built_in: Vec<CheckResult> = self
                .load_failures()
                .into_iter()
                .map(|f| CheckResult {
                    name: f.slice.clone(),
                    slice: Some(f.slice),
                    result: Err(format!("did not load: {}", f.error)),
                })
                .collect();
            built_in.extend(self.degraded().into_iter().map(|d| CheckResult {
                name: d.slice.clone(),
                slice: Some(d.slice),
                result: Err(format!("degraded: {}", d.reason)),
            }));
            built_in.append(&mut checks);
            checks = built_in;
        }
        HealthReport {
            probe,
            phase,
            checks,
        }
    }

    // ----- chains ------------------------------------------------------------

    fn mismatch(event: &'static str, expected: &'static str, found: &'static str) -> Error {
        Error::EventTypeMismatch {
            event,
            expected,
            found,
        }
    }

    fn snapshot<T, A>(&self, event: &'static str) -> Result<Option<Snapshot<T, A>>, Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
    {
        let ty = EventType::of::<T, A>();
        let s = self.read();
        if let Some(t) = s.types.get(event) {
            if t.id != ty.id {
                return Err(Self::mismatch(event, t.name, ty.name));
            }
        }
        s.chains
            .snapshot::<T, A>(event)
            .map_err(|()| Self::mismatch(event, "another type", ty.name))
    }

    fn bind_and_add(
        &self,
        event: &'static str,
        ty: EventType,
        h: Arc<dyn AnyHandler>,
        front: bool,
    ) -> Result<(), Error> {
        let mut s = self.write();
        match s.types.get(event) {
            Some(t) if t.id != ty.id => return Err(Self::mismatch(event, t.name, ty.name)),
            _ => {
                s.types.insert(event, ty);
            }
        }
        if front {
            s.chains.unshift(event, &h);
        } else {
            s.chains.push(event, &[h]);
        }
        Ok(())
    }

    /// Append a free-standing handler to `ev`'s chain (sandwich's `push`).
    /// `label` names it in errors. A no-op while `ev` is locked.
    pub fn push<T, A, F, Fut>(&self, ev: Event<T, A>, label: &str, f: F) -> Result<(), Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Ctx<A>, T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let h = handler(label.into(), f);
        self.bind_and_add(ev.name(), event_type_of::<Event<T, A>>(), h, false)
    }

    /// Prepend a free-standing handler (sandwich's `unshift`).
    pub fn unshift<T, A, F, Fut>(&self, ev: Event<T, A>, label: &str, f: F) -> Result<(), Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
        F: Fn(Ctx<A>, T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let h = handler(label.into(), f);
        self.bind_and_add(ev.name(), event_type_of::<Event<T, A>>(), h, true)
    }

    /// [`Loaf::push`] for a signal.
    pub fn push_signal<A, F, Fut>(&self, sig: Signal<A>, label: &str, f: F) -> Result<(), Error>
    where
        A: Send + Sync + 'static,
        F: Fn(Ctx<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), Error>> + Send + 'static,
    {
        let h = handler(label.into(), move |cx: Ctx<A>, (): ()| f(cx));
        self.bind_and_add(sig.name(), event_type_of::<Signal<A>>(), h, false)
    }

    /// [`Loaf::unshift`] for a signal.
    pub fn unshift_signal<A, F, Fut>(&self, sig: Signal<A>, label: &str, f: F) -> Result<(), Error>
    where
        A: Send + Sync + 'static,
        F: Fn(Ctx<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), Error>> + Send + 'static,
    {
        let h = handler(label.into(), move |cx: Ctx<A>, (): ()| f(cx));
        self.bind_and_add(sig.name(), event_type_of::<Signal<A>>(), h, true)
    }

    /// Remove every handler of `key`. A no-op while it is locked.
    pub fn clear(&self, key: impl Key) {
        self.write().chains.clear(key.name());
    }

    /// Freeze `key`'s chain: `push` / `unshift` / `clear` become no-ops.
    pub fn lock(&self, key: impl Key) {
        self.write().chains.locks.insert(key.name());
    }

    pub fn unlock(&self, key: impl Key) {
        self.write().chains.locks.remove(key.name());
    }

    pub fn is_locked(&self, key: impl Key) -> bool {
        self.read().chains.locks.contains(key.name())
    }

    /// The number of handlers in `key`'s chain.
    pub fn handler_count(&self, key: impl Key) -> usize {
        self.read()
            .chains
            .funcs
            .get(key.name())
            .map_or(0, |c| c.len())
    }

    // ----- execution ---------------------------------------------------------

    /// Start one handler as a tokio task. The handler closure is called
    /// inside the task, so a panic while building its future is caught too.
    fn spawn_handler<T, A>(
        &self,
        event: &'static str,
        h: &Arc<Handler<T, A>>,
        input: T,
        args: Arc<A>,
    ) -> Result<AbortOnDrop<Result<T, Error>>, Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
    {
        if self.depth >= MAX_DEPTH {
            return Err(Error::RecursionLimit {
                event,
                depth: self.depth,
            });
        }
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| Error::NoRuntime)?;
        let (loaf, h) = (self.nested(), h.clone());
        Ok(AbortOnDrop(
            runtime.spawn(async move { (h.f)(loaf, input, args).await }),
        ))
    }

    /// Wait for a spawned handler and attribute its result: an error gets
    /// the event and slice, a panic becomes `HandlerPanicked` and is routed
    /// to `UNHANDLED_REJECTION`. Boxed so the recursion through
    /// `UNHANDLED_REJECTION` has a nameable `Send` type.
    fn finish_handler<T, A>(
        &self,
        event: &'static str,
        h: &Arc<Handler<T, A>>,
        task: AbortOnDrop<Result<T, Error>>,
    ) -> BoxFuture<Result<T, Error>>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
    {
        let loaf = self.clone();
        let slice = h.slice.clone();
        Box::pin(async move {
            match task.await {
                Ok(r) => r.map_err(|e| e.attribute(event, &slice)),
                Err(join) if join.is_panic() => {
                    let err = Error::HandlerPanicked {
                        event,
                        slice: slice.to_string(),
                        message: panic_message(join.into_panic().as_ref()),
                    };
                    loaf.route_panic(event, &err).await;
                    Err(err)
                }
                Err(_) => Err(Error::HandlerCancelled {
                    event,
                    slice: slice.to_string(),
                }),
            }
        })
    }

    /// Run one handler to completion: spawn it, then wait for it.
    async fn run_handler<T, A>(
        &self,
        event: &'static str,
        h: Arc<Handler<T, A>>,
        input: T,
        args: Arc<A>,
    ) -> Result<T, Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
    {
        let task = self.spawn_handler(event, &h, input, args)?;
        self.finish_handler(event, &h, task).await
    }

    /// Route a caught panic to `UNHANDLED_REJECTION` (unless it came from
    /// there). A failing rejection handler must not hide the panic.
    fn route_panic(&self, event: &'static str, err: &Error) -> BoxFuture<()> {
        let loaf = self.clone();
        let err = err.clone();
        Box::pin(async move {
            if event != events::UNHANDLED_REJECTION.name() {
                let _ = loaf.emit(events::UNHANDLED_REJECTION, err).await;
            }
        })
    }

    async fn run_chain<T, A>(
        &self,
        event: &'static str,
        handlers: Snapshot<T, A>,
        start: T,
        args: Arc<A>,
        mut pred: Option<&mut Pred<'_, T>>,
    ) -> Result<T, Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
    {
        let mut value = start;
        for h in handlers.iter() {
            value = self
                .run_handler(event, h.clone(), value, args.clone())
                .await?;
            if let Some(p) = pred.as_deref_mut() {
                if p(&value) {
                    break;
                }
            }
        }
        Ok(value)
    }

    async fn run_all<T, A>(&self, event: &'static str, start: T, args: A) -> Result<Vec<T>, Error>
    where
        T: Clone + Send + 'static,
        A: Send + Sync + 'static,
    {
        let Some(handlers) = self.snapshot::<T, A>(event)? else {
            return Ok(Vec::new());
        };
        let args = Arc::new(args);
        // start every handler before waiting on any, so they run in parallel
        let tasks: Vec<_> = handlers
            .iter()
            .map(|h| self.spawn_handler(event, h, start.clone(), args.clone()))
            .collect();
        // wait for all of them, in chain order; the first error wins
        let mut out = Vec::with_capacity(tasks.len());
        let mut first_err = None;
        for (h, task) in handlers.iter().zip(tasks) {
            let r = match task {
                Ok(task) => self.finish_handler(event, h, task).await,
                Err(e) => Err(e),
            };
            match r {
                Ok(v) => out.push(v),
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// Run `ev`'s handlers in order, each getting the previous result (a
    /// waterfall). Returns `start` when there are no handlers.
    pub async fn execute<T, A>(&self, ev: Event<T, A>, start: T, args: A) -> Result<T, Error>
    where
        T: Send + 'static,
        A: Send + Sync + 'static,
    {
        match self.snapshot::<T, A>(ev.name())? {
            None => Ok(start),
            Some(hs) => {
                self.run_chain(ev.name(), hs, start, Arc::new(args), None)
                    .await
            }
        }
    }

    /// Like `execute`, but stops after the first result for which `pred` is
    /// true. Returns the last result if none matches.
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
        match self.snapshot::<T, A>(ev.name())? {
            None => Ok(start),
            Some(hs) => {
                self.run_chain(ev.name(), hs, start, Arc::new(args), Some(&mut pred))
                    .await
            }
        }
    }

    /// Run every handler concurrently (`Promise.all`), each with a clone of
    /// `start`, as its own tokio task, so they run in parallel on a
    /// multi-thread runtime. Results come back in chain order. If any handler
    /// fails, the first error in chain order is returned after all have
    /// finished.
    pub async fn all<T, A>(&self, ev: Event<T, A>, start: T, args: A) -> Result<Vec<T>, Error>
    where
        T: Clone + Send + 'static,
        A: Send + Sync + 'static,
    {
        self.run_all(ev.name(), start, args).await
    }

    /// Run `sig`'s handlers in order, each with the same args. The first
    /// error stops the chain.
    pub async fn emit<A>(&self, sig: Signal<A>, args: A) -> Result<(), Error>
    where
        A: Send + Sync + 'static,
    {
        match self.snapshot::<(), A>(sig.name())? {
            None => Ok(()),
            Some(hs) => {
                self.run_chain(sig.name(), hs, (), Arc::new(args), None)
                    .await
            }
        }
    }

    /// Run `sig`'s handlers concurrently, each as its own tokio task. If any
    /// fails, the first error in chain order is returned after all have
    /// finished.
    pub async fn emit_all<A>(&self, sig: Signal<A>, args: A) -> Result<(), Error>
    where
        A: Send + Sync + 'static,
    {
        self.run_all::<(), A>(sig.name(), (), args).await.map(drop)
    }

    // ----- introspection ----------------------------------------------------

    /// sandwich's `loaf.get`: the first loaded slice of type `S`.
    pub fn get<S: Slice>(&self) -> Option<Arc<S>> {
        let any = self
            .read()
            .loaded
            .iter()
            .find(|l| l.type_id == TypeId::of::<S>())
            .map(|l| l.any.clone())?;
        any.downcast::<S>().ok()
    }

    /// The loaded slice called `name`, if it has type `S`.
    pub fn get_named<S: Slice>(&self, name: &str) -> Option<Arc<S>> {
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
    pub fn crumb(&self, key: impl Key) -> Option<Vec<String>> {
        self.read().crumbs.get(key.name()).cloned()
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

// ----- load -----------------------------------------------------------------

struct Toast {
    name: String,
    type_id: TypeId,
    slice: Arc<dyn DynSlice>,
    handlers: Vec<(&'static str, Arc<dyn AnyHandler>)>,
    raw_deps: Vec<Dependency>,
    deps: Normalised,
    allow: Vec<&'static str>,
    ignore: Vec<&'static str>,
    sections: Vec<SectionDecl>,
    checks: Vec<CheckEntry>,
    degradable: bool,
}

impl Toast {
    fn handler(&self, event: &str) -> Option<&Arc<dyn AnyHandler>> {
        self.handlers
            .iter()
            .find(|(e, _)| *e == event)
            .map(|(_, h)| h)
    }
}

async fn load(jam: Jam) -> Result<(Loaf, LoadReport), LoadError> {
    let Jam {
        name,
        slices,
        mut allow,
        restricted,
        contexts,
        env,
        overrides,
    } = jam;
    let loaf = Loaf::empty(name, contexts, env, overrides);
    let mut failures: Vec<SliceFailure> = Vec::new();
    let mut toasts: Vec<Toast> = Vec::new();

    // build the toasts
    let mut types = loaf.read().types.clone();
    for slice in slices {
        let name = slice.name();
        let fail = |error| SliceFailure {
            slice: name.clone(),
            error,
        };
        if toasts.iter().any(|t| t.name == name) {
            failures.push(fail(LoadError::DuplicateSlice(name.clone())));
            continue;
        }
        let registered =
            match std::panic::catch_unwind(AssertUnwindSafe(|| slice.clone().register_dyn())) {
                Ok(r) => r,
                Err(p) => {
                    failures.push(fail(LoadError::RegisterPanicked {
                        slice: name.clone(),
                        message: panic_message(p.as_ref()),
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
                .filter(|t| t.id != h.ty().id)
                .map(|t| LoadError::EventTypeMismatch {
                    event,
                    expected: t.name,
                    found: h.ty().name,
                })
        });
        if let Some(e) = mismatch {
            failures.push(fail(e));
            continue;
        }
        for (event, h) in &registered.handlers {
            types.insert(event, h.ty());
        }
        toasts.push(Toast {
            name,
            type_id: slice.type_id_of(),
            slice,
            handlers: registered.handlers,
            raw_deps: registered.deps,
            deps: Normalised::default(),
            allow: registered.allow,
            ignore: registered.ignore,
            sections: registered.sections,
            checks: registered.checks,
            degradable: registered.degradable,
        });
    }
    loaf.write().types = types;

    // resolve typed dependencies, then normalise
    let by_type: Vec<(TypeId, String)> =
        toasts.iter().map(|t| (t.type_id, t.name.clone())).collect();
    for t in &mut toasts {
        let deps = std::mem::take(&mut t.raw_deps)
            .into_iter()
            .map(|d| match d {
                Dependency::Slice { type_id, type_name } => Dependency::Name(
                    by_type
                        .iter()
                        .find(|(id, _)| *id == type_id)
                        .map_or_else(|| type_name.to_string(), |(_, n)| n.clone()),
                ),
                other => other,
            })
            .collect();
        t.deps = normalise(&t.name, deps);
    }
    cascade(&mut toasts, &mut failures);

    // config sections, from the slices still in: a slice dropped for a
    // missing dependency adds no defaults. A section failure drops its
    // slices, so cascade again.
    read_sections(&loaf, &mut toasts, &mut failures);
    cascade(&mut toasts, &mut failures);

    // `allow` on any slice applies to all slices
    for t in &toasts {
        for n in &t.allow {
            push_unique(&mut allow, n);
        }
    }

    // expose slices to `get()` so LOAD handlers can see each other
    loaf.write().loaded = toasts
        .iter()
        .map(|t| LoadedSlice {
            name: t.name.clone(),
            type_id: t.type_id,
            any: t.slice.clone().as_any(),
        })
        .collect();

    // run LOAD handlers in input order
    let mut i = 0;
    while i < toasts.len() {
        let h = toasts[i]
            .handler(events::LOAD.name())
            .and_then(typed::<(), ()>);
        if let Some(h) = h {
            let r = loaf
                .run_handler(events::LOAD.name(), h, (), Arc::new(()))
                .await;
            if let Err(e) = r {
                let t = toasts.remove(i);
                failures.push(SliceFailure {
                    slice: t.name,
                    error: LoadError::LoadHandler(e),
                });
                continue;
            }
        }
        i += 1;
    }
    cascade(&mut toasts, &mut failures);

    // crumb names, in first-seen order
    let mut crumb_names: Vec<&'static str> = Vec::new();
    for t in &toasts {
        for (event, _) in &t.handlers {
            if allow.contains(event) && !restricted.contains(event) {
                push_unique(&mut crumb_names, event);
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
    let mut chains: Vec<(&'static str, Vec<Arc<dyn AnyHandler>>)> = Vec::new();
    for crumb in crumb_names {
        let mut order = sort_by_dependency_info(&names, &infos, Some(crumb))?;
        if crumb == events::SHUTDOWN.name() {
            order.reverse();
        }
        let mut slice_names = Vec::new();
        let mut handlers = Vec::new();
        for n in order {
            let Some(t) = toasts.iter().find(|t| t.name == n) else {
                continue;
            };
            if t.ignore.contains(&crumb) {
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

    // declared checks first, then any a LOAD handler added
    {
        let mut checks: Vec<CheckEntry> = toasts
            .iter_mut()
            .flat_map(|t| std::mem::take(&mut t.checks))
            .collect();
        let mut held = loaf.inner.checks.write().unwrap_or_else(|e| e.into_inner());
        checks.append(&mut held);
        *held = checks;
    }
    let mut requires: HashMap<String, Requires> = HashMap::new();
    for t in &toasts {
        for i in &t.deps.infos {
            let owner = i.module_name.clone().unwrap_or_else(|| t.name.clone());
            let r = requires.entry(owner).or_default();
            r.names.extend(i.required.before.iter().cloned());
            r.names.extend(i.required.after.iter().cloned());
        }
        requires
            .entry(t.name.clone())
            .or_default()
            .one_of
            .extend(t.deps.one_of.iter().cloned());
    }
    *loaf
        .inner
        .load_failures
        .write()
        .unwrap_or_else(|e| e.into_inner()) = failures.clone();
    {
        let mut state = loaf.write();
        state.requires = requires;
        state.degradable = toasts
            .iter()
            .filter(|t| t.degradable)
            .map(|t| t.name.clone())
            .collect();
        state.loaded.retain(|l| names.contains(&l.name));
        state.sorted = sorted;
        state.crumbs = crumbs;
        for (crumb, handlers) in chains {
            state.chains.push(crumb, &handlers);
        }
    }
    Ok((
        loaf,
        LoadReport {
            loaded: names,
            failures,
        },
    ))
}

/// Read every declared config section once, in first-declared order, and
/// cache it on the loaf. A section that can't be read fails every slice that
/// declared it; the requirement cascade then fails their dependents.
fn read_sections(loaf: &Loaf, toasts: &mut Vec<Toast>, failures: &mut Vec<SliceFailure>) {
    let mut order: Vec<&SectionDecl> = Vec::new();
    for t in toasts.iter() {
        for d in &t.sections {
            if !order.iter().any(|o| o.type_id == d.type_id) {
                order.push(d);
            }
        }
    }
    let mut values: Sections = HashMap::new();
    let mut errors = HashMap::new();
    for decl in order {
        let defaults: Vec<(String, Edit)> = toasts
            .iter()
            .flat_map(|t| {
                t.sections
                    .iter()
                    .filter(|d| d.type_id == decl.type_id)
                    .flat_map(|d| d.defaults.iter().map(|f| (t.name.clone(), f.clone())))
            })
            .collect();
        let declared_by = toasts
            .iter()
            .filter(|t| t.sections.iter().any(|d| d.type_id == decl.type_id))
            .map(|t| t.name.clone())
            .collect();
        let built = build_section(
            decl,
            &defaults,
            loaf.overrides(decl.type_id),
            loaf.env(),
            declared_by,
        );
        let mut report = built.report;
        report.from_load = true;
        loaf.record(report);
        match built.value {
            Ok(value) => {
                let value: AnyValue = value;
                values.insert(decl.type_id, Arc::from(value));
            }
            Err(e) => {
                errors.insert(decl.type_id, e);
            }
        }
    }
    *loaf
        .inner
        .sections
        .write()
        .unwrap_or_else(|e| e.into_inner()) = values;
    toasts.retain(|t| {
        let failed = t.sections.iter().find_map(|d| errors.get(&d.type_id));
        match failed {
            Some(e) => {
                failures.push(SliceFailure {
                    slice: t.name.clone(),
                    error: LoadError::Section {
                        slice: t.name.clone(),
                        error: e.clone(),
                    },
                });
                false
            }
            None => true,
        }
    });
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
