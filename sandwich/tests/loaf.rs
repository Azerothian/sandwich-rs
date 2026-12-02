//! Port of `__tests__/loaf.test.ts` (sandwich 1.1.1, commit 223a80a), plus the
//! failure-policy cases of plan §5.
//!
//! Deliberate differences (see the README "Deviations" section):
//! - Lifecycle events carry `()` (plan §4.1). "the value returned by
//!   Initialize is passed to the next slice" is ported with a custom crumb.
//! - Missing required / `oneOf` dependencies fail only that slice, into
//!   `LoadReport::failures`, and cascade (plan §9 Q2) instead of rejecting
//!   `load()`.
//! - A failing `Load` handler fails only that slice (errors are data); later
//!   slices still load.
//! - `oneOf` is a requirement only (Q3): the two "oneOf … order" cases assert
//!   input order.
//! - Not applicable: "should be defined/a class", `cwd`, custom `logger`
//!   (Q5), `buildSlice` factories, `clone`, `devMode` (Q5, Phase 4), the
//!   `process.on("uncaughtException")` listener cases (no global hook), and
//!   "invalid slice at index N" (a `Jam` cannot hold a non-slice).

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{v, Log, TestSlice};
use sandwich::{events, Dependency, Error, Event, Jam, Loaf, Registrar, Slice};

const WARRGH: Event<()> = Event::new("warrgh");
const WARRGH2: Event<()> = Event::new("warrgh2");
const CUSTOM: Event<i32> = Event::new("custom");
const CUSTOM_S: Event<String> = Event::new("custom");
const BUILD: Event<String> = Event::new("build");

fn lifecycle(name: &str, log: &Log, suffix: &str) -> TestSlice {
    TestSlice::new(name)
        .log(events::LOAD, log, &format!("load{suffix}"))
        .log(events::INITIALIZE, log, &format!("initialize{suffix}"))
        .log(events::READY, log, &format!("ready{suffix}"))
        .log(events::SHUTDOWN, log, &format!("shutdown{suffix}"))
}

fn init_ready(name: &str, log: &Log, n: &str) -> TestSlice {
    TestSlice::new(name)
        .log(events::INITIALIZE, log, &format!("initialize{n}"))
        .log(events::READY, log, &format!("ready{n}"))
}

fn fail_with(
    msg: &'static str,
) -> impl Fn(Loaf, (), Arc<()>) -> std::future::Ready<Result<(), Error>> {
    move |_l, (), _| std::future::ready(Err(Error::msg(msg)))
}

/// A stateful slice type, the counterpart of a TS `Slice` subclass.
struct Counter {
    value: i32,
    inits: AtomicUsize,
}

