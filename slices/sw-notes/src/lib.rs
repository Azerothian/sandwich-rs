//! A small app slice on top of `sw-sea-orm` (plan §4.5): it contributes the
//! `note` entity to the schema waterfall and seeds one note once the database
//! is ready.

use std::sync::Arc;

use sandwich::{slice, Error, Event, Loaf, ResultExt};
use sea_orm::{ActiveModelTrait, SchemaBuilder, Set};
use sw_sea_orm::{Db, SeaOrmSlice, DB_READY, DB_SCHEMA};

pub mod entity;
pub use entity::note;

/// Fired after a note is inserted. Other slices may observe or enrich it.
pub const NOTE_CREATED: Event<note::Model> = Event::new("notes:created");

pub struct NotesSlice;

#[slice(name = "notes", depends(SeaOrmSlice), allow(NOTE_CREATED))]
impl NotesSlice {
    /// Contribute the `note` entity to the schema waterfall.
    #[on(DB_SCHEMA)]
    async fn schema(self: Arc<Self>, b: SchemaBuilder) -> Result<SchemaBuilder, Error> {
        Ok(b.register(note::Entity))
    }

    /// Seed one note, and let other slices see it through `NOTE_CREATED`.
    /// `db: Db` is filled in by `sw-sea-orm`'s `FromCall` impl.
    #[on(DB_READY)]
    async fn seed(self: Arc<Self>, db: Db, loaf: Loaf) -> Result<(), Error> {
        let n = note::ActiveModel {
            title: Set("hello".into()),
            body: Set("from a slice".into()),
            ..Default::default()
        }
        .insert(&*db)
        .await
        .handler_err()?;
        loaf.execute(NOTE_CREATED, n, ()).await?;
        Ok(())
    }
}
