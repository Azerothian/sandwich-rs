# sandwich-rs — plan

An async Rust execution engine, built on tokio, that uses the execution model of
[Azerothian/sandwich](https://github.com/Azerothian/sandwich) (TypeScript,
v1.1.1). **Slices are ordinary Rust crates** linked in at compile time. There
are no DLLs and no C ABI. Sandwich defines the format: named lifecycle events,
slices that handle them, per-event dependency rules that order the handlers,
and chained execution where each handler gets the previous handler's result.

Status: **plan only**. Nothing here is implemented yet.

---

## 1. What sandwich is (the bits we port)

| Sandwich term | Meaning | Rust equivalent |
| --- | --- | --- |
| **Loaf** | The engine. Loads slices, builds an ordered chain per event, runs the lifecycle. | `sandwich::Loaf` |
| **Slice** | A module: `name`, `dependencies`, `allow`, `ignore`, plus handler functions keyed by event name. | A type implementing `sandwich::Slice`, usually one per crate |
| **Jam** | Config passed to the Loaf (`name`, `slices`, `crumbNames`, `devMode`, `logger`). | `sandwich::Jam` |
| **Crumb** | An event name plus its ordered list of slice handlers. | Internal `Crumb` |
| **Toast** | A loaded, normalised slice (id + resolved `dependencyInfos`). | Internal `LoadedSlice` |
| **Chains** | Per-event function lists with `execute` / `condition` / `all` / `sync`, `push` / `unshift` / `clear` / `lock`. | Internal `Chains` (owned by `Loaf`) |

### 1.1 Lifecycle

`start()` = `load()` → `initialize()` → `ready()`; then `shutdown()` on its own.
The built-in event names are part of the format and are kept verbatim:

| Constant | String |
| --- | --- |
| `LOAD` | `loaf:load` |
| `INITIALIZE` | `loaf:init` |
| `READY` | `loaf:rdy` |
| `SHUTDOWN` | `loaf:signal:-1` |
| `UNCAUGHT_ERROR` | `loaf:error` |
| `UNHANDLED_REJECTION` | `loaf:error:rejected-fly` |

- `load()` builds every slice, runs each slice's `Load` handler in **input order**
  (not dependency order), collects the allowed crumb names, and builds one sorted
  handler chain per crumb.
- `initialize()` executes `Initialize`. On error, it executes `UncaughtError`
  with the error and then **re-throws**.
- `ready()` executes `Ready`. On error, it executes `UncaughtError` and
  re-throws only if that handler itself fails. This differs from `initialize`, and we keep the difference.
- `shutdown()` executes `Shutdown`.

### 1.2 Chained execution

`execute(event, start, ...args)` awaits the handlers for `event` in order. Each one
gets `(prev, ...args, slice)`, and its return value becomes the next `prev`
(a waterfall). With `ignoreReturn`, every handler gets `start` and the result
is `start`. If there are no handlers, it returns `start`.

- `condition(event, pred, start, ...args)` works like `execute`, but stops after
  the first result where `pred(result)` is true.
- `all(event, start, ...args)` is `Promise.all` over every handler, each called
  with `start`.
- `sync` is a synchronous `execute`.
- `push` / `unshift` / `clear` are no-ops while an event is `lock`ed.

Handlers call back into the Loaf, for example `loaf.execute(other)` from inside
`Initialize`. **Re-entrancy is required**: the README "complex" example depends on it.

### 1.3 Dependency format

A slice's `dependencies` is a list of:

- `"name"`: shorthand for "`name` runs **before** me, for **every** event".
- `{ oneOf: ["a", "b"] }`: at least one of these must be loaded. It's only a requirement.
- `DependencyInfo { moduleName?, event?, required?, optional? }`, where `required` is
  `string[]` or `{ before?, after?, incompatible? }` and `optional` is
  `{ before?, after?, incompatible? }`.

Semantics, from `kitchen.ts::sortArrayByDependencyInfo`:

