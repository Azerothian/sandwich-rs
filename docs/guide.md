# sandwich-rs guide

How to set up sandwich-rs and build an application out of slices. For the
exact rules behind each feature, follow the links to the
[specification](specifications.md).

## Contents

1. [What you are building](#1-what-you-are-building)
2. [Setup](#2-setup)
3. [Your first app](#3-your-first-app)
4. [Writing slices](#4-writing-slices) (including [handler parameters](#43-handler-parameters))
5. [Events and signals](#5-events-and-signals)
6. [The lifecycle](#6-the-lifecycle)
7. [Dependencies and ordering](#7-dependencies-and-ordering)
8. [Crumbs: which events are active](#8-crumbs-which-events-are-active)
9. [App config and talking to other slices](#9-app-config-and-talking-to-other-slices) (including [config from the environment](#94-config-from-the-environment))
10. [Slice state](#10-slice-state)
11. [Errors](#11-errors)
12. [Adding handlers at runtime](#12-adding-handlers-at-runtime)
13. [Organising slice crates](#13-organising-slice-crates)
14. [Testing slices](#14-testing-slices)
15. [Runtimes](#15-runtimes)
16. [Troubleshooting](#16-troubleshooting)

---

## 1. What you are building

A sandwich-rs app is a set of **slices**, which are independent modules, run
by an engine called the **`Loaf`**.

- A slice handles **events** by name: the built-in lifecycle events
  (`INITIALIZE`, `READY`, `SHUTDOWN`, …) and any custom events slices
  define.
- Slices declare **dependencies** ("run me after the database slice"). For
  every event, the engine sorts the slices that handle it into an ordered
  chain.
- Running an event runs its chain in order. In a **waterfall event** each
  handler gets the previous handler's result; in a **signal** every handler
  gets the same input.
- You configure the app with a **`Jam`**, which lists slices and settings,
  and turn it into a `Loaf` with `load()`.

Slices are ordinary Rust crates or modules compiled into your app. There is
no plugin loading at runtime.

---

## 2. Setup

### 2.1 Requirements

- Rust **1.85** or later (2021 edition).
- [tokio](https://tokio.rs) for your `main`: the engine runs every handler
  as a tokio task (see [§15](#15-runtimes)).

### 2.2 Add the dependency

The crates aren't on crates.io; use them from git:

```toml
[dependencies]
sandwich = { git = "https://github.com/Azerothian/sandwich-rs", features = ["macros"] }
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

Or as a path dependency, if you vendor the repository:

```toml
sandwich = { path = "../sandwich-rs/sandwich", features = ["macros"] }
```

### 2.3 Features

| Feature | Default | What it adds |
| --- | --- | --- |
| `macros` | off | The `#[slice]` attribute macro (`sandwich::slice`) and `#[derive(Section)]` for config sections ([§9.4](#94-config-from-the-environment)). It pulls in `syn` and `quote` at compile time only. Without it, you write `impl Slice` (and `impl FromEnv`) by hand ([§4.2](#42-by-hand)). |
| `testing` | off | `sandwich::testing`, a fresh app per test that always shuts down, and with `macros` also `#[sandwich::test]` ([§14](#14-testing-slices)). No extra dependencies. Turn it on in `[dev-dependencies]`. |

The guide uses the macro. Every macro example has an equivalent hand-written
form.

---

## 3. Your first app

```rust
use std::sync::Arc;
use sandwich::{events, slice, Error, Jam};

pub struct Hello;

#[slice(name = "hello")]
impl Hello {
    #[on(events::INITIALIZE)]
    async fn init(self: Arc<Self>) -> Result<(), Error> {
        println!("hello from a slice");
        Ok(())
    }

    #[on(events::SHUTDOWN)]
    async fn shutdown(self: Arc<Self>) -> Result<(), Error> {
        println!("goodbye");
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    // 1. configure and load
    let (loaf, report) = Jam::new("my-app").slice(Hello).load().await?;
    for f in &report.failures {
        eprintln!("{} did not load: {}", f.slice, f.error);
    }

    // 2. run: INITIALIZE, then READY
    loaf.start().await?;

    // ... your app runs here, for example until Ctrl-C ...

    // 3. stop: SHUTDOWN
    loaf.shutdown().await
}
```

The three steps are always the same:

1. **`Jam::new(..)…load()`** builds every slice, checks dependencies and
   builds the event chains. It returns the `Loaf` and a `LoadReport`. A slice
   that can't load (a missing dependency, for example) is listed in
   `report.failures`, and the rest of the app still loads.
2. **`loaf.start()`** emits `INITIALIZE`, then `READY`.
3. **`loaf.shutdown()`** emits `SHUTDOWN`, with dependents first.

The repository has runnable versions:

```sh
cargo run -p sandwich --example basic     # one slice, written by hand
cargo run -p sandwich --example complex   # three slice crates, custom events
cargo run -p sandwich --example app       # config, cross-slice access, the macro
cargo run -p sw-notes --example notes     # a SeaORM database slice
```

---

## 4. Writing slices

### 4.1 With `#[slice]`

Put `#[slice(..)]` on an `impl` block of your slice type, and mark handler
methods with `#[on(KEY)]`:

```rust
#[slice(name = "pricing", allow(PRICE, ORDER_PLACED, TAXED))]
impl Pricing {
    // an event handler: the previous value last, returns the next one
    #[on(PRICE)]
    async fn base(self: Arc<Self>, price: u32) -> Result<u32, Error> {
        Ok(price + 100)
    }

    // an event handler that also asks for the call's args
    #[on(TAXED)]
    async fn tax(self: Arc<Self>, region: Arc<Region>, price: u32) -> Result<u32, Error> {
        Ok(price + price * region.rate_percent / 100)
    }

    // a signal handler: just the signal's args
    #[on(ORDER_PLACED)]
    async fn log_order(self: Arc<Self>, order: Arc<Order>) -> Result<(), Error> {
        println!("order {} for {}", order.id, order.total);
        Ok(())
    }
}
```

Rules for handler methods:

- It is an **`async fn`** whose receiver is **`self: Arc<Self>`**, not
  `&self`. Handler futures must own their data, and an `Arc` clone is cheap.
- After `self` come **whatever parameters you need**, filled in by the engine
  ([§4.3](#43-handler-parameters)). For an **event**, the previous value comes
  last.
- It returns `Result<(), Error>` for a signal and `Result<T, Error>` for an
  `Event<T, ..>`.
- The compiler checks the method against the key's type; a mismatch says
  "this method can't handle a `Signal<Order>`" and lists what fits.
- Other methods and constructors in the same block are left alone.

`#[slice(..)]` arguments:

| Argument | Example | Meaning |
| --- | --- | --- |
| `name` (required) | `name = "pricing"` or `name = NAME` | The slice's unique name |
| `depends(..)` | `depends(Inventory, "audit")` | Dependencies ([§7](#7-dependencies-and-ordering)) |
| `allow(..)` | `allow(PRICE)` | Activate custom events ([§8](#8-crumbs-which-events-are-active)) |
| `ignore(..)` | `ignore(events::READY)` | Leave this slice out of an event |

For anything the arguments can't express, a `#[register]` method gets the raw
`Registrar` at the end of registration:

```rust
#[register]
fn extra(self: &Arc<Self>, r: &mut Registrar<Self>) {
    r.on_signal(events::SHUTDOWN, |me, _cx| async move { Ok(()) });
}
```

Full macro reference: [spec §3.4](specifications.md#34-the-slice-macro).

### 4.2 By hand

The macro generates an `impl Slice`. Writing it yourself is equivalent, and
it's the way to go for slices whose name is only known at runtime:

```rust
impl Slice for DiscountsByHand {
    fn name(&self) -> &str {
        "discounts-by-hand"
    }

    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.depends(Dependency::slice::<Pricing>());
        r.on(PRICE, |_me, _cx, price: u32| async move { Ok(price * 90 / 100) });
    }
}
```

`Registrar` has `on` (events) and `on_signal` (signals) for closures with the
fixed shapes `|me, cx, prev|` and `|me, cx|`, plus `handle(KEY, f)` for
functions with any parameters from [§4.3](#43-handler-parameters)
(`r.handle(PRICE, Self::discount)`), and `depends`, `allow` and `ignore`. Both
styles can be mixed in one app.

### 4.3 Handler parameters

A handler asks for what it needs by parameter type, and the engine fills each
one in for every call:

| Parameter | What you get | If it can't be filled in |
| --- | --- | --- |
| `Arc<A>` | the call's args (an `Order`, a `Region`, …) | — |
| `Ctx<A>` | `cx.loaf` and `cx.args` together | — |
| `Loaf` | the engine, to run other events | — |
| `Context<T>` | an app value from `Jam::context` ([§9.1](#91-config-from-main)); use it like a `&T` | the call fails with `ContextMissing` |
| `Dep<S>` | another slice ([§9.2](#92-calling-another-slice-directly)); use it like a `&S` | the call fails with `SliceNotFound` |
| your own type | anything that implements `FromCall` | your error |

Up to 8 of these, in any order. Then, for an event, the previous value:

```rust
#[on(events::READY)]
async fn ready(
    self: Arc<Self>,
    config: Context<AppConfig>,
    inventory: Dep<Inventory>,
    loaf: Loaf,
) -> Result<(), Error> {
    inventory.take(2)?;
    loaf.emit(SOLD, 2).await?;
    println!("sold 2, prices in {}", config.currency);
    Ok(())
}
```

If a parameter can't be filled in, the handler isn't called, and the call
fails with that error, attributed to your slice.

**Your own parameter types.** Implement `FromCall` to have the engine build
a value from the `Loaf` (and the call's args, if you need them):

```rust
use sandwich::{Error, FromCall, Loaf};

pub struct Currency(String);

impl<A: Send + Sync + 'static> FromCall<A> for Currency {
    fn from_call(loaf: &Loaf, _args: &Arc<A>) -> Result<Self, Error> {
        Ok(Currency(loaf.try_context::<AppConfig>()?.currency.clone()))
    }
}

// now any handler can take `currency: Currency`
```

`sw-sea-orm` does this with `Db`, so database slices can write
`async fn seed(self: Arc<Self>, db: Db) -> Result<(), Error>`.

---

## 5. Events and signals

Events are typed keys. Define each one once, as a `pub const` in the crate
that owns it:

```rust
use sandwich::{Event, Signal};

// waterfall: a u32 flows through every handler
pub const PRICE: Event<u32> = Event::new("shop:price");

// waterfall with shared args: every handler also sees a &Region
pub const TAXED: Event<u32, Region> = Event::new("shop:taxed");

// signal: every handler gets the same Order
pub const ORDER_PLACED: Signal<Order> = Signal::new("shop:order-placed");
```

Names must be unique across the app. Prefixing them with the crate
(`shop:price`) is a good habit.

| | `Event<T, A>` | `Signal<A>` |
| --- | --- | --- |
| Use when | handlers build up or transform a value | handlers react to something |
| Handler | `(self, .., prev: T) -> Result<T, Error>` | `(self, ..) -> Result<(), Error>` |
| Run with | `execute`, `condition`, `all` | `emit`, `emit_all` |

`..` is any parameters from [§4.3](#43-handler-parameters); `Arc<A>` gets the
args. Running them from anywhere you have a `Loaf` (in `main`, or a `loaf:
Loaf` parameter in a handler):

```rust
// waterfall: pricing adds 100, then discounts takes 10%
let price = loaf.execute(PRICE, 1000, ()).await?;               // 990

// with args
let taxed = loaf.execute(TAXED, 1000, Region { rate_percent: 10 }).await?;

// stop at the first result that matches
let first_over = loaf.condition(PRICE, |p| *p > 1000, 1000, ()).await?;  // 1100

// every handler gets the start value, concurrently; results in chain order
let each = loaf.all(PRICE, 1000, ()).await?;                    // [1100, 900]

// signals
loaf.emit(ORDER_PLACED, Order { id: 7, total: 990 }).await?;     // in order
loaf.emit_all(ORDER_PLACED, order).await?;                      // concurrently
```

If no slice handles an event, `execute` returns the start value and `emit`
returns `Ok(())`. A handler may call `loaf.execute(..)` itself, up to 64
levels deep. See [spec §7](specifications.md#7-chain-execution).

---

## 6. The lifecycle

| Event | Emitted by | Typical use |
| --- | --- | --- |
| `events::LOAD` | `load()`, once per slice, in input order | Cheap setup that needs no other slice |
| `events::INITIALIZE` | `start()` / `initialize()` | Connect to things, build state, register schemas |
| `events::READY` | `start()` / `ready()` | Everything is initialised: start work, talk to other slices |
| `events::SHUTDOWN` | `shutdown()` | Release resources. Runs **dependents first**. |
| `events::UNCAUGHT_ERROR` | a failing `initialize` / `ready` | Report startup failures ([§11](#11-errors)) |
| `events::UNHANDLED_REJECTION` | a panicking handler | Report panics |

Order inside each event follows dependencies ([§7](#7-dependencies-and-ordering)).
`SHUTDOWN` runs in the reverse order, so a slice can still use what it depends
on while it shuts down. For example, a slice that depends on the database
slice can flush to the database before the connection closes.

`start()` can be called again after `shutdown()`; the handlers simply run
again.

### 6.1 Stopping a server: deadlines and a second signal

A server has a grace period to stop in (Kubernetes sends `SIGTERM`, then
`SIGKILL` 30 s later). `shutdown_with_timeout` runs `SHUTDOWN` in the same
order, but every handler runs even if one fails, and when the time is up the
handler still running is aborted and the rest are skipped. The report says
which slices did not stop:

```rust
use std::time::Duration;

// listen for signals before load() (in a container, PID 1 drops a signal
// it has no handler for), then:
let (loaf, _) = jam.load().await?;
loaf.start().await?;
sigterm.recv().await;

// a second signal stops the shutdown at once
let l = loaf.clone();
tokio::spawn(async move {
    sigterm.recv().await;
    l.abort_shutdown();
});

let report = loaf.shutdown_with_timeout(Duration::from_secs(25)).await?;
if !report.is_clean() {
    eprintln!("not stopped: {:?}; failed: {:?}", report.unfinished, report.failed);
}
```

`shutdown_until(future)` cuts the shutdown short when your own future
finishes instead (a `select!` of a timer and a signal, say). sandwich never
installs a signal handler itself.

`loaf.phase()` says where the app is: `Loaded`, `Starting`, `Running`,
`Stopping` or `Stopped`. A health endpoint can use it to fail liveness once
the app is stopping.

### 6.2 Starting without a part: degraded slices

By default the first failing `INITIALIZE` or `READY` handler stops
`start()`. A server often wants the opposite for some parts: with its
settings missing or a service down, keep the health endpoint up and say
why on `/readyz`, instead of exiting and crash-looping. Opt in per slice:

```rust
#[slice(name = "worker", degradable)]      // any start failure degrades it
impl Worker { /* ... */ }

// or, from any INITIALIZE / READY handler, for one kind of failure:
let Ok(config) = PoolConfig::from_env() else {
    return Err(Error::degraded("MANAGEWARE_POOL is not set"));
};
```

`start()` then records the slice as degraded and carries on. Slices that
require it are skipped (and recorded as degraded too); they also skip
`SHUTDOWN`, since they never started. Everything else starts normally:

```rust
loaf.start().await?;                       // Ok
for d in loaf.degraded() {
    eprintln!("{} is degraded: {}", d.slice, d.reason);
}
```

The health checks below report each degraded slice, and each slice that
failed to load (`loaf.load_failures()`), as a failed readiness check, so
`/readyz` answers 503 with the reason without any extra code.

### 6.3 Health checks

Each slice says what it needs to be ready, and one place asks them all.
Declare checks in `register` (with `#[slice]`, from a `#[register]`
method):

```rust
#[register]
fn checks(self: &Arc<Self>, r: &mut Registrar<Self>) {
    r.readiness("db", |me| async move {
        me.pool.ping().await.map_err(|e| e.to_string())
    });
    r.readiness_sync("queue", |me| {
        if me.polling.load(Ordering::SeqCst) { Ok(()) } else { Err("not polling".into()) }
    });
}
```

For something a handler creates, add the check then:
`loaf.add_check(Probe::Readiness, "worker", move || ..)`.

Your health endpoint (a slice of its own) runs them all at once:

```rust
let report = loaf.probe_within(Probe::Readiness, Duration::from_secs(2)).await;
let status = if report.is_ok() && !report.checks.is_empty() { 200 } else { 503 };
let body = report.to_string();   // "phase: running (ok)\ndb: ok\nqueue: not polling"
```

`is_ok()` also needs the app to be `Running` (readiness) or not stopping
(liveness), so `/readyz` fails while starting and once shutdown begins. A
check that panics or times out is a failed check, never a crash.

---

## 7. Dependencies and ordering

Declare dependencies in `#[slice(depends(..))]` (or `r.depends(..)`):

```rust
#[slice(
    name = "reports",
    depends(Pricing),                              // by type: Pricing must load; runs before me
    depends("audit"),                              // by name: the same, without a crate dependency
    depends(on(PRICE).optional_after(["cache"])),  // only for PRICE: "cache" runs after me, if loaded
    depends(one_of(["postgres", "sqlite"])),       // at least one must load (no ordering)
)]
impl Reports {}
```

| Form | Required? | Orders? |
| --- | --- | --- |
| `Type` / `"name"` | yes | yes, before me, for every event |
| `on(EV).required_before([..])` / `.required_after([..])` | yes | for `EV` only |
| `on(EV).optional_before([..])` / `.optional_after([..])` | no | for `EV` only, if present |
| `rules().required_before([..])` and friends | as named | for every event |
| `one_of([..])` | at least one | no |

- **Typed vs named.** `depends(Pricing)` catches typos at compile time but
  makes your crate depend on `Pricing`'s crate. `depends("pricing")` keeps
  the crates independent.
- **Missing dependencies don't crash the app.** The slice that needs them
  goes into `report.failures`, and so does every slice that needs *that*
  slice. Everything else loads.
- **Cycles** are configuration bugs: `load()` returns
  `Err(LoadError::Cycle(..))` naming the slices involved.
- **Ties** keep the order you listed slices in the `Jam`.

To see the result, `loaf.crumbs()` maps each event to its ordered slice
names, and `loaf.sorted_slice_names()` gives the overall order.

Exact rules: [spec §5](specifications.md#5-dependency-system).

---

## 8. Crumbs: which events are active

An event only gets a chain (a "crumb") if it is **allowed**. Like the
original sandwich, custom events are **denied by default**: if nothing allows
`PRICE`, handlers for it are registered but never run.

The crate that owns an event normally allows it, which allows it for every
slice:

```rust
#[slice(name = "pricing", allow(PRICE, ORDER_PLACED))]
```

The app can also adjust the list on the `Jam`:

```rust
let (loaf, _) = Jam::new("app")
    .allow(PRICE)              // activate an event
    .restrict(DEBUG)           // never activate this one, even if a slice allows it
    .disallow(events::READY)   // remove an event, built-ins included
    .slice(Pricing)
    .load()
    .await?;
```

A slice can leave itself out of one event with `ignore(KEY)`.

If a handler never runs, check this first ([§16](#16-troubleshooting)). See
[spec §6](specifications.md#6-crumb-system).

---

## 9. App config and talking to other slices

### 9.1 Config from `main`

Put app-wide values on the `Jam`, one per type:

```rust
pub struct AppConfig {
    pub currency: String,
}

let (loaf, _) = Jam::new("store")
    .context(AppConfig { currency: "AUD".into() })
    .slice(Inventory::new(5))
    .slice(Checkout)
    .load()
    .await?;
```

Ask for it as a handler parameter, or read it from a `Loaf`:

```rust
async fn ready(self: Arc<Self>, config: Context<AppConfig>) -> Result<(), Error> { /* config.currency */ }

let config = loaf.try_context::<AppConfig>()?;   // Arc<AppConfig>, or Err(ContextMissing)
let maybe = loaf.context::<AppConfig>();          // Option<Arc<AppConfig>>
```

Context is read-only and available from the first `LOAD` handler on. For
shared mutable state, provide something with interior mutability
(`Mutex<..>`, atomics), or use `Jam::context_arc(arc)` to keep a handle in
`main` too.

Config that only one slice needs is simpler as a constructor argument:
`Inventory::new(5)`.

### 9.2 Calling another slice directly

Ask for the other slice as a `Dep<T>` parameter, and call its methods:

```rust
#[slice(name = "checkout", depends(Inventory))]
impl Checkout {
    #[on(events::READY)]
    async fn ready(
        self: Arc<Self>,
        config: Context<AppConfig>,
        inventory: Dep<Inventory>,
    ) -> Result<(), Error> {
        inventory.take(2)?;
        println!("sold 2, prices in {}", config.currency);
        Ok(())
    }
}
```

Outside a handler parameter list, `loaf.get::<Inventory>()` returns the same
slice as an `Option<Arc<Inventory>>`.

Declare the dependency too (`depends(Inventory)`), so `Inventory` is
initialised first and shut down last. `main` can use `loaf.get::<T>()` the
same way.

**Several instances of one slice** (two HTTP listeners, two database
pools): give the slice a marker type parameter, so each instance is its own
type. The marker carries what differs, such as the name:

```rust
pub trait Instance: Send + Sync + 'static {
    const NAME: &'static str;
}
pub struct Health;
impl Instance for Health { const NAME: &'static str = "listener-health"; }
pub struct Service;
impl Instance for Service { const NAME: &'static str = "listener-service"; }

pub struct Listener<I: Instance> { port: u16, _i: PhantomData<I> }

#[slice(name = I::NAME)]
impl<I: Instance> Listener<I> { /* handlers */ }

#[slice(name = "api", depends(Listener<Service>))]
impl Api {
    #[on(events::INITIALIZE)]
    async fn init(self: Arc<Self>, service: Dep<Listener<Service>>) -> Result<(), Error> {
        Ok(())
    }
}

let jam = Jam::new("app")
    .slice(Listener::<Health> { port: 9000, _i: PhantomData })
    .slice(Listener::<Service> { port: 8080, _i: PhantomData })
    .slice(Api);
```

`get::<Listener<Health>>()`, `Dep<Listener<Health>>` and
`depends(Listener<Health>)` each pick that instance, and each instance is
started and shut down in its own place in the dependency order.
`parton-axum`'s `AxumSlice<I>` works this way. Two instances of the *same*
type also load (with different names), but `get`, `Dep` and typed
dependencies only see the first; reach the others with
`get_named::<T>("name")` and `depends("name")`.

### 9.3 Talking through events

When the caller shouldn't know who listens, the owner defines an event and
emits it. Any slice that knows the key can handle it:

```rust
// in the inventory crate
pub const STOCK_LOW: Signal<String> = Signal::new("inventory:stock-low");
// … somewhere in Inventory:  loaf.emit(STOCK_LOW, item).await?;

// in any other crate
#[on(STOCK_LOW)]
async fn reorder(self: Arc<Self>, item: Arc<String>) -> Result<(), Error> { /* ... */ Ok(()) }
```

Use direct calls for queries and commands with one obvious receiver, and
events for notifications and for extension points. Waterfall events are the
tool for letting several slices contribute to one value; `sw-sea-orm` uses
one to collect database entities from every slice. See
`sandwich/examples/app.rs` for both styles together.

### 9.4 Config from the environment

Settings that come from environment variables (ports, URLs, keys) go in a
**config section**: a struct with `#[derive(Section)]`, one `#[env(..)]`
per field.

```rust
use std::time::Duration;
use sandwich::{Secret, Section};

#[derive(Debug, Clone, Section)]
#[section(name = "shop", prefix = "SHOP_")]
pub struct Shop {
    #[env("PORT", default = 8080)]                       // SHOP_PORT, default 8080
    pub port: u16,
    #[env("CURRENCIES", default = "AUD", separator = "|")]
    pub currencies: Vec<String>,                         // "AUD|NZD"
    #[env("CART_TTL", default = "30m")]                  // 30, 30s, 500ms, 5m, 1h, 7d
    pub cart_ttl: Duration,
    #[env("API_KEY")]                                    // no default: required
    pub api_key: Secret<String>,                         // never printed
    #[env("BANNER")]
    pub banner: Option<String>,                          // None when unset
}
```

- A string `default` is parsed like the variable (`"30m"`, `"AUD|NZD"`);
  any other `default` is a value of the field's type.
- A field with no `default` is required, unless it is an `Option` (unset
  is `None`) or a `Vec` (unset is empty). An empty variable counts as
  unset.
- Durations are whole seconds, or a whole number with `ms`, `s`, `m`, `h`
  or `d`.
- `Secret<T>` prints as `***` in `Debug` and is left out of error
  messages; read it with `.expose()`.
- For your own field types, implement `sandwich::config::EnvValue` (one
  `parse_env(&str)` function).

A slice that needs the section **declares** it, so a missing or bad value
fails that slice at load, in the `LoadReport`, instead of in the middle of a
request. It can also set its own defaults:

```rust
#[slice(name = "checkout", sections(Shop))]
impl Checkout {
    #[register]
    fn defaults(self: &Arc<Self>, r: &mut Registrar<Self>) {
        r.section_defaults::<Shop>(|s| s.banner = Some("Welcome!".into()));
    }

    #[on(events::READY)]
    async fn ready(self: Arc<Self>, shop: Section<Shop>) -> Result<(), Error> {
        println!("listening on {}", shop.port);
        Ok(())
    }
}
```

By hand, that is `r.section::<Shop>()` or `r.section_defaults::<Shop>(..)`
in `register`. Outside a handler, read it with `loaf.section::<Shop>()?`
(an `Arc<Shop>`).

The app has the last word, in code:

```rust
let (loaf, report) = Jam::new("shop")
    .slice(Checkout)
    .configure::<Shop>(|s| s.cart_ttl = s.cart_ttl.min(Duration::from_secs(3600)))
    .load()
    .await?;
```

Each value comes from, lowest to highest:

| | Source | Example |
| --- | --- | --- |
| 1 | the field's `default` | `default = 8080` |
| 2 | each declaring slice's `section_defaults`, in slice order | `s.port = 3000` |
| 3 | the environment variable (from `.env`, the process or `with_env`; [§9.5](#95-env-files-renamed-variables-and-the-config-report)) | `SHOP_PORT=9000` |
| 4 | the app's `Jam::configure` | `s.port = 443` |

With `SHOP_PORT=9000` set and the four lines above, `port` is `443`;
without the `configure` it is `9000`; without the variable too, `3000`.

Sections are read once and cached. If `SHOP_API_KEY` is unset, or
`SHOP_PORT=eighty`, `checkout` (and every other slice that declared `Shop`)
is in `report.failures` with `LoadError::Section`, naming the section, the
variable and the slice; slices that don't use `Shop` load normally. A
section no slice declared is read the first time someone asks for it, and
a problem is an `Error::Section`.

The jam reads the process environment by default. `Jam::with_env(name,
value)`, `with_envs([..])` and `without_env(name)` change what this jam
sees without touching the process, and `isolated_env()` ignores the process
environment entirely; tests use them ([§14](#14-testing-slices)).
`sandwich/examples/settings.rs` puts all of this together.

### 9.5 `.env` files, renamed variables and the config report

**`.env` files** (the `dotenv` feature) sit *under* the process
environment, as in Laravel and most `.env` loaders:

```rust
let jam = Jam::new("shop")
    .dotenv_optional(".env")?        // or .dotenv(path): the file must exist
    .slice(Checkout);
```

For each variable, the first of these that has it wins: `Jam::with_env`,
the process environment, then the `.env` files in the order they were
loaded (and the first assignment within a file). An empty value counts as
unset, and it hides the layers below it. The file is read when you call
`dotenv`, so a syntax error comes back there. The error names the file,
the line number and the variable, never the line's text, which may hold a
secret. Quotes, escapes, `export`, comments and `${VAR}` references work as
in `dotenvy`. Single quotes keep `$` as written. A `${VAR}` is looked up in
the process environment first, then in earlier lines of the same file; it
never sees `with_env` values, and it sees the process environment even in
an `isolated_env()` jam.

**Renamed variables.** When a variable gets a new name, keep the old one
as an alias:

```rust
#[derive(Debug, Clone, Section)]
#[section(name = "db", prefix = "SHOP_")]
pub struct Db {
    /// Where the database is.
    #[env("DATABASE_URL", alias = "DATABASE_URL", alias = "DB_URL")]
    pub url: String,                 // SHOP_DATABASE_URL, else DATABASE_URL, else DB_URL
}
```

Within one layer the canonical name wins, then the aliases in order. But
layers come first: an old name still set in the process environment (or
with `with_env`) beats the new name in a `.env` file, so a deployment that
hasn't been updated isn't overridden by a stale file.
Aliases are used exactly as written; the prefix doesn't apply to them. A
bad value names the variable that was actually used.

**The config report.** After `load()`, `loaf.sections()` lists every
section the jam declared or read. For each section you get its fields,
with each value as text (a `Secret` as `***`) and where it came from:

```rust
use sandwich::config::{ConfigErrors, ValueSource};

let (loaf, report) = jam.load().await?;
if !report.failures.is_empty() {
    // every problem in every section, one per line, no secrets
    eprintln!("{}", ConfigErrors(&loaf.config_errors()));
}
for section in loaf.sections() {
    for f in &section.fields {
        println!("{} = {:?} [{}]", f.info.variable, f.value, f.source);
        if let Some(old) = f.alias_in_use() {
            eprintln!("`{old}` is deprecated: use `{}`", f.info.variable);
        }
    }
}
for name in loaf.unread_env_names("SHOP_") {
    eprintln!("`{name}` is set but nothing reads it");
}
```

`f.source` is a `ValueSource`: `Default`, `SliceDefault { slice }`,
`Env { name }` (the process), `DotEnv { file, name }`, `WithEnv { name }`
or `Code` (`Jam::configure` changed it). A variable that is set counts as
the source even when its value equals the default. `Code` and
`SliceDefault` are found by comparing values, so a closure that sets a
field to the value it already has doesn't show. A secret's default is
reported as `***`. `f.info` is the field's
`FieldInfo`: its canonical variable, aliases, default as text, whether it
is required or secret, the list separator, the kind of value and its doc
comment. That is enough to generate a `.env.example`. `Shop::fields()`
gives the same list without loading anything. `loaf.env_names()` lists
every variable that is set (names only).

`loaf.config_errors()` has every problem, not only the first: a derived
section checks each field on its own (`FromEnv::check`).
`report.section_errors()` gives the first error of each failed section,
straight from the `LoadReport`, without the "missing dependency" failures
that follow from it.

---

## 10. Slice state

Handlers get `Arc<Self>`, so state lives in the slice behind interior
mutability:

```rust
pub struct Counter {
    seen: AtomicUsize,           // counters, flags
    first: OnceLock<String>,     // set once, during INITIALIZE
    users: Mutex<Vec<String>>,   // anything else
}
```

**Never hold a `std::sync::Mutex` guard across an `.await`.** Copy what you
need out of the lock, or scope the guard in a block that ends before the
`.await`:

```rust
{
    let mut users = self.users.lock().unwrap();
    users.push(name.clone());
}                                   // guard dropped here
loaf.emit(USER_ADDED, name).await?;
```

Holding it would make the future non-`Send`, which the compiler rejects, and
can deadlock if another handler needs the same lock.

---

## 11. Errors

There are two error types:

- **`LoadError`**, while loading. Per-slice problems land in
  `report.failures`. Only a dependency cycle, or calling it outside a tokio
  runtime, makes `load()` itself fail.
- **`Error`**, at runtime, from handlers and engine calls. `?` converts a
  `LoadError` into an `Error`.

**Returning errors from handlers.** Wrap foreign errors with `handler_err()`;
the engine records which event and slice they came from:

```rust
use sandwich::ResultExt;

let port: u16 = s.parse().handler_err()?;
let row = model.insert(&db).await.handler_err()?;
return Err(Error::msg("out of stock"));
```

Callers can recover the original with
`err.source_error()?.downcast_ref::<DbErr>()`.

**Startup failures.** If an `INITIALIZE` or `READY` handler fails, every
`UNCAUGHT_ERROR` handler runs, and then `start()` returns the error. Slices
that already started aren't stopped for you, but you still hold the `Loaf`:

```rust
#[slice(name = "reporter")]
impl Reporter {
    #[on(events::UNCAUGHT_ERROR)]
    async fn report(self: Arc<Self>, error: Arc<Error>) -> Result<(), Error> {
        eprintln!("startup failed: {error}");
        Ok(())
    }
}

// in main
if let Err(e) = loaf.start().await {
    eprintln!("start failed: {e}");
    loaf.shutdown().await?;
}
```

**Panics** in handlers are caught. They become `Error::HandlerPanicked`, run
`UNHANDLED_REJECTION` handlers, and stop that chain like any error. One bad
slice never takes the engine down.

**Inspecting load failures:**

```rust
for f in &report.failures {
    match &f.error {
        LoadError::MissingDependency { dependency, .. } => eprintln!("{} needs {dependency}", f.slice),
        other => eprintln!("{}: {other}", f.slice),
    }
}
```

Full table: [spec §8](specifications.md#8-errors).

---

## 12. Adding handlers at runtime

Slices register at load time, but the `Loaf` also accepts free-standing
handlers afterwards:

```rust
loaf.push(PRICE, "rounding", |_cx, p: u32| async move { Ok(p / 10 * 10) })?;  // at the end
loaf.unshift(PRICE, "first", |_cx, p: u32| async move { Ok(p) })?;            // at the start
loaf.push_signal(ORDER_PLACED, "audit", |cx| async move { Ok(()) })?;

loaf.lock(PRICE);     // freeze the chain: push / unshift / clear do nothing
loaf.unlock(PRICE);
loaf.clear(PRICE);    // remove every handler
```

Changes apply to the next call; a call that is already running keeps the
chain it started with. Runtime handlers skip the allow list.

---

## 13. Organising slice crates

A typical workspace:

```text
my-app/
├── Cargo.toml          # workspace
├── app/                # binary: builds the Jam, provides config, runs the loaf
└── slices/
    ├── db/             # owns the connection and the DB_* events
    ├── users/          # depends on db
    └── http/           # depends on users
```

Guidelines:

- **One slice per crate** (or per module in small apps). The crate exports
  the slice type and the events it owns.
- **The owner of an event defines and `allow`s it.** Other crates import the
  constant.
- **Depend on crates only for what you call.** If you only need ordering, use
  a string dependency (`depends("db")`) and skip the crate dependency.
- **Keep `main` thin:** read config, build the `Jam`, `load`, `start`, wait,
  `shutdown`.

The repository's `slices/` directory follows this layout. `sw-sea-orm` and
`sw-notes` show a database slice and a feature slice that contributes to it.

---

## 14. Testing slices

Turn on the `testing` feature for tests:

```toml
[dev-dependencies]
sandwich = { git = "https://github.com/Azerothian/sandwich-rs", features = ["macros", "testing"] }
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

Write **one** function that builds the app under test, and give every test
a fresh app from it:

```rust
use sandwich::{Jam, Loaf};

fn configure() -> Jam {
    Jam::new("test")
        .isolated_env()                        // ignore variables on this machine
        .with_env("SHOP_API_KEY", "test-key")
        .context(AppConfig { currency: "AUD".into() })
        .slice(Inventory::new(5))
        .slice(Checkout)
}

#[sandwich::test(jam = configure)]
async fn checkout_sells_stock(loaf: Loaf) {
    assert!(loaf.get::<Inventory>().unwrap().take(4).is_err());   // 2 already sold
}

// adjust the jam for one test; extra arguments go to #[tokio::test]
#[sandwich::test(jam = configure().with_env("SHOP_PORT", "0"), flavor = "multi_thread")]
async fn binds_any_port(loaf: Loaf) -> Result<(), Error> {
    assert_eq!(loaf.section::<Shop>()?.port, 0);
    Ok(())
}
```

For each test, `#[sandwich::test]`:

1. loads the jam. If any slice failed, the test fails with **every** failure
   listed, one per line;
2. starts it (a start error fails the test, after shutting down);
3. runs your function with the `Loaf`;
4. **always** shuts it down, even if your function panicked. A failing
   `assert!` still fails the test with its own message, and
   `#[should_panic]` works.

`jam = configure` names a function, called once per test; any other
expression (`configure().with_env(..)`) is used as the jam. If a test can
hang, put the timeout inside the test body: a timeout wrapped around the
whole test drops it without shutting the app down.

Without the macro, call the function it wraps:

```rust
#[tokio::test]
async fn checkout_sells_stock() {
    sandwich::testing::run(configure(), |loaf: Loaf| async move {
        assert!(loaf.get::<Checkout>().is_some());
    })
    .await;
}
```

**Tests where boot must fail:**

```rust
use sandwich::{testing, LoadError};

#[tokio::test]
async fn a_missing_key_fails_checkout() {
    let failures = testing::load_fails(configure().without_env("SHOP_API_KEY")).await;
    assert!(matches!(&failures[0].error, LoadError::Section { slice, .. } if slice == "checkout"));
}

#[tokio::test]
async fn an_unreachable_database_fails_start() {
    let err = testing::start_fails(configure().with_env("DB_URL", "postgres://nowhere")).await;
    assert!(err.to_string().contains("connect"));
}
```

`load_fails` returns the `LoadReport` failures; `start_fails` loads (every
slice must load), starts, shuts down, and returns the start error.

**Environment variables in tests.** Set them on the jam with `with_env`,
never with `std::env::set_var`: tests run in parallel, and the process
environment is shared by all of them. A jam's variables are seen only by
that jam.

**A `.env.testing` file.** With the `dotenv` feature too,
`Jam::for_testing(env!("CARGO_MANIFEST_DIR"))?` is
`Jam::new("test").isolated_env()` plus that directory's `.env.testing`, if
it has one. It never reads the developer's `.env`, so tests stay
hermetic:

```rust
fn configure() -> Jam {
    Jam::for_testing(env!("CARGO_MANIFEST_DIR"))
        .expect(".env.testing is valid")
        .slice(Checkout)
}
```

**Several apps in one test.** Each `Loaf` is self-contained: two loafs
built from the same slices (two stacks of a multi-service test, say) can run
at once in one process without seeing each other's state, events or
shutdown. Keep slice state in the slice, never in a `static` or
`OnceLock`, so this holds for your slices too.

Other useful checks:

- `report.failures` / `report.failure("name")` for dependency wiring, when
  you call `jam.load()` yourself.
- `loaf.crumb(EVENT)` for the handler order of an event.
- `loaf.execute(..)` / `loaf.emit(..)` to drive a single event without the
  whole lifecycle.
- To capture output, give the slice an output sink in its constructor, as
  `sw-module1`'s `with_output` does.

---

## 15. Runtimes

The engine runs on tokio: every handler is a task spawned on the current
runtime.

- `execute`, `condition` and `emit` run one handler at a time, in chain
  order.
- `all()` and `emit_all()` start every handler before waiting for any, so on
  a multi-thread runtime (`#[tokio::main]`'s default) they run **in
  parallel** on different threads. On a `current_thread` runtime they
  interleave on one thread.
- Dropping a call (for example in a `tokio::time::timeout` or `select!`)
  aborts the handlers it started.
- Outside a tokio runtime, `load()` returns `LoadError::NoRuntime` and other
  calls return `Error::NoRuntime`.

Handlers still shouldn't block their thread for long: use
`tokio::task::spawn_blocking` for CPU-heavy or blocking work.

---

## 16. Troubleshooting

| Symptom | Likely cause |
| --- | --- |
| A handler never runs | The event isn't allowed ([§8](#8-crumbs-which-events-are-active)), the slice `ignore`s it, or the slice failed to load (check `report.failures`). `loaf.crumbs()` shows what is active. |
| A slice is missing at runtime | It is in `report.failures`: a missing dependency, a duplicate name, or a failing `LOAD` handler. |
| `load()` returns `Err(Cycle)` | Two slices depend on each other, possibly through one event's rules. The error lists the slices involved. |
| `EventTypeMismatch` | Two `Event`/`Signal` constants share a name with different types. Define each event once and import it. |
| `ContextMissing` | A `Context<T>` parameter or `try_context::<T>()`, but `main` never called `.context(T)` on the `Jam`. |
| `SliceNotFound` from a `Dep<S>` parameter | No slice of type `S` loaded: it isn't in the `Jam`, or it is in `report.failures`. |
| `RecursionLimit` | Handlers call `execute` / `emit` on each other in a loop deeper than 64 levels. |
| A config value isn't what you expect | Print `loaf.sections()`: each field's value and its `source` (default, a slice's default, which variable or `.env` file, or `Jam::configure`). |
| `NoRuntime` | `load()` or a call ran outside a tokio runtime: call it from `#[tokio::main]` / `#[tokio::test]` or inside `Runtime::block_on`. |
| `HandlerCancelled` | The runtime shut down (or aborted the task) while a handler was running. |
| "future cannot be sent between threads safely" | A handler holds a `Mutex` guard (or another non-`Send` value) across an `.await` ([§10](#10-slice-state)). |
| `#[slice]` says "a handler takes `self: Arc<Self>`" | Change `&self` to `self: Arc<Self>`. |
| "this method can't handle a `Signal<..>`" / "an `Event<..>`" | The handler's parameters or return type don't fit the key. A signal handler returns `Result<(), Error>`; an event handler takes the previous value **last** and returns `Result<T, Error>`; every other parameter must be one of [§4.3](#43-handler-parameters). |
| "a handler parameter can't borrow" | Take `Arc<Order>` instead of `&Order`. |
| An untyped closure with `r.handle` won't compile | Write the parameter types out, or use `r.on` / `r.on_signal` with the fixed `|me, cx, prev|` / `|me, cx|` shapes. |
| `cannot find attribute slice` | Enable the `macros` feature on the `sandwich` dependency. |
| Wrong order in a chain | Add or fix `depends(..)`. Without rules, slices keep their `Jam` order. `loaf.crumb(EVENT)` shows the order. |
