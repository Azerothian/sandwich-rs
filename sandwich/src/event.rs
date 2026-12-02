//! Typed event keys and the built-in lifecycle events.

use std::fmt;
use std::marker::PhantomData;

/// A typed event key (sandwich's crumb name).
///
/// `T` flows through the chain: each handler receives the previous handler's
/// `T` and returns the next one. `A` is the shared, read-only extra-args type
/// (sandwich's `...args`); every handler gets the same `Arc<A>`.
///
/// Define an event once, as a `const` in the crate that owns it:
///
/// ```
/// use sandwich::Event;
/// pub const RANDOM_FUNCTION: Event<String> = Event::new("module1:random-func");
/// ```
pub struct Event<T, A = ()> {
    name: &'static str,
    _p: PhantomData<fn(T, A) -> T>,
}

impl<T, A> Event<T, A> {
    /// A new event key. The name must be unique across all slices.
    pub const fn new(name: &'static str) -> Self {
        Event {
            name,
            _p: PhantomData,
        }
    }

    /// The event (crumb) name.
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

impl<T, A> Clone for Event<T, A> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T, A> Copy for Event<T, A> {}

impl<T, A> fmt::Debug for Event<T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Event").field(&self.name).finish()
    }
}

/// The built-in lifecycle events. Their names are part of the sandwich format
/// and are kept verbatim.
///
/// In TS, lifecycle handlers receive the Loaf as the waterfall value and
/// `return loaf`. In Rust every handler already gets a [`crate::Loaf`] handle,
/// so lifecycle events carry `()` and run with `ignore_return`.
pub mod events {
    use super::Event;
    use crate::Error;

    /// Run once per slice, in input order, during `load()`.
    pub const LOAD: Event<()> = Event::new("loaf:load");
    /// Run by `initialize()`.
    pub const INITIALIZE: Event<()> = Event::new("loaf:init");
    /// Run by `ready()`.
    pub const READY: Event<()> = Event::new("loaf:rdy");
    /// Run by `shutdown()`.
    pub const SHUTDOWN: Event<()> = Event::new("loaf:signal:-1");
    /// Run when `initialize()` or `ready()` fails. The args carry the error.
    pub const UNCAUGHT_ERROR: Event<(), Error> = Event::new("loaf:error");
    /// Run when a handler panics. The args carry `Error::HandlerPanicked`.
    pub const UNHANDLED_REJECTION: Event<(), Error> = Event::new("loaf:error:rejected-fly");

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
