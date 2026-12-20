//! Transactional schema initialization and migrations for state.db.
use super::{Error, INIT_ERROR};
use rusqlite::{Connection, Transaction};
use rusqlite_migration::{M, Migrations};

const SCHEMA: &str = include_str!("migrations/001_state.sql");

fn definitions(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare(
        "SELECT sql FROM sqlite_schema
         WHERE name NOT GLOB 'sqlite_*' AND sql IS NOT NULL ORDER BY name",
    )?
    .query_map([], |row| row.get(0))?
    .collect()
}

fn validate(db: &Connection, owner: &str) -> rusqlite::Result<()> {
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(SCHEMA)?;
    if definitions(db)? != definitions(&expected)?
        || !db.query_row(
            "SELECT count(*)=1 AND coalesce(min(owner=? AND singleton=1),0) FROM account_binding",
            [owner],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

pub(super) fn apply(db: &mut Connection, owner: &str, initializing: bool) -> Result<(), Error> {
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    match version {
        0 if initializing && definitions(db)?.is_empty() => {}
        1 => validate(db, owner)?,
        _ => return Err(INIT_ERROR.into()),
    }
    let binding = owner.to_owned();
    let migrations = Migrations::new(vec![
        M::up_with_hook(SCHEMA, move |tx: &Transaction| {
            tx.execute("INSERT INTO account_binding VALUES(1,?)", [&binding])?;
            validate(tx, &binding)?;
            Ok(())
        })
        .foreign_key_check(),
    ]);
    migrations.to_latest(db)?;
    Ok(())
}
