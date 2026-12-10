# sandwich-rs specification

This document describes how sandwich-rs **behaves today**: its execution
model, its rules and its public API. The design rationale and phased plan are
in [`sandwich-rs.md`](sandwich-rs.md), the user guide is
[`guide.md`](guide.md), and the overview is in the [README](../README.md). If this document and the code disagree, the tests
under `sandwich/tests/` decide.

- **Reference implementation:** [Azerothian/sandwich](https://github.com/Azerothian/sandwich)
  package `1.1.1`, commit `223a80a` (the last commit before upstream's v2).
- **Scope:** plan phases 0, 1, 2 and 2b, plus an API revision that fits the
  model to Rust (§12). Phase 4 extensions are not implemented.
- **Toolchain:** Rust 2021, stable 1.85 or later. The engine depends on
  tokio 1.x (`rt` only) and runs handlers as tokio tasks (§9).

## Contents

1. [Core concepts](#1-core-concepts)
2. [Keys: events and signals](#2-keys-events-and-signals)
3. [Slices](#3-slices)
4. [Lifecycle](#4-lifecycle)
5. [Dependency system](#5-dependency-system)
6. [Crumb system](#6-crumb-system)
7. [Chain execution](#7-chain-execution)
8. [Errors](#8-errors)
9. [Concurrency and runtime](#9-concurrency-and-runtime)
10. [Public API reference](#10-public-api-reference)
11. [Slice crates in this workspace](#11-slice-crates-in-this-workspace)
12. [Differences from sandwich 1.1.1](#12-differences-from-sandwich-111)
13. [Conformance tests](#13-conformance-tests)

---

## 1. Core concepts

| Term | sandwich (TS) | sandwich-rs |
| --- | --- | --- |
| **Jam** | The config object | `sandwich::Jam`, the **pre-load builder**: a name, slices in input order, and the crumb allow and restrict lists. `Jam::load()` consumes it. |
| **Loaf** | The engine | `sandwich::Loaf`, the **loaded** engine, returned by `Jam::load()`. A cheap-to-clone handle (`Arc` inside) that is `Send + Sync`. |
| **Slice** | A module object or class | A type implementing `sandwich::Slice`, usually one per crate. |
| **Toast** | A loaded, normalised slice | Internal. A slice plus its registered handlers and normalised dependencies. |
| **Crumb** | An event name plus its ordered handlers | An allowed key name that has a sorted handler chain. See `Loaf::crumbs()`. |
| **Event** | A string key | `Event<T, A>`: a typed waterfall key. |
| — | `ignoreReturn` events | `Signal<A>`: a typed notification key. |
| **Chains** | The `Chains` base class | Internal and owned by the `Loaf`, with one typed chain per key. |
| **Kitchen** | `kitchen.ts` | `sandwich::deps` (normalise, check, sort) and `sandwich::graph` (the topological sort). |

Slices are compiled in. The app depends on slice crates in `Cargo.toml`, lists
slice values in a `Jam`, and loads it. Nothing is loaded at runtime.

---

## 2. Keys: events and signals

### 2.1 Two kinds of key

```rust
pub struct Event<T, A = ()>;   // waterfall
pub struct Signal<A = ()>;     // notification
// both: pub const fn new(name: &'static str) -> Self; pub const fn name(&self) -> &'static str;
```

| | `Event<T, A>` | `Signal<A>` |
| --- | --- | --- |
| Handler gets | its slice, `Ctx<A>` and the previous `T` | its slice and `Ctx<A>` |
| Handler returns | `Result<T, Error>`, the next value | `Result<(), Error>` |
| Run with | `execute`, `condition`, `all` | `emit`, `emit_all` |
| sandwich analogue | a normal crumb | a crumb with `ignoreReturn: true` |

- `A` is the **shared args** (sandwich's `...args`). It is passed once per
  call, and every handler gets the same `Arc<A>` through `Ctx::args`.
- Both kinds are `Copy` whatever `T` and `A` are, and both are `Send + Sync`.
- Both implement the sealed trait `Key`, which crumb configuration takes
  (`allow`, `ignore`, `lock`, `crumb`, `Dependency::on`, and so on).
- The crate that defines a key owns its types. Define each key once, as a
  `pub const`.

### 2.2 Built-in lifecycle events

These names are part of the sandwich format and are kept verbatim. All six
are signals.

| Constant (`sandwich::events::`) | Name | Type | Emitted by |
| --- | --- | --- | --- |
| `LOAD` | `loaf:load` | `Signal` | `Jam::load()`, once per slice, in input order |
| `INITIALIZE` | `loaf:init` | `Signal` | `initialize()` |
| `READY` | `loaf:rdy` | `Signal` | `ready()` |
| `SHUTDOWN` | `loaf:signal:-1` | `Signal` | `shutdown()`, in **reverse** dependency order |
| `UNCAUGHT_ERROR` | `loaf:error` | `Signal<Error>` | a failing `initialize()` or `ready()` |
| `UNHANDLED_REJECTION` | `loaf:error:rejected-fly` | `Signal<Error>` | a panicking handler |

`events::ALL` lists the six names. All of them are allowed crumbs by default.

### 2.3 Type binding

The `Loaf` binds each key name to one `(Value, Args)` type pair, keyed by
`TypeId`. The value is `T` for an `Event<T, A>` and `()` for a `Signal<A>`.
So `Signal<A>` and `Event<(), A>` share a binding and are interchangeable.

- The built-in events are bound when the `Loaf` is created.
- A slice's handlers bind their keys during `load()`, in input order. A slice
  whose handler disagrees with an existing binding fails with
  `LoadError::EventTypeMismatch`, and none of its handlers are kept.
- `push`, `unshift`, `push_signal` and `unshift_signal` bind, or check, the
  key's type. A conflict returns `Err(Error::EventTypeMismatch)`.
- `execute`, `condition`, `all`, `emit` and `emit_all` check the caller's key
  against the binding and return `Err(Error::EventTypeMismatch)` on a
  conflict.
- A binding stays once it is made, even if the slice that made it later fails
  a dependency check.

---

## 3. Slices

### 3.1 The `Slice` trait

```rust
pub trait Slice: Any + Send + Sync + 'static {
    fn name(&self) -> &str;
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) where Self: Sized;
}
```

- `name` is a unique id. It is used in string dependencies, crumb lists and
  errors.
- `register` declares **everything** the slice contributes: handlers,
  dependencies, and crumb `allow` and `ignore` rules. It is called exactly
  once, during `load()`, in input order.

### 3.2 The `Registrar`

```rust
impl<S: Slice> Registrar<S> {
    pub fn on<T, A, F, Fut>(&mut self, ev: Event<T, A>, f: F) -> &mut Self
        where F: Fn(Arc<S>, Ctx<A>, T) -> Fut, Fut: Future<Output = Result<T, Error>>;
    pub fn on_signal<A, F, Fut>(&mut self, sig: Signal<A>, f: F) -> &mut Self
        where F: Fn(Arc<S>, Ctx<A>) -> Fut, Fut: Future<Output = Result<(), Error>>;
    pub fn handle<K, H, M>(&mut self, key: K, handler: H) -> &mut Self   // §3.5
        where K: Handles<S, H, M>;
    pub fn depends(&mut self, dep: impl Into<Dependency>) -> &mut Self;  // §5
    pub fn allow(&mut self, key: impl Key) -> &mut Self;                 // §6, applies to all slices
    pub fn ignore(&mut self, key: impl Key) -> &mut Self;                // §6, this slice only
    pub fn section<T: FromEnv>(&mut self) -> &mut Self;                  // §3.6
    pub fn section_defaults<T: FromEnv>(&mut self, f: impl Fn(&mut T)) -> &mut Self;  // §3.6
    pub fn readiness(&mut self, name, f: impl Fn(Arc<S>) -> impl Future<Output = Result<(), String>>) -> &mut Self;  // §3.7
    pub fn readiness_sync(&mut self, name, f: impl Fn(&S) -> Result<(), String>) -> &mut Self;
    pub fn liveness(&mut self, name, f) -> &mut Self;        pub fn liveness_sync(&mut self, name, f) -> &mut Self;
    pub fn degradable(&mut self) -> &mut Self;               // §4.2
    pub fn slice(&self) -> &Arc<S>;
}
pub struct Ctx<A = ()> { pub loaf: Loaf, pub args: Arc<A> }
```

(All closures and futures must also be `Send + Sync + 'static` and `Send +
'static` respectively.)

**Handler call contract for `on` / `on_signal`:** `f(slice, cx, prev)` for an
event, and `f(slice, cx)` for a signal. These fixed shapes suit closures,
whose parameter types Rust has to know up front. `handle` (§3.5) accepts
functions with any parameters the engine can fill in.

- `slice` is the slice's own `Arc<S>`, sandwich's `this` and last argument.
- `cx.loaf` is a handle to the running `Loaf`.
- `cx.args` is the call's shared `Arc<A>`.
- `prev` is the previous handler's result, or the start value.

Handler futures are `'static + Send`: they own their `Arc`s, so no borrow
crosses an `.await`. Keep slice state behind the slice's own interior
mutability (`Mutex`, atomics, `OnceLock`). The handler closure itself is
called inside the handler's future, so a panic while building the future is
caught like any other handler panic (§7.7).

Registering the same key twice from one slice fails that slice with
`LoadError::DuplicateHandler`. A panic inside `register` fails that slice with
`LoadError::RegisterPanicked`.

### 3.3 Reaching other slices and app config

Slices share three things.

**Other slices, directly.** `cx.loaf.get::<S>()` returns the first loaded
slice of type `S` as an `Arc<S>`, and `get_named::<S>(name)` picks one by
name. The caller then uses `S`'s own methods. The calling crate must depend on
`S`'s crate. Declare `Dependency::slice::<S>()` too, so `S` initialises first
and shuts down last.

**Several instances of one slice.** Make each instance its own type with a
marker type parameter, `Listener<I: Instance>` loaded as `Listener<Health>`
and `Listener<Service>`, where the marker supplies the name (and, if needed,
the instance's own event keys) through associated consts. Each instance then
has its own `TypeId`, so `get::<Listener<Health>>()`, `Dep<Listener<Health>>`,
`Dependency::slice::<Listener<Health>>()` and `#[slice(depends(Listener<Health>))]`
all pick that instance, and the dependency sort orders and shuts down each
one separately. Two instances of the *same* type (told apart only by name)
also load, but `get`, `Dep` and typed dependencies see only the first one
loaded; reach the others with `get_named::<S>(name)` and name dependencies.

**Other slices, through keys.** A slice owns a key (a `const` in its crate)
and emits or executes it. Any slice that knows the key can handle it, and the
owner never needs to know who listens.

**App config.** The app puts values on the `Jam`, one per type:

```rust
let (loaf, _) = Jam::new("app").context(AppConfig { .. }).slice(S).load().await?;
// in any handler:
let config = cx.loaf.try_context::<AppConfig>()?;   // Arc<AppConfig>
```

- `Jam::context(value)` stores `Arc::new(value)`. `Jam::context_arc(arc)`
  stores an `Arc` the app keeps, so the app and the slices share it.
  Providing the same type again replaces the earlier value.
- `Loaf::context::<T>()` returns `Option<Arc<T>>`. `Loaf::try_context::<T>()`
  returns `Err(Error::ContextMissing(type_name))` instead of `None`, for use
  with `?`.
- Context is available from the first `LOAD` handler on, and never changes
  after `load()`. For shared mutable state, provide a type with interior
  mutability (for example `Mutex<_>`).
- Config that belongs to one slice is better passed to that slice's
  constructor (`Users::new(seed)`).
- Config read from environment variables is a **config section** (§3.6).

This is the counterpart of TS sandwich, where slices read the config through
`loaf.jam`.

### 3.4 The `#[slice]` macro

With the `macros` feature (off by default), `sandwich::slice` turns an
inherent `impl` block into a slice. It is the counterpart of a TS slice
object, whose handlers sit on the object itself.

```rust
#[slice(name = "greeter", depends(Users), allow(GREET))]
impl Greeter {
    #[on(events::READY)]
    async fn ready(self: Arc<Self>, users: Dep<Users>, config: Context<Config>) -> Result<(), Error> { .. }

    #[on(GREET)]
    async fn greet(self: Arc<Self>, prev: String) -> Result<String, Error> { .. }
}
```

**What it generates.** The `impl` block is kept as written (minus the
macro's own attributes), plus an `impl sandwich::Slice` whose `name` returns
the `name` argument and whose `register` calls, in order: `r.depends(..)` for
each dependency, `r.allow(..)`, `r.ignore(..)`, `r.section::<T>()`, one `r.handle(KEY,
Self::method)` per `#[on]`, and finally each `#[register]` method. That is
exactly the hand-written form, so the macro adds no runtime behaviour.

**`#[slice(..)]` arguments**

| Argument | Meaning |
| --- | --- |
| `name = EXPR` | Required. Any `&str` expression, for example a `const`. |
| `depends(ITEM, ..)` | Repeatable. A string literal is `Dependency::name`; a type path, generic or not (`Users`, `AxumSlice<Health>`, `a::B<C>`), is a slice type, `Dependency::slice::<T>()`; a call chain starting with `on(..)`, `on_name(..)`, `rules()`, `one_of(..)`, `name(..)` or `slice::<T>()` is that `Dependency` builder; anything else must convert `Into<Dependency>`. |
| `allow(KEY, ..)` | Repeatable. `Registrar::allow` (§6). |
| `ignore(KEY, ..)` | Repeatable. `Registrar::ignore` (§6). |
| `sections(TYPE, ..)` | Repeatable. `Registrar::section::<TYPE>()` (§3.6). |
| `degradable` | `Registrar::degradable()` (§4.2). |

**Methods**

- `#[on(KEY)]` registers the method with `Registrar::handle`, so its
  parameters follow §3.5: `self: Arc<Self>`, then any parameters the engine
  fills in, then, for an event, the previous value. Whether the method fits
  the key is checked by the compiler against the key's type. A method can
  carry several `#[on]`s.
- `#[register]` marks `fn x(self: &Arc<Self>, r: &mut Registrar<Self>)`. It
  runs at the end of the generated `register`, for anything the arguments
  can't express.
- Other methods, constructors and associated items are left untouched.
- Generic `impl` blocks are supported; the generated `impl Slice` copies the
  generics and `where` clause.

**Compile-time errors.** The macro can't see a key's type (it runs before
type checking), so checks happen in two layers, each pinned by trybuild
tests:

1. *Shape*, checked by the macro with its own messages:
   - a missing `name`, an unknown argument, or use on anything other than an
     inherent `impl` block;
   - the same key handled twice;
   - a handler whose receiver isn't `self: Arc<Self>` (`&self` can't work:
     handler futures must own their data), or that isn't an `async fn`;
   - a borrowed (`&T`) or `impl Trait` parameter;
   - more than one `Ctx`, or the same parameter type twice.

   These errors are reported next to the user's `impl` block, which is still
   compiled, so the macro's message is the one that shows.
2. *Types*, checked by the compiler with sandwich's wording
   (`#[diagnostic::on_unimplemented]`), pointing at the method name:
   "this method can't handle a `Signal<Order>`", followed by the shape a
   handler for that key must have and the parameter types it may ask for.

**Limits.** The generated code refers to the engine as `::sandwich`, so the
crate must be a dependency under that name. A slice whose name is only known
at runtime (like the tests' `TestSlice`) implements `Slice` by hand. Both
kinds can be mixed in one `Jam`.

### 3.5 Handler parameters

A handler registered with `Registrar::handle` (and so every `#[on]` method)
is a function `Fn(Arc<S>, P1, .., Pn[, prev]) -> impl Future`:

- the first parameter is the slice, `Arc<S>`;
- `P1..Pn` (up to 8) are parameters the engine fills in, each a type that
  implements `FromCall<A>`, where `A` is the key's args type;
- for an `Event<T, A>`, the last parameter is the previous value `T`, and
  the handler returns `Result<T, Error>`. A `Signal<A>` handler has no
  previous value and returns `Result<(), Error>`.

**Parameters the engine can fill in**

| Type | Value | Fails with |
| --- | --- | --- |
| `Ctx<A>` | `{ loaf, args }`, as in §3.2 | — |
| `Arc<A>` | the call's args | — |
| `Loaf` | a handle to the engine (one level deeper, §7.6) | — |
| `Context<T>` | `loaf.try_context::<T>()` (§3.3); derefs to `T` | `Error::ContextMissing` |
| `Section<T>` | `loaf.section::<T>()` (§3.6); derefs to `T` | `Error::Section` |
| `Dep<S>` | `loaf.get::<S>()`; derefs to `S` | `Error::SliceNotFound(type name)` |
| any `T: FromCall<A>` | what `T::from_call(&loaf, &args)` returns | its own error |

`Context<T>`, `Section<T>` and `Dep<S>` keep their inner `Arc` private (`as_arc()`,
`into_arc()`), so `config.field` and `dep.0` reach the inner value.

**Order of work per call.** Inside the handler's future, each parameter is
filled in, left to right; the first failure becomes the call's error
(attributed to the handler's event and slice, §8.3) and the function is not
called. A panic while filling in a parameter is caught like a handler panic
(§7.7). Parameters are filled in fresh for each call.

**Custom parameters.** Implementing `FromCall<A>` for a type lets handlers ask
for it. `sw-sea-orm`'s `Db`, for example, is filled in from
`SeaOrmSlice::from_loaf`, so a handler can be
`async fn seed(self: Arc<Self>, db: Db) -> Result<(), Error>`.

**Type checking.** `handle` requires `K: Handles<S, H, M>`, which holds when
`H` is a `SignalHandler` (for a `Signal`) or an `EventHandler` (for an
`Event`) of the matching types. `M` is inferred and only tells the
implementations apart. A mismatch is a compile error worded by sandwich:

```
error[E0277]: this method can't handle a `Signal<Order>`
   |     async fn placed(self: Arc<Self>, name: Arc<String>) -> Result<(), Error> {
   |              ^^^^^^ its parameters or return type don't fit `Signal<Order>`
   = note: a `Signal<Order>` handler is `async fn(self: Arc<Self>, ..) -> Result<(), Error>`
   = note: `..` is up to 8 of: `Ctx<Order>`, `Arc<Order>`, `Loaf`, `Context<T>`, `Section<T>`, `Dep<S>`, or a type implementing `FromCall<Order>`
```

**Closures.** `handle` works with function items and with closures whose
parameter types are written out. An untyped closure (`|me, cx| ..`) can't
choose between the shapes; use `on` / `on_signal` for those.

### 3.6 Config sections

A **config section** is a type implementing `FromEnv`: a struct whose fields
come from environment variables. `#[derive(Section)]` (the `macros` feature)
writes the impl; it can also be written by hand.

```rust
#[derive(Debug, Clone, Section)]
#[section(name = "http", prefix = "HTTP_")]   // both optional
pub struct Http {
    #[env("PORT", default = 8080)] pub port: u16,                 // HTTP_PORT
    #[env("TIMEOUT", default = "30s")] pub timeout: Duration,
    #[env("ORIGINS", separator = "|")] pub origins: Vec<String>,
    #[env("PROXY")] pub proxy: Option<String>,
    #[env("TOKEN")] pub token: Secret<String>,                    // required
    pub retries: u32,                                             // not from the env
}

pub trait FromEnv: Send + Sync + 'static + Sized {
    fn section_name() -> &'static str;                            // default: type_name
    fn from_env(env: &Env) -> Result<Self, SectionError>;         // field defaults + env
    fn apply_env(&mut self, env: &Env) -> Result<(), SectionError>; // only the variables that are set
    fn fields() -> &'static [FieldInfo];                          // default: none
    fn field_values(&self) -> Vec<FieldValue>;                    // default: none
    fn check(env: &Env) -> Vec<SectionError>;                     // default: from_env's error
}
```

The last three have defaults, so a hand-written impl with only the first
three still compiles; it just has no fields in reports and one error at
most.

**Fields.** `#[env("NAME", default = .., separator = "..", alias = "..")]`:

- The variable is `prefix + NAME`. Its value is parsed with
  `config::EnvValue`, implemented for `String`, `bool` (`true/false`,
  `1/0`, `yes/no`, `on/off`, any case), the integer and float types,
  `char`, `PathBuf`, IP and socket addresses, `Duration` and `Secret<T>`.
  Apps implement `EnvValue` for their own types. A type without it is a
  compile error naming the field's type.
- `Duration` is whole seconds (`30`) or a whole number with one unit: `ms`,
  `s`, `m`, `h` or `d` (`500ms`, `5m`). No other format is accepted.
- `Option<T>`: unset is `None`. `Vec<T>`: split on `separator` (default
  `,`), items trimmed, empty items skipped; unset is an empty `Vec`.
  `separator` on any other field is a compile error.
- `default = "literal"` is parsed exactly like the variable would be;
  `default = EXPR` (not a string literal) is an expression of the field's
  type. A field with no `default` that is not an `Option` or `Vec` is
  **required**: unset is an error.
- An empty value counts as unset.
- A field without `#[env]` starts as `Default::default()`; only slice
  defaults and `Jam::configure` set it.
- `alias = "OLD"` (repeatable) is another name for the variable. Names are
  looked up layer by layer (`Env::get_any`): every name in `with_env`, then
  every name in the process environment, then in each `.env` file, and
  within a layer the canonical `prefix + NAME` before the aliases, in the
  order given. So an old name set in the process environment beats a new
  name in a stale `.env`. Aliases are
  used as written (no prefix). The canonical name wins when both are set. A
  parse error names the variable that was used; a missing required
  variable names the canonical one and lists the aliases. `config::read_any`
  / `read_list_any` / `missing_any` do the same for hand-written impls.

**Field metadata.** The derive writes `fields()`: one `FieldInfo` per
`#[env]` field, in declaration order, with `section`, `field` (the Rust
name), `variable` (canonical), `aliases`, `default` (the `default = ..`
argument as text: a string literal's value, else the expression's tokens),
`required`, `secret` (`EnvValue::SECRET`; a secret's `default` is `***`,
never the text), `separator` (`Vec` fields),
`kind` (`ValueKind`: `Text`, `Bool`, `Int`, `Float`, `Time` for `Duration`,
`List`, `Custom`; a `Secret<T>` or `Option<T>` has `T`'s kind) and `doc`
(the field's doc comment, lines trimmed and joined with `\n`). Hand-written
impls build them in a `const` with `FieldInfo::new(..)` and the `with_*`
methods. `field_values()` gives the current value of each field as a
`FieldValue`: the text from `EnvValue::to_env` (else `Display`, else
`Debug`), with a `Vec` joined by its separator and an unset `Option` or an
empty `Vec` as `None`. A secret keeps only `***` and a private hash, so the
engine can see a change without storing the value. `check()` reads every
field on its own and returns every error, in field order; the first is the
error `from_env` returns.
**The environment.** Each `Jam` has an `Env` with three layers. For each
name, the first layer that has it decides, highest first:

1. `Jam::with_env(name, value)` / `with_envs([..])` (`Env::set`);
2. the process environment, unless `Jam::isolated_env()`;
3. `.env` files: `Jam::dotenv(path)` / `dotenv_optional(path)` (`dotenv`
   feature), in load order; within a file the first assignment wins.

`Jam::without_env(name)` hides a name in every layer. An empty value counts
as unset and still decides (it hides the layers below). The process
environment is never written. Tests set variables on their own jam, so
tests running in parallel can't see each other's values. `Env`'s `Debug`
lists override names and file paths only. `Env::source(name)` says which
layer supplies a name, and `Env::names()` lists every name that is set.

`with_env` beats the process environment because it is the app's own code
(or a test). `.env` is below the process environment, as in Laravel and
`dotenvy`, so a deployment can override the file.

**`.env` files** (the `dotenv` feature, `dotenvy` 0.15). The file is read
when `dotenv` is called. A missing file is an error for `dotenv` and
ignored by `dotenv_optional`. A leading byte order mark is skipped. Syntax
is `dotenvy`'s: `KEY=value`, `export KEY=value`, `#` comments, single
quotes (literal, `$` kept), double quotes (escapes, `${VAR}`), `$VAR` /
`${VAR}` in unquoted values. A reference resolves against the process
environment, then earlier lines of the same file, else empty. It never sees
`with_env` values, and it sees the process environment even in an
isolated jam: `dotenvy` gives no way to change that. A parse error is a
`DotEnvError { file, line, variable, message }`. It never contains the
line's text. The 1-based line is found by re-parsing growing prefixes of
the file until one fails the same way, never by searching for the failing
text (which could match inside an earlier multi-line value); it is left out
for files over 10,000 lines. `variable` is set only when certain: the
failing item's first line is a conventional name (`[A-Z_][A-Z0-9_]*`,
optionally after `export`) and `=`, and parsing failed after the `=`.

**Precedence**, lowest to highest:

1. the field's `default`;
2. the defaults of each slice that declared the section
   (`Registrar::section_defaults`), in slice input order;
3. the environment variable (or an alias), if set, from whichever layer
   has it;
4. the app's `Jam::configure::<T>(|t| ..)` closures, in call order.

The engine runs `from_env`, then each slice's defaults, then `apply_env`
again (so the environment beats the slice defaults), then the app's
closures. A required variable must therefore be in the environment even if
a slice default sets it.

**When sections are read.** Sections declared with `Registrar::section` /
`section_defaults` (or `#[slice(sections(..))]`) are read once in
`load()`, after the first requirement cascade and before the `LOAD`
handlers (§4.1), in first-declared order, and cached. Only slices still
loaded at that point take part: a slice already dropped for a missing
dependency adds no defaults and is not failed for the section. Sections are
read before `LOAD` so `LOAD` handlers can use them, so a slice that later
fails in `LOAD` has already added its defaults. If one can't be read, **every
slice that declared it** fails with `LoadError::Section { slice, error }`,
and the cascade fails slices that require them. Slices that did not declare
it are not affected. A section nobody declared is read the first time
`Loaf::section::<T>()` (or a `Section<T>` parameter) asks for it, with no
slice defaults, and cached; failure is `Err(Error::Section(error))`. A
declared section that failed at load is not cached, so a later
`Loaf::section::<T>()` reads it again the lazy way, from the environment
and `Jam::configure` only, without the slices' defaults.

**Panics.** Reading a section never panics. A panic in the section's reader
(`from_env` / `apply_env`, a field's `EnvValue::parse_env`, or a
`default = ..` expression) is a `SectionError` saying the reader panicked,
**without** the panic's message, which may hold the value. A panic in a
slice's defaults or a `configure` closure is a `SectionError` that includes
the message.

**Errors.** `SectionError { section, variable: Option<String>, message }`
names the section and the variable. A value that doesn't parse is quoted in
the message, except a `Secret<T>`'s (or any `EnvValue` with `SECRET =
true`), which is never included.

**Secrets.** `Secret<T>`'s `Debug` and `Display` print `***`; read it with
`expose()`. A section can derive `Debug` normally.

**The registry.** `Loaf::sections() -> Vec<SectionReport>` lists every
section declared at load (in first-declared order), then every section
read later through `Loaf::section` (in first-read order). Each report has
`name`, `type_name`, `declared_by` (the declaring slices still loaded when
sections were read; empty for a lazy read), `fields` and `errors` (empty
when it was read). Each `FieldReport` has `info` (the `FieldInfo`), `value`
(the `FieldValue` text: `***` for a secret, `None` when unset or when the
section failed) and `source`, one `ValueSource` worked out per field:

1. `Code` if a `Jam::configure` closure changed the field's value;
2. else `WithEnv { name }`, `Env { name }` or `DotEnv { file, name }` if a
   layer has one of the field's names (canonical first). This is decided by
   whether the name is set, not by comparing values, so a variable equal to
   the default still counts;
3. else `SliceDefault { slice }`, the last slice whose defaults changed the
   value;
4. else `Default`.

Steps 1 and 3 compare `field_values` before and after each closure, so a
closure that sets a field to the value it already has isn't seen (the field
keeps its lower source), and a section without `field_values` never reports
`Code` or `SliceDefault`. A declared section's report from `load()` is
kept: a later `Loaf::section` read of a section that failed at load doesn't
replace it, so `config_errors()` still matches the `LoadReport`.

`FieldReport::alias_in_use()` is the alias that supplied the value, if it
wasn't the canonical name. For a failed section, `source` uses steps 2 and
4 only. A lazy read that fails is recorded too, and a later read replaces
the report. Report helpers (`fields`, `field_values`, `check`) that panic
count as empty; they never fail a load. `Loaf::env_names()` lists every
name set in the jam's `Env`; `Loaf::unread_env_names(prefix)` lists those
starting with `prefix` that no field in the registry reads, by name or
alias.

**Aggregated errors.** `Loaf::config_errors()` is every `SectionReport`'s
`errors`, in order. A failed section's errors are `FromEnv::check`'s, plus
the build error first when `check` doesn't already list it (a panic, a slice
default or a `configure` closure). `LoadReport::section_errors()` is each
`LoadError::Section` error once (a section declared by several slices fails
each of them with the same error); dependency cascade failures aren't
included. `config::ConfigErrors(&errors)` displays them as
`the configuration is invalid:` followed by one `  - {error}` line each;
`config::describe_errors` returns that string. None of them ever contains a
secret.

---

### 3.7 Health checks

Slices declare named **readiness** checks (can the app take work now?) and
**liveness** checks (should the process be restarted?) in `register`:

```rust
r.readiness("db", |me| async move { me.pool.ping().await.map_err(|e| e.to_string()) });
r.readiness_sync("queue", |me| if me.polling() { Ok(()) } else { Err("not polling".into()) });
r.liveness_sync("loop", |me| me.heartbeat_fresh());
```

A check returns `Err(reason)` when it fails. Something created at runtime
adds its check with `loaf.add_check(Probe::Readiness, name, || async { .. })`
or `add_check_sync`; those come after the declared ones. A slice that fails
to load adds no checks; checks added by a `LOAD` handler are kept.

`loaf.readiness()` / `loaf.liveness()` run every check of that probe
**concurrently**, each as its own tokio task, and return a `HealthReport`:

```rust
pub enum Probe { Readiness, Liveness }
pub struct HealthReport { pub probe: Probe, pub phase: Phase, pub checks: Vec<CheckResult> }
pub struct CheckResult { pub name: String, pub slice: Option<String>, pub result: Result<(), String> }
impl HealthReport {
    pub fn is_ok(&self) -> bool;                       // see below
    pub fn failures(&self) -> impl Iterator<Item = &CheckResult>;
}
```

- `is_ok()` for readiness: the loaf is `Phase::Running` (§4.4) and every
  check passed. For liveness: the loaf is not stopping and every check
  passed. No checks at all is not a failure; a caller that wants "no check
  is not ready" adds `&& !report.checks.is_empty()`.
- A check that panics fails with `check panicked: <message>`. Outside a
  runtime every check fails with the `NoRuntime` message. Nothing panics.
- `loaf.probe_within(probe, limit)` fails any check not finished within
  `limit` (`timed out after <limit>`) and aborts it. The timer doesn't use
  tokio's time driver.
- `Display` prints `phase: <phase> (ok|not ok)`, then `name: ok` or
  `name: <reason>` per check, one per line, for a probe's response body.
- `loaf.check_names(probe)` lists the registered names.
- Readiness reports start with one failed entry per slice that failed to
  load (`did not load: <error>`) and per degraded slice (`degraded:
  <reason>`, §4.2), named after the slice, before the registered checks.
  Liveness reports don't include them.

A health endpoint is an ordinary slice (or `main`) that calls these. The
engine serves nothing itself.

## 4. Lifecycle

```rust
let (loaf, report) = Jam::new("app").slice(A).slice(B).load().await?;  // configure + load
loaf.start().await?;                                                   // initialize + ready
loaf.shutdown().await?;
```

The lifecycle is a **typestate**. Crumb configuration exists only on `Jam`.
`Jam::load()` consumes the jam, and a `Loaf` only exists once loading has
finished. So configuring crumbs after load and loading twice can't be
expressed.

### 4.1 `Jam::load()`

`Jam::load()` returns `Result<(Loaf, LoadReport), LoadError>`. The steps run
in this order:

1. **Build.** For each slice, in input order:
   - A name already taken by an earlier slice fails with `DuplicateSlice`.
   - `register` runs. A registration error or a panic fails the slice.
   - Key types are checked and bound (§2.3). A conflict fails the slice with
     `EventTypeMismatch`.

2. **Resolve typed dependencies.** Each `Dependency::slice::<S>()` becomes the
   name of the first built slice of type `S`. If there is none, it becomes
   `S`'s type name, which then counts as missing.
3. **Normalise** each slice's dependencies (§5.2).
4. **Cascade** the requirement checks (§5.4). Then the config sections the
   remaining slices declared are read (§3.6); a section that can't be read
   fails every remaining slice that declared it with `LoadError::Section`,
   and the cascade runs again.
5. **Allow.** Every surviving slice's `allow` keys are added to the allow
   list.
6. **Expose.** Surviving slices become visible to `Loaf::get`, so `LOAD`
   handlers can find each other.
7. **`LOAD` handlers.** Each surviving slice's `LOAD` handler runs, in input
   order. It is called directly, whatever the allow list says. A failing or
   panicking `LOAD` fails only that slice, with `LoadError::LoadHandler`, and
   the other slices still load.
8. **Cascade** again.
9. **Crumb names.** For each slice in input order, and each of its handlers in
   registration order, the key name becomes a crumb if it is allowed and not
   restricted. Each name is kept once, in first-seen order.
10. **Global order.** `sorted_slice_names` is the sort with only the unscoped
    rules (§5.5).
11. **Per-crumb chains.** For each crumb, the slices are sorted with the rules
    that apply to it. For `SHUTDOWN` that order is then **reversed**. The
    slices are filtered to those that have a handler for the crumb and don't
    `ignore` it, and their handlers become the crumb's chain.
12. A dependency cycle in step 10 or 11 returns `Err(LoadError::Cycle)`.
    Otherwise `load()` returns the `Loaf` and
    `LoadReport { loaded, failures }`.

`LOAD` is also an allowed crumb, so a later `loaf.emit(events::LOAD, ())`
runs the `LOAD` handlers again, in sorted order. This matches sandwich.

### 4.2 `initialize()`, `ready()` and `start()`

`initialize()` and `ready()` both emit their signal. If that fails, they emit
`UNCAUGHT_ERROR` with the error as `args`. Then:

- If `UNCAUGHT_ERROR` itself fails, they return **its** error.
- Otherwise they return the **original** error.

`ready()` behaves the same as `initialize()`, following the jest suite. A
failing handler stops the rest of the chain. Slices that already started are
not shut down automatically. The caller still holds the `Loaf`, so it can call
`shutdown()`.

`start()` is `initialize()` followed by `ready()`.

**Degraded start (opt-in).** A server should keep serving its health
endpoint when one part can't start (settings missing, a service down), and
report why instead of exiting. Two ways to opt in:

- A slice calls `r.degradable()` in `register` (`#[slice(degradable)]`):
  any error or panic from its `INITIALIZE` or `READY` handler degrades it.
- Any `INITIALIZE` / `READY` handler returns `Err(Error::degraded(reason))`.
  (Anywhere else, `Error::Degraded` is an ordinary error.)

When a slice is degraded, `initialize()` / `ready()` record a `Degraded {
slice, event, reason }` and carry on with the next handler. Then:

- A slice that **requires** a degraded slice (a required name, a typed
  dependency, or a `oneOf` group with no member up) is degraded too, with
  `DegradedReason::Dependency(name)`, and its handler is **skipped**. This
  applies transitively, and to slices with no handler for the event.
  Optional dependencies don't count.
- A degraded slice gets no further start handlers (no `READY` after a
  degraded `INITIALIZE`).
- `SHUTDOWN` (every shutdown method) skips the slices whose `INITIALIZE`
  handler was skipped: they never started. A slice whose own handler
  failed still gets `SHUTDOWN`, since it may have started something.
- `UNCAUGHT_ERROR` is not emitted for a degraded slice, and `start()`
  returns `Ok`. The loaf reaches `Phase::Running`.
- `loaf.degraded()` lists them in order, `loaf.is_degraded(name)` checks
  one, and `loaf.readiness()` reports each as a failed check named after the
  slice (`degraded: <reason>`), so `/readyz` answers 503 with the reason.
  The next `initialize()` clears the list.

`DegradedReason` is `Failed(Error)` (the handler's error, `Error::Degraded`
or `Error::HandlerPanicked`) or `Dependency(String)`. Without either opt-in,
nothing changes: the first error stops the chain as before.

`loaf.load_failures()` keeps the `LoadReport`'s failures (a slice whose
config section couldn't be read, say), and `loaf.readiness()` reports each
as a failed check too (`did not load: <error>`).

### 4.3 `shutdown()`

`shutdown()` emits `SHUTDOWN` in **reverse dependency order**: a slice shuts
down before the slices it depends on, so it can still use them. `shutdown()`
returns the chain's result and does not route errors to `UNCAUGHT_ERROR`.

**With a deadline.** `shutdown_with_timeout(grace)` runs the same chain in
the same order, one handler at a time, with two differences:

- A failing or panicking handler is recorded and the **next one still
  runs**.
- When `grace` has passed, the handler still running is **aborted** (its
  task is cancelled) and the rest are not started.

It returns `Ok(ShutdownReport)`, or `Err(Error::NoRuntime)` outside a
runtime:

```rust
pub struct ShutdownReport {
    pub stopped: Vec<String>,              // finished without error, in run order
    pub failed: Vec<ShutdownFailure>,      // { slice, error }: returned Err or panicked
    pub unfinished: Vec<String>,           // the aborted one first, then those never started
    pub cut_short: Option<CutShort>,       // Deadline(grace) | Stopped | Aborted
}
impl ShutdownReport { pub fn is_clean(&self) -> bool; }  // no failures, nothing unfinished
```

Entries are slice names, or a free-standing handler's label. The deadline
timer runs on tokio's blocking pool, not tokio's time driver, so it works on
a runtime built without `enable_time`.

`shutdown_until(stop)` is the same, cut short when the `stop` future
finishes (`CutShort::Stopped`): pass a timeout raced with a second signal,
for example. `abort_shutdown()` cuts a running `shutdown_with_timeout` /
`shutdown_until` short at once (`CutShort::Aborted`), from any task. If none
is running, the next one stops before its first handler; the next
`initialize()` clears the abort. Plain `shutdown()` ignores it. The engine
never listens for signals itself: the app installs its signal handler
before `load()` and calls these from it.

### 4.4 Lifecycle phase

`loaf.phase()` returns where the loaf is:

| `Phase` | Set when |
| --- | --- |
| `Loaded` | `load()` returned |
| `Starting` | `initialize()` begins; stays if `initialize()` or `ready()` fails |
| `Running` | `ready()` succeeded |
| `Stopping` | any shutdown begins |
| `Stopped` | any shutdown finished, cleanly or not |

`Phase::is_stopping()` is true for `Stopping` and `Stopped`. Calling
`start()` again after a shutdown moves the loaf back to `Starting`.

### 4.5 Failure routing summary

| Situation | Result |
| --- | --- |
| Duplicate slice name | The second slice goes into `failures` (`LoadError::DuplicateSlice`). |
| Conflicting key type | The later slice goes into `failures` (`LoadError::EventTypeMismatch`). |
| Duplicate handler in one slice | That slice goes into `failures` (`LoadError::DuplicateHandler`). |
| `register` panics | That slice goes into `failures` (`LoadError::RegisterPanicked`). |
| Missing required, typed or `oneOf` dependency | That slice goes into `failures`, and slices that need it cascade. |
| `LOAD` handler fails or panics | That slice goes into `failures` (`LoadError::LoadHandler`), with a cascade. |
| A declared config section can't be read | Each slice that declared it goes into `failures` (`LoadError::Section`), with a cascade. |
| Dependency cycle | `load()` returns `Err(LoadError::Cycle)`. |
| `initialize` or `ready` handler returns `Error::degraded(..)`, or fails in a `degradable` slice | Recorded in `loaf.degraded()`; slices that require it are skipped and recorded; `start()` goes on. |
| `initialize` or `ready` handler fails | `UNCAUGHT_ERROR` runs, then `Err` is returned. |
| Error from a handler in a user `execute` or `emit` | `Err(Error::Handler { event, slice, source })`. It is not routed anywhere. |
| A `SHUTDOWN` handler fails or panics under `shutdown_with_timeout` / `shutdown_until` | Recorded in `ShutdownReport::failed`; the next handler runs. |
| The deadline passes, `stop` finishes, or `abort_shutdown()` is called | The running `SHUTDOWN` handler is aborted; it and the rest are in `ShutdownReport::unfinished`. |
| A handler panics (in any chain) | `UNHANDLED_REJECTION` runs, then `Err(Error::HandlerPanicked)` is returned. |

`load()` never panics because of one bad slice.

### 4.6 Test harness (`testing` feature)

`sandwich::testing` gives each test a fresh app built from the app's own
`fn configure() -> Jam`:

```rust
pub async fn run<F, Fut, T>(jam: Jam, body: F) -> T
    where F: FnOnce(Loaf) -> Fut, Fut: Future<Output = T> + Send + 'static, T: Send + 'static;
pub async fn load(jam: Jam) -> Loaf;                       // panics listing every failure
pub async fn start_fails(jam: Jam) -> Error;               // start must fail
pub async fn load_fails(jam: Jam) -> Vec<SliceFailure>;    // a slice must fail to load
pub fn describe_failures(name: &str, report: &LoadReport) -> String;
```

With the `dotenv` feature too, `Jam::for_testing(dir)` is
`Jam::new("test").isolated_env().dotenv_optional(dir/.env.testing)`. It
never reads `dir/.env`.

`run`:

1. loads the jam; `Err` or any `LoadReport` failure panics, listing **every**
   failed slice and its error, one per line, and the body does not run;
2. starts it; on error it shuts down, then panics with the start error;
3. runs `body(loaf)` as its own tokio task;
4. **always** shuts down, then returns the body's value. If the body
   panicked, the panic is raised again after the shutdown, with its original
   payload (so `#[should_panic(expected = ..)]` works). A shutdown error
   after a normal body fails the test; after a panic it is printed to
   stderr.

`start_fails` loads (every slice must load), starts, always shuts down, and
returns the start error, panicking if start succeeded. `load_fails` returns
the failures, panicking if every slice loaded.

With `macros` too, `#[sandwich::test(jam = configure)]` on
`async fn name(loaf: Loaf) [-> R]` expands to a `#[tokio::test]` (every
argument other than `jam` is passed on to it) whose body is
`testing::run(jam, inner).await`, where `inner` is the test's own body as an
`async fn` with the same parameter and return type. `jam = path` calls the
function for each test; any other expression is used as is. The test crate
needs tokio with its `macros` feature. A generic test function or one with
a `where` clause is a compile error. `jam = path` always calls the path, so
it must name a function.

**Not covered.** If the future `run` returns is dropped (for example by a
`tokio::time::timeout` around it), the body task is aborted but shutdown
does not run. A body that never finishes keeps the test waiting; put a
timeout inside the body if it can hang.

---

## 5. Dependency system

### 5.1 Forms

Slices declare dependencies with `r.depends(..)`.

```rust
pub enum Dependency {
    Name(String),         // "x": x is required and runs before me, for every event
    Slice { .. },         // the same, naming the slice by Rust type: Dependency::slice::<X>()
    OneOf(Vec<String>),   // at least one must be loaded; this is a requirement only
    Info(DependencyInfo), // a full rule set
}
pub struct DependencyInfo {
    pub module_name: Option<String>, // whose rules these are; defaults to the declaring slice
    pub event: Option<String>,       // scope to one crumb; None means every crumb
    pub required: Rules,             // a missing name fails the declaring slice
    pub optional: Rules,             // a missing name is dropped silently
}
pub struct Rules { pub before: Vec<String>, pub after: Vec<String>, pub incompatible: Vec<String> }
```

Builders:

- `"x"` (through `From<&str>`) or `Dependency::name("x")`.
- `Dependency::slice::<X>()`. It is typed, so a misspelled name can't happen,
  but the declaring crate must depend on `X`'s crate. Use a string name to
  avoid that crate dependency (as `sw-module2` does).
- `Dependency::one_of(["a", "b"])`.
- `Dependency::on(KEY)`, `Dependency::on_name("event")` or
  `Dependency::rules()` (unscoped). These return a `DependencyInfo`, which
  chains `.module_name(..)`, `.required_before(..)`, `.required_after(..)`,
  `.optional_before(..)` and `.optional_after(..)`. `depends` takes it
  directly.

### 5.2 Normalisation (`deps::normalise`)

This mirrors sandwich's `getDependencyInfos`:

- Each `Info` keeps its position. A missing `module_name` is set to the
  declaring slice.
- All `Name`s are collected into **one trailing** info:
  `{ module_name: me, required: { before: [names…] } }`. `load()` has
  already resolved `Slice` entries to names. Unresolved ones are treated as
  their type name.
- `OneOf` groups are kept apart as requirements only.
- Infos with no `required` and no `optional` names are dropped.

### 5.3 Semantics

- `before: [X]` adds the edge **X → me**: X runs first.
- `after: [X]` adds the edge **me → X**: X runs after me.
- `required` and `optional` order things the same way. They differ only in
  how a missing name is handled.
- A `required` name that is not loaded fails the declaring slice with
  `Missing required dependency - X`. This includes event-scoped `required`
  rules, whatever crumb is being sorted.
- An `optional` name that is not loaded is ignored.
- A `oneOf` group with no loaded member fails the declaring slice with
  `Missing at least one of the required dependencies - a, b`. A `oneOf` never
  adds an edge.
- `incompatible` is stored but **not enforced** (Phase 4).
- An info whose `module_name` names a slice that is not loaded adds no edges.
  Its `required` names are still checked against the declaring slice.

### 5.4 Requirement cascade

The requirement checks repeat until a pass finds no failure. Each pass removes
the first slice, in input order, whose requirements are not met by the slices
still present. So if `c` needs `b`, `b` needs `a`, and `a` needs a missing
slice, then `a`, `b` and `c` all fail, in that order.

### 5.5 Sorting (`deps::sort_by_dependency_info`)

Rules that apply to a sort:

- **Global sort** (`event = None`): unscoped infos only.
- **Crumb sort** (`event = Some(e)`): unscoped infos, plus infos scoped to `e`.

The algorithm is Kahn's algorithm, ported exactly from `topo-graph.ts`:

1. Vertices are the slice indexes, in input order.
2. Edges are added as in §5.3, with duplicates removed per info.
3. The indegree map is built by walking the vertices in insertion order. A
   vertex is added to the map the first time it is seen, either as a vertex
   or as the target of an edge. The initial **FIFO** queue holds the
   zero-indegree vertices in that map's order.
4. Each vertex taken from the queue is appended to the result. Each of its
   edge targets loses one indegree and joins the back of the queue at zero.

Unconstrained slices therefore keep their input order. If the result is
shorter than the vertex count, the sort fails with
`LoadError::Cycle(CycleError { event, sorted, unsorted })`. Its Display starts
with `Graph has a cycle. Topological sorting is not possible.`.
`sandwich::graph::TopologicalGraph` exposes the raw sort.

### 5.6 Worked example (the README complex example)

The input order is `module3, module1, module2`. `module2` declares
`Dependency::on(RANDOM_FUNCTION).required_before(["module1"])` and
`"module3"`.

| Crumb | Edges | Order |
| --- | --- | --- |
| `module1:initialize` | module3 → module2 | module3, module1, module2 |
| `module1:random-func` | module3 → module2, module1 → module2 | module3, module1, module2 |
| `loaf:signal:-1` (if handled) | module3 → module2 | reversed: module2, module1, module3 |

---

## 6. Crumb system

Crumbs are **deny-by-default**. A key becomes a crumb only if its name is on
the allow list and not on the restricted list.

| Source | Effect |
| --- | --- |
| Built-in events | Allowed by `Jam::new`. |
| `Jam::allow(KEY)` | Allows the key, without duplicates (sandwich's `crumbNames` / `allowCrumb`). |
| `Jam::disallow(KEY)` | Removes the key, built-in events included. |
| `Jam::restrict(KEY)` | The key never becomes a crumb, even if allowed. |
| `Jam::unrestrict(KEY)` | Undoes `restrict`. |
| `Registrar::allow(KEY)` | Allowed for **all** slices during `load()`. |
| `Registrar::ignore(KEY)` | Leaves out that slice's own handler only. The crumb still exists for other slices. |

The `Jam` calls apply in the order they are written. Slice `allow`s are added
during `load()`, after every `Jam` call. A handler for a key that is not
allowed is registered and type-bound, but it is never put in a chain, and
running that key returns the start value (or `Ok(())`).

`Loaf::crumbs()` returns `BTreeMap<name, ordered slice names>` for every built
crumb, including crumbs whose list is empty because every handler was ignored.
`Loaf::crumb(KEY)` and `Loaf::crumb_by_name(name)` return one crumb's list.
For `SHUTDOWN` the list is in reverse dependency order.

---

## 7. Chain execution

### 7.1 `execute`: sequential waterfall

```rust
async fn execute<T, A>(&self, ev: Event<T, A>, start: T, args: A) -> Result<T, Error>
```

- Each handler is awaited in chain order, one at a time. They never run
  concurrently.
- Each handler gets the previous result. The first gets `start`.
- If the key has no chain, `execute` returns `Ok(start)`.
- Values move through the chain without being cloned or boxed.
- The first error stops the chain and is returned (§8.3).

### 7.2 `condition`: waterfall with an early stop

```rust
async fn condition<T, A, P: FnMut(&T) -> bool + Send>(&self, ev, pred: P, start: T, args: A) -> Result<T, Error>
```

`condition` works like `execute`, but stops after the first handler whose
result makes `pred` true, and returns that result. If no result matches, it
returns the last handler's result. If the key has no chain, it returns
`start`.

### 7.3 `all`: concurrent waterfall handlers

```rust
async fn all<T: Clone, A>(&self, ev: Event<T, A>, start: T, args: A) -> Result<Vec<T>, Error>
```

- Every handler is started with its own clone of `start`, each as its own
  **tokio task**, before any is awaited. On a multi-thread runtime they run
  in parallel; on a current-thread runtime they interleave.
- Results are returned in **chain order**.
- If any handler fails, `all` waits for every handler to finish, then returns
  the first error in chain order.
- If the key has no chain, `all` returns `Ok(vec![])`.

### 7.4 `emit` and `emit_all`: signals

```rust
async fn emit<A>(&self, sig: Signal<A>, args: A) -> Result<(), Error>      // sequential
async fn emit_all<A>(&self, sig: Signal<A>, args: A) -> Result<(), Error>  // concurrent, as `all`
```

`emit` runs every handler in order, with the same `Arc<A>`, and the first
error stops the chain. `emit_all` runs the handlers as parallel tasks, like
`all`. Neither needs `A: Clone`.

### 7.5 Managing chains

| Method | Behaviour |
| --- | --- |
| `push(ev, label, f)` / `push_signal(sig, label, f)` | Appends a free-standing handler: `f(cx, prev)` for an event, `f(cx)` for a signal. `label` is the "slice" name used in errors. |
| `unshift(..)` / `unshift_signal(..)` | Prepends a handler. It creates the chain if it doesn't exist. |
| `clear(key)` | Removes every handler. |
| `lock(key)` / `unlock(key)` / `is_locked(key)` | While a key is locked, `push`, `unshift` and `clear` are silent no-ops. Locking a key that has no chain yet keeps it from being created. |
| `handler_count(key)` | The current chain length. |

`push`, `unshift` and their signal forms return `Result`, because of the type
binding in §2.3. They ignore the allow list, as in sandwich.

### 7.6 Snapshots, storage and re-entrancy

Each key's chain is stored as a typed `Arc<[Arc<Handler<T, A>>]>` behind one
type-erased box. A call:

1. takes a read lock;
2. downcasts the chain **once** to its typed form and clones the `Arc`;
3. releases the lock;
4. only then runs the handlers.

Two things follow from that:

- Handlers may call back into the `Loaf`: `execute`, `emit`, `push`, `lock`
  and so on. A call that is already running keeps using its snapshot, and
  changes apply from the next call.
- Re-entrant calls are supported up to `MAX_DEPTH` (64) levels of nesting.
  The depth travels with the `Loaf` handle: the handle returned by `load` is
  at depth 0, and each handler gets a `cx.loaf` one level deeper than its
  caller's. Moving that handle into a spawned task keeps its depth, so the
  limit can't be dodged that way. Going deeper returns
  `Err(RecursionLimit { event, depth: 64 })`.

### 7.7 Panics

Every handler runs as a spawned tokio task (§9), and a panic comes back as
the task's `JoinError`. The handler closure is called inside the task, so a
panic while building the future counts too. A panic:

1. becomes `Error::HandlerPanicked { event, slice, message }`;
2. emits `UNHANDLED_REJECTION` with that error, unless the panic came from an
   `UNHANDLED_REJECTION` handler. Any failure of the rejection chain itself is
   ignored;
3. is returned as `Err`, so it stops the chain like any other error.

When `INITIALIZE` panics, both `UNHANDLED_REJECTION` and then `UNCAUGHT_ERROR`
run. The Rust panic hook still prints the panic to stderr.

---

## 8. Errors

There are two error types. `LoadError` covers problems found while loading
slices; `Error` covers everything at runtime. Both are `Clone`, `Send`,
`Sync` and `'static`, and both implement `std::error::Error`.

### 8.1 `LoadError` (the `LoadReport` and `Jam::load`)

| Variant | When | Display |
| --- | --- | --- |
| `MissingDependency { slice, dependency }` | A required name or typed slice is missing | `Missing required dependency - X` |
| `MissingOneOf { slice, options }` | No `oneOf` member is loaded | `Missing at least one of the required dependencies - a, b` |
| `DuplicateSlice(name)` | A second slice has the same name | |
| `DuplicateHandler { slice, event }` | One slice handles the same key twice | |
| `EventTypeMismatch { event, expected, found }` | A type binding conflict (§2.3) | |
| `RegisterPanicked { slice, message }` | `register` panicked | |
| `LoadHandler(Error)` | The slice's `LOAD` handler failed or panicked | the inner error |
| `Cycle(CycleError)` | The dependency graph has a cycle; this fails the whole `load()` | `Graph has a cycle. Topological sorting is not possible. …` |
| `NoRuntime` | `load()` was called outside a tokio runtime; this fails the whole `load()` | `sandwich must be called from inside a tokio runtime …` |
| `Section { slice, error }` | A config section the slice declared can't be read (§3.6) | ``slice `s`: config section `X`: `VAR` …`` |

### 8.2 `Error` (runtime)

| Variant | When |
| --- | --- |
| `EventTypeMismatch { event, expected, found }` | A call or `push` used the wrong key type |
| `Handler { event, slice, source }` | A handler returned an error. Display: `` `event` handler in slice `slice` failed: source `` |
| `HandlerPanicked { event, slice, message }` | A handler panicked |
| `HandlerCancelled { event, slice }` | A handler's task was cancelled before it finished (the runtime is shutting down) |
| `RecursionLimit { event, depth }` | Nesting went past `MAX_DEPTH` |
| `NoRuntime` | An engine call that runs handlers was made outside a tokio runtime |
| `SliceNotFound(name)` | Returned by `Error::missing` |
| `NotReady(what)` | A slice resource isn't available (for example a DB before connect or after close) |
| `ContextMissing(type_name)` | `Loaf::try_context::<T>()` found no `T` on the `Jam` (§3.3) |
| `Load(Arc<LoadError>)` | A `LoadError` converted with `?` (`From<LoadError> for Error`) |
| `Section(SectionError)` | `Loaf::section::<T>()` or a `Section<T>` parameter couldn't read a section nobody declared (§3.6) |
| `Degraded(reason)` | Returned by `Error::degraded`: from a start handler, degrades the slice instead of failing `start()` (§4.2). Display: the reason. |
| `Custom(source)` | An error from slice code that is not yet attributed |

The `Display` strings for the missing-dependency and cycle errors match
sandwich exactly.

### 8.3 Constructors and attribution

- `Error::handler(e)` wraps any `std::error::Error + Send + Sync` as `Custom`
  and keeps it as the source.
- `ResultExt::handler_err()` does the same for a `Result`:
  `db.insert(..).await.handler_err()?`.
- `Error::msg("…")` creates a `Custom` error from a message.
- `Error::missing(name)` creates a `SliceNotFound` error.
- `Error::degraded(reason)` creates a `Degraded` error (§4.2).
- When a `Custom` error leaves a handler, the engine turns it into
  `Handler { event, slice, source }`. Every other variant passes through
  unchanged. A `?` on a nested `cx.loaf.execute(..)` therefore keeps the
  innermost attribution.
- `source_error()` returns the source of a `Handler` or `Custom` error, so
  callers can `downcast_ref::<DbErr>()`.

### 8.4 `LoadReport`

```rust
#[must_use]
pub struct LoadReport { pub loaded: Vec<String>, pub failures: Vec<SliceFailure> }
pub struct SliceFailure { pub slice: String, pub error: LoadError }
impl LoadReport {
    pub fn failure(&self, slice: &str) -> Option<&LoadError>;
    pub fn section_errors(&self) -> Vec<&SectionError>;   // §3.6, once each, no cascade
}
```

`loaded` lists the loaded slices in input order. `failures` lists failed
slices in the order they failed. Ignoring a `LoadReport` gives a compiler
warning.

---

## 9. Concurrency and runtime

- The engine runs on **tokio**. Every handler runs as a task spawned on the
  current runtime (`Handle::try_current`): `execute`, `condition` and `emit`
  spawn one handler at a time and wait for it; `all` and `emit_all` spawn
  them all first, so they run in parallel on a multi-thread runtime. The
  crate uses only tokio's `rt` feature; the app picks the runtime flavour.
- Outside a tokio runtime, `Jam::load()` returns `Err(LoadError::NoRuntime)`
  and calls that run handlers return `Err(Error::NoRuntime)`. Nothing panics.
- **Cancellation.** Dropping a call's future aborts the handler tasks it
  spawned. Aborting is asynchronous: the runtime drops a handler's future
  the next time it reaches that task, shortly after the call is dropped,
  not inside the caller's `drop`. A handler task cancelled by its runtime
  (for example while the runtime shuts down) returns
  `Error::HandlerCancelled`.
- Tests run under both `current_thread` and `multi_thread`. One test shows
  `all` running two blocking handlers on two threads at once; another shows
  every call failing cleanly outside a runtime.
- State lives in a `std::sync::RwLock`. **No lock is held across an
  `.await`**, and `clippy::await_holding_lock` is denied workspace-wide. A
  poisoned lock is recovered, never unwrapped.
- A single `Loaf` can be cloned freely and used from many tasks at once. A
  stress test runs 200 concurrent `execute` calls.
- **Isolation.** The engine has no process-global state: slices,
  contexts, config sections, the environment, chains, locks and the
  lifecycle all belong to one `Loaf`. Several loafs built from the same
  slice types run side by side in one process (for example one per stack in
  an in-process integration test) and never see each other's state, events
  or shutdown. Keep a slice's state in the slice (or in a context), not in
  a `static`, and this holds for it too.
- The `sandwich` crate depends only on **tokio** (`rt`). The optional
  `macros` feature adds the `sandwich-macros` proc-macro crate (`syn`,
  `quote`, `proc-macro2`, compile time only). The optional `testing`
  feature (§4.6) adds no dependencies. The optional `dotenv` feature (§3.6)
  adds `dotenvy` for `.env` parsing.

---

## 10. Public API reference

```rust
// sandwich
pub use {Event, Signal, Key, events, Slice, Registrar, Ctx, Dependency, DependencyInfo,
         Rules, Jam, Loaf, LoadReport, SliceFailure, Error, LoadError, CycleError,
         ResultExt, Source, BoxFuture, MAX_DEPTH};
pub mod deps;   // normalise, check_required, check_normalised, sort_by_dependency_info, Normalised
pub mod graph;  // TopologicalGraph, GraphError, AdjacencyError
pub use {FromCall, Context, Dep, Handles, SignalHandler, EventHandler};  // §3.5
pub mod config;  // §3.6: EnvValue, parse_duration, format_duration, read, read_list, parse,
                 // parse_list, read_any, read_list_any, first_set, missing_any, FieldInfo,
                 // ValueKind, FieldValue, ValueSource, SectionReport, FieldReport,
                 // ConfigErrors, describe_errors, DotEnvError
pub use config::{Env, FromEnv, Secret, Section, SectionError};             // §3.6
#[cfg(feature = "macros")]
pub use sandwich_macros::{slice, Section};  // §3.4, §3.6 (the derive)
#[cfg(feature = "testing")]
pub mod testing;  // §4.6: run, load, start_fails, load_fails, describe_failures
#[cfg(all(feature = "macros", feature = "testing"))]
pub use sandwich_macros::test;  // §4.6

impl Jam {
    fn new(name) -> Self;                         fn name(&self) -> &str;
    fn slice<S: Slice>(self, s: S) -> Self;       fn slice_arc<S: Slice>(self, s: Arc<S>) -> Self;
    fn allow(self, impl Key) -> Self;             fn disallow(self, impl Key) -> Self;
    fn restrict(self, impl Key) -> Self;          fn unrestrict(self, impl Key) -> Self;
    fn context<T: Send + Sync + 'static>(self, T) -> Self;
    fn context_arc<T: Send + Sync + 'static>(self, Arc<T>) -> Self;
    // config sections (§3.6)
    fn with_env(self, name, value) -> Self;       fn with_envs(self, [(name, value)]) -> Self;
    fn without_env(self, name) -> Self;           fn isolated_env(self) -> Self;
    fn env(self, Env) -> Self;
    fn configure<T: FromEnv>(self, f: impl Fn(&mut T)) -> Self;
    #[cfg(feature = "dotenv")]
    fn dotenv(self, path) -> Result<Self, DotEnvError>;
    #[cfg(feature = "dotenv")]
    fn dotenv_optional(self, path) -> Result<Self, DotEnvError>;
    #[cfg(all(feature = "testing", feature = "dotenv"))]
    fn for_testing(dir) -> Result<Self, DotEnvError>;   // §4.6
    async fn load(self) -> Result<(Loaf, LoadReport), LoadError>;
}

impl Loaf {
    fn name(&self) -> &str;
    // lifecycle
    async fn start(&self) -> Result<(), Error>;   // initialize + ready
    async fn initialize(&self) -> Result<(), Error>;
    async fn ready(&self) -> Result<(), Error>;
    async fn shutdown(&self) -> Result<(), Error>;
    async fn shutdown_with_timeout(&self, Duration) -> Result<ShutdownReport, Error>;   // §4.3
    async fn shutdown_until(&self, impl Future<Output = ()> + Send) -> Result<ShutdownReport, Error>;
    fn abort_shutdown(&self);
    fn phase(&self) -> Phase;                                                         // §4.4
    // health checks (§3.7)
    fn add_check(&self, Probe, name, f: impl Fn() -> impl Future<Output = Result<(), String>>);
    fn add_check_sync(&self, Probe, name, f: impl Fn() -> Result<(), String>);
    fn check_names(&self, Probe) -> Vec<String>;
    async fn readiness(&self) -> HealthReport;
    async fn liveness(&self) -> HealthReport;
    async fn probe_within(&self, Probe, Duration) -> HealthReport;
    // degraded start (§4.2)
    fn degraded(&self) -> Vec<Degraded>;
    fn is_degraded(&self, name: &str) -> bool;
    fn load_failures(&self) -> Vec<SliceFailure>;
    // events (waterfall)
    async fn execute<T, A>(&self, Event<T, A>, T, A) -> Result<T, Error>;
    async fn condition<T, A, P>(&self, Event<T, A>, P, T, A) -> Result<T, Error>;
    async fn all<T: Clone, A>(&self, Event<T, A>, T, A) -> Result<Vec<T>, Error>;
    // signals
    async fn emit<A>(&self, Signal<A>, A) -> Result<(), Error>;
    async fn emit_all<A>(&self, Signal<A>, A) -> Result<(), Error>;
    // chains
    fn push(&self, Event<T, A>, label: &str, f) -> Result<(), Error>;
    fn unshift(&self, Event<T, A>, label: &str, f) -> Result<(), Error>;
    fn push_signal(&self, Signal<A>, label: &str, f) -> Result<(), Error>;
    fn unshift_signal(&self, Signal<A>, label: &str, f) -> Result<(), Error>;
    fn clear(&self, impl Key);   fn lock(&self, impl Key);   fn unlock(&self, impl Key);
    fn is_locked(&self, impl Key) -> bool;   fn handler_count(&self, impl Key) -> usize;
    // introspection
    fn get<S: Slice>(&self) -> Option<Arc<S>>;                      // first loaded slice of type S
    fn get_named<S: Slice>(&self, name: &str) -> Option<Arc<S>>;    // None if missing or another type
    fn context<T>(&self) -> Option<Arc<T>>;                         // app value from Jam::context
    fn try_context<T>(&self) -> Result<Arc<T>, Error>;              // Err(ContextMissing)
    fn section<T: FromEnv>(&self) -> Result<Arc<T>, Error>;         // §3.6, Err(Section)
    fn env(&self) -> &Env;
    fn sections(&self) -> Vec<SectionReport>;                       // §3.6, the registry
    fn config_errors(&self) -> Vec<SectionError>;                   // every problem
    fn env_names(&self) -> Vec<String>;
    fn unread_env_names(&self, prefix: &str) -> Vec<String>;
    fn crumbs(&self) -> BTreeMap<&'static str, Vec<String>>;
    fn crumb(&self, impl Key) -> Option<Vec<String>>;
    fn crumb_by_name(&self, &str) -> Option<Vec<String>>;
    fn sorted_slice_names(&self) -> Vec<String>;
}
```

`get` and `get_named` see slices from step 6 of `load()` onwards (§4.1), which
includes `LOAD` handlers. Slices that fail later in `load()` disappear from
them when `load()` finishes.

---

## 11. Slice crates in this workspace

### 11.1 `sw-module1`, `sw-module2`, `sw-module3`

These are the README complex example, one slice per crate, each written
with the `#[slice]` macro (§3.4). The `basic` example shows the hand-written
form.

- **`sw-module1`** owns `NEW_INITIALIZE: Signal` (`module1:initialize`) and
  `RANDOM_FUNCTION: Event<String>` (`module1:random-func`), and `allow`s both.
  Its `INITIALIZE` handler emits `NEW_INITIALIZE`. Its `NEW_INITIALIZE`
  handler executes `RANDOM_FUNCTION` starting from `"start"` and prints the
  result.
- **`sw-module2`** depends on `sw-module1` for the keys. It declares
  `Dependency::on(RANDOM_FUNCTION).required_before(["module1"])` and
  `"module3"`. `module3` is named by string, so `sw-module2` doesn't depend on
  the `sw-module3` crate.
- **`sw-module3`** has no dependencies.
- Each slice has `new()`, which prints to stdout, and `with_output(Output)`,
  which tests use to capture the output. `Output` is
  `Arc<dyn Fn(String) + Send + Sync>`.

`cargo run -p sandwich --example complex` prints:

```
[module3](NewEvents.Initialize)
[module1](NewEvents.Initialize) - start
  [module3](NewEvents.RandomFunction) - prevResult start
  [module1](NewEvents.RandomFunction) - prevResult module3
  [module2](NewEvents.RandomFunction) - prevResult module1
[module1](NewEvents.Initialize) - execute(NewEvents.RandomFunction) - result module2
[module2](NewEvents.Initialize)
```

`cargo run -p sandwich --example basic` prints `Initialize`, `Ready` and
`Shutdown`.

### 11.2 The `app` example

`sandwich/examples/app.rs` shows §3.3 with three slices in one file, each
written with the `#[slice]` macro (§3.4):

- `Users` owns a list of users and the `USER_ADDED` signal. Its seed users
  come from its constructor, and its user limit comes from the app-wide
  `AppConfig`, read with `try_context` in `INITIALIZE`.
- `Greeter` declares `depends(Users)`, a typed dependency. On `READY` it reads the
  greeting from `AppConfig`, calls `Users` directly through
  `cx.loaf.get::<Users>()`, and adds users, one of which hits the limit. It
  also handles `USER_ADDED`.
- `Audit` only listens to `USER_ADDED`, and reports during `SHUTDOWN`, before
  `Users` shuts down.
- `main` provides `AppConfig` with `Jam::context` and reads `Users` after
  `start()`.

`cargo run -p sandwich --example app` prints:

```
[users] limit 3 (from AppConfig), seeded alice, bob
[greeter] Hello, alice!
[greeter] Hello, bob!
[greeter] welcome, dave!
[greeter] could not add eve: user limit (3) reached
[main] users: alice, bob, dave
[audit] saw 1 new user(s)
[users] shutting down with 3 users
```

### 11.3 `sw-sea-orm`

This slice is named `sea-orm` and uses SeaORM 2.0.4. It is not in
`default-members`.

| Item | Specification |
| --- | --- |
| `DB_SCHEMA` | `Event<SchemaBuilder>` (`sea-orm:schema`). A waterfall: each contributor calls `.register(Entity)` and returns the builder. It is allowed by this slice. |
| `DB_READY` | `Signal` (`sea-orm:ready`). It is emitted after the schema is applied, and is allowed by this slice. |
| `SeaOrmSlice::new(opts)` | Takes `impl Into<ConnectOptions>`. Use `.schema_mode(SchemaMode)` to change the mode. |
| `SchemaMode` | `Apply` (the default), `None`, or `Sync` (only with the crate feature `schema-sync`). |
| `INITIALIZE` handler | Connects, executes `DB_SCHEMA` starting from `db.get_schema_builder()`, then applies or syncs the schema per the mode, stores the connection, and emits `DB_READY`. A connection or schema error fails `initialize()` with a `DbErr` source. |
| `SHUTDOWN` handler | Takes the stored connection and closes it. Because `SHUTDOWN` runs in reverse order, slices that depend on `sea-orm` have already shut down and could still use the database. Handles cloned earlier now see a closed pool. |
| `db()` | Returns an owned `DatabaseConnection`, or `Err(NotReady)` before connect and after shutdown. |
| `SeaOrmSlice::from_loaf(&loaf)` | `loaf.get::<SeaOrmSlice>()?.db()`. |
| `Db` | A handler parameter (§3.5) holding the connection: `async fn h(self: Arc<Self>, db: Db)`. Derefs to `DatabaseConnection`; fails like `from_loaf`. |

Facts confirmed by tests:

- `SchemaBuilder: Send + 'static`. A compile-time assertion in the crate
  checks this.
- `sqlite::memory:` gives each pooled connection its own database. Use
  `max_connections(1)` with an in-memory database.
- SeaORM orders foreign keys itself, so `DB_SCHEMA` contribution order doesn't
  matter.

### 11.4 `sw-notes`

This slice is named `notes`. It declares
`Dependency::slice::<SeaOrmSlice>()` and `allow`s
`NOTE_CREATED: Event<note::Model>` (`notes:created`).

- On `DB_SCHEMA` it registers `note::Entity` (`id`, `title`, `body`).
- On `DB_READY` it inserts the note `hello` / `from a slice` and executes
  `NOTE_CREATED` with the inserted model, so other slices can observe it.
  The handler takes `db: Db, loaf: Loaf`, so it never looks the connection
  up itself.

`cargo run -p sw-notes --example notes` prints `1 hello — from a slice`.

---

## 12. Differences from sandwich 1.1.1

| sandwich 1.1.1 | sandwich-rs | Why |
| --- | --- | --- |
| Values are untyped `any`. | Keys are typed: `Event<T, A>` and `Signal<A>`. Types are checked at load. | Plan §4.1 |
| `setOptions({ ignoreReturn })` makes every handler get the start value. | Such events are `Signal`s: handlers get shared args and return `()`. There is no options API. | Rust fit: no runtime clone, no option state |
| Lifecycle handlers get the Loaf as their value and `return loaf`. | Lifecycle events are signals, and handlers get the `Loaf` through `Ctx`. | Plan §4.1 |
| `allowCrumb`, `restrictCrumb` and so on are called on the Loaf before `load()`. | They are `Jam` builder methods, and `Jam::load()` consumes the jam (a typestate). | Rust fit: misuse cannot compile |
| A slice object carries `dependencies`, `allow` and `ignore` properties. | They are declared in `register` through the `Registrar`, with typed keys and optional typed slice references. | Rust fit: one place, no strings |
| `SHUTDOWN` runs in dependency order. | `SHUTDOWN` runs in **reverse** dependency order. | Dependents must stop before what they use |
| `loaf.get(name)` | `loaf.get::<S>()` by type, or `loaf.get_named::<S>(name)`. | Rust fit |
| `all()` uses `Promise.all`. | `all()` / `emit_all()` spawn every handler as a tokio task, so they run in parallel across threads. | Rust fit: real parallelism |
| Built on Node's event loop. | Built on tokio: every handler is a tokio task. | Plan §2 (the "built on tokio" goal) |
| A missing required or `oneOf` dependency rejects `load()`. | Only that slice fails, and the failure cascades. | Plan §9 Q2 |
| `oneOf` also orders slices (through `required.before`). | `oneOf` is a requirement only. | Plan §9 Q3 |
| A failing `Load` rejects `load()`, and later slices don't load. | Only that slice fails. | Errors are data (plan §2 goal 5) |
| A duplicate slice name overwrites the earlier slice. | The second slice fails. | Plan §1.5 |
| `restrictCrumb` pushes a nested array, so it never matches. | `Jam::restrict` works as named. | Plan §1.5 |
| `process.on("uncaughtException")` is registered on every `initialize()`. | There is no global hook. Panics go to `UNHANDLED_REJECTION`. | Plan §1.5 |
| `sync()` | Dropped. | Plan §4.4 |
| `devMode` and the logger | Not implemented. | Plan §9 Q5 (Phase 4) |
| Module loading (paths, classes, `buildSlice`, `clone`, `cwd`) | Not applicable: slices are compiled in. | Plan §2 |
| `incompatible` is typed but not enforced. | The same. | Phase 4 |
| `condition`'s predicate is async and can throw. | It is a synchronous, infallible `FnMut(&T) -> bool`. | |
| The README complex output lists module2's `Initialize` second. | module2's `Initialize` prints last. The 1.1.1 README order cannot come out of the sort, and upstream corrected its README in v2. | §5.6 |
| The plan says `ready()` re-throws only if `UncaughtError` fails. | `ready()` always returns the error, as the jest tests require. | Jest parity |

---

## 13. Conformance tests

Engine and macro tests run under both tokio runtime flavours (`current_thread` and
`multi_thread`) through the `dual!` macro. Each
ported file lists, at its top, the jest cases it skips or adapts and why.

| File | Covers |
| --- | --- |
| `sandwich/tests/graph.rs` | `topo-graph.test.ts` |
| `sandwich/tests/kitchen.rs` | `kitchen.test.ts`: requirements, sorting, normalisation |
| `sandwich/tests/chains.rs` | `chains.test.ts` and `waterfall.test.ts`; `ignoreReturn` cases become signal cases |
| `sandwich/tests/loaf.rs` | `loaf.test.ts`, the failure policy in §4.5, typed dependencies, reverse shutdown |
| `sandwich/tests/async_semantics.rs` | Concurrency in `all` and `emit_all`, strict ordering in `execute`, re-entrancy, the recursion limit, panic routing (including a panic while building the future), type mismatches, parallel handlers on two threads, cancellation aborting spawned handlers, failing cleanly outside a runtime, changing chains from inside handlers, a stress test |
| `sandwich/tests/complex_example.rs` | The complex example, line by line, both in-process and from the compiled example binary |
| `sandwich/tests/app_example.rs` | The `app` example's output, line by line (§11.2) |
| `sandwich/tests/context.rs` | App context (§3.3): reading it from `LOAD` and lifecycle handlers, missing values, replacement, shared `Arc`s; cross-slice `get` / `get_named`, including from `LOAD` and for failed slices |
| `sandwich/tests/properties.rs` | Randomized, seeded invariants: the raw sort over 500 random DAGs and 500 random cycles; 150 random slice graphs per runtime flavour, checking load/failure partitioning, the cascade, crumb membership and order, reverse `SHUTDOWN`, that the lifecycle follows the crumbs, and that loading is deterministic |
| `sandwich/tests/handlers.rs` | Handler parameters (§3.5) through `Registrar::handle`: every built-in parameter, a custom `FromCall`, typed closures, 8 parameters, a missing context or slice, a failing or panicking parameter, mixing `handle` with `on` |
| `sandwich/tests/config.rs` | Config sections (§3.6): field defaults, parsing (`Duration`, `bool`, lists, `Option`), empty values, the precedence order (field default, slice defaults in input order, env, `Jam::configure`), caching, a missing or bad value failing every declaring slice and cascading, slices that don't declare it unaffected, lazy reads and their errors, panicking defaults, a panicking `from_env` / `parse_env` (value not shown) / `default` expression as load failures, slices dropped for a missing dependency adding no defaults, the `Section<T>` parameter, env isolation between 16 parallel jams, secrets hidden from `Debug` and errors |
| `sandwich/tests/config_report.rs` | §3.6 round 2: aliases (canonical wins within a layer, layer order wins across layers including a process alias over a `.env` canonical name, order, apply over slice defaults, errors naming the alias used), `Display` before `Debug` in values, secret defaults shown as `***`, a lazy read keeping the load-time report, derived `FieldInfo`s (aliases unprefixed, defaults as text, required, secret, separator, kind, doc), hand-written defaults, `check` reporting every bad field without secrets, `Env` layers and `source` (with_env > process > `.env`, first file wins, isolation keeps files, empty hides), the registry's sources (`Default`, `SliceDefault`, `Env`, `DotEnv`, `WithEnv`, `Code`, a set value equal to the default, a secret changed by code), lazy reads in the registry, a failed section listing every error once with no cascade, panicking report helpers, `env_names` / `unread_env_names` |
| `sandwich/tests/dotenv.rs` | `.env` files (`dotenv` feature): quotes, escapes, comments, `export`, single-quoted `$`, `${VAR}` from earlier lines, BOM, first assignment wins, a bad line's error (file, line, variable, no value), a bad line after a multi-line secret that contains its text, a variable named only when certain, missing vs optional files, process over file and `with_env` over both, the source in the registry, `Jam::for_testing` reading `.env.testing` and never `.env` |
| `sandwich/tests/testing.rs` | The harness (§4.6): lifecycle order around the body, shutdown after a body panic (inside the future, or while building it) with the panic kept, every load failure listed, a failed start shutting down, `start_fails`, `load_fails`, a fresh app per run |
| `sandwich-macros/tests/test_attr.rs` | `#[sandwich::test]` with a function or an expression jam, tokio arguments, `-> Result`, `#[should_panic]`; `#[slice(sections(..))]`; `#[derive(Section)]` with a prefix |
| `sandwich-macros/tests/instances.rs` | Several instances of one slice type through marker types (§3.3): `get`, `get_named`, `Dep<T<M>>`, generic `depends(T<M>)` including a module path, start and reverse shutdown order, a missing instance failing only its dependents |
| `sandwich-macros/tests/slice_macro.rs` | `#[slice]` (§3.4): both handler kinds, every parameter shape, every `depends` form, `allow` / `ignore`, several keys on one method, `#[register]`, generic slices, typed dependency failures, mixing with hand-written slices |
| `sandwich-macros/tests/ui/*.rs` | trybuild: the exact compile errors for each misuse listed in §3.4, including the compiler's key/handler mismatch messages; bad `#[derive(Section)]` and `#[sandwich::test]` arguments, and a field type without `EnvValue` |
| `sandwich/examples/settings.rs` | Its own tests (`cargo test --example settings`): the example's config through `#[sandwich::test]` |
| `sandwich/tests/isolation.rs` | §9 isolation: two loafs of the same slice types started concurrently keep their own slice instances, contexts, sections, environment, events, runtime handlers, locks and shutdown; 8 stacks in parallel |
| `sandwich/tests/health.rs` | §3.7: declared async and sync checks reading slice state, the phase in `is_ok`, the `Display` body, runtime checks after declared ones, checks added in `LOAD` kept, none from a failed slice, panics and timeouts as failures, concurrent checks, no runtime |
| `sandwich/tests/degraded.rs` | §4.2 degraded start: a degradable slice failing at `INITIALIZE` (core's worker shape), its dependents skipped, no `READY` for degraded slices, readiness reasons, liveness unaffected, shutdown skipping never-started slices (both shutdown methods), `Error::degraded` from any handler, no opt-in still failing with `UNCAUGHT_ERROR`, a panic, transitive and handler-less dependents, `oneOf`, degraded at `READY`, a new start clearing the list, load failures in readiness, `Error::Degraded` outside a start, a hand-written degradable slice |
| `sandwich/tests/shutdown.rs` | §4.3–4.4: `shutdown_with_timeout` in reverse order, a deadline aborting the running handler (its future dropped) and skipping the rest, failing and panicking handlers not stopping the others, `abort_shutdown` from another task and before a shutdown (cleared by the next start), `shutdown_until`, free-standing handler labels, a runtime without the time driver, `NoRuntime`, the `Phase` transitions |
| `sandwich/tests/stability.rs` | Auto traits and `Send` futures, cancellation (dropped `execute` and `all` futures clean up), concurrent `push` / `lock` / `clear` / `execute` without deadlock, a 2,000-handler chain, nesting just under `MAX_DEPTH`, nested error attribution, early stop in `condition`, `emit_all` error order, panics in `LOAD` and in handlers, repeated lifecycles |
| `slices/sw-notes/tests/notes.rs` | §11.3–11.4: the schema waterfall, contribution order and foreign keys, a missing typed dependency, shutdown, a dependent using the database during shutdown, connection failure, the pooling assumption |

Run them with `cargo test` (engine and module slices) or `cargo test
--workspace` (all crates).
