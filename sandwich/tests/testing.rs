//! The test harness, `sandwich::testing`: a fresh app per test that always
//! shuts down.
#![cfg(feature = "testing")]

mod common;

use common::*;
use sandwich::{events, testing, Error, Jam, LoadError, Loaf};

/// A jam whose slice logs its lifecycle.
fn configure(log: &Log) -> Jam {
    Jam::new("test").isolated_env().slice(
        TestSlice::new("svc")
            .log(events::INITIALIZE, log, "init")
            .log(events::READY, log, "ready")
            .log(events::SHUTDOWN, log, "shutdown"),
    )
}

/// The panic message of a future that must panic, run as its own task.
async fn panic_message<F: std::future::Future + Send + 'static>(f: F) -> String
where
    F::Output: Send,
{
    let err = match tokio::spawn(f).await {
        Ok(_) => panic!("expected a panic"),
        Err(e) => e,
    };
    let payload = err.into_panic();
    if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else {
        "<non-string panic>".into()
    }
}

dual! {
    async fn run_starts_runs_the_body_and_shuts_down() {
        let log = Log::new();
        let l = log.clone();
        let out = testing::run(configure(&log), |loaf: Loaf| async move {
            l.push("body");
            loaf.name().to_string()
        })
        .await;
        assert_eq!(out, "test");
        assert_eq!(log.get(), ["init", "ready", "body", "shutdown"]);
    }

    async fn a_panicking_body_still_shuts_down_and_the_panic_is_kept() {
        let log = Log::new();
        let jam = configure(&log);
        let msg = panic_message(testing::run(jam, |_loaf: Loaf| async move {
            panic!("boom in the body");
        }))
        .await;
        assert_eq!(msg, "boom in the body");
        assert_eq!(log.get(), ["init", "ready", "shutdown"]);
    }

    async fn a_body_panicking_before_its_future_still_shuts_down() {
        let log = Log::new();
        let msg = panic_message(testing::run(configure(&log), early_panic)).await;
        assert_eq!(msg, "before the future");
        assert_eq!(log.get(), ["init", "ready", "shutdown"]);
    }

    async fn every_load_failure_is_listed() {
        let jam = Jam::new("app")
            .slice(TestSlice::new("a").dep("missing-1"))
            .slice(TestSlice::new("b").dep("missing-2"))
            .slice(TestSlice::new("ok"));
        let ran = Log::new();
        let r = ran.clone();
        let msg = panic_message(testing::run(jam, move |_loaf: Loaf| async move {
            r.push("body");
        }))
        .await;
        assert!(msg.contains("2 slice(s) of `app` failed to load"), "{msg}");
        assert!(msg.contains("- a: Missing required dependency - missing-1"), "{msg}");
        assert!(msg.contains("- b: Missing required dependency - missing-2"), "{msg}");
        assert!(ran.get().is_empty());
    }

    async fn a_failed_start_shuts_down_and_fails_the_test() {
        let log = Log::new();
        let jam = configure(&log).slice(
            TestSlice::new("bad").on_signal(events::READY, |_cx| async { Err(Error::msg("no db")) }),
        );
        let msg = panic_message(testing::run(jam, |_loaf: Loaf| async {})).await;
        assert!(msg.contains("failed to start") && msg.contains("no db"), "{msg}");
        assert!(log.contains("shutdown"));
    }

    async fn start_fails_returns_the_error_after_shutting_down() {
        let log = Log::new();
        let jam = configure(&log).slice(
            TestSlice::new("bad").on_signal(events::INITIALIZE, |_cx| async { Err(Error::msg("no db")) }),
        );
        let err = testing::start_fails(jam).await;
        assert!(err.to_string().contains("no db"), "{err}");
        assert!(log.contains("shutdown"));
    }

    async fn start_fails_panics_when_start_succeeds() {
        let log = Log::new();
        let msg = panic_message(testing::start_fails(configure(&log))).await;
        assert!(msg.contains("expected `test` to fail to start"), "{msg}");
        assert!(log.contains("shutdown"));
    }

    async fn load_fails_returns_the_failures() {
        let failures = testing::load_fails(Jam::new("app").slice(TestSlice::new("a").dep("x"))).await;
        assert_eq!(failures.len(), 1);
        assert!(matches!(failures[0].error, LoadError::MissingDependency { .. }));

        let msg = panic_message(testing::load_fails(Jam::new("app").slice(TestSlice::new("a")))).await;
        assert!(msg.contains("all loaded"), "{msg}");
    }

    async fn each_run_builds_a_fresh_app() {
        let count = |loaf: Loaf| async move {
            let before = loaf.handler_count(events::READY);
            loaf.push_signal(events::READY, "extra", |_cx| async { Ok(()) }).unwrap();
            before
        };
        let log = Log::new();
        assert_eq!(testing::run(configure(&log), count).await, 1);
        assert_eq!(testing::run(configure(&log), count).await, 1);
    }
}

/// A body that panics while building its future, not inside it.
fn early_panic(_loaf: Loaf) -> std::future::Ready<()> {
    panic!("before the future")
}
