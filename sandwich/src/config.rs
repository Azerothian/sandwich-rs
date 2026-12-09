//! Typed config sections read from the environment.
//!
//! A **section** is a struct whose fields come from environment variables,
//! usually written with `#[derive(Section)]` (the `macros` feature). A slice
//! declares the sections it needs in `register`
//! ([`Registrar::section`](crate::Registrar::section)), and `load()` reads
//! each one once, from the jam's [`Env`], and caches it. Handlers take a
//! [`Section<T>`] parameter, and code holding a `Loaf` calls
//! [`Loaf::section`](crate::Loaf::section).
//!
//! Each field's value comes from, lowest to highest precedence:
//!
//! 1. the field's `default = ..` (or none: then the variable is required,
//!    unless the field is an `Option` or a `Vec`);
//! 2. defaults the slices declaring the section set, with
//!    [`Registrar::section_defaults`](crate::Registrar::section_defaults), in
//!    slice input order;
//! 3. the environment variable, when set (and not empty);
//! 4. the app's own code, [`Jam::configure`](crate::Jam::configure).
//!
//! The environment is the process environment, plus any
//! [`Jam::with_env`](crate::Jam::with_env) overrides. Tests use overrides
//! (and [`Jam::isolated_env`](crate::Jam::isolated_env)) instead of changing
//! the process environment, so tests running in parallel can't see each
//! other's values.

use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::error::Error;
use crate::handler::FromCall;
use crate::loaf::Loaf;

// ----- Env ------------------------------------------------------------------

/// Where sections read their variables: the process environment, overlaid
/// with values set on the [`Jam`](crate::Jam).
///
/// `Debug` lists only the names of the overrides, never their values.
#[derive(Clone, Default)]
pub struct Env {
    overrides: HashMap<String, String>,
    removed: HashSet<String>,
    isolated: bool,
}

impl Env {
    /// The process environment, with no overrides.
    pub fn process() -> Self {
        Env::default()
    }

    /// No process environment at all: only the values set with
    /// [`Env::set`].
    pub fn isolated() -> Self {
        Env {
            isolated: true,
            ..Env::default()
        }
    }

    /// Set `name` for this source only. The process environment is not
    /// changed.
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) -> &mut Self {
        let name = name.into();
        self.removed.remove(&name);
        self.overrides.insert(name, value.into());
        self
    }

    /// Hide `name`, even if the process environment has it.
    pub fn remove(&mut self, name: impl Into<String>) -> &mut Self {
        let name = name.into();
        self.overrides.remove(&name);
        self.removed.insert(name);
        self
    }

    /// Stop (or start again) reading the process environment.
    pub fn set_isolated(&mut self, isolated: bool) -> &mut Self {
        self.isolated = isolated;
        self
    }

    /// The value of `name`: an override, else the process environment
    /// (unless isolated). An empty value counts as unset; a value that isn't
    /// valid Unicode does too.
    pub fn get(&self, name: &str) -> Option<String> {
        if self.removed.contains(name) {
            return None;
        }
        let value = match self.overrides.get(name) {
            Some(v) => Some(v.clone()),
            None if self.isolated => None,
            None => std::env::var(name).ok(),
        };
        value.filter(|v| !v.is_empty())
    }
}

impl fmt::Debug for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<_> = self.overrides.keys().collect();
        names.sort();
        let mut removed: Vec<_> = self.removed.iter().collect();
        removed.sort();
        f.debug_struct("Env")
            .field("overrides", &names)
            .field("removed", &removed)
            .field("isolated", &self.isolated)
            .finish()
    }
}

// ----- values ---------------------------------------------------------------

/// A type a section field can be parsed into from one variable.
///
/// Implemented for `String`, `bool`, the integer and float types, `char`,
/// `PathBuf`, IP and socket addresses, [`Duration`] and [`Secret<T>`]. A
/// field of type `Option<T>` or `Vec<T>` uses `T`'s implementation.
/// Implement it for your own types:
///
/// ```
/// use sandwich::config::EnvValue;
///
/// enum Level { Low, High }
/// impl EnvValue for Level {
///     fn parse_env(s: &str) -> Result<Self, String> {
///         match s {
///             "low" => Ok(Level::Low),
///             "high" => Ok(Level::High),
///             _ => Err("expected `low` or `high`".into()),
///         }
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be read from an environment variable",
    label = "this config field's type",
    note = "implement `sandwich::config::EnvValue` for `{Self}` (one `parse_env(&str)` function), or use a type that has it: String, bool, numbers, Duration, PathBuf, IP / socket addresses, Secret<T>"
)]
pub trait EnvValue: Sized + Send + Sync + 'static {
    /// Parse one value. The error should say what was expected; the engine
    /// adds the variable, the section and (unless [`EnvValue::SECRET`]) the
    /// value.
    fn parse_env(s: &str) -> Result<Self, String>;

    /// When true, errors never include the value.
    const SECRET: bool = false;
}

