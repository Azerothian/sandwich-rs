//! Plan §4.5 tests for `sw-sea-orm` + `sw-notes`.

use std::sync::{Arc, Mutex};

use sandwich::{events, Error, Event, Jam, Loaf, Registrar, Slice};
use sea_orm::{
    ActiveModelTrait, ConnectOptions, ConnectionTrait, DbErr, EntityTrait, SchemaBuilder, Set,
    TransactionTrait,
};
use sw_notes::{note, NotesSlice, NOTE_CREATED};
use sw_sea_orm::{SeaOrmSlice, DB_SCHEMA};

mod tag {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "tag")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub note_id: i32,
        pub label: String,
        #[sea_orm(belongs_to, from = "note_id", to = "id")]
        pub note: BelongsTo<sw_notes::note::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// Contributes `tag` (which has a foreign key to `note`) to the schema.
struct TagsSlice;
impl Slice for TagsSlice {
    fn name(&self) -> &str {
        "tags"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(DB_SCHEMA, |_s, _l, b: SchemaBuilder, _| async move {
            Ok(b.register(tag::Entity))
        });
    }
}

/// Watches `NOTE_CREATED` and `UNCAUGHT_ERROR`.
#[derive(Default)]
struct Watcher {
    created: Mutex<Vec<String>>,
    errors: Mutex<Vec<String>>,
}
impl Slice for Watcher {
    fn name(&self) -> &str {
        "watcher"
    }
    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(NOTE_CREATED, |s, _l, n: note::Model, _| async move {
            s.created.lock().unwrap().push(n.title.clone());
            Ok(n)
        });
        r.on(
            events::UNCAUGHT_ERROR,
            |s, _l, (), e: Arc<Error>| async move {
                s.errors.lock().unwrap().push(e.to_string());
                Ok(())
            },
        );
    }
}

fn memory() -> ConnectOptions {
    let mut o = ConnectOptions::new("sqlite::memory:");
    o.max_connections(1).sqlx_logging(false);
    o
}

#[tokio::test]
async fn schema_waterfall_creates_table_and_seeds() {
    let watcher = Arc::new(Watcher::default());
    let loaf = Loaf::new(
        Jam::new("t")
            .slice(SeaOrmSlice::new(memory()))
            .slice(NotesSlice)
            .slice_arc(watcher.clone()),
    );
    let report = loaf.start().await.unwrap();
    assert!(report.failures.is_empty(), "{:?}", report.failures);

    let db = SeaOrmSlice::from_loaf(&loaf).unwrap();
    let notes = note::Entity::find().all(&db).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(
        (notes[0].title.as_str(), notes[0].body.as_str()),
        ("hello", "from a slice")
    );
    assert_eq!(*watcher.created.lock().unwrap(), ["hello"]);
    loaf.shutdown().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn contribution_order_does_not_matter() {
    // `tags` comes first in input order, so `tag` is registered before `note`
    let loaf = Loaf::new(
        Jam::new("t")
            .slice(TagsSlice)
            .slice(SeaOrmSlice::new(memory()))
            .slice(NotesSlice),
    );
    loaf.start().await.unwrap();
    assert_eq!(loaf.crumb(DB_SCHEMA).unwrap(), ["tags", "notes"]);

    let db = SeaOrmSlice::from_loaf(&loaf).unwrap();
    tag::ActiveModel {
        note_id: Set(1),
        label: Set("first".into()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    // the foreign key is real: a tag for a missing note is rejected
    db.execute_unprepared("PRAGMA foreign_keys = ON")
        .await
        .unwrap();
    let bad = tag::ActiveModel {
        note_id: Set(99),
        label: Set("orphan".into()),
        ..Default::default()
    }
    .insert(&db)
    .await;
    assert!(bad.is_err());
    loaf.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_sea_orm_fails_notes_without_panicking() {
    let loaf = Loaf::new(Jam::new("t").slice(NotesSlice));
    let report = loaf.start().await.unwrap();
    assert!(report.loaded.is_empty());
    assert_eq!(
        report.failure("notes").unwrap().to_string(),
        "Missing required dependency - sea-orm"
    );
}

#[tokio::test]
async fn shutdown_closes_the_connection() {
    let loaf = Loaf::new(
        Jam::new("t")
            .slice(SeaOrmSlice::new(memory()))
            .slice(NotesSlice),
    );
    loaf.start().await.unwrap();
    let before = SeaOrmSlice::from_loaf(&loaf).unwrap();
    loaf.shutdown().await.unwrap();

    assert!(matches!(
        SeaOrmSlice::from_loaf(&loaf),
        Err(Error::NotReady(_))
    ));
    // a handle taken earlier now talks to a closed pool
    assert!(note::Entity::find().all(&before).await.is_err());
}

#[tokio::test]
async fn connect_failure_fails_initialize() {
    let watcher = Arc::new(Watcher::default());
    let loaf = Loaf::new(
        Jam::new("t")
            .slice(SeaOrmSlice::new(ConnectOptions::new(
                "sqlite:///definitely/not/a/dir/db.sqlite?mode=rw",
            )))
            .slice(NotesSlice)
            .slice_arc(watcher.clone()),
    );
    let e = loaf.start().await.unwrap_err();
    assert!(matches!(&e, Error::Handler { event: "loaf:init", slice, .. } if slice == "sea-orm"));
    assert!(e.source_error().unwrap().downcast_ref::<DbErr>().is_some());
    assert_eq!(*watcher.errors.lock().unwrap(), [e.to_string()]);
    assert!(SeaOrmSlice::from_loaf(&loaf).is_err());
}

/// Plan §4.5 assumption: with `sqlite::memory:` every pooled connection has its
/// own database, which is why the example uses `max_connections(1)`.
#[tokio::test]
async fn sqlite_memory_is_per_connection() {
    let mut o = ConnectOptions::new("sqlite::memory:");
    o.max_connections(2).sqlx_logging(false);
    let db = sea_orm::Database::connect(o).await.unwrap();
    // hold one connection in a transaction, so the next query needs another
    let txn = db.begin().await.unwrap();
    txn.execute_unprepared("CREATE TABLE t (x INTEGER)")
        .await
        .unwrap();
    let other = db.execute_unprepared("SELECT * FROM t").await;
    assert!(
        other.is_err(),
        "a second pooled connection must not see the table"
    );
    txn.commit().await.unwrap();
}

#[tokio::test]
async fn note_created_is_a_typed_waterfall() {
    const ALSO_CREATED: Event<note::Model> = NOTE_CREATED;
    let loaf = Loaf::new(
        Jam::new("t")
            .slice(SeaOrmSlice::new(memory()))
            .slice(NotesSlice),
    );
    loaf.start().await.unwrap();
    let n = note::Model {
        id: 7,
        title: "t".into(),
        body: "b".into(),
    };
    // no observers: the value comes back unchanged
    assert_eq!(loaf.execute(ALSO_CREATED, n.clone(), ()).await.unwrap(), n);
    loaf.shutdown().await.unwrap();
}
