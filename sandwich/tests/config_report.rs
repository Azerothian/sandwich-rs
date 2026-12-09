//! Config round 2: aliases, field metadata, the section registry with value
//! sources, env layers and the aggregated error report.
#![cfg(feature = "macros")]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use sandwich::config::{
    describe_errors, format_duration, parse_duration, ConfigErrors, FieldInfo, FieldValue,
    ValueKind, ValueSource,
};
use sandwich::{Env, FromEnv, Jam, LoadError, Registrar, Secret, Section, SectionError, Slice};

/// A database section, renamed to `APP_*` with the old names as aliases.
#[derive(Debug, Clone, Section)]
#[section(name = "db", prefix = "APP_")]
struct Db {
    /// Where the database is.
    ///
    /// A URL.
    #[env("DATABASE_URL", alias = "DATABASE_URL", alias = "DB_URL")]
    url: String,
    /// The password.
    #[env("DB_PASSWORD", default = "")]
    password: Secret<String>,
    #[env("DB_POOL", default = 4)]
    pool: u32,
    #[env("DB_TIMEOUT", default = "30s")]
    timeout: Duration,
    #[env("DB_REPLICAS", separator = ";")]
    replicas: Vec<String>,
    #[env("DB_DEBUG")]
    debug: Option<bool>,
}

/// A section with several bad values, to check they are all reported.
#[derive(Debug, Section)]
#[section(name = "many")]
struct Many {
    #[env("MANY_PORT")]
    _port: u16,
    #[env("MANY_FLAG")]
    _flag: bool,
    #[env("MANY_KEY")]
    _key: Secret<u64>,
    #[env("MANY_OK", default = 1)]
    _ok: u8,
}

/// Slice defaults for a section.
type Defaults<T> = Arc<dyn Fn(&mut T) + Send + Sync>;

/// A slice that declares `T`, with optional defaults.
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

fn field<'a>(
    report: &'a sandwich::config::SectionReport,
    name: &str,
) -> &'a sandwich::config::FieldReport {
    report
        .fields
        .iter()
        .find(|f| f.info.field == name)
        .unwrap_or_else(|| panic!("no field {name}"))
}

fn isolated(vars: &[(&str, &str)]) -> Env {
    let mut env = Env::isolated();
    for (k, v) in vars {
        env.set(*k, *v);
    }
    env
}

// ----- aliases --------------------------------------------------------------

#[test]
fn an_alias_is_read_when_the_canonical_name_is_unset() {
    let db = Db::from_env(&isolated(&[("DB_URL", "postgres://old")])).unwrap();
    assert_eq!(db.url, "postgres://old");
    let db = Db::from_env(&isolated(&[("DATABASE_URL", "postgres://mid")])).unwrap();
    assert_eq!(db.url, "postgres://mid");
}

#[test]
fn the_canonical_name_wins_over_an_alias() {
    let env = isolated(&[
        ("APP_DATABASE_URL", "postgres://new"),
        ("DATABASE_URL", "postgres://mid"),
        ("DB_URL", "postgres://old"),
    ]);
    assert_eq!(Db::from_env(&env).unwrap().url, "postgres://new");
    // and aliases in the order given
    let env = isolated(&[
        ("DATABASE_URL", "postgres://mid"),
        ("DB_URL", "postgres://old"),
    ]);
    assert_eq!(Db::from_env(&env).unwrap().url, "postgres://mid");
}

#[test]
fn aliases_apply_over_slice_defaults_too() {
    let mut db = Db::from_env(&isolated(&[("APP_DATABASE_URL", "x")])).unwrap();
    db.url = "slice".into();
    db.apply_env(&isolated(&[("DB_URL", "postgres://old")]))
        .unwrap();
    assert_eq!(db.url, "postgres://old");
}

#[test]
fn a_bad_alias_value_names_the_alias_and_missing_names_all() {
    #[derive(Debug, Section)]
    struct Port {
        #[env("NEW_PORT", alias = "OLD_PORT")]
        _port: u16,
    }
    let err = Port::from_env(&isolated(&[("OLD_PORT", "eighty")])).unwrap_err();
    assert_eq!(err.variable.as_deref(), Some("OLD_PORT"));
    let err = Port::from_env(&Env::isolated()).unwrap_err();
    assert_eq!(err.variable.as_deref(), Some("NEW_PORT"));
    assert!(err.to_string().contains("`OLD_PORT`"), "{err}");
}