macro_rules! from_str_values {
    ($($t:ty => $what:literal),* $(,)?) => {$(
        impl EnvValue for $t {
            fn parse_env(s: &str) -> Result<Self, String> {
                s.trim().parse::<$t>().map_err(|e| format!("expected {}: {e}", $what))
            }
        }
    )*};
}

from_str_values! {
    u8 => "an integer (u8)", u16 => "an integer (u16)", u32 => "an integer (u32)",
    u64 => "an integer (u64)", u128 => "an integer (u128)", usize => "an integer (usize)",
    i8 => "an integer (i8)", i16 => "an integer (i16)", i32 => "an integer (i32)",
    i64 => "an integer (i64)", i128 => "an integer (i128)", isize => "an integer (isize)",
    f32 => "a number", f64 => "a number",
    IpAddr => "an IP address", Ipv4Addr => "an IPv4 address", Ipv6Addr => "an IPv6 address",
    SocketAddr => "a socket address (host:port)",
}

impl EnvValue for String {
    fn parse_env(s: &str) -> Result<Self, String> {
        Ok(s.to_string())
    }
}

impl EnvValue for PathBuf {
    fn parse_env(s: &str) -> Result<Self, String> {
        Ok(PathBuf::from(s))
    }
}

impl EnvValue for char {
    fn parse_env(s: &str) -> Result<Self, String> {
        let mut chars = s.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => Ok(c),
            _ => Err("expected a single character".into()),
        }
    }
}

/// `true`/`false`, `1`/`0`, `yes`/`no`, `on`/`off`, any case.
impl EnvValue for bool {
    fn parse_env(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            _ => Err("expected a boolean (true/false, 1/0, yes/no, on/off)".into()),
        }
    }
}

/// Whole seconds (`30`), or a whole number with one unit: `ms`, `s`, `m`,
/// `h` or `d` (`500ms`, `30s`, `5m`, `1h`, `7d`).
impl EnvValue for Duration {
    fn parse_env(s: &str) -> Result<Self, String> {
        parse_duration(s)
    }
}

/// Parse a duration the way [`Duration`] section fields do: whole seconds,
/// or a whole number with a unit (`ms`, `s`, `m`, `h`, `d`).
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    const EXPECTED: &str = "expected a duration: whole seconds, or a number with ms, s, m, h or d";
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (digits, unit) = s.split_at(split);
    let n: u64 = digits.parse().map_err(|_| EXPECTED.to_string())?;
    let secs = |mul: u64| {
        n.checked_mul(mul)
            .map(Duration::from_secs)
            .ok_or_else(|| "duration is too large".to_string())
    };
    match unit.trim() {
        "ms" => Ok(Duration::from_millis(n)),
        "" | "s" => secs(1),
        "m" => secs(60),
        "h" => secs(60 * 60),
        "d" => secs(24 * 60 * 60),
        _ => Err(EXPECTED.into()),
    }
}

// ----- Secret ---------------------------------------------------------------

/// A value that must not be printed: `Debug` and `Display` show `***`, and a
/// parse error never includes it. Read it with [`Secret::expose`].
///
/// ```
/// use sandwich::config::Secret;
/// let key = Secret::new("hunter2".to_string());
/// assert_eq!(format!("{key:?}"), "Secret(***)");
/// assert_eq!(key.expose(), "hunter2");
/// ```
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    pub fn new(value: T) -> Self {
        Secret(value)
    }

    /// The secret value. Keep it out of logs.
    pub fn expose(&self) -> &T {
        &self.0
    }

    /// Take the secret value out.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl<T> fmt::Display for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl<T> From<T> for Secret<T> {
    fn from(value: T) -> Self {
        Secret(value)
    }
}

impl<T: EnvValue> EnvValue for Secret<T> {
    fn parse_env(s: &str) -> Result<Self, String> {
        T::parse_env(s).map(Secret)
    }
    const SECRET: bool = true;
}

// ----- sections -------------------------------------------------------------

