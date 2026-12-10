//! Several instances of one slice type, with marker types: each instance is
//! its own Rust type (`Listener<Health>`, `Listener<Service>`), so it has
//! its own name, `TypeId`, `get`, `Dep` and typed dependency. This is the
//! pattern `docs/guide.md` recommends (and `parton-axum` uses for
//! `AxumSlice<I>`).

use std::marker::PhantomData;
use std::sync::{Arc, Mutex};

use sandwich::{events, slice, Dep, Error, Jam, Loaf};

macro_rules! dual {
    ($(async fn $name:ident() $body:block)*) => {$(
        mod $name {
            #[allow(unused_imports)]
            use super::*;
            #[tokio::test(flavor = "current_thread")]
            async fn current_thread() $body
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn multi_thread() $body
        }
    )*};
}

type Log = Arc<Mutex<Vec<String>>>;

/// What tells one instance from another.
pub trait Instance: Send + Sync + 'static {
    const NAME: &'static str;
}

pub struct Health;
impl Instance for Health {
    const NAME: &'static str = "listener-health";
}

pub struct Service;
impl Instance for Service {
    const NAME: &'static str = "listener-service";
}

/// One slice type, loaded twice.
pub struct Listener<I: Instance> {
    port: u16,
    log: Log,
    _i: PhantomData<I>,
}

impl<I: Instance> Listener<I> {
    fn new(port: u16, log: &Log) -> Self {
        Listener {
            port,
            log: log.clone(),
            _i: PhantomData,
        }
    }
}

#[slice(name = I::NAME)]
impl<I: Instance> Listener<I> {
    #[on(events::INITIALIZE)]
    async fn init(self: Arc<Self>) -> Result<(), Error> {
        self.log.lock().unwrap().push(format!("init {}", I::NAME));
        Ok(())
    }

    #[on(events::SHUTDOWN)]
    async fn stop(self: Arc<Self>) -> Result<(), Error> {
        self.log.lock().unwrap().push(format!("stop {}", I::NAME));
        Ok(())
    }
}

/// Depends on one instance by type, with generics written as usual, and
/// takes both as handler parameters.
pub struct Api {
    log: Log,
}

#[slice(name = "api", depends(Listener<Service>, Listener<Health>))]
impl Api {
    #[on(events::INITIALIZE)]
    async fn init(
        self: Arc<Self>,
        service: Dep<Listener<Service>>,
        health: Dep<Listener<Health>>,
    ) -> Result<(), Error> {
        self.log.lock().unwrap().push(format!(
            "init api on {} (health {})",
            service.port, health.port
        ));
        Ok(())
    }

    #[on(events::SHUTDOWN)]
    async fn stop(self: Arc<Self>) -> Result<(), Error> {
        self.log.lock().unwrap().push("stop api".into());
        Ok(())
    }
}

/// A path with a module prefix and generics, mixed with other forms.
mod nested {
    pub use super::{Health, Listener};
}

pub struct Probe;

#[slice(name = "probe", depends(nested::Listener<nested::Health>, "api"))]
impl Probe {
    #[on(events::READY)]
    async fn ready(self: Arc<Self>, loaf: Loaf) -> Result<(), Error> {
        loaf.get::<Listener<Health>>()
            .map(drop)
            .ok_or_else(|| Error::missing("health"))
    }
}

dual! {
    async fn two_instances_load_inject_and_shut_down_in_order() {
        let log = Log::default();
        let (loaf, report) = Jam::new("t")
            .slice(Probe)
            .slice(Api { log: log.clone() })
            .slice(Listener::<Health>::new(9000, &log))
            .slice(Listener::<Service>::new(8080, &log))
            .load()
            .await
            .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(loaf.get::<Listener<Health>>().unwrap().port, 9000);
        assert_eq!(loaf.get::<Listener<Service>>().unwrap().port, 8080);
        assert_eq!(
            loaf.get_named::<Listener<Service>>("listener-service").unwrap().port,
            8080
        );
        // the name must match the type too
        assert!(loaf.get_named::<Listener<Health>>("listener-service").is_none());

        loaf.start().await.unwrap();
        loaf.shutdown().await.unwrap();
        let log = log.lock().unwrap().clone();
        let at = |s: &str| log.iter().position(|l| l == s).unwrap_or_else(|| panic!("{s}: {log:?}"));
        // both listeners start before the api, and stop after it
        assert!(at("init listener-health") < at("init api on 8080 (health 9000)"));
        assert!(at("init listener-service") < at("init api on 8080 (health 9000)"));
        assert!(at("stop api") < at("stop listener-health"));
        assert!(at("stop api") < at("stop listener-service"));
    }

    async fn a_missing_instance_fails_only_its_dependents() {
        let log = Log::default();
        let (loaf, report) = Jam::new("t")
            .slice(Api { log: log.clone() })
            .slice(Listener::<Health>::new(9000, &log))
            .load()
            .await
            .unwrap();
        assert_eq!(
            report.failure("api").unwrap().to_string(),
            format!(
                "Missing required dependency - {}",
                std::any::type_name::<Listener<Service>>()
            )
        );
        assert!(loaf.get::<Listener<Health>>().is_some());
    }
}
