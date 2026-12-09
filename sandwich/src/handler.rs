//! Handler functions with flexible parameters.
//!
//! A handler registered with [`Registrar::handle`] (or `#[on(KEY)]` in the
//! `#[slice]` macro) is a function whose first parameter is the slice,
//! `Arc<Self>`, followed by any parameters the engine can fill in, and, for an
//! event, the previous value last:
//!
//! ```ignore
//! // a Signal<Order> handler: just the args
//! async fn placed(self: Arc<Self>, order: Arc<Order>) -> Result<(), Error>
//!
//! // an Event<u32> handler: just the previous value
//! async fn discount(self: Arc<Self>, price: u32) -> Result<u32, Error>
//!
//! // inject app config, another slice and the engine
//! async fn ready(self: Arc<Self>, config: Context<AppConfig>, users: Dep<Users>, loaf: Loaf)
//!     -> Result<(), Error>
//! ```
//!
//! Each parameter's type says what is passed in (see [`FromCall`]). The
//! compiler checks the whole signature against the key's type.

use std::future::Future;
use std::ops::Deref;
use std::sync::Arc;

use crate::chains::BoxFuture;
use crate::error::Error;
use crate::event::{Event, Signal};
use crate::loaf::Loaf;
use crate::slice::{handler, Ctx, Registrar, Slice};

/// A handler parameter the engine can fill in for a call whose args are `A`.
///
/// Built in: [`Ctx<A>`], `Arc<A>` (the call's args), [`Loaf`],
/// [`Context<T>`] (a value from `Jam::context`) and [`Dep<S>`] (another
/// slice). Implement it for your own types to inject them too. If
/// `from_call` fails, the handler is not called and the call fails with that
/// error.
///
/// ```
/// use std::sync::Arc;
/// use sandwich::{Error, FromCall, Loaf};
///
/// struct RequestId(u64);
///
/// impl<A: Send + Sync + 'static> FromCall<A> for RequestId {
///     fn from_call(loaf: &Loaf, _args: &Arc<A>) -> Result<Self, Error> {
///         let counter = loaf.try_context::<std::sync::atomic::AtomicU64>()?;
///         Ok(RequestId(counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst)))
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a handler parameter for a key whose args are `{A}`",
    label = "the engine can't fill in this parameter",
    note = "handler parameters can be `Ctx<{A}>`, `Arc<{A}>` (the args), `Loaf`, `Context<T>`, `Section<T>`, `Dep<S>`, or a type implementing `FromCall<{A}>`",
    note = "an event handler takes the previous value as its last parameter"
)]
pub trait FromCall<A>: Sized + Send + 'static {
    fn from_call(loaf: &Loaf, args: &Arc<A>) -> Result<Self, Error>;
}

impl<A: Send + Sync + 'static> FromCall<A> for Ctx<A> {
    fn from_call(loaf: &Loaf, args: &Arc<A>) -> Result<Self, Error> {
        Ok(Ctx {
            loaf: loaf.clone(),
            args: args.clone(),
        })
    }
}

impl<A: Send + Sync + 'static> FromCall<A> for Arc<A> {
    fn from_call(_loaf: &Loaf, args: &Arc<A>) -> Result<Self, Error> {
        Ok(args.clone())
    }
}

impl<A: Send + Sync + 'static> FromCall<A> for Loaf {
    fn from_call(loaf: &Loaf, _args: &Arc<A>) -> Result<Self, Error> {
        Ok(loaf.clone())
    }
}

/// A handler parameter holding the app-provided value of type `T` (see
/// `Jam::context`). If the jam has none, the call fails with
/// `Error::ContextMissing` and the handler does not run.
pub struct Context<T> {
    inner: Arc<T>,
}

impl<T> Context<T> {
    /// The shared value.
    pub fn as_arc(&self) -> &Arc<T> {
        &self.inner
    }

    /// Take the shared value out.
    pub fn into_arc(self) -> Arc<T> {
        self.inner
    }
}

impl<T> Deref for Context<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> Clone for Context<T> {
    fn clone(&self) -> Self {
        Context {
            inner: self.inner.clone(),
        }
    }
}

