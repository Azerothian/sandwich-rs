//! Stability: auto traits, cancellation, concurrent chain changes, large and
//! deep chains, error attribution and repeated lifecycles.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{empty, load, v, Log, TestSlice};
use sandwich::{
    events, Ctx, Error, Event, Jam, LoadError, LoadReport, Loaf, ResultExt, Signal, MAX_DEPTH,
};

const NUM: Event<u64> = Event::new("stab:num");
const WORDS: Event<String> = Event::new("stab:words");
const OUTER: Event<String> = Event::new("stab:outer");
const INNER: Event<String> = Event::new("stab:inner");
const PING: Signal = Signal::new("stab:ping");
const RECURSE: Event<usize> = Event::new("stab:recurse");

/// Counts drops, to see that cancelled handler futures are cleaned up.
struct DropGuard(Arc<AtomicUsize>);
impl Drop for DropGuard {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// Wait (up to a second) until `n` handlers have been dropped. Aborting a
/// spawned task is asynchronous: the runtime drops it the next time it gets
/// to it, not inside the caller's `drop`.
async fn dropped_within(dropped: &AtomicUsize, n: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while dropped.load(Ordering::SeqCst) < n {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} of {n} in-flight handlers dropped",
            dropped.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    // and no more than that
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(dropped.load(Ordering::SeqCst), n);
}

// ----- compile-time guarantees --------------------------------------------------

fn assert_send<T: Send>(_: &T) {}

#[test]
fn public_types_have_the_expected_auto_traits() {
    fn send_sync_static<T: Send + Sync + 'static>() {}
    fn clone<T: Clone>() {}
    send_sync_static::<Loaf>();
    clone::<Loaf>();
    send_sync_static::<Error>();
    clone::<Error>();
    send_sync_static::<LoadError>();
    clone::<LoadError>();
    send_sync_static::<LoadReport>();
    send_sync_static::<Event<String>>();
    send_sync_static::<Signal<Error>>();
    fn send<T: Send>() {}
    send::<Jam>();
}

dual! {
    async fn engine_futures_are_send() {
        // so they can be spawned on a multi-threaded runtime
        let (loaf, _) = load(Jam::new("t")).await;
        let f1 = loaf.execute(NUM, 0, ());
        let f2 = loaf.emit(PING, ());
        let f3 = loaf.all(NUM, 0, ());
        let f4 = loaf.condition(NUM, |_| true, 0, ());
        let f5 = loaf.start();
        let f6 = Jam::new("t").load();
        assert_send(&f1);
        assert_send(&f2);
        assert_send(&f3);
        assert_send(&f4);
        assert_send(&f5);
        assert_send(&f6);
        drop((f1, f2, f3, f4, f5, f6));
        let l = loaf.clone();
        let r = tokio::spawn(async move { l.execute(NUM, 1, ()).await }).await;
        assert_eq!(r.unwrap().unwrap(), 1);
    }

    // ----- cancellation ------------------------------------------------------------

    async fn cancelled_execute_drops_the_handler_and_leaves_the_loaf_usable() {
        let dropped = Arc::new(AtomicUsize::new(0));
        let d = dropped.clone();
        let loaf = empty().await;
        loaf.push(NUM, "slow", move |_cx, n: u64| {
            let guard = DropGuard(d.clone());
            async move {
                let _guard = guard;
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(n)
            }
        })
        .unwrap();
        let r = tokio::time::timeout(Duration::from_millis(20), loaf.execute(NUM, 1, ())).await;
        assert!(r.is_err(), "the call should time out");
        // the handler task is aborted; the runtime drops it soon after
        dropped_within(&dropped, 1).await;

        // nothing is left locked or half-done
        loaf.clear(NUM);
        loaf.push(NUM, "fast", |_cx, n: u64| async move { Ok(n + 1) }).unwrap();
        assert_eq!(loaf.execute(NUM, 1, ()).await.unwrap(), 2);
    }

    async fn cancelled_all_drops_every_in_flight_handler() {
        let dropped = Arc::new(AtomicUsize::new(0));
        let loaf = empty().await;
        for i in 0..5 {
            let d = dropped.clone();
            loaf.push(NUM, &format!("h{i}"), move |_cx, n: u64| {
                let guard = DropGuard(d.clone());
                async move {
                    let _guard = guard;
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    Ok(n)
                }
            })
            .unwrap();
        }
        let r = tokio::time::timeout(Duration::from_millis(20), loaf.all(NUM, 0, ())).await;
        assert!(r.is_err());
        dropped_within(&dropped, 5).await;
    }

    // ----- concurrency -------------------------------------------------------------

    async fn concurrent_chain_changes_never_deadlock_or_panic() {
        let loaf = empty().await;
        let mut set = tokio::task::JoinSet::new();
        for t in 0..8u64 {
            let l = loaf.clone();
            set.spawn(async move {
                for i in 0..50u64 {
                    match (t + i) % 6 {
                        0 => l.push(NUM, "p", move |_cx, n: u64| async move { Ok(n + 1) }).unwrap(),
                        1 => l.unshift(NUM, "u", move |_cx, n: u64| async move { Ok(n + 1) }).unwrap(),
                        2 => l.lock(NUM),
                        3 => l.unlock(NUM),
                        4 => l.clear(NUM),
                        _ => {
                            // each handler adds exactly 1, whatever the chain looks like
                            let before = l.handler_count(NUM) as u64;
                            let out = l.execute(NUM, 0, ()).await.unwrap();
                            assert!(out <= before + 400, "{out} from a chain of {before}");
                        }
                    }
                    tokio::task::yield_now().await;
                }
            });
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(r) = set.join_next().await {
                r.unwrap();
            }
        })
        .await
        .expect("no deadlock");
        loaf.unlock(NUM);
        let n = loaf.handler_count(NUM) as u64;
        assert_eq!(loaf.execute(NUM, 0, ()).await.unwrap(), n, "every handler ran once");
    }

