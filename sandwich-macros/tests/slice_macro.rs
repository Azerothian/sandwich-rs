//! Behaviour of `#[slice]`: every argument form, handler kinds, the
//! `#[register]` escape hatch, generics, and mixing with hand-written slices.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use sandwich::{
    events, slice, Context, Ctx, Dep, Dependency, Error, Event, FromCall, Jam, LoadError, Loaf,
    Registrar, Signal, Slice,
};

/// Run each test under both tokio flavours.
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

const GREET: Event<String> = Event::new("m:greet");
const NOTE: Signal<String> = Signal::new("m:note");
const ALSO: Signal = Signal::new("m:also");
const SCOPED: Event<Vec<String>> = Event::new("m:scoped");

type Log = Arc<Mutex<Vec<String>>>;

fn log(l: &Log, s: impl Into<String>) {
    l.lock().unwrap().push(s.into());
}

// ----- a slice using most features ---------------------------------------------

struct Greeter {
    log: Log,
}

#[slice(name = "greeter", depends(Base), allow(GREET, NOTE))]
impl Greeter {
    /// A signal handler: (self, cx).
    #[on(events::INITIALIZE)]
    async fn init(self: Arc<Self>, cx: Ctx) -> Result<(), Error> {
        log(&self.log, "init");
        let s = cx.loaf.execute(GREET, "hi".into(), ()).await?;
        cx.loaf.emit(NOTE, s).await
    }

    /// An event handler: (self, cx, prev).
    #[on(GREET)]
    async fn greet(self: Arc<Self>, _cx: Ctx, prev: String) -> Result<String, Error> {
        Ok(format!("{prev} from greeter"))
    }

    /// A signal with args.
    #[on(NOTE)]
    async fn note(self: Arc<Self>, cx: Ctx<String>) -> Result<(), Error> {
        log(&self.log, format!("note: {}", cx.args));
        Ok(())
    }

    /// No attribute: an ordinary method.
    fn helper(&self) -> usize {
        42
    }
}

/// The typed dependency of `Greeter`.
struct Base {
    log: Log,
}

#[slice(name = "base")]
impl Base {
    #[on(events::INITIALIZE)]
    async fn init(self: Arc<Self>, _cx: Ctx) -> Result<(), Error> {
        log(&self.log, "base init");
        Ok(())
    }

    #[on(GREET)]
    async fn greet(self: Arc<Self>, _cx: Ctx, prev: String) -> Result<String, Error> {
        Ok(format!("{prev}, base"))
    }
}

// ----- dependency forms ----------------------------------------------------------

const NAME: &str = "deps";

struct Deps;

#[slice(
    name = NAME,
    depends("by-name"),
    depends(on(SCOPED).required_before(["scoped-dep"])),
    depends(one_of(["missing", "by-name"])),
    depends(Dependency::rules().optional_before(["not-loaded"])),
    allow(SCOPED),
)]
impl Deps {
    #[on(SCOPED)]
    async fn scoped(self: Arc<Self>, _cx: Ctx, mut v: Vec<String>) -> Result<Vec<String>, Error> {
        v.push("deps".into());
        Ok(v)
    }
}