impl Slice for Counter {
    fn name(&self) -> &str {
        "my-slice"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(events::INITIALIZE, |s, _l, (), _| async move {
            s.inits.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    }
}

struct Panics;
impl Slice for Panics {
    fn name(&self) -> &str {
        "panics"
    }
    fn register(self: Arc<Self>, _r: &mut Registrar<Self>) {
        panic!("register exploded");
    }
}

dual! {
    // ----- describe("Loaf") ----------------------------------------------------

    async fn load_event_runs_once() {
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        let loaf = Loaf::new(Jam::new("test").slice(TestSlice::new("slice1").on(events::LOAD, move |_l, (), _| {
            c.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        })));
        loaf.start().await.unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    async fn order_of_events_single_slice() {
        let log = Log::new();
        let loaf = Loaf::new(Jam::new("test").slice(lifecycle("slice1", &log, "")));
        loaf.start().await.unwrap();
        loaf.shutdown().await.unwrap();
        assert_eq!(log.get(), v(&["load", "initialize", "ready", "shutdown"]));
    }

    async fn order_of_events_two_slices() {
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("test")
                .slice(lifecycle("test1", &log, "1"))
                .slice(lifecycle("test2", &log, "2").dep("test1")),
        );
        loaf.start().await.unwrap();
        loaf.shutdown().await.unwrap();
        assert_eq!(
            log.get(),
            v(&["load1", "load2", "initialize1", "initialize2", "ready1", "ready2", "shutdown1", "shutdown2"])
        );
    }

    async fn order_of_events_with_dependencies() {
        let log = Log::new();
        let s = |name: &str, n: &str| {
            TestSlice::new(name)
                .log(events::INITIALIZE, &log, &format!("initialize{n}"))
                .log(events::READY, &log, &format!("ready{n}"))
                .log(events::SHUTDOWN, &log, &format!("shutdown{n}"))
        };
        let loaf = Loaf::new(Jam::new("test").slice(s("test1", "1").dep("test2")).slice(s("test2", "2")));
        loaf.start().await.unwrap();
        loaf.shutdown().await.unwrap();
        assert_eq!(
            log.get(),
            v(&["initialize2", "initialize1", "ready2", "ready1", "shutdown2", "shutdown1"])
        );
    }

    async fn independent_function_reordering() {
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("test")
                .slice(init_ready("test2", &log, "2").dep("test1"))
                .slice(init_ready("test3", &log, "3").dep(
                    Dependency::on(events::INITIALIZE).required_before(["test1"]).required_after(["test4"]),
                ))
                .slice(init_ready("test4", &log, "4").dep(
                    Dependency::on(events::READY).required_before(["test2", "test1"]).required_after(["test3"]),
                ))
                .slice(init_ready("test1", &log, "1")),
        );
        loaf.load().await.unwrap();
        loaf.initialize().await.unwrap();
        loaf.ready().await.unwrap();
        let at = |s| log.index(s);
        assert!(at("initialize1") < at("initialize2"));
        assert!(at("initialize2") < at("initialize3"));
        assert!(at("initialize3") < at("initialize4"));
        assert!(at("ready1") < at("ready2"));
        assert!(at("ready2") < at("ready4"));
        assert!(at("ready4") < at("ready3"));
    }

    async fn crumbs_only_hold_slices_with_the_handler() {
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("test")
                .slice(TestSlice::new("test1").log(events::INITIALIZE, &log, "initialize1"))
                .slice(init_ready("test2", &log, "2"))
                .slice(TestSlice::new("test3").log(events::INITIALIZE, &log, "initialize3")),
        );
        loaf.load().await.unwrap();
        assert_eq!(loaf.crumb(events::INITIALIZE).unwrap().len(), 3);
        assert_eq!(loaf.crumb(events::READY).unwrap(), v(&["test2"]));
    }

    async fn restrict_extra_crumbs() {
        let log = Log::new();
        let loaf = Loaf::new(Jam::new("test").slice(
            TestSlice::new("test1").log(events::INITIALIZE, &log, "initialize1").log(WARRGH, &log, "warrgh"),
        ));
        loaf.load().await.unwrap();
        assert!(loaf.crumb(WARRGH).is_none());
    }

    async fn restrict_then_allow() {
        let log = Log::new();
        let loaf = Loaf::new(Jam::new("test").slice(
            TestSlice::new("test1").log(WARRGH, &log, "warrgh").log(WARRGH2, &log, "warrgh2"),
        ));
        loaf.allow_crumb(&["warrgh"]);
        loaf.load().await.unwrap();
        assert!(loaf.crumb(WARRGH).is_some());
        assert!(loaf.crumb(WARRGH2).is_none());
    }

    async fn restrict_then_allow_then_restrict() {
        let log = Log::new();
        let loaf = Loaf::new(Jam::new("test").slice(
            TestSlice::new("test1").log(WARRGH, &log, "warrgh").log(WARRGH2, &log, "warrgh2"),
        ));
        loaf.allow_crumb(&["warrgh"]);
        loaf.disallow_crumb(&["warrgh"]);
        loaf.load().await.unwrap();
        assert!(loaf.crumb(WARRGH).is_none());
        assert!(loaf.crumb(WARRGH2).is_none());
    }

    async fn slice_allow_while_restricted() {
        let log = Log::new();
        let loaf = Loaf::new(Jam::new("test").slice(
            TestSlice::new("test1")
                .allow(&["warrgh"])
                .log(WARRGH, &log, "warrgh")
                .log(WARRGH2, &log, "warrgh2"),
        ));
        loaf.load().await.unwrap();
        assert!(loaf.crumb(WARRGH).is_some());
        assert!(loaf.crumb(WARRGH2).is_none());
    }

