//! Config sections from the environment, and testing slices with the
//! harness.
//!
//! ```text
//! cargo run -p sandwich --example settings
//! SHOP_PORT=9000 SHOP_CURRENCIES="AUD|NZD" cargo run -p sandwich --example settings
//! STRIPE_KEY=old cargo run -p sandwich --example settings     # a deprecated alias
//! cargo run -p sandwich --features dotenv --example settings  # also reads ./.env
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
//! - `api_key` also reads the old name `STRIPE_KEY` (an alias); the new
//!   name wins when both are set.
//! - After load, `main` prints every field with its value (the key as
//!   `***`) and where it came from, warns about a deprecated name or a
//!   `SHOP_*` variable nothing reads, and lists every config problem at
//!   once if there are any.
//!
//! Precedence, lowest to highest: the field's `default`, the slice's
//! defaults, a `.env` file (the `dotenv` feature), the process environment,
//! `Jam::with_env`, then `Jam::configure`.
//!
//! The tests at the bottom build a fresh app per test from `configure()`
//! with `#[sandwich::test]` (the `testing` feature), set variables with
//! `Jam::with_env` instead of touching the process environment, and always
//! shut the app down.

use std::sync::Arc;
use std::time::Duration;

use sandwich::config::ConfigErrors;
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
    /// The payment provider's key.
    #[env("API_KEY", alias = "STRIPE_KEY")]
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
    let mut jam = configure();
    // a demo key so the example runs without one in the environment
    if std::env::var_os("SHOP_API_KEY").is_none() && std::env::var_os("STRIPE_KEY").is_none() {
        jam = jam.with_env("SHOP_API_KEY", "demo-key");
    }
    // `.env` sits under the process environment; a bad line names the file
    // and line, never the value
    #[cfg(feature = "dotenv")]
    let jam = jam.dotenv_optional(".env").map_err(Error::handler)?;
    // the app has the last word
    let jam = jam.configure::<Shop>(|s| s.cart_ttl = s.cart_ttl.min(Duration::from_secs(3600)));
    let (loaf, report) = jam.load().await?;
    if !report.failures.is_empty() {
        eprintln!("{}", ConfigErrors(&loaf.config_errors()));
        return Err(Error::msg("checkout did not load"));
    }
    for section in loaf.sections() {
        for f in &section.fields {
            let value = f.value.as_deref().unwrap_or("(unset)");
            println!("{} = {value}  [{}]", f.info.variable, f.source);
            if let Some(old) = f.alias_in_use() {
                eprintln!("warning: `{old}` is deprecated, use `{}`", f.info.variable);
            }
        }
    }
    for name in loaf.unread_env_names("SHOP_") {
        eprintln!("warning: `{name}` is set but nothing reads it");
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

    #[sandwich::test(jam = configure().isolated_env().with_env("STRIPE_KEY", "old-key"))]
    async fn the_old_key_name_still_works(loaf: Loaf) {
        assert_eq!(loaf.section::<Shop>().unwrap().api_key.expose(), "old-key");
        let sections = loaf.sections();
        let key = sections[0]
            .fields
            .iter()
            .find(|f| f.info.field == "api_key")
            .unwrap();
        assert_eq!(key.alias_in_use(), Some("STRIPE_KEY"));
        assert_eq!(key.value.as_deref(), Some("***"));
    }

    #[sandwich::test(jam = test_jam)]
    async fn the_key_is_never_printed(loaf: Loaf) {
        let shop = loaf.section::<Shop>().unwrap();
        assert!(!format!("{shop:?}").contains("test-key"));
        assert_eq!(shop.api_key.expose(), "test-key");
    }
}