/// A slice named at runtime: hand-written, mixed with macro slices.
struct Manual(&'static str);

impl Slice for Manual {
    fn name(&self) -> &str {
        self.0
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(SCOPED, |me, _cx, mut v: Vec<String>| async move {
            v.push(me.0.to_string());
            Ok(v)
        });
    }
}

// ----- several keys, ignore, register, generics -----------------------------------

struct Multi {
    hits: AtomicUsize,
}

#[slice(name = "multi", allow(ALSO), ignore(events::READY))]
impl Multi {
    /// One method for two signals.
    #[on(events::INITIALIZE)]
    #[on(ALSO)]
    async fn hit(self: Arc<Self>, _cx: Ctx) -> Result<(), Error> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Ignored for READY, so it never runs there.
    #[on(events::READY)]
    async fn ready(self: Arc<Self>, _cx: Ctx) -> Result<(), Error> {
        self.hits.fetch_add(100, Ordering::SeqCst);
        Ok(())
    }

    /// Extra registration the arguments can't express.
    #[register]
    fn extra(self: &Arc<Self>, r: &mut Registrar<Self>) {
        r.on_signal(events::SHUTDOWN, |me, _cx| async move {
            me.hits.fetch_add(1000, Ordering::SeqCst);
            Ok(())
        });
    }
}

struct Holder<T> {
    value: T,
    seen: Mutex<Option<String>>,
}

#[slice(name = "holder")]
impl<T> Holder<T>
where
    T: std::fmt::Display + Send + Sync + 'static,
{
    #[on(events::READY)]
    async fn ready(self: Arc<Self>, _cx: Ctx) -> Result<(), Error> {
        *self.seen.lock().unwrap() = Some(self.value.to_string());
        Ok(())
    }
}

dual! {
    async fn handlers_of_both_kinds_run() {
        let l: Log = Log::default();
        let (loaf, report) = Jam::new("t")
            .slice(Greeter { log: l.clone() })
            .slice(Base { log: l.clone() })
            .load()
            .await
            .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        loaf.start().await.unwrap();
        assert_eq!(
            *l.lock().unwrap(),
            ["base init", "init", "note: hi, base from greeter"]
        );
        // the impl block is kept: ordinary methods still exist
        assert_eq!(loaf.get::<Greeter>().unwrap().helper(), 42);
    }

    async fn typed_dependency_orders_and_requires() {
        let l: Log = Log::default();
        let (loaf, _) = Jam::new("t")
            .slice(Greeter { log: l.clone() })
            .slice(Base { log: l.clone() })
            .load()
            .await
            .unwrap();
        assert_eq!(loaf.crumb(events::INITIALIZE).unwrap(), ["base", "greeter"]);

        let (_, report) = Jam::new("t").slice(Greeter { log: l }).load().await.unwrap();
        assert!(matches!(
            report.failure("greeter"),
            Some(LoadError::MissingDependency { dependency, .. }) if dependency.ends_with("Base")
        ));
    }

    async fn every_dependency_form_is_understood() {
        let (loaf, report) = Jam::new("t")
            .slice(Deps)
            .slice(Manual("by-name"))
            .slice(Manual("scoped-dep"))
            .load()
            .await
            .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        // "by-name" runs first everywhere; "scoped-dep" only for SCOPED
        assert_eq!(loaf.crumb(SCOPED).unwrap(), ["by-name", "scoped-dep", "deps"]);
        let out = loaf.execute(SCOPED, Vec::new(), ()).await.unwrap();
        assert_eq!(out, ["by-name", "scoped-dep", "deps"]);
        assert_eq!(loaf.name(), "t");
        assert!(loaf.get_named::<Deps>(NAME).is_some());
    }

    async fn a_missing_required_name_fails_the_slice() {
        let (_, report) = Jam::new("t")
            .slice(Deps)
            .slice(Manual("scoped-dep"))
            .load()
            .await
            .unwrap();
        assert_eq!(
            report.failure("deps").unwrap().to_string(),
            "Missing required dependency - by-name"
        );
    }

    async fn one_method_for_several_keys_ignore_and_register() {
        let (loaf, _) = Jam::new("t")
            .slice(Multi { hits: AtomicUsize::new(0) })
            .load()
            .await
            .unwrap();
        loaf.start().await.unwrap(); // INITIALIZE: +1, READY: ignored
        loaf.emit(ALSO, ()).await.unwrap(); // +1
        loaf.shutdown().await.unwrap(); // from #[register]: +1000
        assert_eq!(loaf.get::<Multi>().unwrap().hits.load(Ordering::SeqCst), 1002);
        assert_eq!(loaf.crumb(events::READY).unwrap(), Vec::<String>::new());
    }

    async fn every_parameter_shape_is_filled_in() {
        let l: Log = Log::default();
        let (loaf, report) = Jam::new("shop")
            .context(Config { bonus: 5 })
            .slice(Shapes { log: l.clone() })
            .slice(Base { log: Log::default() })
            .slice(Doubler)
            .load()
            .await
            .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        loaf.start().await.unwrap();
        loaf.emit(ORDER, Order { id: 7 }).await.unwrap();
        // shapes: 10 + 7 + 5 = 22, then doubler: 44
        assert_eq!(loaf.execute(TOTAL, 10, Order { id: 7 }).await.unwrap(), 44);
        assert_eq!(
            *l.lock().unwrap(),
            ["bare", "bonus 5 on shop with 1 log, loaf:shop", "order 7"]
        );
    }

    async fn a_missing_injected_value_fails_the_call_before_the_handler() {
        let (loaf, _) = Jam::new("t")
            .slice(NeedsConfig { ran: AtomicUsize::new(0) })
            .load()
            .await
            .unwrap();
        match loaf.start().await {
            Err(Error::ContextMissing(ty)) => assert!(ty.ends_with("Config"), "{ty}"),
            other => panic!("expected ContextMissing, got {other:?}"),
        }
        assert_eq!(loaf.get::<NeedsConfig>().unwrap().ran.load(Ordering::SeqCst), 0);
    }

    async fn generic_slices_work() {
        let (loaf, _) = Jam::new("t")
            .slice(Holder { value: 7u32, seen: Mutex::new(None) })
            .load()
            .await
            .unwrap();
        loaf.start().await.unwrap();
        let h = loaf.get::<Holder<u32>>().unwrap();
        assert_eq!(h.seen.lock().unwrap().as_deref(), Some("7"));
    }
}

// ----- flexible handler parameters ---------------------------------------------

pub struct Order {
    id: u64,
}

pub struct Config {
    bonus: u32,
}

const ORDER: Signal<Order> = Signal::new("m:order");
const TOTAL: Event<u32, Order> = Event::new("m:total");

/// A user-defined parameter type: the engine fills it in through `FromCall`.
pub struct Stamp(String);

impl<A: Send + Sync + 'static> FromCall<A> for Stamp {
    fn from_call(loaf: &Loaf, _args: &Arc<A>) -> Result<Self, Error> {
        Ok(Stamp(format!("loaf:{}", loaf.name())))
    }
}

