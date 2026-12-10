//! Errors: [`Error`] at runtime, [`LoadError`] while loading slices.

use std::fmt;
use std::sync::Arc;

use crate::config::SectionError;

/// A shared error source. It lets the lifecycle hand the same error to
/// `UNCAUGHT_ERROR` handlers and still return it.
pub type Source = Arc<dyn std::error::Error + Send + Sync + 'static>;

/// Errors from running handlers and using a loaded [`crate::Loaf`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Error {
    /// The same event name is used with two different key types.
    EventTypeMismatch {
        event: &'static str,
        expected: &'static str,
        found: &'static str,
    },
    /// A handler returned an error.
    Handler {
        event: &'static str,
        slice: String,
        source: Source,
    },
    /// A handler panicked. The panic was caught and routed to
    /// `UNHANDLED_REJECTION`.
    HandlerPanicked {
        event: &'static str,
        slice: String,
        message: String,
    },
    /// Re-entrant calls went deeper than [`crate::MAX_DEPTH`].
    RecursionLimit { event: &'static str, depth: usize },
    /// A slice looked up with `loaf.get` is not loaded.
    SliceNotFound(String),
    /// A resource a slice owns is not available yet (or any more).
    NotReady(String),
    /// The call was made outside a tokio runtime. Handlers run as tokio
    /// tasks, so every engine call needs one.
    NoRuntime,
    /// A handler's task was cancelled before it finished (the runtime is
    /// shutting down, or the task was aborted).
    HandlerCancelled { event: &'static str, slice: String },
    /// `Loaf::try_context` found no value of this type. Provide one with
    /// `Jam::context`.
    ContextMissing(&'static str),
    /// Loading failed (only a dependency cycle does that).
    Load(Arc<LoadError>),
    /// A config section could not be read (see `Loaf::section`).
    Section(SectionError),
    /// An `INITIALIZE` or `READY` handler reports that its slice can't work
    /// but the app should start anyway (see `Error::degraded`). `start()`
    /// records it on the loaf and carries on; anywhere else it is an
    /// ordinary error.
    Degraded(String),
    /// An error raised by slice code that is not attributed to an event yet.
    /// The engine turns it into [`Error::Handler`] when it leaves a handler.
    Custom(Source),
}

/// Why a slice did not load, or (for [`LoadError::Cycle`]) why `load()`
/// failed.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum LoadError {
    /// Display matches sandwich: `Missing required dependency - X`.
    MissingDependency { slice: String, dependency: String },
    /// Display matches sandwich:
    /// `Missing at least one of the required dependencies - a, b`.
    MissingOneOf { slice: String, options: Vec<String> },
    /// A second slice used a name that is already loaded.
    DuplicateSlice(String),
    /// A slice registered two handlers for the same event.
    DuplicateHandler { slice: String, event: &'static str },
    /// The slice's handler disagrees with the event's existing key type.
    EventTypeMismatch {
        event: &'static str,
        expected: &'static str,
        found: &'static str,
    },
    /// `Slice::register` panicked.
    RegisterPanicked { slice: String, message: String },
    /// The slice's `LOAD` handler failed or panicked.
    LoadHandler(Error),
    /// The dependency graph has a cycle. This fails the whole `load()`.
    Cycle(CycleError),
    /// `load()` was called outside a tokio runtime. This fails the whole
    /// `load()`.
    NoRuntime,
    /// A config section the slice declared could not be read: a required
    /// variable is unset, or a value doesn't parse.
    Section { slice: String, error: SectionError },
}

/// A cycle found while sorting slices. Mirrors sandwich's `AdjacencyError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CycleError {
    /// The crumb being sorted, or `None` for the global slice order.
    pub event: Option<String>,
    /// Slices that were sorted before the cycle blocked progress.
    pub sorted: Vec<String>,
    /// Slices left unsorted (on, or behind, a cycle).
    pub unsorted: Vec<String>,
}

const NO_RUNTIME: &str =
    "sandwich must be called from inside a tokio runtime (handlers run as tokio tasks)";

#[derive(Debug)]
struct Message(String);
impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Message {}

impl Error {
    /// Wrap any error from slice code, keeping it as the source so callers can
    /// `downcast_ref` it later (for example to a `sea_orm::DbErr`). See also
    /// [`ResultExt::handler_err`].
    pub fn handler(e: impl std::error::Error + Send + Sync + 'static) -> Self {
        Error::Custom(Arc::new(e))
    }

    /// An error with only a message.
    pub fn msg(message: impl Into<String>) -> Self {
        Error::Custom(Arc::new(Message(message.into())))
    }

    /// Report from an `INITIALIZE` or `READY` handler that this slice is
    /// degraded: `start()` records `reason`, skips the slices that require
    /// this one, and still succeeds. See `Loaf::degraded`.
    ///
    /// ```ignore
    /// let Ok(config) = PoolConfig::from_env() else {
    ///     return Err(Error::degraded("MANAGEWARE_POOL is not set"));
    /// };
    /// ```
    pub fn degraded(reason: impl Into<String>) -> Self {
        Error::Degraded(reason.into())
    }

    /// A slice lookup came back empty.
    pub fn missing(slice: impl Into<String>) -> Self {
        Error::SliceNotFound(slice.into())
    }

    /// The source error of a [`Error::Handler`] or [`Error::Custom`].
    pub fn source_error(&self) -> Option<&(dyn std::error::Error + Send + Sync + 'static)> {
        match self {
            Error::Handler { source, .. } | Error::Custom(source) => Some(&**source),
            _ => None,
        }
    }

    /// Attribute an unattributed error to the handler it came out of.
    pub(crate) fn attribute(self, event: &'static str, slice: &str) -> Self {
        match self {
            Error::Custom(source) => Error::Handler {
                event,
                slice: slice.to_string(),
                source,
            },
            other => other,
        }
    }
}

/// `.handler_err()` instead of `.map_err(Error::handler)`.
///
/// ```ignore
/// let row = model.insert(&db).await.handler_err()?;
/// ```
pub trait ResultExt<T> {
    fn handler_err(self) -> Result<T, Error>;
}

impl<T, E: std::error::Error + Send + Sync + 'static> ResultExt<T> for Result<T, E> {
    fn handler_err(self) -> Result<T, Error> {
        self.map_err(Error::handler)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::EventTypeMismatch {
                event,
                expected,
                found,
            } => write!(
                f,
                "event `{event}` is registered as {expected}, but was used as {found}"
            ),
            Error::Handler {
                event,
                slice,
                source,
            } => write!(f, "`{event}` handler in slice `{slice}` failed: {source}"),
            Error::HandlerPanicked {
                event,
                slice,
                message,
            } => write!(
                f,
                "`{event}` handler in slice `{slice}` panicked: {message}"
            ),
            Error::RecursionLimit { event, depth } => {
                write!(f, "recursion limit ({depth}) reached executing `{event}`")
            }
            Error::SliceNotFound(name) => write!(f, "slice `{name}` is not loaded"),
            Error::NotReady(what) => write!(f, "{what} is not ready"),
            Error::ContextMissing(ty) => {
                write!(f, "no `{ty}` context was provided to the Jam")
            }
            Error::NoRuntime => f.write_str(NO_RUNTIME),
            Error::HandlerCancelled { event, slice } => {
                write!(f, "`{event}` handler in slice `{slice}` was cancelled")
            }
            Error::Load(e) => write!(f, "{e}"),
            Error::Section(e) => write!(f, "{e}"),
            Error::Degraded(reason) => f.write_str(reason),
            Error::Custom(source) => write!(f, "{source}"),
        }
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::MissingDependency { dependency, .. } => {
                write!(f, "Missing required dependency - {dependency}")
            }
            LoadError::MissingOneOf { options, .. } => write!(
                f,
                "Missing at least one of the required dependencies - {}",
                options.join(", ")
            ),
            LoadError::DuplicateSlice(name) => write!(f, "duplicate slice name `{name}`"),
            LoadError::DuplicateHandler { slice, event } => {
                write!(f, "slice `{slice}` registered `{event}` twice")
            }
            LoadError::EventTypeMismatch {
                event,
                expected,
                found,
            } => write!(
                f,
                "event `{event}` is registered as {expected}, but was used as {found}"
            ),
            LoadError::RegisterPanicked { slice, message } => {
                write!(f, "`register` of slice `{slice}` panicked: {message}")
            }
            LoadError::LoadHandler(e) => write!(f, "{e}"),
            LoadError::Cycle(c) => write!(f, "{c}"),
            LoadError::NoRuntime => f.write_str(NO_RUNTIME),
            LoadError::Section { slice, error } => write!(f, "slice `{slice}`: {error}"),
        }
    }
}

impl fmt::Display for CycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Graph has a cycle. Topological sorting is not possible.")?;
        if let Some(event) = &self.event {
            write!(f, " (event `{event}`)")?;
        }
        write!(f, " unsorted: [{}]", self.unsorted.join(", "))
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Handler { source, .. } | Error::Custom(source) => Some(&**source),
            Error::Load(e) => Some(&**e),
            Error::Section(e) => Some(e),
            _ => None,
        }
    }
}

impl std::error::Error for LoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LoadError::LoadHandler(e) => Some(e),
            LoadError::Cycle(c) => Some(c),
            LoadError::Section { error, .. } => Some(error),
            _ => None,
        }
    }
}

impl std::error::Error for CycleError {}

impl From<CycleError> for LoadError {
    fn from(e: CycleError) -> Self {
        LoadError::Cycle(e)
    }
}

impl From<LoadError> for Error {
    fn from(e: LoadError) -> Self {
        Error::Load(Arc::new(e))
    }
}
