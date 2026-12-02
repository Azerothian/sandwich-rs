//! Flexible handler parameters through `Registrar::handle` (spec §3.5),
//! written by hand rather than with `#[slice]`.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{load, v};
use sandwich::{
    events, Context, Ctx, Dep, Error, Event, FromCall, Jam, Loaf, Registrar, Signal, Slice,
};

pub struct Order {
    id: u64,
}

pub struct Config {
    tax: u32,
}

const ORDER: Signal<Order> = Signal::new("h:order");
const PRICE: Event<u32> = Event::new("h:price");
const TOTAL: Event<u32, Order> = Event::new("h:total");

/// A user-defined injected parameter.
struct Trace(String);

impl<A: Send + Sync + 'static> FromCall<A> for Trace {
    fn from_call(loaf: &Loaf, _args: &Arc<A>) -> Result<Self, Error> {
        Ok(Trace(format!("trace:{}", loaf.name())))
    }
}

/// An injected parameter that can fail or panic.
struct Fragile;

impl<A: Send + Sync + 'static> FromCall<A> for Fragile {
    fn from_call(loaf: &Loaf, _args: &Arc<A>) -> Result<Self, Error> {
        match loaf.name() {
            "panic" => panic!("fragile panicked"),
            "fail" => Err(Error::msg("fragile failed")),
            _ => Ok(Fragile),
        }
    }
}

#[derive(Default)]
struct Shop {
    log: Mutex<Vec<String>>,
    ran: AtomicUsize,
}

impl Shop {
    fn note(&self, s: impl Into<String>) {
        self.log.lock().unwrap().push(s.into());
    }

    async fn no_params(self: Arc<Self>) -> Result<(), Error> {
        self.note("init");
        Ok(())
    }

    async fn args_only(self: Arc<Self>, order: Arc<Order>) -> Result<(), Error> {
        self.note(format!("order {}", order.id));
        Ok(())
    }

    async fn everything(
        self: Arc<Self>,
        cx: Ctx<()>,
        loaf: Loaf,
        config: Context<Config>,
        stock: Dep<Stock>,
        trace: Trace,
    ) -> Result<(), Error> {
        assert_eq!(cx.loaf.name(), loaf.name());
        self.note(format!("tax {} stock {} {}", config.tax, stock.0, trace.0));
        Ok(())
    }

    async fn prev_only(self: Arc<Self>, price: u32) -> Result<u32, Error> {
        Ok(price + 1)
    }

    async fn total(self: Arc<Self>, order: Arc<Order>, prev: u32) -> Result<u32, Error> {
        Ok(prev + order.id as u32)
    }

