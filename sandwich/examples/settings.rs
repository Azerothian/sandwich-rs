//! Config sections from the environment, and testing slices with the
//! harness.
//!
//! ```text
//! cargo run -p sandwich --example settings
//! SHOP_PORT=9000 SHOP_CURRENCIES="AUD|NZD" cargo run -p sandwich --example settings
//! cargo test -p sandwich --features macros,testing --example settings
//! ```
//!
//! - `Shop` is a **config section**: `#[derive(Section)]` reads each
//!   `#[env(..)]` field from a variable (`SHOP_PORT`, …), with a default or
//!   as required. `api_key` is a `Secret`, so it never shows in `Debug`
//!   output or in errors.
//! - The `checkout` slice **declares** it with `sections(Shop)`, so `load()`
//!   reads it once and a missing or bad value fails `checkout` in the
//!   `LoadReport` instead of panicking later. Its `#[register]` method sets
//!   the slice's own defaults.
//! - `main` has the last word with `Jam::configure::<Shop>(..)`.
//! - A handler takes the section as a `Section<Shop>` parameter.
//!
//! Precedence, lowest to highest: the field's `default`, the slice's
//! defaults, the environment variable, then `Jam::configure`.
//!
//! The tests at the bottom build a fresh app per test from `configure()`
//! with `#[sandwich::test]` (the `testing` feature), set variables with
//! `Jam::with_env` instead of touching the process environment, and always
//! shut the app down.

use std::sync::Arc;
use std::time::Duration;

use sandwich::{events, slice, Error, Jam, Registrar, Secret, Section};

#[derive(Debug, Clone, Section)]
#[section(name = "shop", prefix = "SHOP_")]
pub struct Shop {
    #[env("PORT", default = 8080)]
    pub port: u16,
    #[env("CURRENCIES", default = "AUD", separator = "|")]
    pub currencies: Vec<String>,
    #[env("CART_TTL", default = "30m")]
    pub cart_ttl: Duration,
    #[env("API_KEY")]
    pub api_key: Secret<String>,
    #[env("BANNER")]
    pub banner: Option<String>,
}

pub struct Checkout;

#[slice(name = "checkout", sections(Shop))]
impl Checkout {
    #[register]
    fn defaults(self: &Arc<Self>, r: &mut Registrar<Self>) {
        // the slice's defaults: above the field defaults, below the env
        r.section_defaults::<Shop>(|s| s.banner = Some("Welcome!".into()));
    }

    #[on(events::READY)]
    async fn ready(self: Arc<Self>, shop: Section<Shop>) -> Result<(), Error> {
        println!(
            "checkout on port {} for {} (carts last {:?})",
            shop.port,
            shop.currencies.join(", "),
            shop.cart_ttl
        );
        if let Some(banner) = &shop.banner {
            println!("banner: {banner}");
        }
        Ok(())
    }
}

/// The app's slices. `main` and the tests both start from this.
pub fn configure() -> Jam {
    Jam::new("shop").slice(Checkout)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let jam = configure()
        // a demo key so the example runs without one in the environment
        .with_env("SHOP_API_KEY", "demo-key")
        // the app has the last word
        .configure::<Shop>(|s| s.cart_ttl = s.cart_ttl.min(Duration::from_secs(3600)));
    let (loaf, report) = jam.load().await?;
    for f in &report.failures {
        eprintln!("{}: {}", f.slice, f.error);
    }
    let shop = loaf.section::<Shop>()?;
    println!("config: {shop:?}");
    loaf.start().await?;
    loaf.shutdown().await
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use super::*;
    use sandwich::{testing, LoadError, Loaf};

    /// The app, with the process environment ignored and the required key
    /// set: each test adds its own variables.
    fn test_jam() -> Jam {
        configure()
            .isolated_env()
            .with_env("SHOP_API_KEY", "test-key")
    }

    #[sandwich::test(jam = test_jam)]
    async fn defaults_apply(loaf: Loaf) {
        let shop = loaf.section::<Shop>().unwrap();
        assert_eq!(shop.port, 8080);
        assert_eq!(shop.currencies, ["AUD"]);
        assert_eq!(shop.banner.as_deref(), Some("Welcome!"));
    }

    #[sandwich::test(jam = test_jam().with_envs([("SHOP_PORT", "9000"), ("SHOP_BANNER", "Sale")]))]
    async fn env_overrides_the_defaults(loaf: Loaf) {
        let shop = loaf.section::<Shop>().unwrap();
        assert_eq!(shop.port, 9000);
        assert_eq!(shop.banner.as_deref(), Some("Sale"));
    }

    #[sandwich::test(jam = test_jam().with_env("SHOP_PORT", "1").configure::<Shop>(|s| s.port = 2))]
    async fn the_app_overrides_the_env(loaf: Loaf) {
        assert_eq!(loaf.section::<Shop>().unwrap().port, 2);
    }

    #[tokio::test]
    async fn a_missing_key_fails_checkout() {
        let failures = testing::load_fails(configure().isolated_env()).await;
        assert!(matches!(
            &failures[0].error,
            LoadError::Section { slice, error } if slice == "checkout"
                && error.variable.as_deref() == Some("SHOP_API_KEY")
        ));
    }

    #[sandwich::test(jam = test_jam)]
    async fn the_key_is_never_printed(loaf: Loaf) {
        let shop = loaf.section::<Shop>().unwrap();
        assert!(!format!("{shop:?}").contains("test-key"));
        assert_eq!(shop.api_key.expose(), "test-key");
    }
}