/// The canonical name in a lower layer loses to an alias in a higher one: a
/// deployment still setting the old name beats a stale `.env`.
#[test]
fn layer_order_wins_over_name_order() {
    let mut env = Env::isolated();
    env.add_dotenv_vars(".env", [("APP_DATABASE_URL", "postgres://stale-file")]);
    env.set("DB_URL", "postgres://deploy");
    assert_eq!(Db::from_env(&env).unwrap().url, "postgres://deploy");
    assert_eq!(
        env.source_any(&["APP_DATABASE_URL", "DATABASE_URL", "DB_URL"]),
        Some(ValueSource::WithEnv {
            name: "DB_URL".into()
        })
    );
    // within one layer the canonical name still wins
    env.set("APP_DATABASE_URL", "postgres://new");
    assert_eq!(Db::from_env(&env).unwrap().url, "postgres://new");
    // an empty canonical value in a higher layer hides that name below,
    // but an alias in a lower layer can still supply the value
    let mut env = Env::isolated();
    env.set("APP_DATABASE_URL", "");
    env.add_dotenv_vars(
        ".env",
        [("APP_DATABASE_URL", "x"), ("DB_URL", "postgres://alias")],
    );
    assert_eq!(
        env.get_any(&["APP_DATABASE_URL", "DB_URL"]),
        Some(("DB_URL", "postgres://alias".into()))
    );
}

/// The process environment (`PATH`, always set) beats a canonical name in
/// a `.env` file when `PATH` is the alias.
#[test]
fn an_alias_in_the_process_beats_the_canonical_name_in_a_file() {
    #[derive(Debug, Section)]
    struct Search {
        #[env("SW_TEST_SEARCH_PATH", alias = "PATH")]
        path: String,
    }
    let mut env = Env::process();
    env.add_dotenv_vars(".env", [("SW_TEST_SEARCH_PATH", "/from-file")]);
    let search = Search::from_env(&env).unwrap();
    assert_ne!(search.path, "/from-file");
    assert_eq!(
        env.source_any(&["SW_TEST_SEARCH_PATH", "PATH"]),
        Some(ValueSource::Env {
            name: "PATH".into()
        })
    );
}

// ----- field metadata -------------------------------------------------------

#[test]
fn the_derive_lists_every_env_field() {
    let fields = Db::fields();
    let names: Vec<_> = fields.iter().map(|f| f.field).collect();
    assert_eq!(
        names,
        ["url", "password", "pool", "timeout", "replicas", "debug"]
    );

    let url = &fields[0];
    assert_eq!(url.section, "db");
    assert_eq!(url.variable, "APP_DATABASE_URL");
    // aliases are used as written: the prefix doesn't apply
    assert_eq!(url.aliases, ["DATABASE_URL", "DB_URL"]);
    assert!(url.required && !url.secret);
    assert_eq!(url.default, None);
    assert_eq!(url.kind, ValueKind::Text);
    assert_eq!(url.doc, "Where the database is.\n\nA URL.");
    assert!(url.reads("DB_URL") && !url.reads("APP_DB_URL"));

    let password = &fields[1];
    assert!(password.secret && !password.required);
    // a secret's default is never shown
    assert_eq!(password.default, Some("***"));
    assert_eq!(password.kind, ValueKind::Text);

    assert_eq!(fields[2].default, Some("4"));
    assert_eq!(fields[2].kind, ValueKind::Int);
    assert_eq!(fields[3].default, Some("30s"));
    assert_eq!(fields[3].kind, ValueKind::Time);
    assert_eq!(fields[4].kind, ValueKind::List);
    assert_eq!(fields[4].separator, Some(";"));
    assert!(!fields[4].required);
    assert_eq!(fields[5].kind, ValueKind::Bool);
    assert!(!fields[5].required);
    assert_eq!(fields[5].doc, "");
}

/// A hand-written section that lists its own fields.
struct Hand {
    port: u16,
}

