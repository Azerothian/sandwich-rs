//! Config sections: `#[derive(Section)]`, the jam's env source, precedence,
//! load failures and secrets.
#![cfg(feature = "macros")]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use sandwich::config::{parse_duration, EnvValue};
use sandwich::{
    events, Ctx, Error, FromEnv, Jam, LoadError, Registrar, Secret, Section, SectionError, Slice,
};

#[derive(Debug, Clone, PartialEq, Section)]
#[section(name = "http", prefix = "HTTP_")]
struct Http {
    #[env("PORT", default = 8080)]
    port: u16,
    #[env("TIMEOUT", default = "30s")]
    timeout: Duration,
    #[env("ORIGINS", separator = "|")]
    origins: Vec<String>,
    #[env("PROXY")]
    proxy: Option<String>,
    #[env("HOST", default = "localhost")]
    host: String,
    retries: u32,
}

#[derive(Debug, Clone, Section)]
struct Db {
    #[env("DB_URL")]
    url: String,
    #[env("DB_PASSWORD")]
    password: Secret<String>,
    #[env("DB_POOL", default = 4)]
    pool: u32,
}

/// Slice defaults for a section.
type Defaults<T> = Arc<dyn Fn(&mut T) + Send + Sync>;

/// A slice that declares a section, with optional defaults.
struct Needs<T> {
    name: &'static str,
    defaults: Option<Defaults<T>>,
}

impl<T: FromEnv> Needs<T> {
    fn new(name: &'static str) -> Self {
        Needs {
            name,
            defaults: None,
        }
    }
    fn with_defaults(name: &'static str, f: impl Fn(&mut T) + Send + Sync + 'static) -> Self {
        Needs {
            name,
            defaults: Some(Arc::new(f)),
        }
    }
}

impl<T: FromEnv> Slice for Needs<T> {
    fn name(&self) -> &str {
        self.name
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        match &self.defaults {
            Some(f) => {
                let f = f.clone();
                r.section_defaults::<T>(move |t| f(t));
            }
            None => {
                r.section::<T>();
            }
        }
    }
}

fn jam() -> Jam {
    Jam::new("test").isolated_env()
}

async fn http(jam: Jam) -> Arc<Http> {
    let (loaf, report) = load(jam.slice(Needs::<Http>::new("web"))).await;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    loaf.section::<Http>().unwrap()
}