    async fn slice_ignore_affects_only_that_slice() {
        let log = Log::new();
        let (l1, l2, l3) = (log.clone(), log.clone(), log.clone());
        let loaf = Loaf::new(Jam::new("test").slice(
            TestSlice::new("test1")
                .allow(&["warrgh", "warrgh2"])
                .ignore(&["warrgh2"])
                .on(events::INITIALIZE, move |l, (), _| {
                    l1.push("initialize1");
                    async move { l.execute(WARRGH, (), ()).await }
                })
                .on(WARRGH, move |l, (), _| {
                    l2.push("warrgh");
                    async move { l.execute(WARRGH2, (), ()).await }
                })
                .on(WARRGH2, move |_l, (), _| {
                    l3.push("warrgh2");
                    async { Ok(()) }
                }),
        ));
        loaf.load().await.unwrap();
        loaf.initialize().await.unwrap();
        assert!(log.contains("initialize1"));
        assert!(log.contains("warrgh"));
        assert!(!log.contains("warrgh2"));
    }

    async fn slice_allow_affects_all_slices() {
        let log = Log::new();
        let (l1, l2) = (log.clone(), log.clone());
        let loaf = Loaf::new(
            Jam::new("test")
                .slice(TestSlice::new("test1").allow(&["warrgh", "warrgh2"]).on(
                    events::INITIALIZE,
                    move |l, (), _| {
                        l1.push("initialize1");
                        async move { l.execute(WARRGH, (), ()).await }
                    },
                ))
                .slice(
                    TestSlice::new("test2")
                        .on(WARRGH, move |l, (), _| {
                            l2.push("warrgh");
                            async move { l.execute(WARRGH2, (), ()).await }
                        })
                        .log(WARRGH2, &log, "warrgh2"),
                ),
        );
        loaf.load().await.unwrap();
        loaf.initialize().await.unwrap();
        assert!(log.contains("initialize1") && log.contains("warrgh") && log.contains("warrgh2"));
    }

    // ----- describe("Loaf - positive") -------------------------------------------

    async fn built_in_event_names() {
        assert_eq!(events::LOAD.name(), "loaf:load");
        assert_eq!(events::INITIALIZE.name(), "loaf:init");
        assert_eq!(events::READY.name(), "loaf:rdy");
        assert_eq!(events::SHUTDOWN.name(), "loaf:signal:-1");
        assert_eq!(events::UNCAUGHT_ERROR.name(), "loaf:error");
        assert_eq!(events::UNHANDLED_REJECTION.name(), "loaf:error:rejected-fly");
    }

    async fn starts_and_shuts_down_with_no_slices() {
        let loaf = Loaf::new(Jam::new("t"));
        let report = loaf.start().await.unwrap();
        assert!(report.loaded.is_empty() && report.failures.is_empty());
        loaf.shutdown().await.unwrap();
    }

    async fn get_returns_a_loaded_slice() {
        let loaf = Loaf::new(Jam::new("t").slice(Counter { value: 42, inits: AtomicUsize::new(0) }));
        loaf.load().await.unwrap();
        assert_eq!(loaf.get::<Counter>("my-slice").unwrap().value, 42);
        assert!(loaf.get::<Counter>("missing").is_none());
        assert!(loaf.get::<TestSlice>("my-slice").is_none(), "wrong type");
    }

