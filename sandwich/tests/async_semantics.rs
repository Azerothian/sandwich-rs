//! Async-specific behaviour (plan Phase 1 and §4.4).

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{load, v, Log, TestSlice};
use sandwich::{events, Ctx, Error, Event, Jam, Signal, MAX_DEPTH};
use tokio::sync::Notify;

const PING: Event<u32> = Event::new("test:ping");
const OUTER: Event<String> = Event::new("test:outer");
const INNER: Event<String> = Event::new("test:inner");
const RECURSE: Event<u32> = Event::new("test:recurse");
const BOOM: Signal = Signal::new("test:boom");
const SPIN: Signal = Signal::new("test:spin");

dual! {
    async fn all_runs_handlers_concurrently() {
        // each handler waits for the other: only completes if both run at once
        let a = Arc::new(Notify::new());
        let b = Arc::new(Notify::new());
        let (a1, b1, a2, b2) = (a.clone(), b.clone(), a, b);
        let (loaf, _) = load(
            Jam::new("t")
                .allow(PING)
                .slice(TestSlice::new("a").on(PING, move |_cx, n: u32| {
                    let (a, b) = (a1.clone(), b1.clone());
                    async move {
                        b.notify_one();
                        a.notified().await;
                        Ok(n + 1)
                    }
                }))
                .slice(TestSlice::new("b").on(PING, move |_cx, n: u32| {
                    let (a, b) = (a2.clone(), b2.clone());
                    async move {
                        a.notify_one();
                        b.notified().await;
                        Ok(n + 2)
                    }
                })),
        )
        .await;
        let r = tokio::time::timeout(Duration::from_secs(5), loaf.all(PING, 10, ()))
            .await
            .expect("all() must run handlers concurrently")
            .unwrap();
        assert_eq!(r, [11, 12], "results come back in chain order");
    }

    async fn all_returns_first_error_in_chain_order_after_all_finish() {
        let finished = Arc::new(AtomicUsize::new(0));
        let f = finished.clone();
        let (loaf, _) = load(
            Jam::new("t")
                .allow(PING)
                .slice(TestSlice::new("slow-fail").on(PING, |_cx, _n: u32| async {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Err(Error::msg("first"))
                }))
                .slice(TestSlice::new("fast-fail").on(PING, |_cx, _n: u32| async { Err(Error::msg("second")) }))
                .slice(TestSlice::new("ok").on(PING, move |_cx, n: u32| {
                    let f = f.clone();
                    async move {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        f.fetch_add(1, Ordering::SeqCst);
                        Ok(n)
                    }
                })),
        )
        .await;
        let e = loaf.all(PING, 0, ()).await.unwrap_err();
        assert!(matches!(&e, Error::Handler { slice, .. } if slice == "slow-fail"));
        assert_eq!(finished.load(Ordering::SeqCst), 1);
    }

    async fn execute_is_strictly_sequential() {
        let log = Log::new();
        let running = Arc::new(AtomicUsize::new(0));
        let mut jam = Jam::new("t").allow(PING);
        for (name, delay) in [("a", 30u64), ("b", 0), ("c", 10)] {
            let (log, running) = (log.clone(), running.clone());
            jam = jam.slice(TestSlice::new(name).on(PING, move |_cx, n: u32| {
                let (log, running) = (log.clone(), running.clone());
                async move {
                    assert_eq!(running.fetch_add(1, Ordering::SeqCst), 0, "overlapping handlers");
                    log.push(&format!("{name}-start"));
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    log.push(&format!("{name}-end"));
                    running.fetch_sub(1, Ordering::SeqCst);
                    Ok(n + 1)
                }
            }));
        }
        let (loaf, _) = load(jam).await;
        assert_eq!(loaf.execute(PING, 0, ()).await.unwrap(), 3);
        assert_eq!(log.get(), v(&["a-start", "a-end", "b-start", "b-end", "c-start", "c-end"]));
    }

    async fn re_entrant_execute() {
        let (loaf, _) = load(
            Jam::new("t")
                .allow(OUTER).allow(INNER)
                .slice(TestSlice::new("outer").on(OUTER, |cx, s: String| async move {
                    let inner = cx.loaf.execute(INNER, format!("{s}>outer"), ()).await?;
                    Ok(format!("{inner}>back"))
                }))
                .slice(TestSlice::new("inner").on(INNER, |_cx, s: String| async move { Ok(format!("{s}>inner")) })),
        )
        .await;
        assert_eq!(loaf.execute(OUTER, "start".into(), ()).await.unwrap(), "start>outer>inner>back");
    }

    async fn recursion_limit() {
        let (loaf, _) = load(Jam::new("t").allow(RECURSE).slice(
            TestSlice::new("r").on(RECURSE, |cx, n: u32| async move { cx.loaf.execute(RECURSE, n + 1, ()).await }),
        )).await;
        match loaf.execute(RECURSE, 0, ()).await {
            Err(Error::RecursionLimit { event, depth }) => {
                assert_eq!(event, "test:recurse");
                assert_eq!(depth, MAX_DEPTH);
            }
            other => panic!("expected RecursionLimit, got {other:?}"),
        }
        // the limit is per call tree, not global: a fresh call still works
        let (ok, _) = load(Jam::new("t2").allow(RECURSE).slice(
            TestSlice::new("r").on(RECURSE, |cx, n: u32| async move {
                if n < 10 { cx.loaf.execute(RECURSE, n + 1, ()).await } else { Ok(n) }
            }),
        )).await;
        assert_eq!(ok.execute(RECURSE, 0, ()).await.unwrap(), 10);
    }

    async fn recursion_limit_survives_spawned_tasks() {
        // the depth travels with the Loaf handle, so moving it into a new
        // task does not reset the count
        let (loaf, _) = load(Jam::new("t").allow(RECURSE).slice(
            TestSlice::new("r").on(RECURSE, |cx, n: u32| async move {
                tokio::spawn(async move { cx.loaf.execute(RECURSE, n + 1, ()).await })
                    .await
                    .expect("task")
            }),
        ))
        .await;
        assert!(matches!(
            loaf.execute(RECURSE, 0, ()).await,
            Err(Error::RecursionLimit { depth: MAX_DEPTH, .. })
        ));
    }

    async fn panic_routes_to_unhandled_rejection() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let (loaf, _) = load(
            Jam::new("t")
                .allow(BOOM)
                .slice(TestSlice::new("bad").on_signal(BOOM, |_cx| async {
                    tokio::task::yield_now().await;
                    panic!("kaboom");
                }))
                .slice(TestSlice::new("watcher").on_signal(events::UNHANDLED_REJECTION, move |cx: Ctx<Error>| {
                    s.lock().unwrap().push(cx.args.to_string());
                    async { Ok(()) }
                })),
        )
        .await;
        let e = loaf.emit(BOOM, ()).await.unwrap_err();
        assert!(matches!(&e, Error::HandlerPanicked { event: "test:boom", slice, message } if slice == "bad" && message == "kaboom"));
        assert_eq!(*seen.lock().unwrap(), [e.to_string()]);

        // the same through emit_all()
        let e = loaf.emit_all(BOOM, ()).await.unwrap_err();
        assert!(matches!(e, Error::HandlerPanicked { .. }));
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    async fn panic_in_initialize_runs_both_error_events() {
        let log = Log::new();
        let (loaf, _) = load(
            Jam::new("t")
                .slice(TestSlice::new("bad").on_signal(events::INITIALIZE, |_cx| async { panic!("init panic") }))
                .slice(TestSlice::new("watcher")
                    .log(events::UNHANDLED_REJECTION, &log, "rejection")
                    .log(events::UNCAUGHT_ERROR, &log, "uncaught")),
        )
        .await;
        assert!(matches!(loaf.start().await, Err(Error::HandlerPanicked { .. })));
        assert_eq!(log.get(), v(&["rejection", "uncaught"]));
    }

    async fn event_type_mismatch_on_execute() {
        const AS_STRING: Event<String> = Event::new("test:ping");
        let (loaf, _) = load(Jam::new("t").allow(PING).slice(
            TestSlice::new("a").on(PING, |_cx, n: u32| async move { Ok(n) }),
        )).await;
        match loaf.execute(AS_STRING, "x".into(), ()).await {
            Err(Error::EventTypeMismatch { event, .. }) => assert_eq!(event, "test:ping"),
            other => panic!("expected EventTypeMismatch, got {other:?}"),
        }
    }

    async fn handlers_can_modify_chains_while_running() {
        // no lock is held across .await: a handler may push/lock its own event
        let (loaf, _) = load(Jam::new("t").allow(PING).slice(
            TestSlice::new("a").on(PING, |cx, n: u32| async move {
                let l = &cx.loaf;
                l.push(PING, "late", |_cx, n: u32| async move { Ok(n + 100) })?;
                l.lock(PING);
                l.clear(PING);
                l.unlock(PING);
                Ok(n + 1)
            }),
        )).await;
        // the running call used its snapshot; the pushed handler runs next time
        assert_eq!(loaf.execute(PING, 0, ()).await.unwrap(), 1);
        assert_eq!(loaf.handler_count(PING), 2);
        assert_eq!(loaf.execute(PING, 0, ()).await.unwrap(), 101);
    }

    async fn many_concurrent_executes_on_one_loaf() {
        let (loaf, _) = load(Jam::new("t").allow(PING).slice(
            TestSlice::new("a").on(PING, |_cx, n: u32| async move {
                tokio::task::yield_now().await;
                Ok(n * 2)
            }),
        )).await;
        let mut set = tokio::task::JoinSet::new();
        for i in 0..200u32 {
            let l = loaf.clone();
            set.spawn(async move { (i, l.execute(PING, i, ()).await.unwrap()) });
        }
        let mut n = 0;
        while let Some(r) = set.join_next().await {
            let (i, out) = r.unwrap();
            assert_eq!(out, i * 2);
            n += 1;
        }
        assert_eq!(n, 200);
    }
}