dual! {
    async fn field_defaults_apply_when_unset() {
        let h = http(jam()).await;
        assert_eq!(
            *h,
            Http {
                port: 8080,
                timeout: Duration::from_secs(30),
                origins: vec![],
                proxy: None,
                host: "localhost".into(),
                retries: 0,
            }
        );
    }

    async fn env_values_are_parsed() {
        let h = http(jam().with_envs([
            ("HTTP_PORT", "9000"),
            ("HTTP_TIMEOUT", "500ms"),
            ("HTTP_ORIGINS", "a.com | b.com||"),
            ("HTTP_PROXY", "proxy:3128"),
        ]))
        .await;
        assert_eq!(h.port, 9000);
        assert_eq!(h.timeout, Duration::from_millis(500));
        assert_eq!(h.origins, v(&["a.com", "b.com"]));
        assert_eq!(h.proxy.as_deref(), Some("proxy:3128"));
    }

    async fn empty_value_counts_as_unset() {
        let h = http(jam().with_env("HTTP_PORT", "")).await;
        assert_eq!(h.port, 8080);
    }

    // precedence, low to high: field default, slice defaults, env, app code
    async fn slice_defaults_override_field_defaults() {
        let (loaf, report) = load(jam().slice(Needs::<Http>::with_defaults("web", |h| {
            h.port = 3000;
            h.host = "slice".into();
        })))
        .await;
        assert!(report.failures.is_empty());
        let h = loaf.section::<Http>().unwrap();
        assert_eq!((h.port, h.host.as_str()), (3000, "slice"));
    }

    async fn env_overrides_slice_defaults() {
        let (loaf, _) = load(
            jam()
                .with_env("HTTP_PORT", "9000")
                .slice(Needs::<Http>::with_defaults("web", |h| {
                    h.port = 3000;
                    h.host = "slice".into();
                })),
        )
        .await;
        let h = loaf.section::<Http>().unwrap();
        assert_eq!((h.port, h.host.as_str()), (9000, "slice"));
    }

    async fn app_code_overrides_env() {
        let (loaf, _) = load(
            jam()
                .with_env("HTTP_PORT", "9000")
                .configure::<Http>(|h| h.port = 1)
                .configure::<Http>(|h| h.port += 1)
                .slice(Needs::<Http>::with_defaults("web", |h| h.port = 3000)),
        )
        .await;
        assert_eq!(loaf.section::<Http>().unwrap().port, 2);
    }

    async fn slice_defaults_run_in_input_order() {
        let (loaf, _) = load(
            jam()
                .slice(Needs::<Http>::with_defaults("a", |h| h.host.push('a')))
                .slice(Needs::<Http>::with_defaults("b", |h| h.host.push('b'))),
        )
        .await;
        assert_eq!(loaf.section::<Http>().unwrap().host, "localhostab");
    }

    async fn sections_are_read_once_and_cached() {
        let (loaf, _) = load(jam().slice(Needs::<Http>::new("web"))).await;
        let a = loaf.section::<Http>().unwrap();
        let b = loaf.section::<Http>().unwrap();
        assert!(Arc::ptr_eq(&a, &b));
    }

    async fn missing_required_variable_fails_the_declaring_slice() {
        let (loaf, report) = load(
            jam()
                .with_env("DB_PASSWORD", "pw")
                .slice(Needs::<Db>::new("db"))
                .slice(TestSlice::new("other")),
        )
        .await;
        assert_eq!(report.loaded, ["other"]);
        let Some(LoadError::Section { slice, error }) = report.failure("db") else {
            panic!("expected a section failure: {:?}", report.failures);
        };
        assert_eq!(slice, "db");
        assert_eq!(error.section, "Db");
        assert_eq!(error.variable.as_deref(), Some("DB_URL"));
        let msg = report.failure("db").unwrap().to_string();
        assert!(msg.contains("db") && msg.contains("Db") && msg.contains("DB_URL"), "{msg}");
        assert!(loaf.get::<Needs<Db>>().is_none());
    }

    async fn bad_value_is_a_load_failure_not_a_panic() {
        let (_, report) = load(jam().with_env("HTTP_PORT", "eighty").slice(Needs::<Http>::new("web"))).await;
        let Some(LoadError::Section { error, .. }) = report.failure("web") else {
            panic!("expected a section failure: {:?}", report.failures);
        };
        assert_eq!(error.variable.as_deref(), Some("HTTP_PORT"));
        assert!(error.message.contains("\"eighty\""), "{}", error.message);
    }

    async fn every_declaring_slice_fails_and_dependents_cascade() {
        let (_, report) = load(
            jam()
                .with_env("HTTP_TIMEOUT", "soon")
                .slice(Needs::<Http>::new("a"))
                .slice(Needs::<Http>::new("b"))
                .slice(TestSlice::new("c").dep("a"))
                .slice(TestSlice::new("d")),
        )
        .await;
        assert_eq!(report.loaded, ["d"]);
        assert!(matches!(report.failure("a"), Some(LoadError::Section { .. })));
        assert!(matches!(report.failure("b"), Some(LoadError::Section { .. })));
        assert!(matches!(report.failure("c"), Some(LoadError::MissingDependency { .. })));
    }

    async fn undeclared_section_is_read_lazily_and_errors() {
        let (loaf, report) = load(jam().slice(TestSlice::new("plain"))).await;
        assert!(report.failures.is_empty());
        let err = loaf.section::<Db>().unwrap_err();
        assert!(matches!(&err, Error::Section(SectionError { variable: Some(v), .. }) if v == "DB_URL"), "{err}");

        let (loaf, _) = load(jam().with_env("HTTP_PORT", "1")).await;
        assert_eq!(loaf.section::<Http>().unwrap().port, 1);
    }

    async fn lazy_sections_take_app_overrides() {
        let (loaf, _) = load(jam().configure::<Http>(|h| h.port = 7)).await;
        assert_eq!(loaf.section::<Http>().unwrap().port, 7);
    }

    async fn panicking_defaults_are_a_load_failure() {
        let (_, report) = load(jam().slice(Needs::<Http>::with_defaults("web", |_| panic!("nope")))).await;
        let msg = report.failure("web").expect("failed").to_string();
        assert!(msg.contains("panicked") && msg.contains("nope"), "{msg}");
    }

    // a panicking reader fails the declaring slice instead of panicking load()
    async fn a_panicking_from_env_is_a_load_failure() {
        let (_, report) = load(jam().slice(Needs::<PanicsInFromEnv>::new("p")).slice(TestSlice::new("ok"))).await;
        assert_eq!(report.loaded, ["ok"]);
        let msg = report.failure("p").expect("failed").to_string();
        assert!(msg.contains("section reader") && msg.contains("panicked"), "{msg}");
    }

    async fn a_panicking_parse_env_is_a_load_failure() {
        let (_, report) = load(jam().with_env("LEVEL", "hunter2").slice(Needs::<Levels>::new("p"))).await;
        let msg = report.failure("p").expect("failed").to_string();
        assert!(msg.contains("panicked"), "{msg}");
        assert!(!msg.contains("hunter2"), "{msg}");
    }

    async fn a_panicking_default_expression_is_a_load_failure() {
        let (_, report) = load(jam().slice(Needs::<PanicsInDefault>::new("p"))).await;
        let msg = report.failure("p").expect("failed").to_string();
        assert!(msg.contains("panicked"), "{msg}");
    }

    async fn a_panicking_reader_read_lazily_is_an_error() {
        let (loaf, _) = load(jam()).await;
        assert!(matches!(loaf.section::<PanicsInFromEnv>(), Err(Error::Section(_))));
    }

    // a slice dropped for a missing dependency adds no defaults, and isn't
    // failed for the section either
    async fn dropped_slices_add_no_section_defaults() {
        let (loaf, report) = load(
            jam()
                .slice(DependsOnMissing)
                .slice(Needs::<Http>::new("web")),
        )
        .await;
        assert!(matches!(report.failure("needs-missing"), Some(LoadError::MissingDependency { .. })));
        assert_eq!(loaf.section::<Http>().unwrap().host, "localhost");

        let (_, report) = load(jam().with_env("HTTP_PORT", "bad").slice(DependsOnMissing)).await;
        assert!(matches!(report.failure("needs-missing"), Some(LoadError::MissingDependency { .. })));
    }

    async fn handlers_take_a_section_parameter() {
        let log = Log::new();
        let l = log.clone();
        struct Web(Log);
        impl Slice for Web {
            fn name(&self) -> &str { "web" }
            fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
                r.section::<Http>();
                r.handle(events::READY, Self::ready);
            }
        }
        impl Web {
            async fn ready(self: Arc<Self>, http: Section<Http>) -> Result<(), Error> {
                self.0.push(&format!("port {}", http.port));
                Ok(())
            }
        }
        let (loaf, _) = load(jam().with_env("HTTP_PORT", "81").slice(Web(l))).await;
        loaf.start().await.unwrap();
        assert_eq!(log.get(), ["port 81"]);
    }

    async fn a_missing_section_parameter_fails_the_call() {
        let (loaf, _) = load(jam().slice(TestSlice::new("s").on_signal(events::READY, |cx: Ctx| async move {
            let db: Section<Db> = sandwich::FromCall::<()>::from_call(&cx.loaf, &cx.args)?;
            let _ = db.pool;
            Ok(())
        })))
        .await;
        let err = loaf.ready().await.unwrap_err();
        assert!(err.to_string().contains("DB_URL"), "{err}");
    }

    // parallel tests each see their own values; the process env is untouched
    async fn env_overrides_are_isolated_between_jams() {
        let tasks: Vec<_> = (0..16u16)
            .map(|i| {
                tokio::spawn(async move {
                    let (loaf, _) = Jam::new("t")
                        .with_env("HTTP_PORT", (1000 + i).to_string())
                        .slice(Needs::<Http>::new("web"))
                        .load()
                        .await
                        .unwrap();
                    tokio::task::yield_now().await;
                    (i, loaf.section::<Http>().unwrap().port)
                })
            })
            .collect();
        for t in tasks {
            let (i, port) = t.await.unwrap();
            assert_eq!(port, 1000 + i);
        }
        assert!(std::env::var("HTTP_PORT").is_err());
    }
}

