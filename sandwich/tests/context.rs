//! App-provided context (`Jam::context` / `Loaf::context`) and cross-slice
//! access (`Loaf::get` / `get_named`).

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{load, v, Log, TestSlice};
use sandwich::{events, Ctx, Dependency, Error, Jam, LoadError, Registrar, Slice};

#[derive(Debug, PartialEq)]
struct Config {
    greeting: &'static str,
}

struct Port(u16);

/// A slice with state other slices reach directly.
struct Counter {
    hits: AtomicUsize,
}

impl Counter {
    fn new() -> Self {
        Counter {
            hits: AtomicUsize::new(0),
        }
    }
    fn hit(&self) -> usize {
        self.hits.fetch_add(1, Ordering::SeqCst) + 1
    }
}

impl Slice for Counter {
    fn name(&self) -> &str {
        "counter"
    }
    fn register(self: Arc<Self>, _r: &mut Registrar<Self>) {}
}

/// A second instance type for `get` vs `get_named`.
struct Named(&'static str);
impl Slice for Named {
    fn name(&self) -> &str {
        self.0
    }
    fn register(self: Arc<Self>, _r: &mut Registrar<Self>) {}
}

dual! {
    async fn context_is_readable_from_load_handlers_and_the_app() {
        let seen = Log::new();
        let s = seen.clone();
        let (loaf, _) = load(
            Jam::new("t")
                .context(Config { greeting: "hi" })
                .slice(TestSlice::new("a").on_signal(events::LOAD, move |cx| {
                    let greeting = cx.loaf.context::<Config>().map(|c| c.greeting);
                    s.push(greeting.unwrap_or("none"));
                    async { Ok(()) }
                })),
        )
        .await;
        assert_eq!(seen.get(), v(&["hi"]));
        assert_eq!(*loaf.context::<Config>().unwrap(), Config { greeting: "hi" });
    }

    async fn context_is_readable_from_lifecycle_handlers() {
        let seen = Log::new();
        let s = seen.clone();
        let (loaf, _) = load(
            Jam::new("t")
                .context(Port(8080))
                .slice(TestSlice::new("a").on_signal(events::INITIALIZE, move |cx| {
                    let s = s.clone();
                    async move {
                        let port = cx.loaf.try_context::<Port>()?;
                        s.push(&port.0.to_string());
                        Ok(())
                    }
                })),
        )
        .await;
        loaf.start().await.unwrap();
        assert_eq!(seen.get(), v(&["8080"]));
    }

    async fn missing_context_is_none_or_an_error() {
        let (loaf, _) = load(Jam::new("t")).await;
        assert!(loaf.context::<Config>().is_none());
        match loaf.try_context::<Config>() {
            Err(Error::ContextMissing(ty)) => assert!(ty.ends_with("Config"), "{ty}"),
            other => panic!("expected ContextMissing, got {:?}", other.map(|_| ())),
        }
    }

    async fn missing_context_fails_initialize_through_question_mark() {
        let uncaught = Arc::new(Mutex::new(Vec::new()));
        let u = uncaught.clone();
        let (loaf, _) = load(
            Jam::new("t").slice(
                TestSlice::new("a")
                    .on_signal(events::INITIALIZE, |cx| async move {
                        cx.loaf.try_context::<Config>()?;
                        Ok(())
                    })
                    .on_signal(events::UNCAUGHT_ERROR, move |cx: Ctx<Error>| {
                        u.lock().unwrap().push(cx.args.to_string());
                        async { Ok(()) }
                    }),
            ),
        )
        .await;
        let e = loaf.start().await.unwrap_err();
        assert!(matches!(e, Error::ContextMissing(_)));
        assert_eq!(uncaught.lock().unwrap().len(), 1);
    }

    async fn one_value_per_type_and_types_coexist() {
        let (loaf, _) = load(
            Jam::new("t")
                .context(Config { greeting: "first" })
                .context(Port(1))
                .context(Config { greeting: "second" }),
        )
        .await;
        assert_eq!(loaf.context::<Config>().unwrap().greeting, "second");
        assert_eq!(loaf.context::<Port>().unwrap().0, 1);
    }

    async fn context_arc_is_shared_with_the_app() {
        let shared = Arc::new(Mutex::new(Vec::<String>::new()));
        let (loaf, _) = load(
            Jam::new("t")
                .context_arc(shared.clone())
                .slice(TestSlice::new("a").on_signal(events::READY, |cx| async move {
                    let log = cx.loaf.try_context::<Mutex<Vec<String>>>()?;
                    log.lock().unwrap().push("from a slice".into());
                    Ok(())
                })),
        )
        .await;
        loaf.start().await.unwrap();
        assert!(Arc::ptr_eq(&shared, &loaf.context::<Mutex<Vec<String>>>().unwrap()));
        assert_eq!(*shared.lock().unwrap(), ["from a slice"]);
    }

    async fn slices_call_each_other_directly() {
        let (loaf, _) = load(
            Jam::new("t")
                .slice(TestSlice::new("user").dep(Dependency::slice::<Counter>()).on_signal(
                    events::READY,
                    |cx| async move {
                        let counter = cx.loaf.get::<Counter>().ok_or(Error::missing("counter"))?;
                        counter.hit();
                        counter.hit();
                        Ok(())
                    },
                ))
                .slice(Counter::new()),
        )
        .await;
        loaf.start().await.unwrap();
        // the app sees the same instance the slice used
        assert_eq!(loaf.get::<Counter>().unwrap().hit(), 3);
    }

    async fn load_handlers_see_every_surviving_slice() {
        // `a` runs its LOAD before `counter` (input order), and can still see it
        let seen = Log::new();
        let s = seen.clone();
        let (_loaf, _) = load(
            Jam::new("t")
                .slice(TestSlice::new("a").on_signal(events::LOAD, move |cx| {
                    s.push(if cx.loaf.get::<Counter>().is_some() { "found" } else { "missing" });
                    async { Ok(()) }
                }))
                .slice(Counter::new()),
        )
        .await;
        assert_eq!(seen.get(), v(&["found"]));
    }

    async fn failed_slices_are_not_reachable() {
        let (loaf, report) = load(
            Jam::new("t")
                .slice(TestSlice::new("broken").dep("missing"))
                .slice(Counter::new()),
        )
        .await;
        assert!(matches!(report.failure("broken"), Some(LoadError::MissingDependency { .. })));
        assert!(loaf.get_named::<TestSlice>("broken").is_none());
        assert!(loaf.get::<TestSlice>().is_none());
        assert!(loaf.get::<Counter>().is_some());
    }

    async fn get_returns_the_first_instance_and_get_named_picks_one() {
        let (loaf, _) = load(Jam::new("t").slice(Named("one")).slice(Named("two"))).await;
        assert_eq!(loaf.get::<Named>().unwrap().0, "one");
        assert_eq!(loaf.get_named::<Named>("two").unwrap().0, "two");
    }
}