/// A config section: a struct read from environment variables.
///
/// Write it with `#[derive(Section)]` (the `macros` feature), or by hand:
///
/// ```
/// use sandwich::config::{Env, FromEnv, SectionError};
///
/// #[derive(Debug, Clone)]
/// struct Http { port: u16 }
///
/// impl FromEnv for Http {
///     fn from_env(env: &Env) -> Result<Self, SectionError> {
///         Ok(Http {
///             port: sandwich::config::read(env, "Http", "HTTP_PORT")?.unwrap_or(8080),
///         })
///     }
///     fn apply_env(&mut self, env: &Env) -> Result<(), SectionError> {
///         if let Some(port) = sandwich::config::read(env, "Http", "HTTP_PORT")? {
///             self.port = port;
///         }
///         Ok(())
///     }
/// }
/// ```
pub trait FromEnv: Send + Sync + 'static + Sized {
    /// The name errors use. Defaults to the type's name.
    fn section_name() -> &'static str {
        std::any::type_name::<Self>()
    }

    /// Build the section from its field defaults and `env`. A required
    /// variable that is unset, or any value that doesn't parse, is an error.
    fn from_env(env: &Env) -> Result<Self, SectionError>;

    /// Overwrite the fields whose variables are set in `env`, keeping the
    /// rest. The engine calls it after the slices' defaults, so the
    /// environment wins over them.
    fn apply_env(&mut self, env: &Env) -> Result<(), SectionError>;
}

/// Why a section could not be read. It names the section and the variable,
/// and never holds a [`Secret`] value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionError {
    /// The section ([`FromEnv::section_name`]).
    pub section: &'static str,
    /// The variable, when one variable is to blame.
    pub variable: Option<String>,
    /// What went wrong.
    pub message: String,
}

impl SectionError {
    /// An error about one variable.
    pub fn variable(
        section: &'static str,
        variable: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        SectionError {
            section,
            variable: Some(variable.into()),
            message: message.into(),
        }
    }

    /// `variable` is required but not set.
    pub fn missing(section: &'static str, variable: impl Into<String>) -> Self {
        Self::variable(section, variable, "is required but not set")
    }
}

impl fmt::Display for SectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.variable {
            Some(v) => write!(
                f,
                "config section `{}`: `{v}` {}",
                self.section, self.message
            ),
            None => write!(f, "config section `{}`: {}", self.section, self.message),
        }
    }
}

impl std::error::Error for SectionError {}

fn invalid<T: EnvValue>(
    section: &'static str,
    variable: &str,
    raw: &str,
    why: String,
) -> SectionError {
    let message = if T::SECRET {
        format!("has an invalid value (hidden: secret): {why}")
    } else {
        format!("has an invalid value {raw:?}: {why}")
    };
    SectionError::variable(section, variable, message)
}

/// Read one variable: `Ok(None)` when unset, an error naming `section` and
/// `variable` when it doesn't parse.
pub fn read<T: EnvValue>(
    env: &Env,
    section: &'static str,
    variable: &str,
) -> Result<Option<T>, SectionError> {
    match env.get(variable) {
        None => Ok(None),
        Some(raw) => parse(section, variable, &raw).map(Some),
    }
}

/// Read a list variable, split on `separator` (items are trimmed and empty
/// items are skipped): `Ok(None)` when unset.
pub fn read_list<T: EnvValue>(
    env: &Env,
    section: &'static str,
    variable: &str,
    separator: &str,
) -> Result<Option<Vec<T>>, SectionError> {
    match env.get(variable) {
        None => Ok(None),
        Some(raw) => parse_list(section, variable, &raw, separator).map(Some),
    }
}

/// Parse `raw` as the value of `variable` (also used for string defaults).
pub fn parse<T: EnvValue>(
    section: &'static str,
    variable: &str,
    raw: &str,
) -> Result<T, SectionError> {
    T::parse_env(raw).map_err(|why| invalid::<T>(section, variable, raw, why))
}

/// Parse `raw` as a list, split on `separator`.
pub fn parse_list<T: EnvValue>(
    section: &'static str,
    variable: &str,
    raw: &str,
    separator: &str,
) -> Result<Vec<T>, SectionError> {
    raw.split(separator)
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .enumerate()
        .map(|(i, item)| {
            T::parse_env(item).map_err(|why| {
                let mut e = invalid::<T>(section, variable, item, why);
                e.message = format!("item {}: {}", i + 1, e.message);
                e
            })
        })
        .collect()
}

// ----- the handler parameter ------------------------------------------------

