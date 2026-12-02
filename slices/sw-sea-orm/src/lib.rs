//! A sandwich slice that owns a [SeaORM](https://www.sea-ql.org/SeaORM/)
//! database connection (plan §4.5).
//!
//! During `INITIALIZE` it connects, runs the [`DB_SCHEMA`] waterfall (each
//! contributing slice registers its entities on the [`SchemaBuilder`] and
//! returns it), applies the schema, then fires [`DB_READY`]. Other slices get
//! the connection with a [`Db`] handler parameter, `loaf.get::<SeaOrmSlice>()?.db()`,
//! or [`SeaOrmSlice::from_loaf`].

use std::sync::{Arc, Mutex};

use sandwich::{events, slice, Error, Event, FromCall, Loaf, ResultExt, Signal};
use sea_orm::{ConnectOptions, Database, DatabaseConnection, SchemaBuilder};

/// The slice name.
pub const NAME: &str = "sea-orm";

/// Waterfall: each contributor gets the builder, calls `.register(Entity)` and
/// returns it. SeaORM orders foreign keys itself, so contribution order does
/// not matter for correctness.
pub const DB_SCHEMA: Event<SchemaBuilder> = Event::new("sea-orm:schema");

/// Emitted right after the schema is applied: seed data, warm caches.
pub const DB_READY: Signal = Signal::new("sea-orm:ready");

// Plan §4.5 assumption: the builder can flow through an `Event`.
const _: fn() = || {
    fn assert_send_static<T: Send + 'static>() {}
    assert_send_static::<SchemaBuilder>();
};

/// What to do with the collected schema.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SchemaMode {
    /// Create every table (a fresh database).
    #[default]
    Apply,
    /// Diff against an existing database. Needs the `schema-sync` feature.
    #[cfg(feature = "schema-sync")]
    Sync,
    /// Leave the schema alone.
    None,
}

pub struct SeaOrmSlice {
    opts: ConnectOptions,
    schema: SchemaMode,
    db: Mutex<Option<DatabaseConnection>>,
}

#[slice(name = NAME, allow(DB_SCHEMA, DB_READY))]
impl SeaOrmSlice {
    pub fn new(opts: impl Into<ConnectOptions>) -> Self {
        SeaOrmSlice {
            opts: opts.into(),
            schema: SchemaMode::default(),
            db: Mutex::new(None),
        }
    }

    pub fn schema_mode(mut self, mode: SchemaMode) -> Self {
        self.schema = mode;
        self
    }

    /// The connection. An error before `INITIALIZE` has connected, and after
    /// `SHUTDOWN` has closed it.
    pub fn db(&self) -> Result<DatabaseConnection, Error> {
        self.db
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| Error::NotReady("the sea-orm connection".into()))
    }

    /// Shorthand for `loaf.get::<SeaOrmSlice>()?.db()`.
    pub fn from_loaf(loaf: &Loaf) -> Result<DatabaseConnection, Error> {
        loaf.get::<SeaOrmSlice>()
            .ok_or_else(|| Error::missing(NAME))?
            .db()
    }

    /// Connect, collect the schema from `DB_SCHEMA`, apply it, emit `DB_READY`.
    #[on(events::INITIALIZE)]
    async fn initialize(self: Arc<Self>, loaf: Loaf) -> Result<(), Error> {
        let db = Database::connect(self.opts.clone()).await.handler_err()?;
        let builder = loaf.execute(DB_SCHEMA, db.get_schema_builder(), ()).await?;
        match self.schema {
            SchemaMode::Apply => builder.apply(&db).await.handler_err()?,
            #[cfg(feature = "schema-sync")]
            SchemaMode::Sync => builder.sync(&db).await.handler_err()?,
            SchemaMode::None => {}
        }
        // the guard is a temporary, dropped at the `;`: not held across `.await`
        *self.db.lock().unwrap_or_else(|e| e.into_inner()) = Some(db);
        loaf.emit(DB_READY, ()).await
    }

    /// SHUTDOWN runs in reverse dependency order, so slices that depend on
    /// sea-orm have shut down (and could still use the db) before this runs.
    #[on(events::SHUTDOWN)]
    async fn shutdown(self: Arc<Self>) -> Result<(), Error> {
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(db) = db {
            db.close().await.handler_err()?;
        }
        Ok(())
    }
}

/// A handler parameter holding the connection: `async fn h(self: Arc<Self>,
/// db: Db)`. If the database isn't connected (before `INITIALIZE`, after
/// `SHUTDOWN`, or without a `SeaOrmSlice`), the call fails and the handler
/// does not run.
#[derive(Clone)]
pub struct Db(DatabaseConnection);

impl Db {
    pub fn into_inner(self) -> DatabaseConnection {
        self.0
    }
}

impl std::ops::Deref for Db {
    type Target = DatabaseConnection;
    fn deref(&self) -> &DatabaseConnection {
        &self.0
    }
}

impl<A: Send + Sync + 'static> FromCall<A> for Db {
    fn from_call(loaf: &Loaf, _args: &Arc<A>) -> Result<Self, Error> {
        SeaOrmSlice::from_loaf(loaf).map(Db)
    }
}