impl FromEnv for Hand {
    fn section_name() -> &'static str {
        "hand"
    }
    fn from_env(env: &Env) -> Result<Self, SectionError> {
        Ok(Hand {
            port: sandwich::config::read_any(env, "hand", &["HAND_PORT", "PORT"])?.unwrap_or(80),
        })
    }
    fn apply_env(&mut self, env: &Env) -> Result<(), SectionError> {
        if let Some(p) = sandwich::config::read_any(env, "hand", &["HAND_PORT", "PORT"])? {
            self.port = p;
        }
        Ok(())
    }
    fn fields() -> &'static [FieldInfo] {
        const FIELDS: &[FieldInfo] = &[FieldInfo::new("hand", "port", "HAND_PORT")
            .with_aliases(&["PORT"])
            .with_default("80")
            .with_kind(ValueKind::Int)];
        FIELDS
    }
    fn field_values(&self) -> Vec<FieldValue> {
        vec![FieldValue::of::<u16>(Some(self.port.to_string()))]
    }
}

/// A hand-written section that lists nothing (the pre-round-2 shape).
struct Bare;
impl FromEnv for Bare {
    fn section_name() -> &'static str {
        "Bare"
    }
    fn from_env(env: &Env) -> Result<Self, SectionError> {
        match env.get("BARE") {
            Some(_) => Ok(Bare),
            None => Err(SectionError::missing("Bare", "BARE")),
        }
    }
    fn apply_env(&mut self, _: &Env) -> Result<(), SectionError> {
        Ok(())
    }
}

/// A field type with both `Display` and `Debug` and no `to_env`.
#[derive(Debug, Clone, PartialEq)]
struct Shown(u8);
impl std::fmt::Display for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "display-{}", self.0)
    }
}
impl sandwich::config::EnvValue for Shown {
    fn parse_env(s: &str) -> Result<Self, String> {
        s.parse().map(Shown).map_err(|_| "a number".into())
    }
}

/// Only `Debug`.
#[derive(Debug, Clone, PartialEq)]
struct DebugOnly(u8);
impl sandwich::config::EnvValue for DebugOnly {
    fn parse_env(s: &str) -> Result<Self, String> {
        s.parse().map(DebugOnly).map_err(|_| "a number".into())
    }
}

#[derive(Debug, Section)]
struct Custom {
    #[env("SHOWN", default = "1")]
    shown: Shown,
    #[env("DEBUG_ONLY", default = "2")]
    debug_only: DebugOnly,
    #[env("TOKEN", default = "changeme")]
    token: Secret<String>,
    #[env("TOKENS", default = "a,b")]
    tokens: Vec<Secret<String>>,
}

#[test]
fn values_use_display_before_debug() {
    let c = Custom::from_env(&Env::isolated()).unwrap();
    let values: Vec<_> = c
        .field_values()
        .iter()
        .map(|v| v.text().map(str::to_string))
        .collect();
    assert_eq!(
        values,
        [
            Some("display-1".to_string()),
            Some("DebugOnly(2)".to_string()),
            Some("***".to_string()),
            Some("***".to_string()),
        ]
    );
}

#[test]
fn a_secret_default_is_never_shown() {
    let fields = Custom::fields();
    assert_eq!(fields[2].default, Some("***"));
    assert_eq!(fields[3].default, Some("***"));
    assert_eq!(fields[0].default, Some("1"));
    let all = format!("{fields:?}");
    assert!(!all.contains("changeme") && !all.contains("a,b"), "{all}");
}

#[test]
fn hand_written_sections_default_to_no_fields_and_one_error() {
    assert!(Bare::fields().is_empty());
    assert!(Bare.field_values().is_empty());
    assert_eq!(
        Bare::check(&Env::isolated()),
        [SectionError::missing("Bare", "BARE")]
    );
    assert!(Bare::check(&isolated(&[("BARE", "1")])).is_empty());
}

// ----- aggregated errors ----------------------------------------------------

#[test]
fn check_reports_every_bad_field_without_secrets() {
    let env = isolated(&[("MANY_FLAG", "maybe"), ("MANY_KEY", "hunter2")]);
    let errors = Many::check(&env);
    let vars: Vec<_> = errors
        .iter()
        .map(|e| e.variable.as_deref().unwrap())
        .collect();
    assert_eq!(vars, ["MANY_PORT", "MANY_FLAG", "MANY_KEY"]);
    let text = describe_errors(&errors);
    assert!(
        text.starts_with("the configuration is invalid:\n  - "),
        "{text}"
    );
    assert_eq!(text.lines().count(), 4, "{text}");
    assert!(!text.contains("hunter2"), "{text}");
    assert!(text.contains("\"maybe\""), "{text}");
    // the first error is what from_env returns
    assert_eq!(Many::from_env(&env).err().as_ref(), errors.first());
}

