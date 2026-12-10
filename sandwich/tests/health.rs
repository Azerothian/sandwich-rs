//! Readiness and liveness checks: declared in `register` or added at
//! runtime, sync or async, and evaluated together by `Loaf::readiness` /
//! `Loaf::liveness` / `Loaf::probe_within`.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use sandwich::{events, Error, HealthReport, Jam, Loaf, Phase, Probe, Registrar, Slice};

/// A slice with one async readiness check, one sync readiness check and a
/// liveness check, all reading its own state.
#[derive(Default)]
struct Db {
    connected: AtomicBool,
    pool_full: AtomicBool,
}

impl Slice for Db {
    fn name(&self) -> &str {
        "db"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.readiness("db-connection", |me| async move {
            if me.connected.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err("not connected".into())
            }
        })
        .readiness_sync("db-pool", |me| {
            if me.pool_full.load(Ordering::SeqCst) {
                Err("pool exhausted".into())
            } else {
                Ok(())
            }
        })
        .liveness_sync("db-alive", |_| Ok(()))
        .on_signal(events::INITIALIZE, |me, _cx| async move {
            me.connected.store(true, Ordering::SeqCst);
            Ok(())
        });
    }
}

/// A health endpoint slice: it evaluates every check through its loaf.
struct HealthHttp;

impl Slice for HealthHttp {
    fn name(&self) -> &str {
        "health"
    }
    fn register(self: Arc<Self>, _r: &mut Registrar<Self>) {}
}

impl HealthHttp {
    /// What `/readyz` would answer.
    async fn readyz(loaf: &Loaf) -> (u16, String) {
        let report = loaf.readiness().await;
        let code = if report.is_ok() && !report.checks.is_empty() {
            200
        } else {
            503
        };
        (code, report.to_string())
    }
}

fn names(r: &HealthReport) -> Vec<String> {
    r.checks.iter().map(|c| c.name.clone()).collect()
}