    async fn fragile(self: Arc<Self>, _f: Fragile) -> Result<(), Error> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl Slice for Shop {
    fn name(&self) -> &str {
        "shop"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.allow(ORDER).allow(PRICE).allow(TOTAL);
        r.handle(events::INITIALIZE, Self::no_params)
            .handle(ORDER, Self::args_only)
            .handle(events::READY, Self::everything)
            .handle(PRICE, Self::prev_only)
            .handle(TOTAL, Self::total)
            .handle(events::SHUTDOWN, Self::fragile);
    }
}

struct Stock(u32);

impl Slice for Stock {
    fn name(&self) -> &str {
        "stock"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        // a typed closure works with `handle` too
        r.handle(PRICE, |_me: Arc<Self>, config: Context<Config>, price: u32| async move {
            Ok(price * config.tax)
        });
    }
}

/// Registers `with_config` on PRICE, to check a missing context.
struct Taxed;

impl Slice for Taxed {
    fn name(&self) -> &str {
        "taxed"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.allow(PRICE);
        r.handle(PRICE, |_me: Arc<Self>, config: Context<Config>, price: u32| async move {
            Ok(price + config.tax)
        });
    }
}

/// Eight injected parameters: the most a handler can take.
struct Wide;

impl Wide {
    #[allow(clippy::too_many_arguments)]
    async fn wide(
        self: Arc<Self>,
        _a: Ctx,
        _b: Loaf,
        _c: Trace,
        _d: Context<Config>,
        _e: Arc<()>,
        _f: Fragile,
        _g: Dep<Stock>,
        _h: Dep<Wide>,
        prev: u32,
    ) -> Result<u32, Error> {
        Ok(prev + 8)
    }
}

impl Slice for Wide {
    fn name(&self) -> &str {
        "wide"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.allow(PRICE).handle(PRICE, Self::wide);
    }
}

dual! {
    async fn every_shape_is_filled_in() {
        let (loaf, report) = load(
            Jam::new("t")
                .context(Config { tax: 3 })
                .slice(Shop::default())
                .slice(Stock(9)),
        )
        .await;
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        loaf.start().await.unwrap();
        loaf.emit(ORDER, Order { id: 4 }).await.unwrap();
        // shop: 10 + 1 = 11, stock: 11 * 3 = 33
        assert_eq!(loaf.execute(PRICE, 10, ()).await.unwrap(), 33);
        assert_eq!(loaf.execute(TOTAL, 10, Order { id: 5 }).await.unwrap(), 15);
        loaf.shutdown().await.unwrap();
        let shop = loaf.get::<Shop>().unwrap();
        assert_eq!(
            *shop.log.lock().unwrap(),
            v(&["init", "tax 3 stock 9 trace:t", "order 4"])
        );
        assert_eq!(shop.ran.load(Ordering::SeqCst), 1);
    }

    async fn a_missing_context_fails_the_call_without_running_the_handler() {
        let (loaf, _) = load(Jam::new("t").slice(Taxed)).await;
        match loaf.execute(PRICE, 1, ()).await {
            Err(Error::ContextMissing(ty)) => assert!(ty.ends_with("Config"), "{ty}"),
            other => panic!("expected ContextMissing, got {other:?}"),
        }
    }

    async fn a_missing_dependency_slice_fails_the_call() {
        // Shop's READY handler asks for Dep<Stock>, which isn't loaded
        let (loaf, _) = load(Jam::new("t").context(Config { tax: 1 }).slice(Shop::default())).await;
        match loaf.ready().await {
            Err(Error::SliceNotFound(ty)) => assert!(ty.ends_with("Stock"), "{ty}"),
            other => panic!("expected SliceNotFound, got {other:?}"),
        }
    }

    async fn a_failing_parameter_is_attributed_to_the_handler() {
        let (loaf, _) = load(Jam::new("fail").slice(Shop::default())).await;
        let e = loaf.shutdown().await.unwrap_err();
        assert!(matches!(&e, Error::Handler { event: "loaf:signal:-1", slice, .. } if slice == "shop"));
        assert_eq!(e.source_error().unwrap().to_string(), "fragile failed");
        assert_eq!(loaf.get::<Shop>().unwrap().ran.load(Ordering::SeqCst), 0);
    }

    async fn a_panicking_parameter_is_caught() {
        let (loaf, _) = load(Jam::new("panic").slice(Shop::default())).await;
        match loaf.shutdown().await {
            Err(Error::HandlerPanicked { message, .. }) => assert_eq!(message, "fragile panicked"),
            other => panic!("expected HandlerPanicked, got {other:?}"),
        }
    }

    async fn eight_injected_parameters() {
        let (loaf, report) = load(
            Jam::new("t")
                .context(Config { tax: 1 })
                .slice(Stock(1))
                .slice(Wide),
        )
        .await;
        assert!(report.failures.is_empty());
        // stock: 2 * 1 = 2, wide: 2 + 8 = 10
        assert_eq!(loaf.execute(PRICE, 2, ()).await.unwrap(), 10);
    }

    async fn handle_and_on_can_be_mixed() {
        struct Mixed;
        impl Slice for Mixed {
            fn name(&self) -> &str {
                "mixed"
            }
            fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
                r.allow(PRICE);
                r.on(PRICE, |_me, _cx, p: u32| async move { Ok(p * 10) });
                r.handle(events::INITIALIZE, |_me: Arc<Self>| async { Ok(()) });
            }
        }
        let (loaf, _) = load(Jam::new("t").slice(Mixed)).await;
        loaf.start().await.unwrap();
        assert_eq!(loaf.execute(PRICE, 2, ()).await.unwrap(), 20);
    }
}