/// A handler parameter holding the config section `T`, `loaf.section::<T>()`.
/// If it can't be read, the call fails with [`Error::Section`] and the
/// handler does not run. Declare it in `register` (`r.section::<T>()`) so a
/// bad value fails the slice at load instead.
pub struct Section<T> {
    inner: Arc<T>,
}

impl<T> Section<T> {
    /// The shared value.
    pub fn as_arc(&self) -> &Arc<T> {
        &self.inner
    }

    /// Take the shared value out.
    pub fn into_arc(self) -> Arc<T> {
        self.inner
    }
}

impl<T> Deref for Section<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> Clone for Section<T> {
    fn clone(&self) -> Self {
        Section {
            inner: self.inner.clone(),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for Section<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}

impl<A: Send + Sync + 'static, T: FromEnv> FromCall<A> for Section<T> {
    fn from_call(loaf: &Loaf, _args: &Arc<A>) -> Result<Self, Error> {
        loaf.section::<T>().map(|inner| Section { inner })
    }
}

// ----- engine plumbing ------------------------------------------------------

/// A boxed section value.
pub(crate) type AnyValue = Box<dyn Any + Send + Sync>;
/// A closure editing a section in place (slice defaults, app overrides).
pub(crate) type Edit = Arc<dyn Fn(&mut (dyn Any + Send + Sync)) + Send + Sync>;

pub(crate) fn edit<T: FromEnv>(f: impl Fn(&mut T) + Send + Sync + 'static) -> Edit {
    Arc::new(move |any: &mut (dyn Any + Send + Sync)| {
        if let Some(t) = any.downcast_mut::<T>() {
            f(t)
        }
    })
}

/// One section a slice declared, with the slice's defaults for it.
#[derive(Clone)]
pub(crate) struct SectionDecl {
    pub type_id: TypeId,
    pub name: &'static str,
    pub build: fn(&Env) -> Result<AnyValue, SectionError>,
    pub apply_env: fn(&mut AnyValue, &Env) -> Result<(), SectionError>,
    pub defaults: Vec<Edit>,
}

impl SectionDecl {
    pub fn of<T: FromEnv>() -> Self {
        SectionDecl {
            type_id: TypeId::of::<T>(),
            name: T::section_name(),
            build: |env| T::from_env(env).map(|t| Box::new(t) as AnyValue),
            apply_env: |any, env| match any.downcast_mut::<T>() {
                Some(t) => t.apply_env(env),
                None => Ok(()),
            },
            defaults: Vec::new(),
        }
    }
}

/// Run `f` on `value`; a panic becomes a [`SectionError`].
pub(crate) fn run_edit(
    name: &'static str,
    who: &str,
    f: &Edit,
    value: &mut AnyValue,
) -> Result<(), SectionError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut **value))).map_err(|p| {
        SectionError {
            section: name,
            variable: None,
            message: format!(
                "{who} panicked: {}",
                crate::chains::panic_message(p.as_ref())
            ),
        }
    })
}

/// Run the section's own reader (`from_env` / `apply_env`, which include
/// `EnvValue::parse_env` and `default = ..` expressions). A panic becomes a
/// [`SectionError`]; its payload is left out, since it may hold a value.
fn run_reader<R>(
    name: &'static str,
    f: impl FnOnce() -> Result<R, SectionError>,
) -> Result<R, SectionError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| {
        Err(SectionError {
            section: name,
            variable: None,
            message: "the section reader (`FromEnv::from_env` / `apply_env`, a field's \
                      `EnvValue::parse_env` or `default` expression) panicked"
                .into(),
        })
    })
}

/// Build one section: field defaults and env, then `defaults` (each tagged
/// with who set it), then env again, then the app's `overrides`. Never
/// panics: a panic in any step is a [`SectionError`].
pub(crate) fn build_section(
    decl: &SectionDecl,
    defaults: &[(String, Edit)],
    overrides: &[Edit],
    env: &Env,
) -> Result<AnyValue, SectionError> {
    let mut value = run_reader(decl.name, || (decl.build)(env))?;
    if !defaults.is_empty() {
        for (slice, f) in defaults {
            run_edit(
                decl.name,
                &format!("section defaults of slice `{slice}`"),
                f,
                &mut value,
            )?;
        }
        run_reader(decl.name, || (decl.apply_env)(&mut value, env))?;
    }
    for f in overrides {
        run_edit(decl.name, "`Jam::configure`", f, &mut value)?;
    }
    Ok(value)
}