/// Poll a future to completion with a no-op waker: no tokio runtime at all.
fn block_on<F: std::future::Future>(f: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut f = Box::pin(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

#[test]
fn outside_a_tokio_runtime_calls_fail_without_panicking() {
    let jam = || {
        Jam::new("t")
            .allow(PING)
            .slice(TestSlice::new("a").on(PING, |_cx, n: u32| async move { Ok(n + 1) }))
    };
    // load() checks first
    assert!(matches!(
        block_on(jam().load()),
        Err(sandwich::LoadError::NoRuntime)
    ));

    // a Loaf taken out of its runtime: every call returns NoRuntime
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let (loaf, _) = rt.block_on(jam().load()).unwrap();
    drop(rt);
    assert!(matches!(
        block_on(loaf.execute(PING, 1, ())),
        Err(Error::NoRuntime)
    ));
    assert!(matches!(
        block_on(loaf.all(PING, 1, ())),
        Err(Error::NoRuntime)
    ));
    assert!(
        matches!(block_on(loaf.emit_all(SPIN, ())), Ok(())),
        "no handlers, nothing to spawn"
    );
    assert_eq!(
        Error::NoRuntime.to_string(),
        "sandwich must be called from inside a tokio runtime (handlers run as tokio tasks)"
    );
}

/// Each handler blocks its thread until the other has started too, so this
/// only finishes if they run on two threads at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_runs_handlers_in_parallel_on_a_multi_thread_runtime() {
    let started = Arc::new(AtomicUsize::new(0));
    let handler = |started: Arc<AtomicUsize>| {
        move |_cx, n: u32| {
            let started = started.clone();
            async move {
                started.fetch_add(1, Ordering::SeqCst);
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                // a blocking wait: the other handler can only run on another thread
                while started.load(Ordering::SeqCst) < 2 {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "handlers ran one at a time"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(n + 1)
            }
        }
    };
    let (loaf, _) = load(
        Jam::new("t")
            .allow(PING)
            .slice(TestSlice::new("a").on(PING, handler(started.clone())))
            .slice(TestSlice::new("b").on(PING, handler(started.clone()))),
    )
    .await;
    assert_eq!(loaf.all(PING, 1, ()).await.unwrap(), [2, 2]);
}

dual! {
    async fn dropping_a_call_aborts_the_handlers_it_spawned() {
        let finished = Arc::new(AtomicUsize::new(0));
        let f = finished.clone();
        let (loaf, _) = load(
            Jam::new("t").allow(PING).slice(TestSlice::new("slow").on(PING, move |_cx, n: u32| {
                let f = f.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    f.fetch_add(1, Ordering::SeqCst);
                    Ok(n)
                }
            })),
        )
        .await;
        // give up on both calls long before the handlers finish
        let r = tokio::time::timeout(Duration::from_millis(20), loaf.all(PING, 1, ())).await;
        assert!(r.is_err());
        let r = tokio::time::timeout(Duration::from_millis(20), loaf.execute(PING, 1, ())).await;
        assert!(r.is_err());
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(finished.load(Ordering::SeqCst), 0, "the spawned handlers were aborted");
    }

    async fn a_panic_while_building_the_handler_future_is_caught() {
        let (loaf, _) = load(
            Jam::new("t")
                .allow(PING)
                .slice(TestSlice::new("eager").on(PING, |_cx, _n: u32| -> std::future::Ready<Result<u32, Error>> {
                    panic!("before the future")
                })),
        )
        .await;
        let e = loaf.execute(PING, 1, ()).await.unwrap_err();
        assert!(
            matches!(&e, Error::HandlerPanicked { slice, message, .. } if slice == "eager" && message == "before the future"),
            "{e}"
        );
    }
}