- `before: [X]` adds the edge `X → me`, so X runs first. `after: [X]` adds `me → X`.
- A `required` name that isn't loaded is an error: `Missing required dependency - X`.
- An `optional` name that isn't loaded is dropped silently.
- A dependency with no `event` applies to every crumb. One with `event` applies only to that crumb.
- The sort is Kahn's algorithm with a FIFO queue seeded in slice **input order**,
  so ties keep input order. A cycle is an `AdjacencyError` listing the unsorted vertices.
- Each crumb's chain is the sorted slice list, filtered to slices that handle the
  event and don't list it in `ignore`.

### 1.4 Crumb allow-listing

Only these event names become crumbs: the built-in events, `jam.crumbNames`,
and any name a slice lists in `allow` (which applies to **all** slices).
`loaf.allowCrumb` / `disallowCrumb` adjust the list before `load()`. A slice's
`ignore` removes only its own handler. Anything else is denied (see the
"restrict extra crumbs" tests).

### 1.5 TS quirks we deliberately do **not** copy

| Quirk in sandwich 1.1.1 | sandwich-rs behaviour |
| --- | --- |
| `restrictCrumb` pushes a nested array, so restriction never matches. | `restrict_crumb` works as named. |
| A `oneOf` in a dependency list ends up in `required.before`, and `addEdge(-1, …)` throws. | `oneOf` is only a requirement check (§9 Q3). |
| `incompatible` is typed but never enforced. | Phase 4: `required.incompatible` is a load error; `optional.incompatible` drops that handler. |
| `process.on("uncaughtException")` is registered on every `initialize()`. | No global hook. A handler panic is caught and routed to `UnhandledRejection`. |
| `devMode` pushes logging shims into the chains, where they act as handlers. | `dev_mode` traces through the logger and never touches the chains. |
| Duplicate slice names silently overwrite each other. | A duplicate name is a load failure for the second slice. |
| Values are untyped `any`. | Events are **typed**. See §4. |

---

## 2. Goals and non-goals

**Goals**

1. **Matching semantics.** The ordering and chaining behaviour of sandwich's jest tests
   and README examples, reproduced as Rust tests.
2. **Slices are crates.** A slice is a library crate exposing a type that
   implements `Slice`. The app depends on it in `Cargo.toml` and lists it in
   the `Jam`.
3. **Async on tokio.** The engine API is `async fn`, and handlers are futures.
4. **Typed events.** The value type that flows through a chain is checked by
   the compiler wherever possible, and by `TypeId` at load time otherwise.
