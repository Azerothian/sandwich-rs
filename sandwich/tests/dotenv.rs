//! `.env` files (the `dotenv` feature): parsing, precedence, errors that
//! never print a value, and `Jam::for_testing`.
#![cfg(all(feature = "macros", feature = "dotenv", feature = "testing"))]

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use sandwich::config::ValueSource;
use sandwich::{Env, Jam, Section};

/// A fresh, empty directory under cargo's per-target temp dir.
fn scratch() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "dotenv-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &std::path::Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    path
}

fn env_from(contents: &str) -> Env {
    let dir = scratch();
    let path = write(&dir, ".env", contents);
    let mut env = Env::isolated();
    env.dotenv(&path).unwrap();
    env
}

#[test]
fn quotes_escapes_comments_and_export() {
    let env = env_from(
        "# a comment\n\
         PLAIN=plain\n\
         DOUBLE=\"two words\" # trailing comment\n\
         SINGLE='it is $HOME'\n\
         ESCAPED=\"line\\nbreak\"\n\
         export EXPORTED=yes\n\
         EMPTY=\n",
    );
    assert_eq!(env.get("PLAIN").as_deref(), Some("plain"));
    assert_eq!(env.get("DOUBLE").as_deref(), Some("two words"));
    // single quotes keep `$` as written
    assert_eq!(env.get("SINGLE").as_deref(), Some("it is $HOME"));
    assert_eq!(env.get("ESCAPED").as_deref(), Some("line\nbreak"));
    assert_eq!(env.get("EXPORTED").as_deref(), Some("yes"));
    assert_eq!(env.get("EMPTY"), None);
}

#[test]
fn references_use_earlier_lines() {
    // names nobody sets in the process, so the file's own values are used
    let env = env_from(
        "SW_DOTENV_HOST=db.local\n\
         SW_DOTENV_URL=postgres://${SW_DOTENV_HOST}:5432\n\
         SWDOTENVHOST=bare.local\n\
         SW_DOTENV_BARE=$SWDOTENVHOST/x\n\
         SW_DOTENV_UNSET=[${SW_DOTENV_NOT_SET_ANYWHERE}]\n",
    );
    assert_eq!(
        env.get("SW_DOTENV_URL").as_deref(),
        Some("postgres://db.local:5432")
    );
    assert_eq!(env.get("SW_DOTENV_BARE").as_deref(), Some("bare.local/x"));
    assert_eq!(env.get("SW_DOTENV_UNSET").as_deref(), Some("[]"));
}

#[test]
fn a_byte_order_mark_is_skipped() {
    let env = env_from("\u{feff}FIRST=1\nSECOND=2\n");
    assert_eq!(env.get("FIRST").as_deref(), Some("1"));
    assert_eq!(env.get("SECOND").as_deref(), Some("2"));
}

#[test]
fn the_first_assignment_in_a_file_wins() {
    let env = env_from("DUP=first\nDUP=second\n");
    assert_eq!(env.get("DUP").as_deref(), Some("first"));
}

#[test]
fn a_bad_line_names_the_file_and_line_but_not_the_value() {
    let dir = scratch();
    let path = write(&dir, ".env", "OK=1\n# comment\nAPI_KEY=\"hunter2-secret\n");
    let err = Env::isolated().dotenv(&path).unwrap_err();
    assert_eq!(err.file, path);
    assert_eq!(err.line, Some(3));
    assert_eq!(err.variable.as_deref(), Some("API_KEY"));
    let text = err.to_string();
    assert!(
        text.contains(".env") && text.contains("line 3") && text.contains("API_KEY"),
        "{text}"
    );
    assert!(!text.contains("hunter2"), "{text}");
    assert!(!format!("{err:?}").contains("hunter2"));

    // a line that isn't an assignment at all
    let path = write(&dir, "other.env", "A=1\nhunter2 is not a line\n");
    let err = Env::isolated().dotenv(&path).unwrap_err();
    assert_eq!((err.line, err.variable.as_deref()), (Some(2), None));
    assert!(!err.to_string().contains("hunter2"), "{err}");
}

#[test]
fn a_bad_line_after_a_multi_line_secret_is_located_exactly() {
    let dir = scratch();
    // the key's body contains both bad lines' text; the error must point
    // at the real lines, not inside the key, and print none of it
    let path = write(
        &dir,
        ".env",
        "OK=1\n\
         TLS_KEY=\"-----BEGIN KEY-----\n\
         oops\n\
         SECRET_PART=in value\n\
         -----END KEY-----\"\n\
         SECRET_PART=in value\n",
    );
    let err = Env::isolated().dotenv(&path).unwrap_err();
    assert_eq!(
        (err.line, err.variable.as_deref()),
        (Some(6), Some("SECRET_PART"))
    );
    let text = format!("{err} {err:?}");
    assert!(
        !text.contains("in value") && !text.contains("BEGIN"),
        "{text}"
    );

    let path = write(
        &dir,
        "b.env",
        "TLS_KEY=\"-----BEGIN KEY-----\n\
         oops\n\
         -----END KEY-----\"\n\
         \n\
         oops\n",
    );
    let err = Env::isolated().dotenv(&path).unwrap_err();
    assert_eq!((err.line, err.variable.as_deref()), (Some(5), None));
    assert!(!err.to_string().contains("oops"), "{err}");
}