    async fn clones_share_one_engine() {
        let a = empty().await;
        let b = a.clone();
        b.push(NUM, "x", |_cx, n: u64| async move { Ok(n * 10) }).unwrap();
        assert_eq!(a.execute(NUM, 4, ()).await.unwrap(), 40);
        a.lock(NUM);
        assert!(b.is_locked(NUM));
    }

    // ----- size and depth ----------------------------------------------------------

    async fn a_chain_of_two_thousand_handlers() {
        let loaf = empty().await;
        for i in 0..2000u64 {
            loaf.push(NUM, "add", move |_cx, n: u64| async move { Ok(n + i) }).unwrap();
        }
        assert_eq!(loaf.execute(NUM, 0, ()).await.unwrap(), (0..2000).sum::<u64>());
        assert_eq!(loaf.all(NUM, 1, ()).await.unwrap().len(), 2000);
    }

    async fn nesting_just_below_the_limit_succeeds() {
        let (loaf, _) = load(Jam::new("t").allow(RECURSE).slice(
            TestSlice::new("r").on(RECURSE, |cx, n: usize| async move {
                if n + 1 < MAX_DEPTH {
                    cx.loaf.execute(RECURSE, n + 1, ()).await
                } else {
                    Ok(n)
                }
            }),
        ))
        .await;
        assert_eq!(loaf.execute(RECURSE, 0, ()).await.unwrap(), MAX_DEPTH - 1);
    }

    // ----- errors ------------------------------------------------------------------

    async fn nested_errors_keep_the_innermost_attribution() {
        let (loaf, _) = load(
            Jam::new("t")
                .allow(OUTER)
                .allow(INNER)
                .slice(TestSlice::new("outer").on(OUTER, |cx, s: String| async move {
                    cx.loaf.execute(INNER, s, ()).await
                }))
                .slice(TestSlice::new("inner").on(INNER, |_cx, _s: String| async {
                    "x".parse::<u32>().handler_err()?;
                    Ok(String::new())
                })),
        )
        .await;
        match loaf.execute(OUTER, "go".into(), ()).await {
            Err(e @ Error::Handler { event: "stab:inner", .. }) => {
                assert!(matches!(&e, Error::Handler { slice, .. } if slice == "inner"));
                let src = e.source_error().unwrap();
                assert!(src.downcast_ref::<std::num::ParseIntError>().is_some());
            }
            other => panic!("expected the inner handler's error, got {other:?}"),
        }
    }

