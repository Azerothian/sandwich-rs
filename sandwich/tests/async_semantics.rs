//! Async-specific behaviour (plan Phase 1 and §4.4).

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{v, Log, TestSlice};
use sandwich::{events, Error, Event, Jam, Loaf, MAX_DEPTH};
use tokio::sync::Notify;

const PING: Event<u32> = Event::new("test:ping");
const OUTER: Event<String> = Event::new("test:outer");
const INNER: Event<String> = Event::new("test:inner");
const RECURSE: Event<u32> = Event::new("test:recurse");
const BOOM: Event<()> = Event::new("test:boom");

dual! {
    async fn all_runs_handlers_concurrently() {
        // each handler waits for the other: only completes if both run at once
        let a = Arc::new(Notify::new());
        let b = Arc::new(Notify::new());
        let (a1, b1, a2, b2) = (a.clone(), b.clone(), a, b);
        let loaf = Loaf::new(
            Jam::new("t")
                .crumbs(["test:ping"])
                .slice(TestSlice::new("a").on(PING, move |_l, n: u32, _| {
                    let (a, b) = (a1.clone(), b1.clone());
                    async move {
                        b.notify_one();
                        a.notified().await;
                        Ok(n + 1)
                    }
                }))
                .slice(TestSlice::new("b").on(PING, move |_l, n: u32, _| {
                    let (a, b) = (a2.clone(), b2.clone());
                    async move {
                        a.notify_one();
                        b.notified().await;
                        Ok(n + 2)
                    }
                })),
        );
        loaf.load().await.unwrap();
        let r = tokio::time::timeout(Duration::from_secs(5), loaf.all(PING, 10, ()))
            .await
            .expect("all() must run handlers concurrently")
            .unwrap();
        assert_eq!(r, [11, 12], "results come back in chain order");
    }

    async fn all_returns_first_error_in_chain_order_after_all_finish() {
        let finished = Arc::new(AtomicUsize::new(0));
        let f = finished.clone();
        let loaf = Loaf::new(
            Jam::new("t")
                .crumbs(["test:ping"])
                .slice(TestSlice::new("slow-fail").on(PING, |_l, _n: u32, _| async {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Err(Error::msg("first"))
                }))
                .slice(TestSlice::new("fast-fail").on(PING, |_l, _n: u32, _| async { Err(Error::msg("second")) }))
                .slice(TestSlice::new("ok").on(PING, move |_l, n: u32, _| {
                    let f = f.clone();
                    async move {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        f.fetch_add(1, Ordering::SeqCst);
                        Ok(n)
                    }
                })),
        );
        loaf.load().await.unwrap();
        let e = loaf.all(PING, 0, ()).await.unwrap_err();
        assert!(matches!(&e, Error::Handler { slice, .. } if slice == "slow-fail"));
        assert_eq!(finished.load(Ordering::SeqCst), 1);
    }

    async fn execute_is_strictly_sequential() {
        let log = Log::new();
        let running = Arc::new(AtomicUsize::new(0));
        let mut jam = Jam::new("t").crumbs(["test:ping"]);
        for (name, delay) in [("a", 30u64), ("b", 0), ("c", 10)] {
            let (log, running) = (log.clone(), running.clone());
            jam = jam.slice(TestSlice::new(name).on(PING, move |_l, n: u32, _| {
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
        let loaf = Loaf::new(jam);
        loaf.load().await.unwrap();
        assert_eq!(loaf.execute(PING, 0, ()).await.unwrap(), 3);
        assert_eq!(log.get(), v(&["a-start", "a-end", "b-start", "b-end", "c-start", "c-end"]));
    }

    async fn re_entrant_execute() {
        let loaf = Loaf::new(
            Jam::new("t")
                .crumbs(["test:outer", "test:inner"])
                .slice(TestSlice::new("outer").on(OUTER, |l, s: String, _| async move {
                    let inner = l.execute(INNER, format!("{s}>outer"), ()).await?;
                    Ok(format!("{inner}>back"))
                }))
                .slice(TestSlice::new("inner").on(INNER, |_l, s: String, _| async move { Ok(format!("{s}>inner")) })),
        );
        loaf.load().await.unwrap();
        assert_eq!(loaf.execute(OUTER, "start".into(), ()).await.unwrap(), "start>outer>inner>back");
    }

    async fn recursion_limit() {
        let loaf = Loaf::new(Jam::new("t").crumbs(["test:recurse"]).slice(
            TestSlice::new("r").on(RECURSE, |l, n: u32, _| async move { l.execute(RECURSE, n + 1, ()).await }),
        ));
        loaf.load().await.unwrap();
        match loaf.execute(RECURSE, 0, ()).await {
            Err(Error::RecursionLimit { event, depth }) => {
                assert_eq!(event, "test:recurse");
                assert_eq!(depth, MAX_DEPTH);
            }
            other => panic!("expected RecursionLimit, got {other:?}"),
        }
        // the limit is per call tree, not global: a fresh call still works
        let ok = Loaf::new(Jam::new("t2").crumbs(["test:recurse"]).slice(
            TestSlice::new("r").on(RECURSE, |l, n: u32, _| async move {
                if n < 10 { l.execute(RECURSE, n + 1, ()).await } else { Ok(n) }
            }),
        ));
        ok.load().await.unwrap();
        assert_eq!(ok.execute(RECURSE, 0, ()).await.unwrap(), 10);
    }

    async fn panic_routes_to_unhandled_rejection() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let loaf = Loaf::new(
            Jam::new("t")
                .crumbs(["test:boom"])
                .slice(TestSlice::new("bad").on(BOOM, |_l, (), _| async {
                    tokio::task::yield_now().await;
                    panic!("kaboom");
                }))
                .slice(TestSlice::new("watcher").on(events::UNHANDLED_REJECTION, move |_l, (), e: Arc<Error>| {
                    s.lock().unwrap().push(e.to_string());
                    async { Ok(()) }
                })),
        );
        loaf.load().await.unwrap();
        let e = loaf.execute(BOOM, (), ()).await.unwrap_err();
        assert!(matches!(&e, Error::HandlerPanicked { event: "test:boom", slice, message } if slice == "bad" && message == "kaboom"));
        assert_eq!(*seen.lock().unwrap(), [e.to_string()]);

        // the same through all()
        let e = loaf.all(BOOM, (), ()).await.unwrap_err();
        assert!(matches!(e, Error::HandlerPanicked { .. }));
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    async fn panic_in_initialize_runs_both_error_events() {
        let log = Log::new();
        let loaf = Loaf::new(
            Jam::new("t")
                .slice(TestSlice::new("bad").on(events::INITIALIZE, |_l, (), _| async { panic!("init panic") }))
                .slice(TestSlice::new("watcher")
                    .log(events::UNHANDLED_REJECTION, &log, "rejection")
                    .log(events::UNCAUGHT_ERROR, &log, "uncaught")),
        );
        assert!(matches!(loaf.start().await, Err(Error::HandlerPanicked { .. })));
        assert_eq!(log.get(), v(&["rejection", "uncaught"]));
    }

    async fn event_type_mismatch_on_execute() {
        const AS_STRING: Event<String> = Event::new("test:ping");
        let loaf = Loaf::new(Jam::new("t").crumbs(["test:ping"]).slice(
            TestSlice::new("a").on(PING, |_l, n: u32, _| async move { Ok(n) }),
        ));
        loaf.load().await.unwrap();
        match loaf.execute(AS_STRING, "x".into(), ()).await {
            Err(Error::EventTypeMismatch { event, .. }) => assert_eq!(event, "test:ping"),
            other => panic!("expected EventTypeMismatch, got {other:?}"),
        }
    }

    async fn handlers_can_modify_chains_while_running() {
        // no lock is held across .await: a handler may push/lock its own event
        let loaf = Loaf::new(Jam::new("t").crumbs(["test:ping"]).slice(
            TestSlice::new("a").on(PING, |l, n: u32, _| async move {
                l.push(PING, "late", |_l, n: u32, _| async move { Ok(n + 100) })?;
                l.lock(PING);
                l.clear(PING);
                l.unlock(PING);
                Ok(n + 1)
            }),
        ));
        loaf.load().await.unwrap();
        // the running call used its snapshot; the pushed handler runs next time
        assert_eq!(loaf.execute(PING, 0, ()).await.unwrap(), 1);
        assert_eq!(loaf.handler_count(PING), 2);
        assert_eq!(loaf.execute(PING, 0, ()).await.unwrap(), 101);
    }

    async fn many_concurrent_executes_on_one_loaf() {
        let loaf = Loaf::new(Jam::new("t").crumbs(["test:ping"]).slice(
            TestSlice::new("a").on(PING, |_l, n: u32, _| async move {
                tokio::task::yield_now().await;
                Ok(n * 2)
            }),
        ));
        loaf.load().await.unwrap();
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

#[test]
fn all_without_a_runtime_is_an_error() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let loaf = Loaf::new(Jam::new("t"));
    let mut fut = Box::pin(loaf.all(PING, 0, ()));
    let mut cx = Context::from_waker(Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(Err(Error::NoRuntime)) => {}
        other => panic!("expected NoRuntime, got {other:?}"),
    }
}
