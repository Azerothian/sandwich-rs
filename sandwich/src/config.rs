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
//! The environment has layers. For each variable the first layer that has
//! it decides, from highest to lowest:
//!
//! 1. [`Jam::with_env`](crate::Jam::with_env) overrides (code and tests);
//! 2. the process environment (unless
//!    [`Jam::isolated_env`](crate::Jam::isolated_env));
//! 3. `.env` files loaded with [`Jam::dotenv`](crate::Jam::dotenv) (the
//!    `dotenv` feature), the first file loaded first.
//!
//! Tests use overrides (and `isolated_env`) instead of changing the process
//! environment, so tests running in parallel can't see each other's values.
//!
//! After load, [`Loaf::sections`](crate::Loaf::sections) lists every section
//! with each field's value (secrets as `***`) and where it came from
//! ([`ValueSource`]), and [`Loaf::config_errors`](crate::Loaf::config_errors)
//! lists every problem at once ([`ConfigErrors`]).

use std::any::{Any, TypeId};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::error::Error;
use crate::handler::FromCall;
use crate::loaf::Loaf;

// ----- Env ------------------------------------------------------------------

/// Where sections read their variables: [`Env::set`] overrides, then the
/// process environment, then `.env` files.
///
/// `Debug` lists only the names of the overrides and the paths of the
/// files, never a value.
#[derive(Clone, Default)]
pub struct Env {
    overrides: HashMap<String, String>,
    removed: HashSet<String>,
    isolated: bool,
    files: Vec<Arc<DotEnvFile>>,
}

/// The variables of one `.env` file, first assignment of each name.
struct DotEnvFile {
    path: PathBuf,
    vars: HashMap<String, String>,
}

