//! Cross-slice access and app-provided config.
//!
//! ```text
//! cargo run -p sandwich --example app
//! ```
//!
//! It shows two ways to configure slices, and two ways for slices to work
//! together:
//!
//! - **App-wide config** goes in the `Jam` with `Jam::context(AppConfig)`.
//!   A handler asks for it with a `config: Context<AppConfig>` parameter (or
//!   calls `loaf.try_context::<AppConfig>()`).
//! - **Per-slice config** is plain constructor injection: `Users::new(seed)`.
//! - **Direct access:** `Greeter` asks for the `Users` slice with a
//!   `users: Dep<Users>` parameter (or calls `loaf.get::<Users>()`) and uses
//!   its methods. It declares `depends(Users)`, so `Users` initialises first.
//! - **Event access:** `Users` owns the `USER_ADDED` signal. `Greeter` and
//!   `Audit` react to it without `Users` knowing about them.
//!
//! `main` reads a slice too, and `SHUTDOWN` runs in reverse dependency order,
//! so `Audit` reports before `Users` shuts down.
//!
//! The slices are written with the `#[slice]` macro (the `macros` feature):
//! each `#[on(KEY)]` method is a handler whose parameters the engine fills
//! in, and `depends(..)` / `allow(..)` declare the rest. See `basic.rs` for the same thing written by hand.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use sandwich::{events, slice, Context, Dep, Error, Jam, Loaf, Signal};

/// App-wide configuration, provided once by `main`.
struct AppConfig {
    greeting: String,
    max_users: usize,
}

// ----- Users: owns state, offers methods, owns an event -----------------------

/// Emitted after a user is added. The args carry the user's name.
pub const USER_ADDED: Signal<String> = Signal::new("users:added");

struct Users {
    /// Per-slice config, injected by the constructor.
    seed: Vec<String>,
    /// Read from `AppConfig` during `INITIALIZE`.
    limit: OnceLock<usize>,
    users: Mutex<Vec<String>>,
}

#[slice(name = "users", allow(USER_ADDED))]
impl Users {
    fn new(seed: &[&str]) -> Self {
        Users {
            seed: seed.iter().map(|s| s.to_string()).collect(),
            limit: OnceLock::new(),
            users: Mutex::new(Vec::new()),
        }
    }

    /// A method other slices (and `main`) call directly.
    fn list(&self) -> Vec<String> {
        self.users.lock().unwrap().clone()
    }

    /// Add a user, then tell interested slices through `USER_ADDED`.
    async fn add(&self, loaf: &Loaf, name: &str) -> Result<(), Error> {
        {
            // the guard is dropped before the `.await` below
            let mut users = self.users.lock().unwrap();
            let limit = *self.limit.get().ok_or(Error::NotReady("users".into()))?;
            if users.len() >= limit {
                return Err(Error::msg(format!("user limit ({limit}) reached")));
            }
            users.push(name.to_string());
        }
        loaf.emit(USER_ADDED, name.to_string()).await
    }

    /// `Context<AppConfig>` is filled in from `Jam::context`.
    #[on(events::INITIALIZE)]
    async fn initialize(self: Arc<Self>, config: Context<AppConfig>) -> Result<(), Error> {
        self.limit.set(config.max_users).ok();
        self.users.lock().unwrap().extend(self.seed.iter().cloned());
        println!(
            "[users] limit {} (from AppConfig), seeded {}",
            config.max_users,
            self.seed.join(", ")
        );
        Ok(())
    }

    #[on(events::SHUTDOWN)]
    async fn shutdown(self: Arc<Self>) -> Result<(), Error> {
        println!("[users] shutting down with {} users", self.list().len());
        Ok(())
    }
}

// ----- Greeter: uses Users directly, and reacts to its event -------------------

struct Greeter;

/// `depends(Users)` is a typed dependency: Users initialises first.
#[slice(name = "greeter", depends(Users))]
impl Greeter {
    /// Each parameter is filled in by the engine: the app config, the
    /// `Users` slice (direct, typed access), and the engine itself.
    #[on(events::READY)]
    async fn ready(
        self: Arc<Self>,
        config: Context<AppConfig>,
        users: Dep<Users>,
        loaf: Loaf,
    ) -> Result<(), Error> {
        for name in users.list() {
            println!("[greeter] {}, {name}!", config.greeting);
        }
        for name in ["dave", "eve"] {
            if let Err(e) = users.add(&loaf, name).await {
                println!("[greeter] could not add {name}: {e}");
            }
        }
        Ok(())
    }

    /// Just the signal's args.
    #[on(USER_ADDED)]
    async fn welcome(self: Arc<Self>, name: Arc<String>) -> Result<(), Error> {
        println!("[greeter] welcome, {name}!");
        Ok(())
    }
}

// ----- Audit: only listens ----------------------------------------------------

#[derive(Default)]
struct Audit {
    added: AtomicUsize,
}

#[slice(name = "audit", depends(Users))]
impl Audit {
    /// A handler can ignore the args entirely.
    #[on(USER_ADDED)]
    async fn count(self: Arc<Self>) -> Result<(), Error> {
        self.added.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Runs before Users' SHUTDOWN, because Audit depends on Users.
    #[on(events::SHUTDOWN)]
    async fn shutdown(self: Arc<Self>) -> Result<(), Error> {
        println!(
            "[audit] saw {} new user(s)",
            self.added.load(Ordering::SeqCst)
        );
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let (loaf, report) = Jam::new("app")
        .context(AppConfig {
            greeting: "Hello".into(),
            max_users: 3,
        })
        .slice(Greeter)
        .slice(Users::new(&["alice", "bob"]))
        .slice(Audit::default())
        .load()
        .await?;
    for f in &report.failures {
        eprintln!("slice `{}` failed to load: {}", f.slice, f.error);
    }

    loaf.start().await?;

    // the app can reach slices too
    let users = loaf.get::<Users>().ok_or(Error::missing("users"))?;
    println!("[main] users: {}", users.list().join(", "));

    loaf.shutdown().await
}
