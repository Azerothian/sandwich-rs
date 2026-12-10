# AGENTS.md

A Rust workspace that ports the sandwich execution model. Behaviour is
specified in [`docs/specifications.md`](docs/specifications.md), and the user
guide is [`docs/guide.md`](docs/guide.md). Keep both in step with the code;
the guide's snippets should compile against the current API. The original plan is [`docs/sandwich-rs.md`](docs/sandwich-rs.md),
and the overview is in [`README.md`](README.md).

## Commands

Use the rustup toolchain (stable, 1.85 or later). On this machine
`/usr/bin/cargo` is 1.75 and comes before `~/.cargo/bin` on `PATH`, so prefix
commands with `PATH="$HOME/.cargo/bin:$PATH"` or call `~/.cargo/bin/cargo`.

```sh
cargo build                     # sandwich, sandwich-macros, sw-module1..3 (default-members)
cargo test                      # same, fast
cargo test --workspace          # also sw-sea-orm / sw-notes (pulls in sqlx)
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p sandwich --example complex
cargo run -p sandwich --example app
cargo test -p sandwich --all-features --example settings
cargo run -p sw-notes --example notes
```

## Boundaries

- `sandwich` runs on tokio: every handler is a task spawned on the current
  runtime, and `all` / `emit_all` start them all before awaiting any. Its
  only dependencies are tokio (`rt` only; the app picks the runtime flavour)
  and `sandwich-macros` behind the optional `macros` feature, which stays
  **off by default**. Justify any new dependency. `sandwich` never depends
  on SeaORM.
- Spawned handler tasks are wrapped in `AbortOnDrop`, so dropping a call
  cancels its handlers. Outside a runtime, return `NoRuntime`; never
  panic.
- `shutdown_with_timeout` / `shutdown_until` run every `SHUTDOWN` handler
  in reverse dependency order, record failures instead of stopping, and
  abort the running handler when cut short. The deadline timer uses
  tokio's blocking pool, never `tokio::time` (a runtime without
  `enable_time` must not panic). sandwich never installs a signal
  handler; the app calls `abort_shutdown` from its own. Keep the tests in
  `sandwich/tests/shutdown.rs` that pin these.
- Degraded starts are opt-in (`r.degradable()` / `Error::degraded`):
  without them `start()` fails on the first error exactly as before.
  Slices that require a degraded slice are skipped and recorded, and skip
  `SHUTDOWN`. Readiness reports degraded slices and load failures. Keep
  the tests in `sandwich/tests/degraded.rs` and `sandwich/tests/health.rs`
  that pin these.
- `#[slice]` must expand to exactly what a hand-written `impl Slice` would
  do: no hidden runtime behaviour. Its compile errors are pinned by
  trybuild in `sandwich-macros/tests/ui`; after changing a message, run
  `TRYBUILD=overwrite cargo test -p sandwich-macros` and review the
  `.stderr` diffs.
- Never hold a lock across `.await`. `clippy::await_holding_lock` is denied
  for the whole workspace. Snapshot chains, then release the lock.
- Never panic on one bad slice. A bad slice goes into `LoadReport::failures`
  as a `LoadError`. Only a dependency cycle (or no tokio runtime) makes `Jam::load()` return
  `Err`.
- Keep the typestate: crumb configuration belongs on `Jam`, and a `Loaf` is
  always loaded. Slices declare everything (handlers, dependencies, `allow`,
  `ignore`) in `register`.
- Engine tests use the `dual!` macro (`sandwich/tests/common`), so each one
  runs under both `current_thread` and `multi_thread`.
- Config sections never panic (a panicking reader, parser or default is a
  `SectionError`) and never read or write the process
  environment directly in tests: a missing or bad value is a
  `LoadError::Section` for each slice that declared it (only those) or an
  `Error::Section`, and errors never echo a `Secret` value. Precedence is
  field default < slice `section_defaults` < env < `Jam::configure`. Keep
  the tests in `sandwich/tests/config.rs` that pin these.
- The env layers are `with_env` > process > `.env` files (first loaded
  wins). A `.env` error names the file and line, never the line's text.
  `Jam::for_testing` reads `.env.testing` only, never `.env`. Names are
  looked up layer by layer (every name in `with_env`, then the process,
  then `.env`), canonical before aliases within a layer. A secret's
  default is reported as `***`. A `.env` error's line is found by
  re-parsing, never by searching the file for its text, and names a
  variable only when certain. `loaf.sections()` reports a
  field's source by whether a layer sets its name (not by comparing
  values), shows secrets as `***`, keeps a declared section's load-time
  report over a later lazy read, and `loaf.config_errors()` lists every
  bad field once. Report helpers never panic a load. `dotenvy` stays
  behind the `dotenv` feature, off by default. Keep the tests in
  `sandwich/tests/config_report.rs` and `sandwich/tests/dotenv.rs` that
  pin these.
- The `testing` harness always shuts the app down, including after a panic
  in the test body, and lists every load failure. It stays behind the
  `testing` feature with no extra dependencies. Keep the tests in
  `sandwich/tests/testing.rs` that pin these.
- Keep `sw-sea-orm` and `sw-notes` out of `default-members`.
- Ported tests track sandwich commit `223a80a` (package 1.1.1). Don't port
  upstream v2 features (hooks, context, chain control) without a plan update.
