//! Two `Loaf`s built from the same slice types run side by side in one
//! process without sharing anything: slice instances, contexts, config
//! sections, the environment, chains added at runtime, locks and the
//! lifecycle are all per loaf. This is what lets an app replace process
//! globals (`OnceLock` statics) with slice state and still run several
//! stacks in one test process.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::*;
use sandwich::config::{read, Env, FromEnv, SectionError};
use sandwich::{events, Error, Event, Jam, Loaf, Registrar, Signal, Slice};

/// A config section read from the jam's environment.
#[derive(Debug)]
struct Db {
    url: String,
}

impl FromEnv for Db {
    fn from_env(env: &Env) -> Result<Self, SectionError> {
        Ok(Db {
            url: read(env, "Db", "DB_URL")?.unwrap_or_else(|| "none".into()),
        })
    }
    fn apply_env(&mut self, env: &Env) -> Result<(), SectionError> {
        if let Some(url) = read(env, "Db", "DB_URL")? {
            self.url = url;
        }
        Ok(())
    }
}

/// App-wide value given to each jam.
struct Tenant(&'static str);

const BUMP: Signal = Signal::new("iso:bump");
const COLLECT: Event<Vec<String>> = Event::new("iso:collect");

/// The kind of state an app would otherwise keep in a `OnceLock`: set once
/// at `INITIALIZE`, counted on every call, torn down at `SHUTDOWN`.
#[derive(Default)]
struct Store {
    installed: Mutex<Option<String>>,
    bumps: AtomicUsize,
    stopped: AtomicUsize,
}

impl Slice for Store {
    fn name(&self) -> &str {
        "store"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.section::<Db>().allow(BUMP).allow(COLLECT);
        r.on_signal(events::INITIALIZE, |me, cx| async move {
            let db = cx.loaf.section::<Db>()?;
            let tenant = cx.loaf.try_context::<Tenant>()?;
            let mut slot = me.installed.lock().unwrap();
            if slot.is_some() {
                return Err(Error::msg("installed twice"));
            }
            *slot = Some(format!("{}@{}", tenant.0, db.url));
            Ok(())
        });
        r.on_signal(BUMP, |me, _cx| async move {
            me.bumps.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        r.on(COLLECT, |me, _cx, mut v: Vec<String>| async move {
            v.push(me.installed.lock().unwrap().clone().unwrap_or_default());
            Ok(v)
        });
        r.on_signal(events::SHUTDOWN, |me, _cx| async move {
            me.stopped.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    }
}

/// Depends on `Store` and reads it through the loaf it was called with.
struct Api;

impl Slice for Api {
    fn name(&self) -> &str {
        "api"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.depends(sandwich::Dependency::slice::<Store>());
        r.on(COLLECT, |_me, cx, mut v: Vec<String>| async move {
            let store = cx
                .loaf
                .get::<Store>()
                .ok_or_else(|| Error::missing("store"))?;
            v.push(format!("api sees {}", store.bumps.load(Ordering::SeqCst)));
            Ok(v)
        });
    }
}

fn stack(tenant: &'static str, url: &str) -> Jam {
    Jam::new(tenant)
        .isolated_env()
        .with_env("DB_URL", url)
        .context(Tenant(tenant))
        .slice(Api)
        .slice(Store::default())
}

async fn started(jam: Jam) -> Loaf {
    let (loaf, report) = jam.load().await.unwrap();
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    loaf.start().await.unwrap();
    loaf
}

dual! {
    async fn two_loafs_of_the_same_slices_share_nothing() {
        // started concurrently, as two stacks of an in-process test would be
        let (a, b) = tokio::join!(
            started(stack("alpha", "pg://a")),
            started(stack("beta", "pg://b")),
        );

        // each has its own slice instances, contexts and sections
        let (sa, sb) = (a.get::<Store>().unwrap(), b.get::<Store>().unwrap());
        assert!(!Arc::ptr_eq(&sa, &sb));
        assert_eq!(sa.installed.lock().unwrap().as_deref(), Some("alpha@pg://a"));
        assert_eq!(sb.installed.lock().unwrap().as_deref(), Some("beta@pg://b"));
        assert_eq!(a.section::<Db>().unwrap().url, "pg://a");
        assert_eq!(b.section::<Db>().unwrap().url, "pg://b");
        assert_eq!(a.env().get("DB_URL").as_deref(), Some("pg://a"));
        assert_eq!(b.env().get("DB_URL").as_deref(), Some("pg://b"));

        // events go to that loaf's slices only
        a.emit(BUMP, ()).await.unwrap();
        a.emit(BUMP, ()).await.unwrap();
        b.emit(BUMP, ()).await.unwrap();
        assert_eq!(sa.bumps.load(Ordering::SeqCst), 2);
        assert_eq!(sb.bumps.load(Ordering::SeqCst), 1);
        assert_eq!(
            a.execute(COLLECT, Vec::new(), ()).await.unwrap(),
            ["alpha@pg://a", "api sees 2"]
        );
        assert_eq!(
            b.execute(COLLECT, Vec::new(), ()).await.unwrap(),
            ["beta@pg://b", "api sees 1"]
        );

        // handlers added, and chains locked, at runtime stay on one loaf
        let log = Log::new();
        let l = log.clone();
        a.push_signal(BUMP, "extra", move |_| {
            l.push("extra");
            async { Ok(()) }
        })
        .unwrap();
        a.lock(COLLECT);
        assert_eq!(a.handler_count(BUMP), 2);
        assert_eq!(b.handler_count(BUMP), 1);
        assert!(!b.is_locked(COLLECT));
        b.emit(BUMP, ()).await.unwrap();
        assert!(log.get().is_empty());

        // shutting one down leaves the other running
        a.shutdown().await.unwrap();
        assert_eq!(sa.stopped.load(Ordering::SeqCst), 1);
        assert_eq!(sb.stopped.load(Ordering::SeqCst), 0);
        b.emit(BUMP, ()).await.unwrap();
        assert_eq!(sb.bumps.load(Ordering::SeqCst), 3);
        b.shutdown().await.unwrap();
        assert_eq!(sb.stopped.load(Ordering::SeqCst), 1);

        // the config reports are per loaf too
        assert_eq!(a.sections().len(), 1);
        assert_eq!(b.sections().len(), 1);
        assert_eq!(a.name(), "alpha");
        assert_eq!(b.name(), "beta");
    }

    async fn many_stacks_in_parallel_keep_their_own_state() {
        let urls: Vec<String> = (0..8).map(|i| format!("pg://{i}")).collect();
        let mut tasks = Vec::new();
        for (i, url) in urls.iter().cloned().enumerate() {
            tasks.push(tokio::spawn(async move {
                let loaf = started(stack("t", &url)).await;
                for _ in 0..=i {
                    loaf.emit(BUMP, ()).await.unwrap();
                }
                let out = loaf.execute(COLLECT, Vec::new(), ()).await.unwrap();
                loaf.shutdown().await.unwrap();
                out
            }));
        }
        for (i, t) in tasks.into_iter().enumerate() {
            assert_eq!(
                t.await.unwrap(),
                [format!("t@pg://{i}"), format!("api sees {}", i + 1)]
            );
        }
    }
}