/// Which layer of an [`Env`] has a variable.
enum Layer<'a> {
    Override,
    Process,
    File(&'a Path),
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
    /// (unless isolated), else the first `.env` file that sets it. The first
    /// layer that has the name decides: an empty value there counts as
    /// unset, and so does a value that isn't valid Unicode.
    pub fn get(&self, name: &str) -> Option<String> {
        self.lookup(name).map(|(value, _)| value)
    }

    /// Where the value of `name` comes from: [`ValueSource::WithEnv`],
    /// [`ValueSource::Env`] or [`ValueSource::DotEnv`], or `None` when it is
    /// unset (as [`Env::get`] sees it).
    pub fn source(&self, name: &str) -> Option<ValueSource> {
        self.source_any(&[name])
    }

    /// The first of `names` that is set, by layer: every name is tried in
    /// the highest layer ([`Env::set`]) before any lower one (the process,
    /// then `.env` files), and within a layer `names` are tried in order.
    /// So an old name still set in the process environment beats a new name
    /// in a stale `.env` file. A name whose highest layer holds an empty
    /// value counts as unset in the layers below.
    pub fn get_any<'n>(&self, names: &[&'n str]) -> Option<(&'n str, String)> {
        self.lookup_any(names).map(|(name, value, _)| (name, value))
    }

    /// [`Env::source`] for [`Env::get_any`].
    pub fn source_any(&self, names: &[&str]) -> Option<ValueSource> {
        self.lookup_any(names).map(|(name, _, layer)| {
            let name = name.to_string();
            match layer {
                Layer::Override => ValueSource::WithEnv { name },
                Layer::Process => ValueSource::Env { name },
                Layer::File(path) => ValueSource::DotEnv {
                    file: path.to_path_buf(),
                    name,
                },
            }
        })
    }

    fn lookup(&self, name: &str) -> Option<(String, Layer<'_>)> {
        self.lookup_any(&[name])
            .map(|(_, value, layer)| (value, layer))
    }

    fn lookup_any<'n>(&self, names: &[&'n str]) -> Option<(&'n str, String, Layer<'_>)> {
        // names already decided: hidden, or empty in a higher layer
        let mut decided: Vec<&str> = names
            .iter()
            .copied()
            .filter(|n| self.removed.contains(*n))
            .collect();
        for layer in 0..2 + self.files.len() {
            for &name in names {
                if decided.contains(&name) {
                    continue;
                }
                // None: not in this layer; Some(None): there but not Unicode
                let hit: Option<Option<(String, Layer<'_>)>> = match layer {
                    0 => self
                        .overrides
                        .get(name)
                        .map(|v| Some((v.clone(), Layer::Override))),
                    1 if self.isolated => None,
                    1 => std::env::var_os(name)
                        .map(|v| v.into_string().ok().map(|v| (v, Layer::Process))),
                    i => {
                        let f = &self.files[i - 2];
                        f.vars
                            .get(name)
                            .map(|v| Some((v.clone(), Layer::File(f.path.as_path()))))
                    }
                };
                match hit {
                    None => {}
                    Some(Some((v, l))) if !v.is_empty() => return Some((name, v, l)),
                    Some(_) => decided.push(name),
                }
            }
        }
        None
    }

    /// Every variable name that has a value (as [`Env::get`] sees it), in
    /// every layer, sorted. Use it to warn about variables no section reads.
    pub fn names(&self) -> Vec<String> {
        let mut candidates: BTreeSet<String> = self.overrides.keys().cloned().collect();
        if !self.isolated {
            candidates.extend(std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()));
        }
        for f in &self.files {
            candidates.extend(f.vars.keys().cloned());
        }
        candidates
            .into_iter()
            .filter(|n| self.get(n).is_some())
            .collect()
    }

    /// The `.env` files loaded into this source, in load order.
    pub fn dotenv_files(&self) -> Vec<PathBuf> {
        self.files.iter().map(|f| f.path.clone()).collect()
    }

    /// Add `vars` as the lowest layer, as if read from the `.env` file
    /// `path` (the first assignment of a name wins). [`Env::dotenv`] reads
    /// a real file; this is for files read some other way.
    pub fn add_dotenv_vars<K, V>(
        &mut self,
        path: impl Into<PathBuf>,
        vars: impl IntoIterator<Item = (K, V)>,
    ) -> &mut Self
    where
        K: Into<String>,
        V: Into<String>,
    {
        let mut map = HashMap::new();
        for (k, v) in vars {
            map.entry(k.into()).or_insert_with(|| v.into());
        }
        self.files.push(Arc::new(DotEnvFile {
            path: path.into(),
            vars: map,
        }));
        self
    }

    /// Read the `.env` file at `path` into the lowest layer. A missing file
    /// is an error; see [`Env::dotenv_optional`].
    #[cfg(feature = "dotenv")]
    pub fn dotenv(&mut self, path: impl AsRef<Path>) -> Result<&mut Self, DotEnvError> {
        let path = path.as_ref();
        match crate::dotenv::read(path)? {
            Some(vars) => Ok(self.add_dotenv_vars(path, vars)),
            None => Err(DotEnvError::new(
                path,
                None,
                None,
                "the file does not exist",
            )),
        }
    }

    /// [`Env::dotenv`], but a missing file is fine.
    #[cfg(feature = "dotenv")]
    pub fn dotenv_optional(&mut self, path: impl AsRef<Path>) -> Result<&mut Self, DotEnvError> {
        let path = path.as_ref();
        if let Some(vars) = crate::dotenv::read(path)? {
            self.add_dotenv_vars(path, vars);
        }
        Ok(self)
    }
}

impl fmt::Debug for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<_> = self.overrides.keys().collect();
        names.sort();
        let mut removed: Vec<_> = self.removed.iter().collect();
        removed.sort();
        let files: Vec<_> = self.files.iter().map(|f| &f.path).collect();
        f.debug_struct("Env")
            .field("overrides", &names)
            .field("removed", &removed)
            .field("isolated", &self.isolated)
            .field("dotenv_files", &files)
            .finish()
    }
}

/// A `.env` file that can't be read or doesn't parse. It names the file and
/// the line (and the variable, when it can be found), never the line's
/// text, which may hold a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DotEnvError {
    /// The file.
    pub file: PathBuf,
    /// The 1-based line, for a syntax error.
    pub line: Option<usize>,
    /// The variable the bad line assigns, when it can be found.
    pub variable: Option<String>,
    /// What went wrong.
    pub message: String,
}

impl DotEnvError {
    /// A new error. `message` must not hold a value from the file.
    pub fn new(
        file: impl Into<PathBuf>,
        line: Option<usize>,
        variable: Option<String>,
        message: impl Into<String>,
    ) -> Self {
        DotEnvError {
            file: file.into(),
            line,
            variable,
            message: message.into(),
        }
    }
}