impl<A: Send + Sync + 'static, T: Send + Sync + 'static> FromCall<A> for Context<T> {
    fn from_call(loaf: &Loaf, _args: &Arc<A>) -> Result<Self, Error> {
        loaf.try_context::<T>().map(|inner| Context { inner })
    }
}

/// A handler parameter holding another loaded slice, `loaf.get::<S>()`. If
/// none is loaded, the call fails with `Error::SliceNotFound` and the handler
/// does not run. Declare the dependency too (`depends(S)`), so `S` starts
/// first.
pub struct Dep<S> {
    inner: Arc<S>,
}

impl<S> Dep<S> {
    /// The shared value.
    pub fn as_arc(&self) -> &Arc<S> {
        &self.inner
    }

    /// Take the shared value out.
    pub fn into_arc(self) -> Arc<S> {
        self.inner
    }
}

impl<S> Deref for Dep<S> {
    type Target = S;
    fn deref(&self) -> &S {
        &self.inner
    }
}

impl<S> Clone for Dep<S> {
    fn clone(&self) -> Self {
        Dep {
            inner: self.inner.clone(),
        }
    }
}

impl<A: Send + Sync + 'static, S: Slice> FromCall<A> for Dep<S> {
    fn from_call(loaf: &Loaf, _args: &Arc<A>) -> Result<Self, Error> {
        loaf.get::<S>()
            .map(|inner| Dep { inner })
            .ok_or_else(|| Error::SliceNotFound(std::any::type_name::<S>().to_string()))
    }
}

/// A function that can handle a `Signal<A>` for slice `S`. Implemented for
/// `Fn(Arc<S>, P1, .., Pn) -> impl Future<Output = Result<(), Error>>` where
/// every `Pi: FromCall<A>` (up to 8 parameters). `M` only tells the
/// implementations apart; you never name it.
#[diagnostic::on_unimplemented(
    message = "this method can't handle a `Signal<{A}>`",
    label = "its parameters or return type don't fit `Signal<{A}>`",
    note = "a `Signal<{A}>` handler is `async fn(self: Arc<Self>, ..) -> Result<(), Error>`",
    note = "`..` is up to 8 of: `Ctx<{A}>`, `Arc<{A}>`, `Loaf`, `Context<T>`, `Section<T>`, `Dep<S>`, or a type implementing `FromCall<{A}>`"
)]
pub trait SignalHandler<S, A, M>: Send + Sync + 'static {
    #[doc(hidden)]
    fn call(
        this: &Arc<Self>,
        slice: Arc<S>,
        loaf: Loaf,
        args: Arc<A>,
    ) -> BoxFuture<Result<(), Error>>;
}

/// A function that can handle an `Event<T, A>` for slice `S`. Implemented for
/// `Fn(Arc<S>, P1, .., Pn, T) -> impl Future<Output = Result<T, Error>>`
/// where every `Pi: FromCall<A>` (up to 8 parameters).
#[diagnostic::on_unimplemented(
    message = "this method can't handle an `Event<{T}, {A}>`",
    label = "its parameters or return type don't fit `Event<{T}, {A}>`",
    note = "an `Event<{T}, {A}>` handler is `async fn(self: Arc<Self>, .., prev: {T}) -> Result<{T}, Error>`",
    note = "`..` is up to 8 of: `Ctx<{A}>`, `Arc<{A}>`, `Loaf`, `Context<T>`, `Section<T>`, `Dep<S>`, or a type implementing `FromCall<{A}>`"
)]
pub trait EventHandler<S, T, A, M>: Send + Sync + 'static {
    #[doc(hidden)]
    fn call(
        this: &Arc<Self>,
        slice: Arc<S>,
        loaf: Loaf,
        args: Arc<A>,
        prev: T,
    ) -> BoxFuture<Result<T, Error>>;
}