#[test]
fn a_variable_is_named_only_when_certain() {
    let dir = scratch();
    // fails in the name: no variable
    let path = write(&dir, "a.env", "A=1\nMII+abc=def\n");
    let err = Env::isolated().dotenv(&path).unwrap_err();
    assert_eq!((err.line, err.variable.as_deref()), (Some(2), None));
    // not a conventional name (a stray piece of something): no variable
    let path = write(&dir, "b.env", "A=1\nmiiQabc=x y\n");
    let err = Env::isolated().dotenv(&path).unwrap_err();
    assert_eq!((err.line, err.variable.as_deref()), (Some(2), None));
    assert!(!err.to_string().contains("miiQabc"), "{err}");
    // an unterminated quote runs to the end: the line it starts on
    let path = write(&dir, "c.env", "A=1\nexport DB_PASSWORD=\"hunter2\nB=2\n");
    let err = Env::isolated().dotenv(&path).unwrap_err();
    assert_eq!(
        (err.line, err.variable.as_deref()),
        (Some(2), Some("DB_PASSWORD"))
    );
    assert!(!err.to_string().contains("hunter2"), "{err}");
}

#[test]
fn a_missing_file_is_an_error_unless_optional() {
    let dir = scratch();
    let missing = dir.join("nope.env");
    let err = Env::isolated().dotenv(&missing).unwrap_err();
    assert_eq!(err.file, missing);
    assert!(err.to_string().contains("does not exist"), "{err}");
    let mut env = Env::isolated();
    env.dotenv_optional(&missing).unwrap();
    assert!(env.dotenv_files().is_empty());
    assert!(Jam::new("x").dotenv(&missing).is_err());
    assert!(Jam::new("x").dotenv_optional(&missing).is_ok());
}

/// `PATH` is always set in the process, so the test doesn't have to set it.
#[test]
fn the_process_wins_over_the_file_and_with_env_over_both() {
    let dir = scratch();
    let path = write(&dir, ".env", "PATH=/from-file\nSW_DOTENV_ONLY=file\n");
    let mut env = Env::process();
    env.dotenv(&path).unwrap();
    assert_ne!(env.get("PATH").as_deref(), Some("/from-file"));
    assert_eq!(
        env.source("SW_DOTENV_ONLY"),
        Some(ValueSource::DotEnv {
            file: path.clone(),
            name: "SW_DOTENV_ONLY".into()
        })
    );
    env.set("SW_DOTENV_ONLY", "code");
    assert_eq!(env.get("SW_DOTENV_ONLY").as_deref(), Some("code"));
    // isolated: the file is used, the process is not
    let mut env = Env::isolated();
    env.dotenv(&path).unwrap();
    assert_eq!(env.get("PATH").as_deref(), Some("/from-file"));
}

#[derive(Debug, Section)]
#[section(name = "svc", prefix = "SVC_")]
struct Svc {
    #[env("PORT", default = 80)]
    port: u16,
    #[env("NAME", alias = "SERVICE_NAME")]
    name: String,
}

struct UsesSvc;
impl sandwich::Slice for UsesSvc {
    fn name(&self) -> &str {
        "svc"
    }
    fn register(self: std::sync::Arc<Self>, r: &mut sandwich::Registrar<Self>) {
        r.section::<Svc>();
    }
}

dual! {
    async fn a_jam_reads_its_dotenv_file_under_with_env() {
        let dir = scratch();
        let path = write(&dir, ".env", "SVC_PORT=8000\nSERVICE_NAME=old\n");
        let (loaf, report) = load(
            Jam::new("t")
                .isolated_env()
                .dotenv(&path)
                .unwrap()
                .with_env("SVC_PORT", "9000")
                .slice(UsesSvc),
        )
        .await;
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        let svc = loaf.section::<Svc>().unwrap();
        assert_eq!((svc.port, svc.name.as_str()), (9000, "old"));
        let sections = loaf.sections();
        let fields = &sections[0].fields;
        assert_eq!(fields[0].source, ValueSource::WithEnv { name: "SVC_PORT".into() });
        assert_eq!(
            fields[1].source,
            ValueSource::DotEnv { file: path.clone(), name: "SERVICE_NAME".into() }
        );
        assert_eq!(fields[1].alias_in_use(), Some("SERVICE_NAME"));
        assert_eq!(loaf.env().dotenv_files(), [path]);
    }

    async fn for_testing_reads_env_testing_and_never_env() {
        let dir = scratch();
        write(&dir, ".env", "SVC_NAME=dev\nSVC_PORT=1\n");
        write(&dir, ".env.testing", "SVC_NAME=test\n");
        let (loaf, report) = load(Jam::for_testing(&dir).unwrap().slice(UsesSvc)).await;
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        let svc = loaf.section::<Svc>().unwrap();
        assert_eq!((svc.port, svc.name.as_str()), (80, "test"));
        // the process environment is hidden
        assert!(loaf.env().get("PATH").is_none());
    }

    async fn for_testing_without_a_file_is_just_isolated() {
        let dir = scratch();
        write(&dir, ".env", "SVC_NAME=dev\n");
        let jam = Jam::for_testing(&dir).unwrap();
        assert_eq!(jam.name(), "test");
        let (loaf, report) = load(jam.slice(UsesSvc)).await;
        assert_eq!(report.section_errors().len(), 1);
        assert!(loaf.env().dotenv_files().is_empty());
    }
}
