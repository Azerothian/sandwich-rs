//! Error type shared by the engine and by slice handlers.

use std::fmt;
use std::sync::Arc;

/// A boxed error source that can be shared between the caller and
/// `UNCAUGHT_ERROR` handlers.
pub type Source = Arc<dyn std::error::Error + Send + Sync + 'static>;

/// Every error sandwich-rs produces.
///
/// `Error` is `Clone` (sources sit behind an `Arc`), so the lifecycle can hand
/// the same error to `UNCAUGHT_ERROR` handlers and still return it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Error {
    /// A required dependency is not loaded. Display matches sandwich:
    /// `Missing required dependency - X`.
    MissingDependency { slice: String, dependency: String },
    /// No option of a `oneOf` is loaded. Display matches sandwich:
    /// `Missing at least one of the required dependencies - a, b`.
    MissingOneOf { slice: String, options: Vec<String> },
    /// A second slice used a name that is already loaded.
    DuplicateSlice(String),
    /// A slice registered two handlers for the same event.
    DuplicateHandler { slice: String, event: &'static str },
    /// The same event name is used with two different `Event<T, A>` types.
    EventTypeMismatch {
        event: &'static str,
        expected: &'static str,
        found: &'static str,
    },
    /// The dependency graph of a crumb (or of the slice list) has a cycle.
    Cycle(CycleError),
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
    /// Re-entrant `execute` went deeper than [`crate::MAX_DEPTH`].
    RecursionLimit { event: &'static str, depth: usize },
    /// `all()` was called outside a tokio runtime.
    NoRuntime,
    /// `load()` was called twice.
    AlreadyLoaded,
    /// `loaf.get(name)` found no slice of that name and type.
    SliceNotFound(String),
    /// A resource a slice owns is not available yet (or any more).
    NotReady(String),
    /// An error raised by slice code that has not been attributed to an event
    /// yet. The engine turns it into [`Error::Handler`] when it leaves a
    /// handler.
    Custom(Source),
}

/// A cycle found while sorting slices. Mirrors sandwich's `AdjacencyError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CycleError {
    /// The crumb being sorted, or `None` for the global slice order.
    pub event: Option<String>,
    /// Slices that were sorted before the cycle blocked progress.
    pub sorted: Vec<String>,
    /// Slices left unsorted (they are on, or behind, a cycle).
    pub unsorted: Vec<String>,
}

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
    /// `downcast_ref` it later (for example to a `sea_orm::DbErr`).
    pub fn handler(e: impl std::error::Error + Send + Sync + 'static) -> Self {
        Error::Custom(Arc::new(e))
    }

    /// An error with only a message.
    pub fn msg(message: impl Into<String>) -> Self {
        Error::Custom(Arc::new(Message(message.into())))
    }

    /// `loaf.get(name)` came back empty.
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

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::MissingDependency { dependency, .. } => {
                write!(f, "Missing required dependency - {dependency}")
            }
            Error::MissingOneOf { options, .. } => write!(
                f,
                "Missing at least one of the required dependencies - {}",
                options.join(", ")
            ),
            Error::DuplicateSlice(name) => write!(f, "duplicate slice name `{name}`"),
            Error::DuplicateHandler { slice, event } => {
                write!(f, "slice `{slice}` registered `{event}` twice")
            }
            Error::EventTypeMismatch {
                event,
                expected,
                found,
            } => write!(
                f,
                "event `{event}` is registered as {expected}, but was used as {found}"
            ),
            Error::Cycle(c) => write!(f, "{c}"),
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
            Error::NoRuntime => f.write_str("no tokio runtime is running"),
            Error::AlreadyLoaded => f.write_str("the loaf is already loaded"),
            Error::SliceNotFound(name) => write!(f, "slice `{name}` is not loaded"),
            Error::NotReady(what) => write!(f, "{what} is not ready"),
            Error::Custom(source) => write!(f, "{source}"),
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
            _ => None,
        }
    }
}

impl std::error::Error for CycleError {}

impl From<CycleError> for Error {
    fn from(e: CycleError) -> Self {
        Error::Cycle(e)
    }
}