impl fmt::Display for DotEnvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}`", self.file.display())?;
        if let Some(line) = self.line {
            write!(f, " line {line}")?;
        }
        if let Some(v) = &self.variable {
            write!(f, " (`{v}`)")?;
        }
        write!(f, ": {}", self.message)
    }
}

impl std::error::Error for DotEnvError {}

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

    /// When true, errors never include the value, and reports show it as
    /// `***`.
    const SECRET: bool = false;

    /// The value as it would be written in the variable, for reports
    /// ([`Loaf::sections`](crate::Loaf::sections)). `None` (the default)
    /// makes the report fall back to the type's `Display`, then `Debug`.
    /// [`Secret<T>`] returns the inner value here; the engine masks it.
    fn to_env(&self) -> Option<String> {
        None
    }
}

macro_rules! from_str_values {
    ($($t:ty => $what:literal),* $(,)?) => {$(
        impl EnvValue for $t {
            fn parse_env(s: &str) -> Result<Self, String> {
                s.trim().parse::<$t>().map_err(|e| format!("expected {}: {e}", $what))
            }
            fn to_env(&self) -> Option<String> {
                Some(self.to_string())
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
    fn to_env(&self) -> Option<String> {
        Some(self.clone())
    }
}

impl EnvValue for PathBuf {
    fn parse_env(s: &str) -> Result<Self, String> {
        Ok(PathBuf::from(s))
    }
    fn to_env(&self) -> Option<String> {
        Some(self.display().to_string())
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
    fn to_env(&self) -> Option<String> {
        Some(self.to_string())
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
    fn to_env(&self) -> Option<String> {
        Some(self.to_string())
    }
}

/// Whole seconds (`30`), or a whole number with one unit: `ms`, `s`, `m`,
/// `h` or `d` (`500ms`, `30s`, `5m`, `1h`, `7d`).
impl EnvValue for Duration {
    fn parse_env(s: &str) -> Result<Self, String> {
        parse_duration(s)
    }
    fn to_env(&self) -> Option<String> {
        Some(format_duration(*self))
    }
}

/// Write a duration the way [`parse_duration`] reads it, in the largest
/// unit that is exact (`90s`, `5m`, `1h`, `500ms`). Sub-millisecond parts
/// are dropped.
pub fn format_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms % 1000 != 0 {
        return format!("{ms}ms");
    }
    let secs = d.as_secs();
    for (unit, size) in [("d", 86_400), ("h", 3_600), ("m", 60)] {
        if secs != 0 && secs % size == 0 {
            return format!("{}{unit}", secs / size);
        }
    }
    format!("{secs}s")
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
    fn to_env(&self) -> Option<String> {
        self.0.to_env()
    }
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

    /// The section's fields, for reports and `.env.example` generation.
    /// `#[derive(Section)]` lists every `#[env]` field; a hand-written impl
    /// may list its own (see [`FieldInfo::new`]). Defaults to none.
    fn fields() -> &'static [FieldInfo] {
        &[]
    }

    /// The current value of each field in [`FromEnv::fields`], in the same
    /// order, for reports. Build each with [`FieldValue::of`] so secrets
    /// are masked. Defaults to none (the report then has no values).
    fn field_values(&self) -> Vec<FieldValue> {
        Vec::new()
    }

    /// Every problem reading the section from `env`, not only the first.
    /// `#[derive(Section)]` checks each field on its own; the default runs
    /// [`FromEnv::from_env`] and returns its error, if any.
    fn check(env: &Env) -> Vec<SectionError> {
        match Self::from_env(env) {
            Ok(_) => Vec::new(),
            Err(e) => vec![e],
        }
    }
}

// ----- field metadata -------------------------------------------------------

/// What kind of value a field holds (for reports and example files).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ValueKind {
    /// Text: `String`, `PathBuf`, `char`.
    Text,
    /// `bool`: `true`/`false`, `1`/`0`, `yes`/`no`, `on`/`off`.
    Bool,
    /// An integer type.
    Int,
    /// `f32` / `f64`.
    Float,
    /// A [`Duration`]: whole seconds or a number with a unit.
    Time,
    /// `Vec<T>`, split on [`FieldInfo::separator`].
    List,
    /// Any other [`EnvValue`] (IP and socket addresses included).
    Custom,
}