struct Shapes {
    log: Log,
}

#[slice(name = "shapes", depends(Base), allow(ORDER, TOTAL))]
impl Shapes {
    /// No parameters besides the slice.
    #[on(events::INITIALIZE)]
    async fn bare(self: Arc<Self>) -> Result<(), Error> {
        log(&self.log, "bare");
        Ok(())
    }

    /// Just the signal's args.
    #[on(ORDER)]
    async fn args_only(self: Arc<Self>, order: Arc<Order>) -> Result<(), Error> {
        log(&self.log, format!("order {}", order.id));
        Ok(())
    }

    /// Several injected parameters, in any order.
    #[on(events::READY)]
    async fn injected(
        self: Arc<Self>,
        config: Context<Config>,
        loaf: Loaf,
        base: Dep<Base>,
        stamp: Stamp,
    ) -> Result<(), Error> {
        log(
            &self.log,
            format!(
                "bonus {} on {} with {} log, {}",
                config.bonus,
                loaf.name(),
                base.log.lock().unwrap().len(),
                stamp.0
            ),
        );
        Ok(())
    }

    /// An event: injected parameters first, the previous value last.
    #[on(TOTAL)]
    async fn total(
        self: Arc<Self>,
        order: Arc<Order>,
        config: Context<Config>,
        prev: u32,
    ) -> Result<u32, Error> {
        Ok(prev + order.id as u32 + config.bonus)
    }
}

/// An event handler that only takes the previous value.
struct Doubler;

#[slice(name = "doubler", depends("shapes"))]
impl Doubler {
    #[on(TOTAL)]
    async fn double(self: Arc<Self>, prev: u32) -> Result<u32, Error> {
        Ok(prev * 2)
    }
}

/// Needs a context value that may be missing.
struct NeedsConfig {
    ran: AtomicUsize,
}

#[slice(name = "needs-config")]
impl NeedsConfig {
    #[on(events::READY)]
    async fn ready(self: Arc<Self>, _config: Context<Config>) -> Result<(), Error> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn compile_errors_are_clear() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
}

// ----- degradable --------------------------------------------------------------

/// `#[slice(degradable)]`: a failing start handler degrades the slice.
struct NeedsSettings;

#[slice(name = "needs-settings", degradable)]
impl NeedsSettings {
    #[on(events::INITIALIZE)]
    async fn init(self: Arc<Self>) -> Result<(), Error> {
        Err(Error::msg("SETTING is not set"))
    }
}

#[tokio::test]
async fn degradable_slices_let_start_succeed() {
    let (loaf, _) = Jam::new("t").slice(NeedsSettings).load().await.unwrap();
    loaf.start().await.unwrap();
    assert!(loaf.is_degraded("needs-settings"));
    let report = loaf.readiness().await;
    assert!(!report.is_ok());
    assert!(
        report.to_string().contains("SETTING is not set"),
        "{report}"
    );
}