#[test]
fn durations_format_the_way_they_parse() {
    for (d, s) in [
        (Duration::from_secs(30), "30s"),
        (Duration::from_secs(90), "90s"),
        (Duration::from_secs(300), "5m"),
        (Duration::from_secs(7200), "2h"),
        (Duration::from_secs(86400), "1d"),
        (Duration::from_millis(1500), "1500ms"),
        (Duration::ZERO, "0s"),
    ] {
        assert_eq!(format_duration(d), s);
        assert_eq!(parse_duration(s), Ok(d));
    }
}

// ----- env layers -----------------------------------------------------------

/// `PATH` is always set in the process, so no test has to set it.
#[test]
fn layers_with_env_then_process_then_dotenv() {
    let mut env = Env::process();
    env.add_dotenv_vars(".env", [("PATH", "/from-file"), ("ONLY_IN_FILE", "f")]);
    assert_ne!(env.get("PATH").as_deref(), Some("/from-file"));
    assert_eq!(
        env.source("PATH"),
        Some(ValueSource::Env {
            name: "PATH".into()
        })
    );
    assert_eq!(env.get("ONLY_IN_FILE").as_deref(), Some("f"));
    assert_eq!(
        env.source("ONLY_IN_FILE"),
        Some(ValueSource::DotEnv {
            file: ".env".into(),
            name: "ONLY_IN_FILE".into()
        })
    );
    env.set("PATH", "/override");
    assert_eq!(env.get("PATH").as_deref(), Some("/override"));
    assert_eq!(
        env.source("PATH"),
        Some(ValueSource::WithEnv {
            name: "PATH".into()
        })
    );
    env.remove("ONLY_IN_FILE");
    assert_eq!(env.get("ONLY_IN_FILE"), None);
    assert_eq!(env.source("ONLY_IN_FILE"), None);
}

#[test]
fn isolation_hides_the_process_but_not_dotenv_files() {
    let mut env = Env::isolated();
    env.add_dotenv_vars("a.env", [("PATH", "/from-a"), ("X", "a")]);
    env.add_dotenv_vars("b.env", [("X", "b"), ("Y", "b")]);
    assert_eq!(env.get("PATH").as_deref(), Some("/from-a"));
    // the first file loaded wins
    assert_eq!(env.get("X").as_deref(), Some("a"));
    assert_eq!(env.get("Y").as_deref(), Some("b"));
    assert_eq!(env.names(), ["PATH", "X", "Y"]);
    assert_eq!(
        env.dotenv_files(),
        [std::path::PathBuf::from("a.env"), "b.env".into()]
    );
    let debug = format!("{env:?}");
    assert!(
        debug.contains("a.env") && !debug.contains("/from-a"),
        "{debug}"
    );
}

#[test]
fn an_empty_value_in_a_higher_layer_counts_as_unset() {
    let mut env = Env::isolated();
    env.add_dotenv_vars(".env", [("X", "file")]);
    env.set("X", "");
    assert_eq!(env.get("X"), None);
    assert!(!env.names().contains(&"X".to_string()));
}

// ----- the registry ---------------------------------------------------------

