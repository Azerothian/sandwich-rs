//! `shutdown_with_timeout`, `shutdown_until`, `abort_shutdown` and the
//! lifecycle `Phase`.

mod common;

use std::time::{Duration, Instant};

use common::*;
use sandwich::{events, CutShort, Error, Jam, Loaf, Phase};

/// Records when its future is dropped (the task was aborted).
struct DropGuard(Log, &'static str);
impl Drop for DropGuard {
    fn drop(&mut self) {
        self.0.push(self.1);
    }
}

/// `c` depends on `b` depends on `a`, so shutdown runs c, b, a. `b`'s
/// shutdown handler is `b_stop`.
fn stack<F, Fut>(log: &Log, b_stop: F) -> Jam
where
    F: Fn(Log) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<(), Error>> + Send + 'static,
{
    let l = log.clone();
    Jam::new("t")
        .slice(
            TestSlice::new("c")
                .dep("b")
                .log(events::SHUTDOWN, log, "stop c"),
        )
        .slice(
            TestSlice::new("b")
                .dep("a")
                .on_signal(events::SHUTDOWN, move |_cx| b_stop(l.clone())),
        )
        .slice(TestSlice::new("a").log(events::SHUTDOWN, log, "stop a"))
}

async fn hang(log: Log) -> Result<(), Error> {
    log.push("b running");
    let _guard = DropGuard(log, "b aborted");
    std::future::pending::<()>().await;
    Ok(())
}

async fn started(jam: Jam) -> Loaf {
    let (loaf, report) = load(jam).await;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    loaf.start().await.unwrap();
    loaf
}

dual! {
    async fn a_clean_shutdown_runs_every_handler_in_reverse_order() {
        let log = Log::new();
        let loaf = started(stack(&log, |l| async move {
            l.push("stop b");
            Ok(())
        }))
        .await;
        let report = loaf.shutdown_with_timeout(Duration::from_secs(30)).await.unwrap();
        assert!(report.is_clean(), "{report:?}");
        assert_eq!(report.stopped, v(&["c", "b", "a"]));
        assert_eq!(report.cut_short, None);
        assert_eq!(log.get(), v(&["stop c", "stop b", "stop a"]));
        assert_eq!(loaf.phase(), Phase::Stopped);
    }

    async fn the_deadline_aborts_the_running_handler_and_skips_the_rest() {
        let log = Log::new();
        let loaf = started(stack(&log, hang)).await;
        let t = Instant::now();
        let report = loaf.shutdown_with_timeout(Duration::from_millis(100)).await.unwrap();
        assert!(t.elapsed() < Duration::from_secs(10));
        assert_eq!(report.stopped, v(&["c"]));
        assert_eq!(report.unfinished, v(&["b", "a"]));
        assert_eq!(report.cut_short, Some(CutShort::Deadline(Duration::from_millis(100))));
        assert!(!report.is_clean());
        assert_eq!(loaf.phase(), Phase::Stopped);
        // the hanging handler's task is aborted, not left running
        for _ in 0..200 {
            if log.contains("b aborted") {
                break;
            }
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(log.get(), v(&["stop c", "b running", "b aborted"]));
    }

    async fn a_failing_handler_does_not_stop_the_others() {
        let log = Log::new();
        let loaf = started(stack(&log, |_| async { Err(Error::msg("boom")) })).await;
        let report = loaf.shutdown_with_timeout(Duration::from_secs(30)).await.unwrap();
        assert_eq!(report.stopped, v(&["c", "a"]));
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].slice, "b");
        assert!(report.failed[0].error.to_string().contains("boom"));
        assert!(report.unfinished.is_empty());
        assert!(!report.is_clean());
    }

    async fn a_panicking_handler_is_a_failure() {
        let log = Log::new();
        let loaf = started(stack(&log, |_| async { panic!("kaboom") })).await;
        let report = loaf.shutdown_with_timeout(Duration::from_secs(30)).await.unwrap();
        assert_eq!(report.stopped, v(&["c", "a"]));
        assert!(matches!(report.failed[0].error, Error::HandlerPanicked { .. }));
    }

    async fn abort_shutdown_cuts_it_short_from_another_task() {
        let log = Log::new();
        let loaf = started(stack(&log, hang)).await;
        let l2 = loaf.clone();
        let running = tokio::spawn(async move {
            l2.shutdown_with_timeout(Duration::from_secs(3600)).await
        });
        // wait until `b` is running, then abort (the "second SIGTERM")
        while !log.contains("b running") {
            tokio::task::yield_now().await;
        }
        assert_eq!(loaf.phase(), Phase::Stopping);
        loaf.abort_shutdown();
        let report = running.await.unwrap().unwrap();
        assert_eq!(report.cut_short, Some(CutShort::Aborted));
        assert_eq!(report.stopped, v(&["c"]));
        assert_eq!(report.unfinished, v(&["b", "a"]));
    }

    async fn an_abort_before_the_shutdown_stops_it_at_once_until_the_next_start() {
        let log = Log::new();
        let loaf = started(stack(&log, |_| async { Ok(()) })).await;
        loaf.abort_shutdown();
        let report = loaf.shutdown_with_timeout(Duration::from_secs(30)).await.unwrap();
        assert_eq!(report.cut_short, Some(CutShort::Aborted));
        assert_eq!(report.unfinished, v(&["c", "b", "a"]));
        assert!(log.get().is_empty());
        // a new lifecycle clears the abort
        loaf.start().await.unwrap();
        let report = loaf.shutdown_with_timeout(Duration::from_secs(30)).await.unwrap();
        assert!(report.is_clean(), "{report:?}");
    }

    async fn shutdown_until_stops_when_its_future_finishes() {
        let log = Log::new();
        let loaf = started(stack(&log, hang)).await;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let l2 = loaf.clone();
        let running = tokio::spawn(async move {
            l2.shutdown_until(async move {
                let _ = rx.await;
            })
            .await
        });
        while !log.contains("b running") {
            tokio::task::yield_now().await;
        }
        tx.send(()).unwrap();
        let report = running.await.unwrap().unwrap();
        assert_eq!(report.cut_short, Some(CutShort::Stopped));
        assert_eq!(report.unfinished, v(&["b", "a"]));
    }

    async fn free_standing_handlers_are_reported_by_label() {
        let (loaf, _) = load(Jam::new("t")).await;
        loaf.push_signal(events::SHUTDOWN, "flush-logs", |_| async { Ok(()) })
            .unwrap();
        let report = loaf.shutdown_with_timeout(Duration::from_secs(30)).await.unwrap();
        assert_eq!(report.stopped, v(&["flush-logs"]));
    }

    async fn the_phase_follows_the_lifecycle() {
        let (loaf, _) = load(
            Jam::new("t").slice(TestSlice::new("a").on_signal(events::READY, |_| async {
                Err(Error::msg("not yet"))
            })),
        )
        .await;
        assert_eq!(loaf.phase(), Phase::Loaded);
        assert!(loaf.start().await.is_err());
        assert_eq!(loaf.phase(), Phase::Starting);
        loaf.shutdown().await.unwrap();
        assert_eq!(loaf.phase(), Phase::Stopped);
        assert!(loaf.phase().is_stopping());

        let ok = started(Jam::new("t").slice(TestSlice::new("a"))).await;
        assert_eq!(ok.phase(), Phase::Running);
        assert!(!ok.phase().is_stopping());
    }
}

/// The deadline doesn't use tokio's time driver, so it works (and doesn't
/// panic) on a runtime built without `enable_time`.
#[test]
fn the_deadline_works_without_the_time_driver() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(async {
        let log = Log::new();
        let loaf = started(stack(&log, hang)).await;
        let report = loaf
            .shutdown_with_timeout(Duration::from_millis(50))
            .await
            .unwrap();
        assert_eq!(report.unfinished, v(&["b", "a"]));
    });
}

#[test]
fn outside_a_runtime_it_returns_no_runtime() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let loaf = rt.block_on(async { load(Jam::new("t")).await.0 });
    drop(rt);
    let r = futures_block_on(loaf.shutdown_with_timeout(Duration::from_secs(1)));
    assert!(matches!(r, Err(Error::NoRuntime)));
    let r = futures_block_on(loaf.shutdown_until(async {}));
    assert!(matches!(r, Err(Error::NoRuntime)));
}

fn futures_block_on<F: std::future::Future>(f: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut f = Box::pin(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}