    async fn condition_stops_calling_handlers_once_matched() {
        let calls = Log::new();
        let loaf = empty().await;
        for i in 0..5 {
            let calls = calls.clone();
            loaf.push(WORDS, "w", move |_cx, s: String| {
                calls.push(&i.to_string());
                async move { Ok(format!("{s}{i}")) }
            })
            .unwrap();
        }
        let r = loaf.condition(WORDS, |s| s.ends_with('2'), String::new(), ()).await.unwrap();
        assert_eq!(r, "012");
        assert_eq!(calls.get(), v(&["0", "1", "2"]));
    }

    async fn emit_all_runs_everything_and_reports_the_first_error() {
        let ran = Arc::new(AtomicUsize::new(0));
        let loaf = empty().await;
        for (i, fail) in [(0, false), (1, true), (2, true), (3, false)] {
            let ran = ran.clone();
            loaf.push_signal(PING, &format!("h{i}"), move |_cx| {
                ran.fetch_add(1, Ordering::SeqCst);
                async move { if fail { Err(Error::msg(format!("fail {i}"))) } else { Ok(()) } }
            })
            .unwrap();
        }
        let e = loaf.emit_all(PING, ()).await.unwrap_err();
        assert!(matches!(&e, Error::Handler { slice, .. } if slice == "h1"));
        assert_eq!(ran.load(Ordering::SeqCst), 4);
    }

    async fn a_panicking_load_handler_fails_only_that_slice() {
        let (loaf, report) = load(
            Jam::new("t")
                .slice(TestSlice::new("bad").on_signal(events::LOAD, |_cx| async { panic!("load panic") }))
                .slice(TestSlice::new("good")),
        )
        .await;
        assert!(matches!(
            report.failure("bad"),
            Some(LoadError::LoadHandler(Error::HandlerPanicked { message, .. })) if message == "load panic"
        ));
        assert_eq!(report.loaded, v(&["good"]));
        loaf.start().await.unwrap();
    }

    async fn a_panicking_handler_does_not_poison_the_loaf() {
        let loaf = empty().await;
        loaf.push(NUM, "bad", |_cx, _n: u64| async { panic!("boom") }).unwrap();
        assert!(matches!(loaf.execute(NUM, 0, ()).await, Err(Error::HandlerPanicked { .. })));
        // the engine's lock was never held by the handler, so everything still works
        loaf.clear(NUM);
        loaf.push(NUM, "ok", |_cx, n: u64| async move { Ok(n + 1) }).unwrap();
        assert_eq!(loaf.execute(NUM, 1, ()).await.unwrap(), 2);
    }

    // ----- lifecycle ---------------------------------------------------------------

    async fn the_lifecycle_can_run_more_than_once() {
        let log = Log::new();
        let (loaf, _) = load(
            Jam::new("t").slice(
                TestSlice::new("a")
                    .log(events::INITIALIZE, &log, "init")
                    .log(events::READY, &log, "ready")
                    .log(events::SHUTDOWN, &log, "down"),
            ),
        )
        .await;
        for _ in 0..3 {
            loaf.start().await.unwrap();
            loaf.shutdown().await.unwrap();
        }
        assert_eq!(log.get().len(), 9);
        assert_eq!(log.get()[..3], v(&["init", "ready", "down"]));
    }

    async fn uncaught_error_handlers_see_the_same_error_that_is_returned() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let (loaf, _) = load(
            Jam::new("t").slice(
                TestSlice::new("a")
                    .on_signal(events::READY, |_cx| async { Err(Error::msg("nope")) })
                    .on_signal(events::UNCAUGHT_ERROR, move |cx: Ctx<Error>| {
                        s.lock().unwrap().push(cx.args.to_string());
                        async { Ok(()) }
                    }),
            ),
        )
        .await;
        let e = loaf.start().await.unwrap_err();
        assert_eq!(*seen.lock().unwrap(), [e.to_string()]);
    }
}
