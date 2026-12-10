//! Degraded starts: a slice that can't work (missing settings, a service
//! down) is recorded instead of failing `start()`, the slices that require
//! it are skipped, and the health checks report it, so a server keeps
//! serving its health endpoint and answers `/readyz` with 503 and a reason.

mod common;

use std::time::Duration;

use common::*;
use sandwich::{
    events, DegradedReason, Error, Jam, LoadError, Loaf, Phase, Probe, Registrar, Slice,
};

fn names(loaf: &Loaf) -> Vec<String> {
    loaf.degraded().into_iter().map(|d| d.slice).collect()
}

/// `TestSlice` with `r.degradable()`.
fn degradable(name: &str) -> TestSlice {
    TestSlice::new(name).with_reg(|r: &mut Registrar<TestSlice>| {
        r.degradable();
    })
}

/// Logs INITIALIZE, READY and SHUTDOWN as `<event> <name>`.
fn logged(slice: TestSlice, log: &Log) -> TestSlice {
    let name = slice.name.clone();
    slice.log(events::READY, log, &format!("ready {name}")).log(
        events::SHUTDOWN,
        log,
        &format!("stop {name}"),
    )
}

/// The shape of core's worker role: a health server that must keep
/// running, a worker that can't start without its settings, a dispatcher
/// on top of the worker, and an unrelated api.
fn worker_role(log: &Log) -> Jam {
    let l = log.clone();
    Jam::new("worker")
        .slice(logged(TestSlice::new("health"), log))
        .slice(logged(
            degradable("worker").on_signal(events::INITIALIZE, |_| async {
                Err(Error::msg("MANAGEWARE_POOL is not set"))
            }),
            log,
        ))
        .slice(logged(
            TestSlice::new("dispatcher")
                .dep("worker")
                .on_signal(events::INITIALIZE, move |_| {
                    l.push("init dispatcher");
                    async { Ok(()) }
                }),
            log,
        ))
        .slice(logged(TestSlice::new("api"), log))
}

