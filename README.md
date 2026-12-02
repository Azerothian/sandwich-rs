# sandwich-rs

An async Rust port, on tokio, of the execution model of
[Azerothian/sandwich](https://github.com/Azerothian/sandwich). It has named
lifecycle events, **slices** that handle them, per-event dependency rules that
order the handlers, and chained (waterfall) execution where each handler gets
the previous handler's result.

Slices are ordinary Rust crates linked in at compile time. There are no DLLs
and no FFI. The design is in [`docs/sandwich-rs.md`](docs/sandwich-rs.md).

**Spec pin:** sandwich `1.1.1`, commit `223a80a` (the last commit before
upstream's v2 rewrite). The Rust tests port that commit's jest suites.

| Crate | What it is |
| --- | --- |
| [`sandwich`](sandwich) | The engine: `Loaf`, `Jam`, `Slice`, `Event<T, A>`, dependencies. Depends only on `tokio` (`rt`, `sync`). |
| [`slices/sw-module1..3`](slices) | The README "complex example" slices. |
| [`slices/sw-sea-orm`](slices/sw-sea-orm) | A slice that owns a SeaORM connection. Other slices add entities through the `sea-orm:schema` waterfall. |
| [`slices/sw-notes`](slices/sw-notes) | An app slice on top of `sw-sea-orm`, plus `examples/notes.rs`. |

## Writing a slice crate

```toml
# slices/my-slice/Cargo.toml
[dependencies]
sandwich = { path = "../../sandwich" }
```

```rust
use std::sync::Arc;
use sandwich::{events, Dependency, Event, Registrar, Slice};

/// The crate that defines an event owns its value type.
pub const GREET: Event<String> = Event::new("my-slice:greet");

pub struct MySlice;

impl Slice for MySlice {
    fn name(&self) -> &str { "my-slice" }

    // "other" must be loaded, and runs before me for every event.
    fn dependencies(&self) -> Vec<Dependency> { vec![Dependency::name("other")] }

    // Crumbs are deny-by-default (as in sandwich). Allowing a custom event
    // here allows it for every slice.
    fn allow(&self) -> Vec<&'static str> { vec![GREET.name()] }

    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(events::INITIALIZE, |_me, loaf, (), _args| async move {
            let s = loaf.execute(GREET, "hi".to_string(), ()).await?;
            println!("{s}");
            Ok(())
        });
        r.on(GREET, |_me, _loaf, prev: String, _args| async move {
            Ok(format!("{prev} from my-slice"))
        });
    }
}
```

The app depends on the slice crates and lists them in the `Jam`. Input order
matters: `Load` runs in that order, and it breaks ties in the sort.

```rust
let loaf = Loaf::new(Jam::new("app").slice(Other).slice(MySlice));
let report = loaf.start().await?;      // a bad slice ends up in report.failures
loaf.shutdown().await?;
```

Handlers get owned `Arc<Self>` and `Loaf` handles, so their futures are
`'static + Send`. Keep slice state behind the slice's own `Mutex` or atomics.
To reach another slice, use `loaf.get::<OtherSlice>("other")`.

## Running the examples

```sh
cargo run -p sandwich --example basic
cargo run -p sandwich --example complex
cargo run -p sw-notes --example notes     # builds sqlx; not in default-members
```

`cargo build` and `cargo test` cover the engine and the module slices. Use
`cargo test --workspace` to include the SeaORM crates.

## Deviations from upstream and from the plan

These are deliberate, and each one has a test that pins it:

- **Complex example order.** The plan's expected output (copied from the 1.1.1
  README) puts `[module2](NewEvents.Initialize)` second. Sandwich's own sort
  can't produce that order: the only `module1:initialize` edge is
  module3 → module2, so module1 is queued before module2. Upstream's v2 README
  shows the order this repo prints. See
  [`sandwich/tests/complex_example.rs`](sandwich/tests/complex_example.rs).
- **`ready()` re-throws**, like `initialize()`. The jest suite expects this
  ("ready calls UncaughtError handlers and rethrows"). Plan §1.1 says it only
  re-throws when the `UncaughtError` handler fails.
- **Lifecycle events carry `()`** (plan §4.1). The TS test that chains an
  `Initialize` return value is ported with a custom crumb.
- **Failing `Load` handler:** only that slice fails, into `LoadReport`, and
  the failure cascades. TS rejects `load()`.
- **`oneOf` is a requirement only** (§9 Q3). The TS cases where `oneOf` orders
  slices now assert input order.
- **`UNCAUGHT_ERROR` / `UNHANDLED_REJECTION` are `Event<(), Error>`**.
  `Error` is `Clone`, so handlers get `Arc<Error>` rather than
  `Arc<Arc<Error>>`.
- **`SeaOrmSlice::db()` returns an owned `DatabaseConnection`**, not a
  reference. The connection sits in a `Mutex<Option<_>>` so that `shutdown`
  can take and close it, and `db()` returns an error after that.
- Not ported: `sync` chains, `devMode`, loggers, `cwd`, dynamic module
  loading, `buildSlice`/`clone`, and the `uncaughtException` listener. Each
  test file lists the jest cases it skips and why.