/// One field of a section: its variable, aliases, default and so on.
/// `#[derive(Section)]` writes these; a hand-written impl builds them with
/// [`FieldInfo::new`] and the `with_*` methods, in a `const`:
///
/// ```
/// use sandwich::config::{FieldInfo, ValueKind};
/// const FIELDS: &[FieldInfo] = &[FieldInfo::new("Http", "port", "HTTP_PORT")
///     .with_aliases(&["PORT"])
///     .with_default("8080")
///     .with_kind(ValueKind::Int)
///     .with_doc("The port to listen on.")];
/// assert!(!FIELDS[0].required);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct FieldInfo {
    /// The section ([`FromEnv::section_name`]).
    pub section: &'static str,
    /// The Rust field name.
    pub field: &'static str,
    /// The canonical variable (with the section's prefix).
    pub variable: &'static str,
    /// Other names read when the canonical one is unset, in order (old,
    /// deprecated names). The canonical name wins when both are set.
    pub aliases: &'static [&'static str],
    /// The default as display text (`default = ..` as written), if any.
    /// A secret field's default is `***`, never the text.
    pub default: Option<&'static str>,
    /// The section fails without it: no default, not an `Option` or `Vec`.
    pub required: bool,
    /// A [`Secret`]: reports show `***`.
    pub secret: bool,
    /// The list separator of a `Vec` field.
    pub separator: Option<&'static str>,
    /// The kind of value.
    pub kind: ValueKind,
    /// The field's doc comment (empty if none).
    pub doc: &'static str,
}

impl FieldInfo {
    /// A field read from `variable`, not required, no default, of kind
    /// [`ValueKind::Custom`].
    pub const fn new(section: &'static str, field: &'static str, variable: &'static str) -> Self {
        FieldInfo {
            section,
            field,
            variable,
            aliases: &[],
            default: None,
            required: false,
            secret: false,
            separator: None,
            kind: ValueKind::Custom,
            doc: "",
        }
    }

    pub const fn with_aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    pub const fn with_default(mut self, default: &'static str) -> Self {
        self.default = Some(default);
        self
    }

    pub const fn with_required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    pub const fn with_secret(mut self, secret: bool) -> Self {
        self.secret = secret;
        self
    }

    pub const fn with_separator(mut self, separator: &'static str) -> Self {
        self.separator = Some(separator);
        self
    }

    pub const fn with_kind(mut self, kind: ValueKind) -> Self {
        self.kind = kind;
        self
    }

    pub const fn with_doc(mut self, doc: &'static str) -> Self {
        self.doc = doc;
        self
    }

    /// The canonical variable, then the aliases.
    pub fn names(&self) -> impl Iterator<Item = &'static str> {
        std::iter::once(self.variable).chain(self.aliases.iter().copied())
    }

    /// Whether `name` is this field's variable or one of its aliases.
    pub fn reads(&self, name: &str) -> bool {
        self.names().any(|n| n == name)
    }
}

/// A field's current value, as a report shows it. A secret keeps only
/// `***` (and, privately, a hash so the engine can tell when it changed);
/// the value itself is never stored.
#[derive(Clone, PartialEq, Eq)]
pub struct FieldValue {
    text: Option<String>,
    hash: u64,
}

impl FieldValue {
    /// A value shown as `text` (`None`: unset, an empty `Option` or `Vec`).
    pub fn shown(text: Option<String>) -> Self {
        let hash = hash_of(&text);
        FieldValue { text, hash }
    }

    /// A secret: shown as `***` when set.
    pub fn secret(text: Option<String>) -> Self {
        let hash = hash_of(&text);
        FieldValue {
            text: text.map(|_| "***".to_string()),
            hash,
        }
    }

    /// [`FieldValue::secret`] when `T` is secret, else [`FieldValue::shown`].
    pub fn of<T: EnvValue>(text: Option<String>) -> Self {
        if T::SECRET {
            Self::secret(text)
        } else {
            Self::shown(text)
        }
    }