dual! {
    async fn checks_follow_the_slices_state_and_the_phase() {
        let (loaf, _) = load(Jam::new("t").slice(HealthHttp).slice(Db::default())).await;
        assert_eq!(loaf.check_names(Probe::Readiness), v(&["db-connection", "db-pool"]));
        assert_eq!(loaf.check_names(Probe::Liveness), v(&["db-alive"]));

        // before start: not ready (phase), and the db isn't connected yet
        let r = loaf.readiness().await;
        assert_eq!(r.phase, Phase::Loaded);
        assert!(!r.is_ok());
        assert_eq!(r.checks[0].result, Err("not connected".into()));
        assert_eq!(r.checks[0].slice.as_deref(), Some("db"));
        assert!(loaf.liveness().await.is_ok());

        loaf.start().await.unwrap();
        let (code, body) = HealthHttp::readyz(&loaf).await;
        assert_eq!(code, 200, "{body}");
        assert_eq!(body, "phase: running (ok)\ndb-connection: ok\ndb-pool: ok");

        loaf.get::<Db>().unwrap().pool_full.store(true, Ordering::SeqCst);
        let (code, body) = HealthHttp::readyz(&loaf).await;
        assert_eq!(code, 503);
        assert_eq!(body, "phase: running (ok)\ndb-connection: ok\ndb-pool: pool exhausted");
        let r = loaf.readiness().await;
        assert_eq!(r.failures().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["db-pool"]);

        // stopping: neither ready nor live, whatever the checks say
        loaf.get::<Db>().unwrap().pool_full.store(false, Ordering::SeqCst);
        loaf.shutdown().await.unwrap();
        assert!(!loaf.readiness().await.is_ok());
        let live = loaf.liveness().await;
        assert!(!live.is_ok());
        assert_eq!(live.to_string(), "phase: stopped (not ok)\ndb-alive: ok");
    }

    async fn runtime_checks_are_added_after_declared_ones() {
        let (loaf, _) = load(Jam::new("t").slice(Db::default())).await;
        loaf.start().await.unwrap();
        let polling = Arc::new(AtomicBool::new(false));
        let p = polling.clone();
        loaf.add_check(Probe::Readiness, "engine-worker", move || {
            let ok = p.load(Ordering::SeqCst);
            async move { if ok { Ok(()) } else { Err("not polling".into()) } }
        });
        loaf.add_check_sync(Probe::Liveness, "heartbeat", || Ok(()));
        let r = loaf.readiness().await;
        assert_eq!(names(&r), v(&["db-connection", "db-pool", "engine-worker"]));
        assert_eq!(r.checks[2].slice, None);
        assert!(!r.is_ok());
        polling.store(true, Ordering::SeqCst);
        assert!(loaf.readiness().await.is_ok());
        assert_eq!(names(&loaf.liveness().await), v(&["db-alive", "heartbeat"]));
    }

    async fn a_check_added_in_load_is_kept() {
        let jam = Jam::new("t").slice(Db::default()).slice(
            TestSlice::new("loader").on_signal(events::LOAD, |cx| async move {
                cx.loaf.add_check_sync(Probe::Readiness, "from-load", || Ok(()));
                Ok(())
            }),
        );
        let (loaf, _) = load(jam).await;
        assert_eq!(
            loaf.check_names(Probe::Readiness),
            v(&["db-connection", "db-pool", "from-load"])
        );
    }

    async fn a_slice_that_fails_to_load_adds_no_checks() {
        let (loaf, report) = load(
            Jam::new("t").slice(TestSlice::new("needs-db").dep("missing").reg_check("orphan")),
        )
        .await;
        assert_eq!(report.failures.len(), 1);
        assert!(loaf.check_names(Probe::Readiness).is_empty());
        // its check is gone, but the failure to load is reported instead
        loaf.start().await.unwrap();
        let r = loaf.readiness().await;
        assert_eq!(names(&r), v(&["needs-db"]));
        assert!(!r.is_ok());
        assert_eq!(HealthHttp::readyz(&loaf).await.0, 503);
    }

    async fn no_checks_at_all_is_ok_by_the_report() {
        // a stricter caller checks for an empty list itself
        let (loaf, _) = load(Jam::new("t").slice(TestSlice::new("plain"))).await;
        loaf.start().await.unwrap();
        let r = loaf.readiness().await;
        assert!(r.is_ok() && r.checks.is_empty());
        assert_eq!(HealthHttp::readyz(&loaf).await.0, 503);
    }

    async fn panics_and_timeouts_are_failed_checks() {
        let (loaf, _) = load(Jam::new("t")).await;
        loaf.start().await.unwrap();
        loaf.add_check_sync(Probe::Readiness, "panics", || panic!("bad check"));
        loaf.add_check(Probe::Readiness, "hangs", || async {
            std::future::pending::<()>().await;
            Ok(())
        });
        loaf.add_check_sync(Probe::Readiness, "fine", || Ok(()));
        let r = loaf.probe_within(Probe::Readiness, Duration::from_millis(50)).await;
        assert_eq!(r.checks[0].result, Err("check panicked: bad check".into()));
        assert_eq!(r.checks[1].result, Err("timed out after 50ms".into()));
        assert_eq!(r.checks[2].result, Ok(()));
        assert!(!r.is_ok());
    }

    async fn checks_run_concurrently() {
        let (loaf, _) = load(Jam::new("t")).await;
        loaf.start().await.unwrap();
        // each check waits for the other to start: only finishes if both run at once
        let gate = Arc::new(tokio::sync::Barrier::new(2));
        for name in ["a", "b"] {
            let g = gate.clone();
            loaf.add_check(Probe::Readiness, name, move || {
                let g = g.clone();
                async move {
                    g.wait().await;
                    Ok(())
                }
            });
        }
        let r = loaf.probe_within(Probe::Readiness, Duration::from_secs(10)).await;
        assert!(r.is_ok(), "{r}");
    }
}

/// A check outside a runtime fails; it doesn't panic.
#[test]
fn outside_a_runtime_checks_fail_cleanly() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let loaf = rt.block_on(async { load(Jam::new("t").slice(Db::default())).await.0 });
    drop(rt);
    let r = block_on(loaf.readiness());
    assert_eq!(r.checks.len(), 2);
    assert!(r
        .checks
        .iter()
        .all(|c| c.result == Err(Error::NoRuntime.to_string())));
}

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

trait RegCheck {
    fn reg_check(self, name: &'static str) -> Self;
}

impl RegCheck for TestSlice {
    fn reg_check(self, name: &'static str) -> Self {
        self.with_reg(move |r| {
            r.readiness_sync(name, |_| Ok(()));
        })
    }
}
