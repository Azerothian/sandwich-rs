# sandwich-rs

A tokio-based async Rust port of the execution model of
[Azerothian/sandwich](https://github.com/Azerothian/sandwich). It has named
lifecycle events, **slices** that handle them, per-event dependency rules that
order the handlers, and chained (waterfall) execution where each handler gets
the previous handler's result.

Slices are ordinary Rust crates linked in at compile time. There are no DLLs
and no FFI.

**Documentation:**

- [`docs/guide.md`](docs/guide.md): setup and how to use the library (start
  here).
- [`docs/specifications.md`](docs/specifications.md): the exact behaviour and
  API.
- [`docs/sandwich-rs.md`](docs/sandwich-rs.md): the original design plan.

**Spec pin:** sandwich `1.1.1`, commit `223a80a` (the last commit before
upstream's v2 rewrite). The Rust tests port that commit's jest suites.

| Crate | What it is |
| --- | --- |
| [`sandwich`](sandwich) | The engine: `Jam`, `Loaf`, `Slice`, `Event<T, A>`, `Signal<A>`, dependencies. Runs every handler as a tokio task; `all` / `emit_all` run them in parallel. |
| [`sandwich-macros`](sandwich-macros) | The `#[slice]` attribute macro and `#[derive(Section)]`, re-exported from `sandwich` with the `macros` feature (off by default), and `#[sandwich::test]` with `macros` + `testing`. |
| [`slices/sw-module1..3`](slices) | The README "complex example" slices. |
| [`slices/sw-sea-orm`](slices/sw-sea-orm) | A slice that owns a SeaORM connection. Other slices add entities through the `sea-orm:schema` waterfall. |
| [`slices/sw-notes`](slices/sw-notes) | An app slice on top of `sw-sea-orm`, plus `examples/notes.rs`. |

## Writing a slice crate

```toml
# slices/my-slice/Cargo.toml
[dependencies]
sandwich = { path = "../../sandwich", features = ["macros"] }
```

With the `macros` feature, a slice is an `impl` block. Each `#[on(KEY)]`
method is a handler, and the `#[slice(..)]` arguments declare the rest.
Handlers ask for what they need by parameter type (`Arc<Args>`, `Loaf`,
`Context<Config>`, `Dep<OtherSlice>`, …), and the compiler checks each method
against its key:

```rust
use std::sync::Arc;
use sandwich::{events, slice, Dep, Error, Event, Loaf, Slice};

/// A waterfall: each handler gets the previous handler's String.
/// The crate that defines an event owns its value type.
pub const GREET: Event<String> = Event::new("my-slice:greet");

pub struct MySlice;

#[slice(
    name = "my-slice",
    depends(OtherSlice),   // OtherSlice must be loaded, and runs before me
    allow(GREET),          // crumbs are deny-by-default; this allows GREET for every slice
)]
impl MySlice {
    /// A signal handler. Its parameters are filled in by the engine:
    /// here the engine itself and another slice.
    #[on(events::INITIALIZE)]
    async fn init(self: Arc<Self>, loaf: Loaf, other: Dep<OtherSlice>) -> Result<(), Error> {
        let s = loaf.execute(GREET, "hi".to_string(), ()).await?;
        println!("{s} ({})", other.name());
        Ok(())
    }

    /// An event handler: the previous value last, returns the next one.
    #[on(GREET)]
    async fn greet(self: Arc<Self>, prev: String) -> Result<String, Error> {
        Ok(format!("{prev} from my-slice"))
    }
}
```

`depends(..)` takes a slice type (`OtherSlice`), a name (`"other"`), or a
builder such as `on(EV).required_before(["x"])` or `one_of(["a", "b"])`.
`ignore(KEY)` leaves this slice out of a crumb, and a `#[register]` method can
add anything the arguments can't express. The full rules are in
[spec §3.4](docs/specifications.md#34-the-slice-macro).

Without the feature, implement `Slice` by hand: `name` plus a `register` that
calls `r.depends(..)`, `r.allow(..)`, `r.on(..)` and `r.on_signal(..)`. That
is exactly what the macro generates; `examples/basic.rs` shows it.

The app depends on the slice crates, lists them in a `Jam`, and loads it.
Input order matters: `LOAD` runs in that order, and it breaks ties in the
sort.

```rust
let (loaf, report) = Jam::new("app").slice(OtherSlice).slice(MySlice).load().await?;
// a bad slice is in report.failures; only a dependency cycle is an Err
loaf.start().await?;      // initialize + ready
loaf.shutdown().await?;   // in reverse dependency order
```

Handlers own their parameters (`Arc<Self>`, `Arc<Args>`, …), so their futures
are `'static + Send`. Keep slice state behind the slice's own `Mutex` or
atomics. To reach another slice, take a `Dep<OtherSlice>` parameter (or call
`loaf.get::<OtherSlice>()`). For app-wide config, provide it on the `Jam` with
`.context(AppConfig { .. })` and take a `Context<AppConfig>` parameter. The
`app` example shows both, and the [guide](docs/guide.md) covers every
parameter type. Wrap foreign errors with `.handler_err()?`
(`sandwich::ResultExt`). To run several instances of one slice (two HTTP
listeners), give it a marker type parameter so each instance is its own
type: `Dep<Listener<Health>>`, `depends(Listener<Health>)`
([guide §9.2](docs/guide.md#92-calling-another-slice-directly)).

Settings from environment variables go in a **config section**, a
`#[derive(Section)]` struct with `#[env("NAME", default = ..)]` fields. A slice
declares it (`#[slice(.., sections(Http))]`), so a missing or bad value fails
that slice in the `LoadReport` instead of panicking. Handlers take a
`Section<Http>` parameter. Precedence, lowest first: field default, slice
defaults, the variable, then the app's `Jam::configure::<Http>(..)`. Tests
set variables with `Jam::with_env` instead of touching the process
environment ([guide §9.4](docs/guide.md#94-config-from-the-environment)).
The `dotenv` feature adds `.env` files below the process environment, and
`#[env("NEW", alias = "OLD")]` keeps renamed variables working. After load,
`loaf.sections()` shows each value and where it came from (secrets as
`***`), and `loaf.config_errors()` lists every problem at once
([guide §9.5](docs/guide.md#95-env-files-renamed-variables-and-the-config-report)).

For servers, `loaf.shutdown_with_timeout(Duration::from_secs(25))` stops
slices in reverse dependency order within a grace period, aborts the one
still running when it runs out, and reports which slices did not stop;
`loaf.abort_shutdown()` (on a second signal) cuts it short at once
([guide §6.1](docs/guide.md#61-stopping-a-server-deadlines-and-a-second-signal)).

A slice marked `#[slice(degradable)]` (or a handler returning
`Error::degraded(reason)`) doesn't stop `start()`: it is recorded in
`loaf.degraded()`, the slices that require it are skipped, and readiness
reports why ([guide §6.2](docs/guide.md#62-starting-without-a-part-degraded-slices)).
Slices declare named readiness and liveness checks
(`r.readiness("db", |me| async move { .. })`), and a health endpoint asks
them all with `loaf.readiness().await`, which also accounts for the
lifecycle phase ([guide §6.3](docs/guide.md#63-health-checks)).

For tests, the `testing` feature builds a fresh app per test from your
`fn configure() -> Jam` and always shuts it down, even when the test panics:

```rust
#[sandwich::test(jam = configure)]
async fn checkout_works(loaf: Loaf) { /* ... */ }
```

See [guide §14](docs/guide.md#14-testing-slices).

## Running the examples

```sh
cargo run -p sandwich --example basic     # a slice written by hand
cargo run -p sandwich --example complex
cargo run -p sandwich --example app       # cross-slice access + app config
cargo run -p sandwich --example settings --features macros   # config sections
cargo test -p sandwich --example settings --features macros,testing   # ... and its tests
cargo run -p sw-notes --example notes     # builds sqlx; not in default-members
```

`cargo build` and `cargo test` cover the engine, the macro and the module slices. Use
`cargo test --workspace` to include the SeaORM crates.

## Deviations from upstream

The full table is in [spec §12](docs/specifications.md#12-differences-from-sandwich-111).
The main ones:

- **Typed keys.** `Event<T, A>` is a waterfall and `Signal<A>` is a
  notification. Lifecycle events are signals, which replaces TS's
  `ignoreReturn` option.
- **Typestate lifecycle.** Crumb configuration lives on `Jam`, and
  `Jam::load()` consumes it and returns a `Loaf`. You can't configure crumbs
  after loading or load twice.
- **Declarations in `register`.** Dependencies, `allow` and `ignore` are
  declared through the `Registrar`, with typed keys and typed slice
  references.
- **`SHUTDOWN` runs in reverse dependency order**, so a slice can still use
  its dependencies while it shuts down.
- **Errors are data.** A missing dependency or a failing `LOAD` fails only
  that slice, and the failure cascades. Load-time problems are `LoadError`s
  in the `LoadReport`.
- **`oneOf` is a requirement only.** It doesn't order slices.
- **The complex example prints module2's `Initialize` last.** The 1.1.1
  README's order can't come out of sandwich's own sort, and upstream fixed its
  README in v2.