5. **Errors are data.** One bad slice is reported in a `LoadReport`. It never
   panics the engine (this follows the repo's `host` philosophy).
6. **Light on dependencies.** `tokio` (`rt`, `sync`) only, plus `tracing` if
   §9 Q5 says so.

**Non-goals (v1)**

- Loading slices at runtime (DLLs, scripts, WASM). Everything is compiled in.
- Wire compatibility with the npm package or JS/TS slices.
- Adding or removing slices after `load()`.

---

## 3. Layout

This doesn't depend on `host` and has no ABI. It lives as a member of the
existing `host/` workspace, so it shares `host/target/` (see §9 Q6 for the
alternative of a top-level workspace).

```text
host/
├── Cargo.toml                 # add sandwich + slices/* to [workspace].members
├── sandwich/                  # crate `sandwich` (lib)
│   ├── Cargo.toml             # deps: tokio { rt, sync }; dev: tokio { macros, rt-multi-thread, test-util }
│   ├── src/
│   │   ├── lib.rs             # re-exports, crate docs
│   │   ├── event.rs           # Event<T, A> typed keys + built-in lifecycle events
│   │   ├── slice.rs           # Slice trait, Registrar
│   │   ├── deps.rs            # Dependency model, normalisation, requirement checks
│   │   ├── graph.rs           # Kahn topo sort + CycleError
│   │   ├── chains.rs          # type-erased handler chains, push/unshift/clear/lock
│   │   ├── loaf.rs            # Loaf + Jam, lifecycle, crumb resolution, execute/all/condition
│   │   └── error.rs
│   ├── examples/
│   │   ├── basic.rs           # README basic example
│   │   └── complex.rs         # README complex example, using the slice crates below
│   └── tests/                 # ported jest tests
└── slices/
    ├── sw-module1/            # lib crate: defines events NEW_INITIALIZE, RANDOM_FUNCTION
    ├── sw-module2/            # lib crate: depends on sw-module1 (for its event keys)
    ├── sw-module3/
    ├── sw-sea-orm/            # SeaORM database slice (§4.5)
    └── sw-notes/              # example app slice using sw-sea-orm (§4.5)
                               #   + examples/notes.rs
```

The SeaORM crates pull in `sqlx` and a lot of compile time. So the workspace
sets `default-members` to everything **except** `sw-sea-orm` / `sw-notes`, and
`cargo build` / `cargo test` stay fast. Use `cargo test --workspace` to include them.
The `sandwich` crate itself never depends on SeaORM.

**Crate dependencies mirror TS imports.** In the TS complex example,
`module2.ts` imports `NewEvents` from `module1.ts`. In Rust, `sw-module2`
depends on `sw-module1` for its `Event` constants. The crate that *defines* an
event owns its value type.

---

## 4. Rust API sketch

### 4.1 Typed events

```rust
/// A typed event key. `T` flows through the chain (prev → result);
/// `A` is the shared, read-only extra-args type (sandwich's `...args`).
pub struct Event<T, A = ()> { name: &'static str, _p: PhantomData<fn(T, A) -> T> }
impl<T, A> Event<T, A> {
    pub const fn new(name: &'static str) -> Self;
    pub const fn name(&self) -> &'static str;
}

pub mod events {
    pub const LOAD: Event<()>                              = Event::new("loaf:load");
    pub const INITIALIZE: Event<()>                        = Event::new("loaf:init");
    pub const READY: Event<()>                             = Event::new("loaf:rdy");
    pub const SHUTDOWN: Event<()>                          = Event::new("loaf:signal:-1");
    pub const UNCAUGHT_ERROR: Event<(), Arc<Error>>        = Event::new("loaf:error");
    pub const UNHANDLED_REJECTION: Event<(), Arc<Error>>   = Event::new("loaf:error:rejected-fly");
}

// in sw-module1:
pub const NEW_INITIALIZE: Event<()>       = Event::new("module1:initialize");
pub const RANDOM_FUNCTION: Event<String>  = Event::new("module1:random-func");
```

In TS, lifecycle handlers receive the Loaf as the waterfall value and
`return loaf`. In Rust, every handler receives a `Loaf` handle, so lifecycle
events carry `()` and run with `ignore_return`.

**Type safety:** the `Registrar` records `TypeId::of::<(T, A)>()` per event
name. If a second slice registers the same name with different types, that slice
fails to load (`Error::EventTypeMismatch`). `execute` downcasts and returns the
same error if someone declares a conflicting `Event` constant. Normally an event
constant is defined once, in its owning crate, so the compiler catches the rest.

### 4.2 Slices

```rust
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

pub trait Slice: Any + Send + Sync + 'static {
    fn name(&self) -> &str;
    fn dependencies(&self) -> Vec<Dependency> { vec![] }
    fn allow(&self) -> Vec<&'static str> { vec![] }
    fn ignore(&self) -> Vec<&'static str> { vec![] }
    /// Declare handlers. Called once during load(), in input order.
    fn register(self: Arc<Self>, r: &mut Registrar<Self>);
}

impl<S: Slice> Registrar<S> {
    pub fn on<T, A, F, Fut>(&mut self, ev: Event<T, A>, f: F)
    where
        T: Send + 'static, A: Send + Sync + 'static,
        F: Fn(Arc<S>, Loaf, T, Arc<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Error>> + Send + 'static;
}
```

Example slice crate (module2 from the README):

```rust
pub struct Module2;
impl Slice for Module2 {
    fn name(&self) -> &str { "module2" }
    fn dependencies(&self) -> Vec<Dependency> {
        vec![
            Dependency::on(RANDOM_FUNCTION).required_before(["module1"]),
            Dependency::name("module3"),
        ]
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(NEW_INITIALIZE, |_s, _loaf, (), _| async {
            println!("[module2](NewEvents.Initialize)");
            Ok(())
        });
        r.on(RANDOM_FUNCTION, |_s, _loaf, prev: String, _| async move {
            println!("  [module2](NewEvents.RandomFunction) - prevResult {prev}");
            Ok("module2".to_string())
        });
    }
}
```

Handlers take owned `Arc<S>` and `Loaf` (both cheap clones), so futures are
`'static + Send`. That makes `all()` spawnable and keeps borrows from crossing
an `.await`. Slice state uses the slice's own interior mutability (`Mutex`,
atomics), the same way a TS slice object mutates itself. A later
`#[slice]` attribute macro can remove the boilerplate (Phase 4).