dual! {
    async fn the_registry_lists_each_field_with_its_source() {
        let (loaf, report) = load(
            jam()
                .env({
                    let mut env = Env::isolated();
                    env.set("DB_URL", "postgres://old")
                        .set("APP_DB_PASSWORD", "hunter2");
                    env.add_dotenv_vars(".env.test", [("APP_DB_TIMEOUT", "5m")]);
                    env
                })
                .configure::<Db>(|d| d.debug = Some(true))
                .slice(Needs::<Db>::with_defaults("db", |d| d.pool = 8))
                .slice(Needs::<Db>::new("other")),
        )
        .await;
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        let sections = loaf.sections();
        assert_eq!(sections.len(), 1);
        let db = &sections[0];
        assert_eq!((db.name, db.is_ok()), ("db", true));
        assert_eq!(db.declared_by, ["db", "other"]);
        assert!(db.type_name.ends_with("Db"), "{}", db.type_name);

        let url = field(db, "url");
        assert_eq!(url.value.as_deref(), Some("postgres://old"));
        assert_eq!(url.source, ValueSource::WithEnv { name: "DB_URL".into() });
        assert_eq!(url.alias_in_use(), Some("DB_URL"));

        let password = field(db, "password");
        assert_eq!(password.value.as_deref(), Some("***"));
        assert_eq!(password.alias_in_use(), None);

        let pool = field(db, "pool");
        assert_eq!(pool.value.as_deref(), Some("8"));
        assert_eq!(pool.source, ValueSource::SliceDefault { slice: "db".into() });

        let timeout = field(db, "timeout");
        assert_eq!(timeout.value.as_deref(), Some("5m"));
        assert_eq!(
            timeout.source,
            ValueSource::DotEnv { file: ".env.test".into(), name: "APP_DB_TIMEOUT".into() }
        );

        let replicas = field(db, "replicas");
        assert_eq!((replicas.value.as_deref(), &replicas.source), (None, &ValueSource::Default));

        let debug = field(db, "debug");
        assert_eq!((debug.value.as_deref(), &debug.source), (Some("true"), &ValueSource::Code));

        // no secret anywhere in the report
        let all = format!("{sections:?}");
        assert!(!all.contains("hunter2"), "{all}");
    }

    async fn a_value_equal_to_its_default_still_reports_the_env() {
        let (loaf, _) = load(
            jam()
                .with_envs([("APP_DATABASE_URL", "x"), ("APP_DB_POOL", "4"), ("APP_DB_TIMEOUT", "30s")])
                .slice(Needs::<Db>::new("db")),
        )
        .await;
        let sections = loaf.sections();
        let db = &sections[0];
        let pool = field(db, "pool");
        assert_eq!(pool.value.as_deref(), Some("4"));
        assert_eq!(pool.source, ValueSource::WithEnv { name: "APP_DB_POOL".into() });
        assert_eq!(field(db, "timeout").source, ValueSource::WithEnv { name: "APP_DB_TIMEOUT".into() });
        assert_eq!(field(db, "url").alias_in_use(), None);
    }

    async fn the_process_environment_is_reported_as_env() {
        #[derive(Debug, Section)]
        struct Path {
            #[env("PATH")]
            _path: String,
        }
        let (loaf, _) = load(Jam::new("test").slice(Needs::<Path>::new("p"))).await;
        let sections = loaf.sections();
        let report = &sections[0];
        assert_eq!(report.fields[0].source, ValueSource::Env { name: "PATH".into() });
        assert!(report.fields[0].value.is_some());
    }

    async fn a_secret_changed_by_code_is_reported_as_code() {
        let (loaf, _) = load(
            jam()
                .with_envs([("APP_DATABASE_URL", "x"), ("APP_DB_PASSWORD", "hunter2")])
                .configure::<Db>(|d| d.password = Secret::new("other".into()))
                .slice(Needs::<Db>::new("db")),
        )
        .await;
        let sections = loaf.sections();
        let password = field(&sections[0], "password");
        assert_eq!((password.value.as_deref(), &password.source), (Some("***"), &ValueSource::Code));
    }

    async fn sections_read_after_load_join_the_registry() {
        let loaf = load(jam().with_env("HAND_PORT", "81")).await.0;
        assert!(loaf.sections().is_empty());
        assert_eq!(loaf.section::<Hand>().unwrap().port, 81);
        assert!(loaf.section::<Bare>().is_err());
        let sections = loaf.sections();
        let names: Vec<_> = sections.iter().map(|s| s.name).collect();
        assert_eq!(names, ["hand", "Bare"]);
        assert!(sections[0].declared_by.is_empty());
        assert_eq!(sections[0].fields[0].value.as_deref(), Some("81"));
        assert_eq!(sections[0].fields[0].source, ValueSource::WithEnv { name: "HAND_PORT".into() });
        assert!(sections[1].fields.is_empty());
        assert_eq!(loaf.config_errors(), [SectionError::missing("Bare", "BARE")]);
    }

    async fn a_failed_section_lists_every_error_once() {
        let (loaf, report) = load(
            jam()
                .with_envs([("MANY_FLAG", "maybe"), ("MANY_KEY", "hunter2")])
                .slice(Needs::<Many>::new("a"))
                .slice(Needs::<Many>::new("b"))
                .slice(TestSlice::new("c").dep("a")),
        )
        .await;
        assert_eq!(report.failures.len(), 3);
        assert!(matches!(report.failure("c"), Some(LoadError::MissingDependency { .. })));
        // one per section, not per slice, and no cascade
        let section_errors = report.section_errors();
        assert_eq!(section_errors.len(), 1);
        assert_eq!(section_errors[0].variable.as_deref(), Some("MANY_PORT"));
        // the loaf has all of them
        let errors = loaf.config_errors();
        assert_eq!(errors.len(), 3);
        let text = ConfigErrors(&errors).to_string();
        assert!(text.contains("MANY_PORT") && text.contains("MANY_FLAG") && text.contains("MANY_KEY"), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
        let sections = loaf.sections();
        let many = &sections[0];
        assert!(!many.is_ok());
        assert_eq!(many.fields.len(), 4);
        assert!(many.fields.iter().all(|f| f.value.is_none()));
        assert_eq!(many.fields[1].source, ValueSource::WithEnv { name: "MANY_FLAG".into() });
        assert_eq!(many.fields[0].source, ValueSource::Default);
    }

    async fn a_later_read_keeps_the_load_time_report() {
        let (loaf, report) = load(
            jam()
                .with_env("MANY_FLAG", "maybe")
                .slice(Needs::<Many>::new("a")),
        )
        .await;
        assert_eq!(report.section_errors().len(), 1);
        let before = loaf.config_errors();
        assert_eq!(before.len(), 3); // MANY_PORT, MANY_FLAG, MANY_KEY
        // a lazy read fails again, and doesn't replace the load-time report
        assert!(loaf.section::<Many>().is_err());
        assert_eq!(loaf.config_errors(), before);
        assert_eq!(loaf.sections()[0].declared_by, ["a"]);

        // a section that loaded keeps its slice-default source too
        let (loaf, _) = load(
            jam()
                .with_env("APP_DATABASE_URL", "x")
                .slice(Needs::<Db>::with_defaults("db", |d| d.pool = 8)),
        )
        .await;
        let _ = loaf.section::<Db>().unwrap();
        let sections = loaf.sections();
        assert_eq!(field(&sections[0], "pool").source, ValueSource::SliceDefault { slice: "db".into() });
    }

    async fn a_panicking_configure_is_listed_with_the_field_errors() {
        let (loaf, report) = load(
            jam()
                .with_env("APP_DATABASE_URL", "x")
                .configure::<Db>(|_| panic!("no"))
                .slice(Needs::<Db>::new("db")),
        )
        .await;
        assert_eq!(report.failures.len(), 1);
        let errors = loaf.config_errors();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].message.contains("Jam::configure"), "{errors:?}");
    }

    async fn unread_env_names_are_the_ones_no_field_reads() {
        let (loaf, _) = load(
            jam()
                .with_envs([
                    ("APP_DATABASE_URL", "x"),
                    ("DB_URL", "y"),
                    ("APP_DB_POOLL", "9"),
                    ("APP_OTHER", "1"),
                    ("UNRELATED", "1"),
                ])
                .slice(Needs::<Db>::new("db")),
        )
        .await;
        assert_eq!(
            loaf.env_names(),
            ["APP_DATABASE_URL", "APP_DB_POOLL", "APP_OTHER", "DB_URL", "UNRELATED"]
        );
        assert_eq!(loaf.unread_env_names("APP_"), ["APP_DB_POOLL", "APP_OTHER"]);
        assert_eq!(loaf.unread_env_names(""), ["APP_DB_POOLL", "APP_OTHER", "UNRELATED"]);
    }
}

/// Report helpers that panic never take load down.
struct PanickyReport;
impl FromEnv for PanickyReport {
    fn from_env(_: &Env) -> Result<Self, SectionError> {
        Ok(PanickyReport)
    }
    fn apply_env(&mut self, _: &Env) -> Result<(), SectionError> {
        Ok(())
    }
    fn fields() -> &'static [FieldInfo] {
        panic!("fields")
    }
    fn field_values(&self) -> Vec<FieldValue> {
        panic!("values")
    }
}

dual! {
    async fn panicking_report_helpers_are_ignored() {
        let (loaf, report) = load(jam().slice(Needs::<PanickyReport>::new("p"))).await;
        assert!(report.failures.is_empty());
        assert!(loaf.sections()[0].fields.is_empty());
    }
}