/// `without_env` hides a process variable, and `isolated_env` ignores the
/// process environment. `PATH` is always set, so no test has to set it.
#[test]
fn env_source_reads_process_env_unless_hidden() {
    let env = sandwich::Env::process();
    assert!(env.get("PATH").is_some());
    let mut hidden = sandwich::Env::process();
    hidden.remove("PATH");
    assert!(hidden.get("PATH").is_none());
    assert!(sandwich::Env::isolated().get("PATH").is_none());
    let mut set = sandwich::Env::isolated();
    set.set("PATH", "/x");
    assert_eq!(set.get("PATH").as_deref(), Some("/x"));
}

#[test]
fn secret_values_never_print() {
    let env = {
        let mut e = sandwich::Env::isolated();
        e.set("DB_URL", "postgres://db")
            .set("DB_PASSWORD", "hunter2");
        e
    };
    let db = Db::from_env(&env).unwrap();
    assert_eq!(db.password.expose(), "hunter2");
    let debug = format!("{db:?}");
    assert!(!debug.contains("hunter2"), "{debug}");
    assert!(debug.contains("postgres://db"), "{debug}");
    // the env source's Debug lists names only
    let env_debug = format!("{env:?}");
    assert!(
        !env_debug.contains("hunter2") && env_debug.contains("DB_PASSWORD"),
        "{env_debug}"
    );
}

