//! A sandwich slice that owns a [SeaORM](https://www.sea-ql.org/SeaORM/)
//! database connection (plan §4.5).
//!
//! During `INITIALIZE` it connects, runs the [`DB_SCHEMA`] waterfall (each
//! contributing slice registers its entities on the [`SchemaBuilder`] and
//! returns it), applies the schema, then fires [`DB_READY`]. Other slices get
//! the connection with `loaf.get::<SeaOrmSlice>(NAME)?.db()`.

use std::sync::{Arc, Mutex};

use sandwich::{events, ChainOptions, Error, Event, Loaf, Registrar, Slice};
use sea_orm::{ConnectOptions, Database, DatabaseConnection, SchemaBuilder};

/// The slice name.
pub const NAME: &str = "sea-orm";

/// Waterfall: each contributor gets the builder, calls `.register(Entity)` and
/// returns it. SeaORM orders foreign keys itself, so contribution order does
/// not matter for correctness.
pub const DB_SCHEMA: Event<SchemaBuilder> = Event::new("sea-orm:schema");

/// Fired (with `ignore_return`) right after the schema is applied: seed data,
/// warm caches.
pub const DB_READY: Event<()> = Event::new("sea-orm:ready");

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

    /// Shorthand for `loaf.get::<SeaOrmSlice>(NAME)?.db()`.
    pub fn from_loaf(loaf: &Loaf) -> Result<DatabaseConnection, Error> {
        loaf.get::<SeaOrmSlice>(NAME)
            .ok_or_else(|| Error::missing(NAME))?
            .db()
    }
}

impl Slice for SeaOrmSlice {
    fn name(&self) -> &str {
        NAME
    }

    fn allow(&self) -> Vec<&'static str> {
        vec![DB_SCHEMA.name(), DB_READY.name()]
    }

    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(events::INITIALIZE, |s, loaf: Loaf, (), _| async move {
            let db = Database::connect(s.opts.clone())
                .await
                .map_err(Error::handler)?;
            let builder = loaf.execute(DB_SCHEMA, db.get_schema_builder(), ()).await?;
            match s.schema {
                SchemaMode::Apply => builder.apply(&db).await.map_err(Error::handler)?,
                #[cfg(feature = "schema-sync")]
                SchemaMode::Sync => builder.sync(&db).await.map_err(Error::handler)?,
                SchemaMode::None => {}
            }
            *s.db.lock().unwrap_or_else(|e| e.into_inner()) = Some(db);
            loaf.set_options(
                DB_READY,
                ChainOptions {
                    ignore_return: true,
                },
            );
            loaf.execute(DB_READY, (), ()).await
        });
        r.on(events::SHUTDOWN, |s, _loaf, (), _| async move {
            let db = s.db.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(db) = db {
                db.close().await.map_err(Error::handler)?;
            }
            Ok(())
        });
    }
}
