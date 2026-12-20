//! Append-only migrations. Version one is exactly the original event schema.
use super::{Error, INIT_ERROR};
use rusqlite::{Connection, Transaction};
use rusqlite_migration::{M, Migrations};
use std::path::Path;

mod import;

const EVENTS: &str = include_str!("migrations/001_events.sql");
const RECEIPTS: &str = include_str!("migrations/002_send_receipts.sql");

pub(super) fn version(db: &Connection) -> rusqlite::Result<i64> {
    db.pragma_query_value(None, "user_version", |r| r.get(0))
}

fn definitions(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare("SELECT sql FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*' AND sql IS NOT NULL ORDER BY name")?
        .query_map([], |row| row.get(0))?.collect()
}

fn validate(db: &Connection, owner: &str, version: i64) -> rusqlite::Result<()> {
    let expected = Connection::open_in_memory()?;
    let scripts = [EVENTS, RECEIPTS];
    for sql in scripts
        .get(..version as usize)
        .ok_or(rusqlite::Error::InvalidQuery)?
    {
        expected.execute_batch(sql)?;
    }
    if definitions(db)? != definitions(&expected)? ||
        (version != 0 && !db.query_row(
            "SELECT count(*)=1 AND coalesce(min(owner=? AND singleton=1),0) FROM account_binding",
            [owner], |r| r.get::<_,bool>(0),
        )?) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

pub(super) fn apply(
    db: &mut Connection,
    owner: &str,
    receipts: &Path,
    fresh: bool,
) -> Result<(), Error> {
    let current = version(db)?;
    // A published empty/truncated database is never a new installation.
    if current == 0 && !fresh {
        return Err(INIT_ERROR.into());
    }
    validate(db, owner, current)?;
    let binding = owner.to_owned();
    let account = owner.to_owned();
    let file = receipts.to_owned();
    let migrations = Migrations::new(vec![
        M::up_with_hook(EVENTS, move |tx: &Transaction| {
            tx.execute("INSERT INTO account_binding VALUES(1,?)", [&binding])?;
            Ok(())
        }),
        M::up_with_hook(RECEIPTS, move |tx: &Transaction| {
            import::receipts(tx, &file, &account)?;
            validate(tx, &account, 2)?;
            Ok(())
        })
        .foreign_key_check(),
    ]);
    migrations.to_latest(db)?;
    Ok(())
}