    /// The text a report shows (`***` for a secret).
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }
}

impl fmt::Debug for FieldValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.text, f)
    }
}

fn hash_of(text: &Option<String>) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Where a field's value came from.
///
/// The env sources are decided by whether a layer sets one of the field's
/// names, so a variable equal to the default still counts. `Code` and
/// `SliceDefault` are decided by comparing the field's value (as
/// [`FromEnv::field_values`] shows it) before and after each closure, so a
/// closure that sets a field to the value it already has isn't seen, and
/// the field keeps its lower source. A section without `field_values`
/// never reports them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ValueSource {
    /// The field's own default (or unset).
    Default,
    /// [`Registrar::section_defaults`](crate::Registrar::section_defaults)
    /// of this slice.
    SliceDefault { slice: String },
    /// The process environment, variable `name` (the canonical name or an
    /// alias).
    Env { name: String },
    /// A `.env` file.
    DotEnv { file: PathBuf, name: String },
    /// [`Jam::with_env`](crate::Jam::with_env) / [`Env::set`].
    WithEnv { name: String },
    /// [`Jam::configure`](crate::Jam::configure) changed it.
    Code,
}

impl ValueSource {
    /// The variable that supplied the value, for the env sources.
    pub fn variable(&self) -> Option<&str> {
        match self {
            ValueSource::Env { name }
            | ValueSource::DotEnv { name, .. }
            | ValueSource::WithEnv { name } => Some(name),
            _ => None,
        }
    }
}

impl fmt::Display for ValueSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ValueSource::Default => f.write_str("default"),
            ValueSource::SliceDefault { slice } => write!(f, "default of slice `{slice}`"),
            ValueSource::Env { name } => write!(f, "env `{name}`"),
            ValueSource::DotEnv { file, name } => {
                write!(f, "`{}` `{name}`", file.display())
            }
            ValueSource::WithEnv { name } => write!(f, "with_env `{name}`"),
            ValueSource::Code => f.write_str("code (Jam::configure)"),
        }
    }
}

/// One field in a [`SectionReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FieldReport {
    pub info: FieldInfo,
    /// The value as text (`***` for a secret), or `None` when unset or when
    /// the section could not be read.
    pub value: Option<String>,
    /// Where the value came from.
    pub source: ValueSource,
}

impl FieldReport {
    /// The value came from an alias, not the canonical name: a deprecated
    /// name is in use.
    pub fn alias_in_use(&self) -> Option<&str> {
        self.source
            .variable()
            .filter(|name| *name != self.info.variable)
    }
}

/// A section the jam declared or read: its fields, their values and
/// sources, and its errors. From [`Loaf::sections`](crate::Loaf::sections).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SectionReport {
    /// [`FromEnv::section_name`].
    pub name: &'static str,
    /// The Rust type.
    pub type_name: &'static str,
    /// Slices that declared it, in input order (empty when only read with
    /// `Loaf::section`).
    pub declared_by: Vec<String>,
    /// One per [`FromEnv::fields`] entry.
    pub fields: Vec<FieldReport>,
    /// Every problem reading it (empty when it was read).
    pub errors: Vec<SectionError>,
    pub(crate) type_id: TypeId,
    /// Read by `load()`: a later lazy read never replaces it.
    pub(crate) from_load: bool,
}

impl SectionReport {
    /// Whether the section was read.
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Every config problem at once, one per line, in the spirit of "the
/// environment is invalid:". Secrets never appear ([`SectionError`] never
/// holds one).
///
/// ```
/// use sandwich::config::{ConfigErrors, SectionError};
/// let errors = [SectionError::missing("db", "DB_URL")];
/// assert_eq!(
///     ConfigErrors(&errors).to_string(),
///     "the configuration is invalid:\n  - config section `db`: `DB_URL` is required but not set",
/// );
/// ```
#[derive(Debug, Clone, Copy)]
pub struct ConfigErrors<'a>(pub &'a [SectionError]);

impl fmt::Display for ConfigErrors<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the configuration is invalid:")?;
        for e in self.0 {
            write!(f, "\n  - {e}")?;
        }
        Ok(())
    }
}