#[test]
fn bad_secret_value_is_not_echoed() {
    #[derive(Debug, Section)]
    struct Key {
        #[env("KEY")]
        key: Secret<u64>,
    }
    let mut env = sandwich::Env::isolated();
    env.set("KEY", "hunter2");
    let err = Key::from_env(&env).unwrap_err();
    assert_eq!(err.variable.as_deref(), Some("KEY"));
    assert!(!err.to_string().contains("hunter2"), "{err}");
    assert!(err.to_string().contains("secret"), "{err}");
}

#[test]
fn durations_take_seconds_or_a_unit() {
    let d = |s| parse_duration(s);
    assert_eq!(d("30"), Ok(Duration::from_secs(30)));
    assert_eq!(d("30s"), Ok(Duration::from_secs(30)));
    assert_eq!(d("500ms"), Ok(Duration::from_millis(500)));
    assert_eq!(d("5m"), Ok(Duration::from_secs(300)));
    assert_eq!(d("1h"), Ok(Duration::from_secs(3600)));
    assert_eq!(d(" 2d "), Ok(Duration::from_secs(2 * 86400)));
    for bad in ["", "s", "1.5s", "10x", "-1", "1 h m"] {
        assert!(d(bad).is_err(), "{bad:?}");
    }
    assert!(d(&format!("{}d", u64::MAX)).is_err());
}

#[test]
fn bools_take_common_spellings() {
    for t in ["true", "1", "YES", "On"] {
        assert_eq!(bool::parse_env(t), Ok(true), "{t}");
    }
    for f in ["false", "0", "no", "OFF"] {
        assert_eq!(bool::parse_env(f), Ok(false), "{f}");
    }
    assert!(bool::parse_env("maybe").is_err());
}

#[test]
fn list_errors_name_the_item() {
    #[derive(Debug, Section)]
    struct Ports {
        #[env("PORTS", default = "1,2")]
        ports: Vec<u16>,
    }
    assert_eq!(
        Ports::from_env(&sandwich::Env::isolated()).unwrap().ports,
        [1, 2]
    );
    let mut env = sandwich::Env::isolated();
    env.set("PORTS", "80,http,443");
    let err = Ports::from_env(&env).unwrap_err();
    assert!(
        err.message.contains("item 2") && err.message.contains("\"http\""),
        "{err}"
    );
}

#[test]
fn a_bad_string_default_is_an_error_not_a_panic() {
    #[derive(Debug, Section)]
    struct Bad {
        #[env("BAD_PORT", default = "eighty")]
        port: u16,
    }
    let err = Bad::from_env(&sandwich::Env::isolated()).unwrap_err();
    assert_eq!(err.variable.as_deref(), Some("BAD_PORT"));
}

/// A hand-written section whose reader panics.
struct PanicsInFromEnv;
impl FromEnv for PanicsInFromEnv {
    fn from_env(_: &sandwich::Env) -> Result<Self, SectionError> {
        panic!("from_env unwrapped a None")
    }
    fn apply_env(&mut self, _: &sandwich::Env) -> Result<(), SectionError> {
        Ok(())
    }
}

/// A field type whose parser panics, with the value in the message.
struct Level;
impl EnvValue for Level {
    fn parse_env(s: &str) -> Result<Self, String> {
        panic!("bad level {s}")
    }
}

#[derive(Section)]
struct Levels {
    #[env("LEVEL")]
    _level: Level,
}

fn exploding_default() -> u16 {
    panic!("no default today")
}

#[derive(Section)]
struct PanicsInDefault {
    #[env("UNSET_PORT", default = exploding_default())]
    _port: u16,
}

/// Sets a section default, but requires a slice that is never loaded.
struct DependsOnMissing;
impl Slice for DependsOnMissing {
    fn name(&self) -> &str {
        "needs-missing"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.depends("missing");
        r.section_defaults::<Http>(|h| h.host = "dropped".into());
    }
}
