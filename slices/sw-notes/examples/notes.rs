//! SeaORM example: `sw-sea-orm` owns an in-memory SQLite database, `sw-notes`
//! contributes its entity and seeds a note.
//!
//! ```text
//! cargo run -p sw-notes --example notes
//! ```

use sandwich::{Error, Jam, Loaf};
use sea_orm::{ConnectOptions, EntityTrait};
use sw_notes::{note, NotesSlice};
use sw_sea_orm::SeaOrmSlice;

#[tokio::main]
async fn main() -> Result<(), Error> {
    // `sqlite::memory:` gives each pooled connection its own database, so
    // keep the pool to one connection.
    let mut opts = ConnectOptions::new("sqlite::memory:");
    opts.max_connections(1).sqlx_logging(false);

    let loaf = Loaf::new(
        Jam::new("notes-demo")
            .slice(SeaOrmSlice::new(opts))
            .slice(NotesSlice),
    );
    let report = loaf.start().await?;
    for f in &report.failures {
        eprintln!("slice `{}` failed to load: {}", f.slice, f.error);
    }

    let db = SeaOrmSlice::from_loaf(&loaf)?;
    for n in note::Entity::find()
        .all(&db)
        .await
        .map_err(Error::handler)?
    {
        println!("{} {} — {}", n.id, n.title, n.body);
    }
    loaf.shutdown().await
}