macro_rules! impl_handlers {
    ($($P:ident),*) => {
        impl<S, A, F, Fut, $($P,)*> SignalHandler<S, A, ($($P,)*)> for F
        where
            S: Send + Sync + 'static,
            A: Send + Sync + 'static,
            F: Fn(Arc<S>, $($P,)*) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<(), Error>> + Send + 'static,
            $($P: FromCall<A>,)*
        {
            #[allow(non_snake_case, unused_variables)]
            fn call(
                this: &Arc<Self>,
                slice: Arc<S>,
                loaf: Loaf,
                args: Arc<A>,
            ) -> BoxFuture<Result<(), Error>> {
                let f = this.clone();
                Box::pin(async move {
                    $( let $P = <$P as FromCall<A>>::from_call(&loaf, &args)?; )*
                    f(slice, $($P,)*).await
                })
            }
        }

        impl<S, T, A, F, Fut, $($P,)*> EventHandler<S, T, A, ($($P,)*)> for F
        where
            S: Send + Sync + 'static,
            T: Send + 'static,
            A: Send + Sync + 'static,
            F: Fn(Arc<S>, $($P,)* T) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<T, Error>> + Send + 'static,
            $($P: FromCall<A>,)*
        {
            #[allow(non_snake_case, unused_variables)]
            fn call(
                this: &Arc<Self>,
                slice: Arc<S>,
                loaf: Loaf,
                args: Arc<A>,
                prev: T,
            ) -> BoxFuture<Result<T, Error>> {
                let f = this.clone();
                Box::pin(async move {
                    $( let $P = <$P as FromCall<A>>::from_call(&loaf, &args)?; )*
                    f(slice, $($P,)* prev).await
                })
            }
        }
    };
}

impl_handlers!();
impl_handlers!(P1);
impl_handlers!(P1, P2);
impl_handlers!(P1, P2, P3);
impl_handlers!(P1, P2, P3, P4);
impl_handlers!(P1, P2, P3, P4, P5);
impl_handlers!(P1, P2, P3, P4, P5, P6);
impl_handlers!(P1, P2, P3, P4, P5, P6, P7);
impl_handlers!(P1, P2, P3, P4, P5, P6, P7, P8);

/// A key (`Event` or `Signal`) that handler `H` can handle for slice `S`.
/// This is what [`Registrar::handle`] checks; you never implement it.
#[diagnostic::on_unimplemented(
    message = "this handler doesn't match `{Self}`",
    label = "its parameters or return type don't fit `{Self}`",
    note = "a `Signal<A>` handler is `async fn(self: Arc<Self>, ..) -> Result<(), Error>`",
    note = "an `Event<T, A>` handler is `async fn(self: Arc<Self>, .., prev: T) -> Result<T, Error>`",
    note = "`..` is any of: `Ctx<A>`, `Arc<A>`, `Loaf`, `Context<T>`, `Section<T>`, `Dep<S>`, or a type implementing `FromCall<A>`"
)]
pub trait Handles<S: Slice, H, M> {
    #[doc(hidden)]
    fn register_handler(self, r: &mut Registrar<S>, handler: H);
}

impl<S, A, H, M> Handles<S, H, M> for Signal<A>
where
    S: Slice,
    A: Send + Sync + 'static,
    H: SignalHandler<S, A, M>,
{
    fn register_handler(self, r: &mut Registrar<S>, h: H) {
        let h = Arc::new(h);
        let slice = r.slice().clone();
        let erased = handler(r.name.clone(), move |cx: Ctx<A>, (): ()| {
            H::call(&h, slice.clone(), cx.loaf, cx.args)
        });
        r.add(self.name(), erased);
    }
}

impl<S, T, A, H, M> Handles<S, H, M> for Event<T, A>
where
    S: Slice,
    T: Send + 'static,
    A: Send + Sync + 'static,
    H: EventHandler<S, T, A, M>,
{
    fn register_handler(self, r: &mut Registrar<S>, h: H) {
        let h = Arc::new(h);
        let slice = r.slice().clone();
        let erased = handler(r.name.clone(), move |cx: Ctx<A>, prev: T| {
            H::call(&h, slice.clone(), cx.loaf, cx.args, prev)
        });
        r.add(self.name(), erased);
    }
}