### 4.3 Loaf and Jam

```rust
pub struct Jam {
    pub name: String,
    pub slices: Vec<Arc<dyn Slice>>,     // input order matters (Load order, sort tie-breaks)
    pub crumb_names: Vec<&'static str>,
    pub dev_mode: bool,
}
// Jam::new("app").slice(Module3).slice(Module1).slice(Module2).crumbs([...])

#[derive(Clone)]          // Arc inside; Send + Sync
pub struct Loaf { /* ... */ }
impl Loaf {
    pub fn new(jam: Jam) -> Self;
    pub fn allow_crumb(&self, names: &[&'static str]);
    pub fn disallow_crumb(&self, names: &[&'static str]);
    pub fn restrict_crumb(&self, names: &[&'static str]);
    pub async fn load(&self) -> Result<LoadReport, Error>;
    pub async fn initialize(&self) -> Result<(), Error>;
    pub async fn ready(&self) -> Result<(), Error>;
    pub async fn start(&self) -> Result<LoadReport, Error>;
    pub async fn shutdown(&self) -> Result<(), Error>;

    pub async fn execute<T, A>(&self, ev: Event<T, A>, start: T, args: A) -> Result<T, Error>;
    pub async fn condition<T, A>(&self, ev: Event<T, A>, pred: impl FnMut(&T) -> bool + Send,
                                 start: T, args: A) -> Result<T, Error>;
    pub async fn all<T: Clone, A>(&self, ev: Event<T, A>, start: T, args: A) -> Result<Vec<T>, Error>;
    pub fn set_options<T, A>(&self, ev: Event<T, A>, opts: ChainOptions);   // ignore_return, …
    pub fn lock<T, A>(&self, ev: Event<T, A>);
    pub fn unlock<T, A>(&self, ev: Event<T, A>);

    /// sandwich's `loaf.get(name)`: typed access to another slice.
    pub fn get<S: Slice>(&self, name: &str) -> Option<Arc<S>>;
    pub fn crumbs(&self) -> BTreeMap<&'static str, Vec<String>>;   // event → ordered slice names
    pub fn sorted_slice_names(&self) -> Vec<String>;
}
```

`LoadReport { loaded: Vec<String>, failures: Vec<SliceFailure> }` has the same
shape and philosophy as `host::PluginReport`.

### 4.4 Async semantics

| Sandwich | sandwich-rs |
| --- | --- |
| `execute`: `await` each handler in turn | The same. Sequential `.await`, never concurrent. Order is the contract. |
| `all`: `Promise.all` | Handlers run **concurrently** in a `tokio::task::JoinSet`. Results come back in chain order. The first error is returned after the others finish. |
| `condition` | Sequential, with an early break. |
| `sync` | Dropped. An async engine has nothing to be synchronous against. |
| `UnhandledRejection` | Fires when a handler **panics** (caught as a `JoinError`, or `catch_unwind` on the future). The error is routed there and then returned as `Err`. |
| Re-entrant `loaf.execute` from a handler | Supported. Internal recursion is `Box::pin`ned, with a depth limit of 64 tracked in a task-local, which gives `Error::RecursionLimit`. |

