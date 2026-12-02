//! A small app slice on top of `sw-sea-orm` (plan §4.5): it contributes the
//! `note` entity to the schema waterfall and seeds one note once the database
//! is ready.

use std::sync::Arc;

use sandwich::{Dependency, Error, Event, Registrar, Slice};
use sea_orm::{ActiveModelTrait, SchemaBuilder, Set};
use sw_sea_orm::{SeaOrmSlice, DB_READY, DB_SCHEMA};

pub mod entity;
pub use entity::note;

/// Fired after a note is inserted. Other slices may observe or enrich it.
pub const NOTE_CREATED: Event<note::Model> = Event::new("notes:created");

pub struct NotesSlice;

impl Slice for NotesSlice {
    fn name(&self) -> &str {
        "notes"
    }

    fn dependencies(&self) -> Vec<Dependency> {
        vec![Dependency::name(sw_sea_orm::NAME)]
    }

    fn allow(&self) -> Vec<&'static str> {
        vec![NOTE_CREATED.name()]
    }

    fn register(self: Arc<Self>, r: &mut Registrar<Self>) {
        r.on(DB_SCHEMA, |_s, _loaf, b: SchemaBuilder, _| async move {
            Ok(b.register(note::Entity))
        });
        r.on(DB_READY, |_s, loaf, (), _| async move {
            let db = SeaOrmSlice::from_loaf(&loaf)?;
            let n = note::ActiveModel {
                title: Set("hello".into()),
                body: Set("from a slice".into()),
                ..Default::default()
            }
            .insert(&db)
            .await
            .map_err(Error::handler)?;
            loaf.execute(NOTE_CREATED, n, ()).await?;
            Ok(())
        });
    }
}
