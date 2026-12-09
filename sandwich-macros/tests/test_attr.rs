//! `#[sandwich::test]`, `#[derive(Section)]` through the macros crate, and
//! `#[slice(sections(..))]`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use sandwich::{events, slice, Error, Jam, LoadError, Loaf, Section};

#[derive(Debug, Clone, Section)]
#[section(prefix = "GREETER_")]
struct GreeterConfig {
    #[env("GREETING", default = "hello")]
    greeting: String,
    #[env("TIMES")]
    times: u32,
}

static SHUTDOWNS: AtomicUsize = AtomicUsize::new(0);

struct Greeter;

#[slice(name = "greeter", sections(GreeterConfig))]
impl Greeter {
    #[on(events::SHUTDOWN)]
    async fn shutdown(self: Arc<Self>) -> Result<(), Error> {
        SHUTDOWNS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn configure() -> Jam {
    Jam::new("test")
        .isolated_env()
        .with_env("GREETER_TIMES", "2")
        .slice(Greeter)
}

#[sandwich::test(jam = configure)]
async fn reads_the_section(loaf: Loaf) {
    let config = loaf.section::<GreeterConfig>().unwrap();
    assert_eq!(config.greeting, "hello");
    assert_eq!(config.times, 2);
}

#[sandwich::test(jam = configure().with_env("GREETER_GREETING", "hi"), flavor = "multi_thread", worker_threads = 2)]
async fn takes_a_jam_expression_and_tokio_args(loaf: Loaf) -> Result<(), Error> {
    let config = loaf.section::<GreeterConfig>()?;
    assert_eq!(config.greeting, "hi");
    Ok(())
}

#[sandwich::test(jam = configure)]
#[should_panic(expected = "deliberate")]
async fn keeps_other_attributes_and_the_panic(_loaf: Loaf) {
    panic!("deliberate");
}

#[tokio::test]
async fn a_slice_declaring_a_section_fails_when_it_is_missing() {
    let failures =
        sandwich::testing::load_fails(Jam::new("test").isolated_env().slice(Greeter)).await;
    let LoadError::Section { slice, error } = &failures[0].error else {
        panic!("expected a section failure: {failures:?}");
    };
    assert_eq!(slice, "greeter");
    assert_eq!(error.section, "GreeterConfig");
    assert_eq!(error.variable.as_deref(), Some("GREETER_TIMES"));
}

#[tokio::test]
async fn the_harness_shuts_down_after_a_panic() {
    let before = SHUTDOWNS.load(Ordering::SeqCst);
    let r = tokio::spawn(sandwich::testing::run(configure(), |_loaf: Loaf| async {
        panic!("in the body")
    }))
    .await;
    assert!(r.unwrap_err().is_panic());
    assert!(SHUTDOWNS.load(Ordering::SeqCst) > before);
}