/// [`ConfigErrors`] as a string.
pub fn describe_errors(errors: &[SectionError]) -> String {
    ConfigErrors(errors).to_string()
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

/// The first of `names` that is set, and its value ([`Env::get_any`]):
/// layer order wins (`with_env`, then the process, then `.env` files), and
/// within a layer the canonical name comes before the aliases.
pub fn first_set<'a>(env: &Env, names: &[&'a str]) -> Option<(&'a str, String)> {
    env.get_any(names)
}

/// [`read`] with aliases: the first of `names` that is set. A parse error
/// names the variable that was used.
pub fn read_any<T: EnvValue>(
    env: &Env,
    section: &'static str,
    names: &[&str],
) -> Result<Option<T>, SectionError> {
    match first_set(env, names) {
        None => Ok(None),
        Some((name, raw)) => parse(section, name, &raw).map(Some),
    }
}

/// [`read_list`] with aliases.
pub fn read_list_any<T: EnvValue>(
    env: &Env,
    section: &'static str,
    names: &[&str],
    separator: &str,
) -> Result<Option<Vec<T>>, SectionError> {
    match first_set(env, names) {
        None => Ok(None),
        Some((name, raw)) => parse_list(section, name, &raw, separator).map(Some),
    }
}

/// A required variable with aliases is unset: the error names the
/// canonical variable (`names[0]`) and lists the aliases.
pub fn missing_any(section: &'static str, names: &[&str]) -> SectionError {
    match names {
        [] => SectionError {
            section,
            variable: None,
            message: "a required variable is not set".into(),
        },
        [one] => SectionError::missing(section, *one),
        [first, rest @ ..] => SectionError::variable(
            section,
            *first,
            format!(
                "is required but not set (nor its alias{} {})",
                if rest.len() > 1 { "es" } else { "" },
                rest.iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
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
    pub type_name: &'static str,
    pub build: fn(&Env) -> Result<AnyValue, SectionError>,
    pub apply_env: fn(&mut AnyValue, &Env) -> Result<(), SectionError>,
    pub fields: fn() -> &'static [FieldInfo],
    pub values: fn(&AnyValue) -> Vec<FieldValue>,
    pub check: fn(&Env) -> Vec<SectionError>,
    pub defaults: Vec<Edit>,
}

impl SectionDecl {
    pub fn of<T: FromEnv>() -> Self {
        SectionDecl {
            type_id: TypeId::of::<T>(),
            name: T::section_name(),
            type_name: std::any::type_name::<T>(),
            build: |env| T::from_env(env).map(|t| Box::new(t) as AnyValue),
            apply_env: |any, env| match any.downcast_mut::<T>() {
                Some(t) => t.apply_env(env),
                None => Ok(()),
            },
            fields: T::fields,
            values: |any| match any.downcast_ref::<T>() {
                Some(t) => t.field_values(),
                None => Vec::new(),
            },
            check: T::check,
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

/// Run a report helper (`fields`, `field_values`, `check`); a panic gives
/// `fallback`. Reports must never take the app down.
fn quietly<R>(f: impl FnOnce() -> R, fallback: R) -> R {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// A section that was read: the value and its report.
pub(crate) struct Built {
    pub value: Result<AnyValue, SectionError>,
    pub report: SectionReport,
}

/// Build one section: field defaults and env, then `defaults` (each tagged
/// with the slice that set it), then env again, then the app's `overrides`.
/// Never panics: a panic in any step is a [`SectionError`]. The report says
/// where each field's value came from; on failure it lists every problem
/// ([`FromEnv::check`]).
pub(crate) fn build_section(
    decl: &SectionDecl,
    defaults: &[(String, Edit)],
    overrides: &[Edit],
    env: &Env,
    declared_by: Vec<String>,
) -> Built {
    let fields: &'static [FieldInfo] = quietly(decl.fields, &[]);
    let mut report = SectionReport {
        name: decl.name,
        type_name: decl.type_name,
        declared_by,
        fields: Vec::new(),
        errors: Vec::new(),
        type_id: decl.type_id,
        from_load: false,
    };
    match build_traced(decl, defaults, overrides, env, fields.len()) {
        Ok((value, values, slice_set, code_set)) => {
            report.fields = fields
                .iter()
                .enumerate()
                .map(|(i, info)| {
                    let source = if code_set[i] {
                        ValueSource::Code
                    } else if let Some(s) = env_source(env, info) {
                        s
                    } else if let Some(slice) = &slice_set[i] {
                        ValueSource::SliceDefault {
                            slice: slice.clone(),
                        }
                    } else {
                        ValueSource::Default
                    };
                    FieldReport {
                        info: *info,
                        value: values.get(i).and_then(|v| v.text.clone()),
                        source,
                    }
                })
                .collect();
            Built {
                value: Ok(value),
                report,
            }
        }
        Err(e) => {
            report.fields = fields
                .iter()
                .map(|info| FieldReport {
                    info: *info,
                    value: None,
                    source: env_source(env, info).unwrap_or(ValueSource::Default),
                })
                .collect();
            let mut errors = quietly(|| (decl.check)(env), Vec::new());
            if !errors.contains(&e) {
                // a panic, or a failing slice default / configure step
                errors.insert(0, e.clone());
            }
            report.errors = errors;
            Built {
                value: Err(e),
                report,
            }
        }
    }
}

/// Where an env layer supplied one of the field's names, if any.
fn env_source(env: &Env, info: &FieldInfo) -> Option<ValueSource> {
    let names: Vec<&str> = info.names().collect();
    env.source_any(&names)
}

type Traced = (AnyValue, Vec<FieldValue>, Vec<Option<String>>, Vec<bool>);

fn build_traced(
    decl: &SectionDecl,
    defaults: &[(String, Edit)],
    overrides: &[Edit],
    env: &Env,
    n: usize,
) -> Result<Traced, SectionError> {
    let snap = |v: &AnyValue| {
        let mut values = quietly(|| (decl.values)(v), Vec::new());
        values.resize_with(n, || FieldValue::shown(None));
        values
    };
    let mut value = run_reader(decl.name, || (decl.build)(env))?;
    let mut slice_set: Vec<Option<String>> = vec![None; n];
    if !defaults.is_empty() {
        let mut prev = snap(&value);
        for (slice, f) in defaults {
            run_edit(
                decl.name,
                &format!("section defaults of slice `{slice}`"),
                f,
                &mut value,
            )?;
            let now = snap(&value);
            for (i, set) in slice_set.iter_mut().enumerate() {
                if now[i] != prev[i] {
                    *set = Some(slice.clone());
                }
            }
            prev = now;
        }
        run_reader(decl.name, || (decl.apply_env)(&mut value, env))?;
    }
    let before = snap(&value);
    for f in overrides {
        run_edit(decl.name, "`Jam::configure`", f, &mut value)?;
    }
    let after = snap(&value);
    let code_set = (0..n).map(|i| before[i] != after[i]).collect();
    Ok((value, after, slice_set, code_set))
}

/// Support code for `#[derive(Section)]`. Not public API.
#[doc(hidden)]
pub mod __private {
    use std::fmt;

    /// Shows a field value with `Display`, else `Debug`, else nothing,
    /// picked at the derive's concrete type by autoref:
    /// `(&&&Show(&v)).__sandwich_show()`. Method lookup tries receiver
    /// types `&&&Show`, then `&&Show`, then `&Show`; each trait's method
    /// takes `&self`, so `ViaDisplay` (on `&&Show`) is tried first.
    pub struct Show<'a, T: ?Sized>(pub &'a T);

    pub trait ViaDisplay {
        fn __sandwich_show(&self) -> Option<String>;
    }
    impl<T: fmt::Display + ?Sized> ViaDisplay for &&Show<'_, T> {
        fn __sandwich_show(&self) -> Option<String> {
            Some(self.0.to_string())
        }
    }

    pub trait ViaDebug {
        fn __sandwich_show(&self) -> Option<String>;
    }
    impl<T: fmt::Debug + ?Sized> ViaDebug for &Show<'_, T> {
        fn __sandwich_show(&self) -> Option<String> {
            Some(format!("{:?}", self.0))
        }
    }

    pub trait ViaNothing {
        fn __sandwich_show(&self) -> Option<String>;
    }
    impl<T: ?Sized> ViaNothing for Show<'_, T> {
        fn __sandwich_show(&self) -> Option<String> {
            None
        }
    }
}
