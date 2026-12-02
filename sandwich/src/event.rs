//! Typed event keys and the built-in lifecycle events.
//!
//! There are two kinds of key:
//!
//! - [`Event<T, A>`]: a **waterfall**. Each handler gets the previous
//!   handler's `T` and returns the next one. Run with `execute`, `condition`
//!   or `all`.
//! - [`Signal<A>`]: a **notification**. Each handler gets the same args and
//!   returns `()`. Run with `emit` or `emit_all`.

use std::fmt;
use std::marker::PhantomData;

mod sealed {
    pub trait Sealed {}
}

/// Anything that names a crumb: an [`Event`] or a [`Signal`].
///
/// This trait is sealed. It lets crumb configuration (`allow`, `ignore`,
/// `lock`, …) take either kind of key.
pub trait Key: sealed::Sealed + Copy + Send + Sync + 'static {
    /// The value that flows through the chain (`()` for a signal).
    type Value: Send + 'static;
    /// The shared args every handler gets.
    type Args: Send + Sync + 'static;
    /// The crumb name.
    fn name(&self) -> &'static str;
}

/// A typed waterfall key (sandwich's crumb name).
///
/// `T` flows through the chain; `A` is the shared, read-only args type
/// (sandwich's `...args`). Define each event once, as a `const` in the crate
/// that owns it:
///
/// ```
/// use sandwich::Event;
/// pub const RANDOM_FUNCTION: Event<String> = Event::new("module1:random-func");
/// ```
pub struct Event<T, A = ()> {
    name: &'static str,
    _p: PhantomData<fn(T, A) -> T>,
}

/// A typed notification key: handlers get `A` and return `()`.
///
/// ```
/// use sandwich::Signal;
/// pub const NEW_INITIALIZE: Signal = Signal::new("module1:initialize");
/// ```
pub struct Signal<A = ()> {
    name: &'static str,
    _p: PhantomData<fn(A)>,
}

macro_rules! key_common {
    ($ty:ident <$($g:ident),*>) => {
        impl<$($g),*> $ty<$($g),*> {
            /// A new key. The name must be unique across all slices.
            pub const fn new(name: &'static str) -> Self {
                $ty { name, _p: PhantomData }
            }
            /// The crumb name.
            pub const fn name(&self) -> &'static str {
                self.name
            }
        }
        impl<$($g),*> Clone for $ty<$($g),*> {
            fn clone(&self) -> Self {
                *self
            }
        }
        impl<$($g),*> Copy for $ty<$($g),*> {}
        impl<$($g),*> fmt::Debug for $ty<$($g),*> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_tuple(stringify!($ty)).field(&self.name).finish()
            }
        }
        impl<$($g),*> sealed::Sealed for $ty<$($g),*> {}
    };
}

key_common!(Event<T, A>);
key_common!(Signal<A>);

impl<T: Send + 'static, A: Send + Sync + 'static> Key for Event<T, A> {
    type Value = T;
    type Args = A;
    fn name(&self) -> &'static str {
        self.name
    }
}

impl<A: Send + Sync + 'static> Key for Signal<A> {
    type Value = ();
    type Args = A;
    fn name(&self) -> &'static str {
        self.name
    }
}

/// The built-in lifecycle events. Their names are part of the sandwich format
/// and are kept verbatim. They are signals: every handler already has a
/// [`crate::Loaf`] handle, so nothing needs to flow through the chain.
pub mod events {
    use super::Signal;
    use crate::Error;

    /// Run once per slice, in input order, during `load()`.
    pub const LOAD: Signal = Signal::new("loaf:load");
    /// Run by `initialize()`.
    pub const INITIALIZE: Signal = Signal::new("loaf:init");
    /// Run by `ready()`.
    pub const READY: Signal = Signal::new("loaf:rdy");
    /// Run by `shutdown()`, in **reverse** dependency order.
    pub const SHUTDOWN: Signal = Signal::new("loaf:signal:-1");
    /// Run when `initialize()` or `ready()` fails. The args carry the error.
    pub const UNCAUGHT_ERROR: Signal<Error> = Signal::new("loaf:error");
    /// Run when a handler panics. The args carry `Error::HandlerPanicked`.
    pub const UNHANDLED_REJECTION: Signal<Error> = Signal::new("loaf:error:rejected-fly");

    /// Every built-in event name, in declaration order.
    pub const ALL: [&str; 6] = [
        LOAD.name(),
        INITIALIZE.name(),
        READY.name(),
        SHUTDOWN.name(),
        UNCAUGHT_ERROR.name(),
        UNHANDLED_REJECTION.name(),
    ];
}