Implementation notes:

- **No lock is held across `.await`.** Chains live in a `std::sync::RwLock`.
  `execute` snapshots the handler list (`Arc<[Handler]>`) and releases the lock
  before awaiting, so handlers may `push`, `lock` or `allow` freely. CI enforces
  `clippy::await_holding_lock` as an error.
- **No runtime of its own.** The library runs on the caller's tokio runtime and
  works on both `current_thread` and `multi_thread`. Tests run under both.
  Only `all()` needs `Handle::try_current()`, and it returns `Error::NoRuntime`
  instead of panicking.
- **Type erasure.** Internally a handler is
  `Arc<dyn Fn(Loaf, Box<dyn Any + Send>, Arc<dyn Any + Send + Sync>) -> BoxFuture<Result<Box<dyn Any + Send>, Error>>>`.
  `Registrar::on` wraps the typed closure. Downcasts are checked once per call.

### 4.5 Example slice: SeaORM

This shows a real-world slice: [SeaORM](https://www.sea-ql.org/SeaORM/)
(`sea-orm` **2.0.x**, current stable 2.0.4) owns the database connection,
**other slices contribute their entities** to the schema through a waterfall
event, and the app's slices then use the connection. This is the same pattern
as the README complex example (a slice running a custom event from inside its
`Initialize` handler), but doing real work.

**`slices/sw-sea-orm`**

```toml
[dependencies]
sandwich = { path = "../../sandwich" }
sea-orm  = { version = "2.0", default-features = false,
             features = ["sqlx-sqlite", "runtime-tokio", "macros"] }
             # Postgres/MySQL: add "sqlx-postgres"/"sqlx-mysql" + "runtime-tokio-rustls"
```

Events it defines (it owns their types):

| Event | Type | Fired | Purpose |
| --- | --- | --- | --- |
| `DB_SCHEMA` = `"sea-orm:schema"` | `Event<SchemaBuilder>` | during `INITIALIZE`, after connecting | **Waterfall.** Each contributor gets the builder, calls `.register(my::Entity)`, and returns it. Ordering uses normal sandwich dependencies. SeaORM resolves foreign-key order itself, so registration order doesn't matter for correctness. |
| `DB_READY` = `"sea-orm:ready"` | `Event<()>` (`ignore_return`) | right after the schema is applied | Seed data, warm caches. |

The lifecycle inside the slice:

```rust
pub struct SeaOrmSlice {
    opts: ConnectOptions,
    db: OnceLock<DatabaseConnection>,      // set once in INITIALIZE
    schema: SchemaMode,                    // Apply (fresh DB) | Sync (existing DB) | None
}

impl SeaOrmSlice {
    pub fn new(opts: impl Into<ConnectOptions>) -> Self;
    /// For other slices: `loaf.get::<SeaOrmSlice>("sea-orm")?.db()`
    pub fn db(&self) -> Result<&DatabaseConnection, sandwich::Error>;   // Err before INITIALIZE
}

impl Slice for SeaOrmSlice {
    fn name(&self) -> &str { "sea-orm" }
    fn allow(&self) -> Vec<&'static str> { vec![DB_SCHEMA.name(), DB_READY.name()] }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(events::INITIALIZE, |s, loaf, (), _| async move {
            let db = Database::connect(s.opts.clone()).await.map_err(Error::handler)?;
            let builder = loaf.execute(DB_SCHEMA, db.get_schema_builder(), ()).await?;
            match s.schema {
                SchemaMode::Apply => builder.apply(&db).await.map_err(Error::handler)?,
                SchemaMode::Sync  => builder.sync(&db).await.map_err(Error::handler)?,  // "schema-sync" feature
                SchemaMode::None  => {}
            }
            s.db.set(db).ok();
            loaf.execute(DB_READY, (), ()).await
        });
        r.on(events::SHUTDOWN, |s, _loaf, (), _| async move {
            if let Some(db) = s.db.get() { db.clone().close().await.map_err(Error::handler)?; }
            Ok(())
        });
    }
}
```

**`slices/sw-notes`** is a small app slice with a SeaORM entity:

```rust
// entity/note.rs (SeaORM 2.0 entity format)
#[sea_orm::model]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "note")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub title: String,
    pub body: String,
}
impl ActiveModelBehavior for ActiveModel {}

// lib.rs
pub const NOTE_CREATED: Event<note::Model> = Event::new("notes:created");

impl Slice for NotesSlice {
    fn name(&self) -> &str { "notes" }
    fn dependencies(&self) -> Vec<Dependency> { vec![Dependency::name("sea-orm")] }
    fn allow(&self) -> Vec<&'static str> { vec![NOTE_CREATED.name()] }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(DB_SCHEMA, |_s, _loaf, b: SchemaBuilder, _| async move {
            Ok(b.register(note::Entity))
        });
        r.on(DB_READY, |_s, loaf, (), _| async move {
            let db = loaf.get::<SeaOrmSlice>("sea-orm").ok_or(Error::missing("sea-orm"))?.db()?.clone();
            let n = note::ActiveModel { title: Set("hello".into()), body: Set("from a slice".into()), ..Default::default() }
                .insert(&db).await.map_err(Error::handler)?;
            loaf.execute(NOTE_CREATED, n, ()).await?;    // other slices may observe/enrich
            Ok(())
        });
    }
}
```

**`examples/notes.rs`** (in `sw-notes`):

```rust
#[tokio::main]
async fn main() -> Result<(), sandwich::Error> {
    let loaf = Loaf::new(Jam::new("notes-demo")
        .slice(SeaOrmSlice::new(ConnectOptions::new("sqlite::memory:").max_connections(1).to_owned()))
        .slice(NotesSlice));
    loaf.start().await?;
    let db = loaf.get::<SeaOrmSlice>("sea-orm").unwrap().db()?.clone();
    for n in note::Entity::find().all(&db).await.map_err(Error::handler)? {
        println!("{} {} — {}", n.id, n.title, n.body);
    }
    loaf.shutdown().await
}
```

Tests (`sw-notes/tests/`):

- **The schema waterfall:** after `start()`, the `note` table exists and holds the
  seeded row.
- **Contribution order:** a second test slice registers a `tag` entity with
  a foreign key to `note` *before* `notes` in input order, and `apply` still
  succeeds (SeaORM sorts the foreign keys).
- **Missing dependency:** `NotesSlice` without `SeaOrmSlice` puts `notes` into
  `report.failures` (`Missing required dependency - sea-orm`). No panic.
- **Shutdown:** the connection is closed, and `db()` after `shutdown()` gives an
  error rather than a dead pool.
- **Connect failure:** a bad URL makes `initialize()` fail, `UNCAUGHT_ERROR` fires,
  and the error comes back as `Err`.

Notes and assumptions to verify in Phase 2b:

- `sqlite::memory:` gives **each pooled connection its own database**, so the
  example forces `max_connections(1)`, or uses `sqlite:file:demo?mode=memory&cache=shared`.
- `SchemaBuilder` needs to be `Send + 'static` to flow through an `Event`. If
  it isn't, `DB_SCHEMA` carries a `Vec<Box<dyn FnOnce(SchemaBuilder) -> SchemaBuilder + Send>>`
  instead, and the SeaORM slice applies them.
- `sync` needs SeaORM's `schema-sync` feature. `apply` is enough for a fresh database.
- Not in scope: SeaORM's own migration crate (`sea-orm-migration`). A
  `sea-orm:migrate` event that slices contribute `MigrationTrait` steps to is a
  natural follow-up. So is SeaORM's `entity-registry` (`get_schema_registry("crate::entity::*")`)
  as an alternative to the explicit waterfall.

---

## 5. Error and failure policy

| Situation | Behaviour |
| --- | --- |
| Duplicate slice name | The second slice goes into `report.failures`. The others keep loading. |
| Event registered with conflicting types | The later slice goes into `failures` (`EventTypeMismatch`). |
| Required dependency or `oneOf` missing | The declaring slice goes into `failures`. This **cascades**: re-check until nothing more fails (§9 Q2). |
| Cycle in any crumb's sort | `load()` returns `Err(CycleError { event, unsorted })`. This is a configuration error. |
| Error in `initialize` | Run `UncaughtError`, then return `Err`. |
| Error in `ready` | Run `UncaughtError`. Return `Err` only if that also fails (TS parity). |
| Error in user `execute` | `Err(HandlerError { event, slice, source })`. It isn't routed automatically. |
| Handler panic | Caught, `UnhandledRejection` runs, and the result is `Err(HandlerPanicked { event, slice })`. |

---

## 6. Phased delivery

### Phase 0: spec freeze
- Pin the sandwich commit (current `master`, package 1.1.1) in `sandwich/README.md`.
- List every jest case as a Rust test stub (`#[ignore]`):
  `kitchen.test.ts` (requirements, 4 sort cases), `loaf.test.ts` (event order,
  dependency order, independent per-event reordering, crumb filtering,
  allow/restrict/ignore), `topo-graph.test.ts`, `chains.test.ts`,
  `waterfall.test.ts`, plus the README basic and complex expected output.

### Phase 1: core engine
- `event.rs`, `deps.rs`, `graph.rs`, `chains.rs`, `slice.rs`, `loaf.rs`, `error.rs`.
- Un-ignore and pass all of the Phase 0 tests with in-test slices, under both runtime flavours.
- Async tests: `all()` really runs concurrently (two handlers that each wait on
  the other's `Notify` both complete), `execute` stays strictly sequential,
  re-entrant `execute`, the recursion limit, panic → `UnhandledRejection`, and
  an event type mismatch.

**Exit:** `cargo test -p sandwich` is green.

### Phase 2: slice crates and examples
- `slices/sw-module1..3` as library crates, with `sw-module2` depending on
  `sw-module1` for its event keys.
- `examples/basic.rs` and `examples/complex.rs`. The integration tests capture
  the complex example's output and assert it line for line:

```
[module3](NewEvents.Initialize)
[module2](NewEvents.Initialize)
[module1](NewEvents.Initialize) - start
  [module3](NewEvents.RandomFunction) - prevResult start
  [module1](NewEvents.RandomFunction) - prevResult module3
  [module2](NewEvents.RandomFunction) - prevResult module1
[module1](NewEvents.Initialize) - execute(NewEvents.RandomFunction) - result module2
```

(Under deny-by-default crumbs, the example has to put `module1:*` in
`crumb_names` or `allow`. Upstream's README omits this. See §9 Q4.)

**Exit:** `cargo build --workspace && cargo test --workspace` is green, and
`cargo run -p sandwich --example complex` prints the output above.

### Phase 2b: SeaORM example slice
- `slices/sw-sea-orm` and `slices/sw-notes` with `examples/notes.rs`, as in §4.5.
- Settle the two assumptions there (`SchemaBuilder: Send`, and pooling for SQLite in memory).
- Leave them out of `default-members`. CI runs `cargo test --workspace`.

**Exit:** `cargo run -p sw-notes --example notes` prints the seeded note, and
the §4.5 tests are green.

### Phase 3: hardening and docs
- A stress test (many concurrent `execute`s on one `Loaf` under `multi_thread`),
  `lock`/`unlock` from inside handlers, and a `shutdown` ordering test.
- `cargo fmt` / `clippy` clean.
- `sandwich/README.md` with a "write a slice crate" guide. Update the root `AGENTS.md`:
  the repo is no longer only a DLL loader, and `sandwich` depends on tokio.

### Phase 4: optional extensions (each one separate, each one opt-in)
- `incompatible` enforcement (§1.5).
- `dev_mode` tracing (event, slice, duration).
- A `#[slice]` attribute macro (a separate `sandwich-macros` proc-macro crate) to cut
  `register` boilerplate.
- **Auto-registration** via `inventory`/`linkme`: depending on a slice crate
  is enough to register it, so you don't list it in the `Jam`. Caveat: rustc may drop a
  crate that's never referenced, so the app still needs `use sw_module1 as _;`.
- **A named registry plus a config file:** a `SliceRegistry` maps names → constructors
  for compiled-in slices, so a JSON/TOML jam can choose and order them by name.
  That's the closest crate-world equivalent of `slices: ["./module1.ts"]`.

---

## 7. Risks

| Risk | Mitigation |
| --- | --- |
| Type erasure leaks as runtime `EventTypeMismatch` errors. | Events are constants owned by one crate. The `Registrar` checks at load time, so mismatches show up before any `execute`. |
| A lock held across `.await` deadlocks re-entrant handlers. | Snapshot-then-release, and the clippy lint is a hard error. |
| The sort order differs subtly from TS (tie-breaking). | Kahn with a FIFO seeded in input order, the same as `topo-graph.ts`. The tests assert relative order, as the jest tests do. |
| `'static` futures make handlers clone a lot. | Clones are of `Arc`s and the `Loaf` handle only. Values move through the chain without being cloned, except in `all()` (`T: Clone`). |
| SeaORM/sqlx make every workspace build heavy. | The SeaORM crates aren't in `default-members`. `sandwich` never depends on them. |
| A handler error type only carries a `DbErr` as an opaque value. | `Error::handler(impl std::error::Error + Send + Sync + 'static)` keeps the source, so callers can `downcast_ref::<DbErr>()`. |
| Event names are `&'static str`, so you can't build event names at runtime. | Sandwich always uses fixed enum strings. Add `Event::dynamic(String)` only if a need shows up. |

---

## 8. What changed from the DLL version of this plan

The C ABI, `libloading`, `host` reuse, `SW_CRUMB_BLOCKING`/`ASYNC` modes, the
completion callbacks, unload safety and the tokio-across-the-DLL-boundary
problem are all gone. Values went from opaque bytes to typed `Event<T, A>`, and
`loaf.get(name)` is now possible through `Any` downcasting.

---

## 9. Open questions

1. **Blocking handlers:** should `Registrar` also offer `on_blocking(ev, |…| …)`, which wraps
   `spawn_blocking`, for CPU-heavy or blocking slice code? (The plan says yes, cheap to add in Phase 3.)
2. **Missing required dependency:** fail only that slice and cascade (this
   plan), or fail the whole Loaf (TS behaviour)?
3. **`oneOf` ordering:** a requirement only (this plan), or also "run after
   whichever one is present"?
4. **Default crumb policy:** deny by default (as the TS tests do), or allow every event a
   slice registers? With typed events registered explicitly, allow-by-default
   is arguably the more natural fit for Rust, and it keeps the README example as written.
5. **Logging:** add `tracing` as a dependency for `dev_mode`, or use a small
   `Logger` trait the app implements?
6. **Placement:** `host/sandwich` as a workspace member (this plan), or a new
   top-level workspace? It no longer shares anything with `host`.
7. **SeaORM example database:** SQLite in memory only (this plan, with no external
   services), or also a Postgres variant behind a feature for real use?
8. **Migrations:** is the `DB_SCHEMA` waterfall plus `apply`/`sync` enough, or
   should the SeaORM slice also expose `sea-orm-migration` steps as a
   `sea-orm:migrate` event in v1?