    async fn load_receives_the_slice() {
        let seen = Arc::new(Mutex::new(None));
        let s = seen.clone();
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").on_slice(events::LOAD, move |slice, _l, (), _| {
            *s.lock().unwrap() = Some(slice);
            async { Ok(()) }
        })));
        loaf.load().await.unwrap();
        let got = seen.lock().unwrap().take().unwrap();
        assert!(Arc::ptr_eq(&got, &loaf.get::<TestSlice>("a").unwrap()));
    }

    async fn handlers_receive_their_slice() {
        let seen = Arc::new(Mutex::new(None));
        let s = seen.clone();
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").on_slice(events::INITIALIZE, move |slice, _l, (), _| {
            *s.lock().unwrap() = Some(slice);
            async { Ok(()) }
        })));
        loaf.start().await.unwrap();
        let got = seen.lock().unwrap().take().unwrap();
        assert!(Arc::ptr_eq(&got, &loaf.get::<TestSlice>("a").unwrap()));
    }

    async fn returned_value_is_passed_to_the_next_slice() {
        // lifecycle events carry `()`, so this uses a custom waterfall crumb
        let received = Arc::new(Mutex::new(Vec::new()));
        let r = received.clone();
        let loaf = Loaf::new(
            Jam::new("t")
                .crumbs(["build"])
                .slice(TestSlice::new("a").on(BUILD, |_l, _v, _| async { Ok("from-a".to_string()) }))
                .slice(TestSlice::new("b").dep("a").on(BUILD, move |_l, v: String, _| {
                    r.lock().unwrap().push(v.clone());
                    async move { Ok(v) }
                })),
        );
        loaf.start().await.unwrap();
        loaf.execute(BUILD, String::new(), ()).await.unwrap();
        assert_eq!(*received.lock().unwrap(), ["from-a"]);
    }

    async fn stateful_slice_types() {
        let loaf = Loaf::new(Jam::new("t").slice(Counter { value: 0, inits: AtomicUsize::new(0) }));
        loaf.start().await.unwrap();
        assert_eq!(loaf.get::<Counter>("my-slice").unwrap().inits.load(Ordering::SeqCst), 1);
    }

    async fn custom_crumbs_from_jam_are_chained() {
        let loaf = Loaf::new(
            Jam::new("t")
                .crumbs(["build"])
                .slice(TestSlice::new("a").on(BUILD, |_l, o: String, _| async move { Ok(format!("{o}-a")) }))
                .slice(TestSlice::new("b").dep("a").on(BUILD, |_l, o: String, _| async move { Ok(format!("{o}-b")) })),
        );
        loaf.load().await.unwrap();
        assert_eq!(loaf.execute(BUILD, "start".into(), ()).await.unwrap(), "start-a-b");
    }

    async fn allow_crumb_ignores_duplicates() {
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").on(CUSTOM, |_l, o: i32, _| async move { Ok(o + 1) })));
        loaf.allow_crumb(&["custom", "custom"]);
        loaf.load().await.unwrap();
        assert_eq!(loaf.crumb(CUSTOM).unwrap(), v(&["a"]));
        assert_eq!(loaf.execute(CUSTOM, 0, ()).await.unwrap(), 1);
    }

    async fn unrestrict_re_enables_a_crumb() {
        let loaf = Loaf::new(
            Jam::new("t").crumbs(["custom"]).slice(TestSlice::new("a").on(CUSTOM, |_l, o: i32, _| async move { Ok(o + 1) })),
        );
        loaf.restrict_crumb(&["custom"]);
        loaf.unrestrict_crumb(&["custom"]);
        loaf.load().await.unwrap();
        assert_eq!(loaf.crumb(CUSTOM).unwrap(), v(&["a"]));
    }

    async fn optional_dependencies_order_when_present() {
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("a").dep(Dependency::rules().optional_before(["b"])).log(events::INITIALIZE, &log, "a"))
                .slice(TestSlice::new("b").log(events::INITIALIZE, &log, "b")),
        );
        loaf.start().await.unwrap();
        assert_eq!(log.get(), v(&["b", "a"]));
    }

    async fn optional_dependencies_ignored_when_absent() {
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").dep(Dependency::rules().optional_before(["missing"]))));
        let report = loaf.start().await.unwrap();
        assert_eq!(report.loaded, v(&["a"]));
    }

    async fn shutdown_runs_in_dependency_order() {
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("a").dep("b").log(events::SHUTDOWN, &log, "a"))
                .slice(TestSlice::new("b").log(events::SHUTDOWN, &log, "b")),
        );
        loaf.start().await.unwrap();
        loaf.shutdown().await.unwrap();
        assert_eq!(log.get(), v(&["b", "a"]));
    }

    async fn sorted_slice_names_reflect_dependencies() {
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("a").dep("c"))
                .slice(TestSlice::new("b").dep("a"))
                .slice(TestSlice::new("c")),
        );
        loaf.load().await.unwrap();
        assert_eq!(loaf.sorted_slice_names(), v(&["c", "a", "b"]));
    }

    async fn one_of_is_satisfied_by_any_present_slice() {
        // TS orders "a" after "c"; here oneOf is a requirement only (Q3)
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("a").dep(Dependency::one_of(["b", "c"])).log(events::INITIALIZE, &log, "a"))
                .slice(TestSlice::new("c").log(events::INITIALIZE, &log, "c")),
        );
        let report = loaf.start().await.unwrap();
        assert!(report.failures.is_empty());
        assert_eq!(log.get(), v(&["a", "c"]));
    }

    async fn one_of_does_not_order() {
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("a").dep(Dependency::one_of(["b", "c"])).log(events::INITIALIZE, &log, "a"))
                .slice(TestSlice::new("b").log(events::INITIALIZE, &log, "b"))
                .slice(TestSlice::new("c").log(events::INITIALIZE, &log, "c")),
        );
        loaf.start().await.unwrap();
        assert_eq!(log.get(), v(&["a", "b", "c"]));
    }

    // ----- describe("Loaf - negative") -------------------------------------------

    async fn missing_required_dependency_fails_the_slice() {
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").dep("missing")).slice(TestSlice::new("b")));
        let report = loaf.load().await.unwrap();
        assert_eq!(report.loaded, v(&["b"]));
        assert_eq!(report.failure("a").unwrap().to_string(), "Missing required dependency - missing");
    }

    async fn missing_one_of_fails_the_slice() {
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").dep(Dependency::one_of(["b", "c"]))));
        let report = loaf.load().await.unwrap();
        assert_eq!(
            report.failure("a").unwrap().to_string(),
            "Missing at least one of the required dependencies - b, c"
        );
    }

    async fn circular_dependencies_are_a_cycle_error() {
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").dep("b")).slice(TestSlice::new("b").dep("a")));
        match loaf.load().await {
            Err(Error::Cycle(c)) => assert_eq!(c.unsorted, v(&["a", "b"])),
            other => panic!("expected a cycle, got {other:?}"),
        }
    }

    async fn self_dependency_is_a_cycle_error() {
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").dep("a")));
        assert!(matches!(loaf.load().await, Err(Error::Cycle(_))));
    }

    async fn event_scoped_cycle_is_a_cycle_error() {
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("a").dep(Dependency::on(events::INITIALIZE).required_before(["b"])).log(events::INITIALIZE, &Log::new(), "a"))
                .slice(TestSlice::new("b").dep(Dependency::on(events::INITIALIZE).required_before(["a"])).log(events::INITIALIZE, &Log::new(), "b")),
        );
        match loaf.load().await {
            Err(Error::Cycle(c)) => assert_eq!(c.event.as_deref(), Some("loaf:init")),
            other => panic!("expected a cycle, got {other:?}"),
        }
    }

    async fn failing_load_handler_fails_only_that_slice() {
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("a").on(events::LOAD, fail_with("load failed")))
                .slice(TestSlice::new("b").log(events::LOAD, &log, "b")),
        );
        let report = loaf.load().await.unwrap();
        assert!(report.failure("a").unwrap().to_string().contains("load failed"));
        assert_eq!(report.loaded, v(&["b"]));
        assert_eq!(log.get(), v(&["b"]));
    }

    async fn initialize_routes_to_uncaught_error_and_returns_it() {
        let seen = Arc::new(Mutex::new(None));
        let s = seen.clone();
        let loaf = Loaf::new(Jam::new("t").slice(
            TestSlice::new("a")
                .on(events::INITIALIZE, fail_with("init failed"))
                .on(events::UNCAUGHT_ERROR, move |_l, (), e: Arc<Error>| {
                    *s.lock().unwrap() = Some(e.to_string());
                    async { Ok(()) }
                }),
        ));
        loaf.load().await.unwrap();
        let e = loaf.initialize().await.unwrap_err();
        assert!(matches!(&e, Error::Handler { event: "loaf:init", slice, .. } if slice == "a"));
        assert_eq!(e.source_error().unwrap().to_string(), "init failed");
        assert_eq!(seen.lock().unwrap().as_deref(), Some(e.to_string().as_str()));
    }

    async fn initialize_stops_later_slices() {
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("a").on(events::INITIALIZE, fail_with("init failed")))
                .slice(TestSlice::new("b").dep("a").log(events::INITIALIZE, &log, "b")),
        );
        assert!(loaf.start().await.unwrap_err().to_string().contains("init failed"));
        assert!(log.get().is_empty());
    }

    async fn initialize_surfaces_the_uncaught_handlers_error() {
        let loaf = Loaf::new(Jam::new("t").slice(
            TestSlice::new("a")
                .on(events::INITIALIZE, fail_with("init failed"))
                .on(events::UNCAUGHT_ERROR, |_l, (), _e| async { Err(Error::msg("handler failed")) }),
        ));
        loaf.load().await.unwrap();
        let e = loaf.initialize().await.unwrap_err();
        assert_eq!(e.source_error().unwrap().to_string(), "handler failed");
    }

    async fn ready_routes_to_uncaught_error_and_returns_it() {
        let seen = Arc::new(Mutex::new(false));
        let s = seen.clone();
        let loaf = Loaf::new(Jam::new("t").slice(
            TestSlice::new("a")
                .on(events::READY, fail_with("ready failed"))
                .on(events::UNCAUGHT_ERROR, move |_l, (), e: Arc<Error>| {
                    *s.lock().unwrap() = e.to_string().contains("ready failed");
                    async { Ok(()) }
                }),
        ));
        let e = loaf.start().await.unwrap_err();
        assert_eq!(e.source_error().unwrap().to_string(), "ready failed");
        assert!(*seen.lock().unwrap());
    }

    async fn ready_fails_when_the_uncaught_handler_fails() {
        let loaf = Loaf::new(Jam::new("t").slice(
            TestSlice::new("a")
                .on(events::READY, fail_with("ready failed"))
                .on(events::UNCAUGHT_ERROR, |_l, (), _e| async { Err(Error::msg("handler failed")) }),
        ));
        let e = loaf.start().await.unwrap_err();
        assert_eq!(e.source_error().unwrap().to_string(), "handler failed");
    }

    async fn shutdown_fails_when_a_handler_fails() {
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").on(events::SHUTDOWN, fail_with("shutdown failed"))));
        loaf.start().await.unwrap();
        assert!(loaf.shutdown().await.unwrap_err().to_string().contains("shutdown failed"));
    }

    async fn crumbs_not_allowed_are_not_registered() {
        let called = Arc::new(Mutex::new(false));
        let c = called.clone();
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").on(CUSTOM_S, move |_l, o: String, _| {
            *c.lock().unwrap() = true;
            async move { Ok(o) }
        })));
        loaf.load().await.unwrap();
        assert!(loaf.crumb(CUSTOM_S).is_none());
        assert_eq!(loaf.execute(CUSTOM_S, "start".into(), ()).await.unwrap(), "start");
        assert!(!*called.lock().unwrap());
    }

    async fn ignored_crumbs_never_run_for_that_slice() {
        let log = Log::new();
        let loaf = Loaf::new(Jam::new("t").slice(
            TestSlice::new("a").ignore(&["loaf:init"]).log(events::INITIALIZE, &log, "a"),
        ));
        loaf.start().await.unwrap();
        assert!(log.get().is_empty());
        assert_eq!(loaf.crumb(events::INITIALIZE).unwrap(), Vec::<String>::new());
    }

    async fn disallow_crumb_can_remove_a_lifecycle_event() {
        let log = Log::new();
        let loaf = Loaf::new(Jam::new("t").slice(TestSlice::new("a").log(events::READY, &log, "ready")));
        loaf.disallow_crumb(&[events::READY.name()]);
        loaf.start().await.unwrap();
        assert!(log.get().is_empty());
    }

    async fn restrict_crumb_prevents_registration() {
        let called = Arc::new(Mutex::new(false));
        let c = called.clone();
        let loaf = Loaf::new(Jam::new("t").crumbs(["custom"]).slice(TestSlice::new("a").on(CUSTOM_S, move |_l, o: String, _| {
            *c.lock().unwrap() = true;
            async move { Ok(o) }
        })));
        loaf.restrict_crumb(&["custom"]);
        loaf.load().await.unwrap();
        assert!(loaf.crumb(CUSTOM_S).is_none());
        loaf.execute(CUSTOM_S, "start".into(), ()).await.unwrap();
        assert!(!*called.lock().unwrap());
    }

    // ----- plan §5 failure policy ------------------------------------------------

    async fn duplicate_slice_name_fails_the_second() {
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("a").log(events::INITIALIZE, &log, "first"))
                .slice(TestSlice::new("a").log(events::INITIALIZE, &log, "second"))
                .slice(TestSlice::new("b")),
        );
        let report = loaf.start().await.unwrap();
        assert_eq!(report.loaded, v(&["a", "b"]));
        assert!(matches!(report.failure("a"), Some(Error::DuplicateSlice(n)) if n == "a"));
        assert_eq!(log.get(), v(&["first"]));
    }

    async fn conflicting_event_types_fail_the_later_slice() {
        let loaf = Loaf::new(
            Jam::new("t")
                .crumbs(["custom"])
                .slice(TestSlice::new("a").on(CUSTOM, |_l, o: i32, _| async move { Ok(o) }))
                .slice(TestSlice::new("b").on(CUSTOM_S, |_l, o: String, _| async move { Ok(o) })),
        );
        let report = loaf.load().await.unwrap();
        assert_eq!(report.loaded, v(&["a"]));
        assert!(matches!(report.failure("b"), Some(Error::EventTypeMismatch { event: "custom", .. })));
        // executing with the wrong type is an error, not a panic
        assert!(matches!(
            loaf.execute(CUSTOM_S, "x".into(), ()).await,
            Err(Error::EventTypeMismatch { .. })
        ));
    }

    async fn missing_dependencies_cascade() {
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("c").dep("b"))
                .slice(TestSlice::new("b").dep("a"))
                .slice(TestSlice::new("a").dep("missing"))
                .slice(TestSlice::new("d")),
        );
        let report = loaf.start().await.unwrap();
        assert_eq!(report.loaded, v(&["d"]));
        let failed: Vec<_> = report.failures.iter().map(|f| f.slice.as_str()).collect();
        assert_eq!(failed, ["a", "b", "c"]);
        assert_eq!(report.failure("c").unwrap().to_string(), "Missing required dependency - b");
    }

    async fn event_scoped_requirement_missing_fails_the_slice() {
        let loaf = Loaf::new(Jam::new("t").slice(
            TestSlice::new("a").dep(Dependency::on(events::READY).required_after(["gone"])),
        ));
        let report = loaf.load().await.unwrap();
        assert_eq!(report.failure("a").unwrap().to_string(), "Missing required dependency - gone");
    }

    async fn panicking_register_fails_only_that_slice() {
        let loaf = Loaf::new(Jam::new("t").slice(Panics).slice(TestSlice::new("ok")));
        let report = loaf.load().await.unwrap();
        assert_eq!(report.loaded, v(&["ok"]));
        assert!(matches!(report.failure("panics"), Some(Error::HandlerPanicked { message, .. }) if message == "register exploded"));
    }

    async fn duplicate_handler_in_one_slice_fails_it() {
        let loaf = Loaf::new(Jam::new("t").slice(
            TestSlice::new("a").log(events::READY, &Log::new(), "x").log(events::READY, &Log::new(), "y"),
        ));
        let report = loaf.load().await.unwrap();
        assert!(matches!(report.failure("a"), Some(Error::DuplicateHandler { .. })));
    }

    async fn load_twice_is_an_error() {
        let loaf = Loaf::new(Jam::new("t"));
        loaf.load().await.unwrap();
        assert!(matches!(loaf.load().await, Err(Error::AlreadyLoaded)));
    }
}