dual! {
    async fn a_degradable_slice_that_fails_lets_the_app_start() {
        let log = Log::new();
        let (loaf, report) = load(worker_role(&log)).await;
        assert!(report.failures.is_empty());
        loaf.start().await.unwrap();
        assert_eq!(loaf.phase(), Phase::Running);

        let degraded = loaf.degraded();
        assert_eq!(names(&loaf), v(&["worker", "dispatcher"]));
        assert_eq!(degraded[0].event, events::INITIALIZE.name());
        assert!(matches!(&degraded[0].reason, DegradedReason::Failed(e)
            if e.to_string().contains("MANAGEWARE_POOL is not set")));
        assert!(matches!(&degraded[1].reason, DegradedReason::Dependency(d) if d == "worker"));
        assert!(loaf.is_degraded("dispatcher") && !loaf.is_degraded("api"));

        // the dependent's handlers never ran; degraded slices get no READY
        assert!(!log.contains("init dispatcher"));
        assert_eq!(log.get(), v(&["ready health", "ready api"]));

        // /readyz: 503, saying why
        let r = loaf.readiness().await;
        assert!(!r.is_ok());
        assert_eq!(
            r.to_string(),
            "phase: running (ok)\n\
             worker: degraded: `loaf:init` handler in slice `worker` failed: MANAGEWARE_POOL is not set\n\
             dispatcher: degraded: requires `worker`, which is degraded"
        );
        // liveness doesn't care
        assert!(loaf.liveness().await.is_ok());

        // shutdown skips the slice that never started, but stops the one that tried
        loaf.shutdown().await.unwrap();
        assert_eq!(
            log.get(),
            v(&["ready health", "ready api", "stop api", "stop worker", "stop health"])
        );
    }

    async fn shutdown_with_timeout_skips_slices_that_never_started() {
        let log = Log::new();
        let (loaf, _) = load(worker_role(&log)).await;
        loaf.start().await.unwrap();
        let report = loaf.shutdown_with_timeout(Duration::from_secs(30)).await.unwrap();
        assert_eq!(report.stopped, v(&["api", "worker", "health"]));
        assert!(report.is_clean());
    }

    async fn any_handler_can_report_degraded() {
        let log = Log::new();
        let (loaf, _) = load(
            Jam::new("t")
                .slice(TestSlice::new("operator").on_signal(events::INITIALIZE, |_| async {
                    Err(Error::degraded("Temporal is unreachable"))
                }))
                .slice(logged(TestSlice::new("web"), &log)),
        )
        .await;
        loaf.start().await.unwrap();
        let d = loaf.degraded();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].reason.to_string(), "Temporal is unreachable");
        assert!(matches!(&d[0].reason, DegradedReason::Failed(Error::Degraded(_))));
        assert_eq!(log.get(), v(&["ready web"]));
    }

    async fn without_opting_in_a_failure_still_fails_start() {
        let log = Log::new();
        let l = log.clone();
        let (loaf, _) = load(
            Jam::new("t")
                .slice(TestSlice::new("strict").on_signal(events::INITIALIZE, |_| async {
                    Err(Error::msg("boom"))
                }))
                .slice(logged(TestSlice::new("after"), &log))
                .slice(TestSlice::new("reporter").on_signal(events::UNCAUGHT_ERROR, move |_| {
                    l.push("uncaught");
                    async { Ok(()) }
                })),
        )
        .await;
        let err = loaf.start().await.unwrap_err();
        assert!(err.to_string().contains("boom"));
        assert_eq!(log.get(), v(&["uncaught"]));
        assert!(loaf.degraded().is_empty());
        assert_eq!(loaf.phase(), Phase::Starting);
    }

    async fn a_panic_in_a_degradable_slice_degrades_it() {
        let (loaf, _) = load(Jam::new("t").slice(
            degradable("flaky").on_signal(events::READY, |_| async { panic!("oops") }),
        ))
        .await;
        loaf.start().await.unwrap();
        let d = loaf.degraded();
        assert_eq!(d[0].event, events::READY.name());
        assert!(matches!(&d[0].reason, DegradedReason::Failed(Error::HandlerPanicked { .. })));
    }

    async fn dependents_are_degraded_transitively_even_without_handlers() {
        let (loaf, _) = load(
            Jam::new("t")
                .slice(degradable("a").on_signal(events::INITIALIZE, |_| async {
                    Err(Error::msg("down"))
                }))
                .slice(TestSlice::new("b").dep("a").on_signal(events::INITIALIZE, |_| async {
                    Ok(())
                }))
                .slice(TestSlice::new("c").dep("b")) // no handlers at all
                .slice(TestSlice::new("free")),
        )
        .await;
        loaf.start().await.unwrap();
        assert_eq!(names(&loaf), v(&["a", "b", "c"]));
        let c = &loaf.degraded()[2];
        assert!(matches!(&c.reason, DegradedReason::Dependency(d) if d == "b"));
    }

    async fn one_of_needs_one_member_up() {
        let fail = |n: &str| {
            degradable(n).on_signal(events::INITIALIZE, |_| async { Err(Error::msg("down")) })
        };
        // one of two down: fine
        let (loaf, _) = load(
            Jam::new("t")
                .slice(fail("pg"))
                .slice(TestSlice::new("sqlite"))
                .slice(TestSlice::new("store").dep(sandwich::Dependency::one_of(["pg", "sqlite"]))),
        )
        .await;
        loaf.start().await.unwrap();
        assert_eq!(names(&loaf), v(&["pg"]));
        // both down: degraded
        let (loaf, _) = load(
            Jam::new("t")
                .slice(fail("pg"))
                .slice(fail("sqlite"))
                .slice(TestSlice::new("store").dep(sandwich::Dependency::one_of(["pg", "sqlite"]))),
        )
        .await;
        loaf.start().await.unwrap();
        assert_eq!(names(&loaf), v(&["pg", "sqlite", "store"]));
    }

    async fn degraded_at_ready_keeps_the_dependents_shutdown() {
        let log = Log::new();
        let (loaf, report) = load(
            Jam::new("t")
                .slice(
                    TestSlice::new("temporal")
                        .on_signal(events::READY, |_| async {
                            Err(Error::degraded("no connection"))
                        })
                        .log(events::SHUTDOWN, &log, "stop temporal"),
                )
                .slice(logged(TestSlice::new("engine").dep("temporal"), &log)),
        )
        .await;
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        loaf.start().await.unwrap();
        assert_eq!(names(&loaf), v(&["temporal", "engine"]));
        assert_eq!(loaf.degraded()[1].event, events::READY.name());
        assert!(!log.contains("ready engine"));
        // both initialised, so both shut down
        loaf.shutdown().await.unwrap();
        assert_eq!(log.get(), v(&["stop engine", "stop temporal"]));
    }

    async fn a_new_start_clears_the_degraded_list() {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let f = flag.clone();
        let (loaf, _) = load(Jam::new("t").slice(TestSlice::new("s").on_signal(
            events::INITIALIZE,
            move |_| {
                let down = f.load(std::sync::atomic::Ordering::SeqCst);
                async move {
                    if down {
                        Err(Error::degraded("down"))
                    } else {
                        Ok(())
                    }
                }
            },
        )))
        .await;
        loaf.start().await.unwrap();
        assert_eq!(names(&loaf), v(&["s"]));
        loaf.shutdown().await.unwrap();
        flag.store(false, std::sync::atomic::Ordering::SeqCst);
        loaf.start().await.unwrap();
        assert!(loaf.degraded().is_empty());
        assert!(loaf.readiness().await.is_ok());
    }

    async fn load_failures_are_kept_and_fail_readiness() {
        let (loaf, report) = load(
            Jam::new("t")
                .slice(TestSlice::new("ok"))
                .slice(TestSlice::new("needs-settings").dep("settings")),
        )
        .await;
        assert_eq!(report.failures.len(), 1);
        loaf.start().await.unwrap();
        let kept = loaf.load_failures();
        assert_eq!(kept.len(), 1);
        assert!(matches!(kept[0].error, LoadError::MissingDependency { .. }));
        let r = loaf.readiness().await;
        assert!(!r.is_ok());
        assert_eq!(
            r.to_string(),
            "phase: running (ok)\nneeds-settings: did not load: Missing required dependency - settings"
        );
        // only readiness: liveness is unaffected
        assert!(loaf.probe_within(Probe::Liveness, Duration::from_secs(5)).await.is_ok());
    }

    async fn error_degraded_elsewhere_is_an_ordinary_error() {
        const PING: sandwich::Signal = sandwich::Signal::new("t:ping");
        let (loaf, _) = load(
            Jam::new("t").allow(PING).slice(
                TestSlice::new("s").on_signal(PING, |_| async { Err(Error::degraded("nope")) }),
            ),
        )
        .await;
        let err = loaf.emit(PING, ()).await.unwrap_err();
        assert!(matches!(err, Error::Degraded(ref m) if m == "nope"));
        assert!(loaf.degraded().is_empty());
    }
}

/// Hand-written slices use `r.degradable()` too.
struct Manual;

impl Slice for Manual {
    fn name(&self) -> &str {
        "manual"
    }
    fn register(self: std::sync::Arc<Self>, r: &mut Registrar<Self>) {
        r.degradable()
            .on_signal(events::INITIALIZE, |_me, _cx| async {
                Err(Error::msg("x"))
            });
    }
}

#[tokio::test]
async fn a_hand_written_slice_can_be_degradable() {
    let (loaf, _) = load(Jam::new("t").slice(Manual)).await;
    loaf.start().await.unwrap();
    assert!(loaf.is_degraded("manual"));
}
