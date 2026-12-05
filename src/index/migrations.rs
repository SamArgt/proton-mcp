//! Append-only embedded migrations for the already-unlocked SQLCipher connection.
use rusqlite::Connection;
use rusqlite_migration::{M, Migrations};

const SQL: &[&str] = &[
    include_str!("migrations/001_initial.sql"),
    include_str!("migrations/002_account_binding.sql"),
];
const SCHEMA_ERROR: &str = "search index schema or account binding is invalid; restore matching state or rebuild the index";

fn migration_steps(owner: &str, fresh: bool) -> Vec<M<'static>> {
    let owner = owner.to_owned();
    let mut steps = vec![M::up_with_hook(SQL[0], move |transaction| {
        if fresh {
            // Bind a new database in the same transaction as its schema and version.
            transaction.execute("INSERT INTO metadata(owner,version) VALUES(?,1)", [&owner])?;
        }
        Ok(())
    })];
    steps.extend(SQL[1..].iter().map(|sql| M::up(sql)));
    steps
}

pub(super) fn initialize(db: &mut Connection, owner: &str, existing: bool) -> Result<(), String> {
    let fresh = validate(db, owner, existing)?;
    execute(db, migration_steps(owner, fresh))
}

#[cfg(test)]
fn apply(
    db: &mut Connection,
    owner: &str,
    existing: bool,
    steps: Vec<M<'static>>,
) -> Result<(), String> {
    validate(db, owner, existing)?;
    execute(db, steps)
}

fn execute(db: &mut Connection, steps: Vec<M<'static>>) -> Result<(), String> {
    // A validated legacy database has user_version=0. Replaying the idempotent
    // baseline adopts it without changing content; all pending steps, binding
    // changes and user_version then commit together, or all roll back.
    Migrations::new(steps)
        .to_latest(db)
        // Library errors contain SQL; only a fixed diagnostic may leave this module.
        .map_err(|_| {
            "search index migration failed; pending migrations were rolled back".to_owned()
        })
}

/// Read-only preflight, also used before changing any persistent SQLite PRAGMA.
pub(super) fn validate(db: &Connection, owner: &str, existing: bool) -> Result<bool, String> {
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| SCHEMA_ERROR)?;
    if version > SQL.len() as i64 {
        return Err(
            "search index schema is newer than this binary; use a compatible release".into(),
        );
    }
    if version < 0 {
        return Err(SCHEMA_ERROR.into());
    }
    let actual = schema_objects(db).map_err(|_| SCHEMA_ERROR)?;
    // A rolled-back first migration may leave an encrypted but empty file.
    // There is no account or content to adopt; retry initialization atomically.
    if version == 0 && actual.is_empty() {
        return Ok(true);
    }
    if !existing {
        return Err(SCHEMA_ERROR.into());
    }

    // Reconstruct the claimed schema without mail or credentials. Comparing all
    // user definitions also catches missing constraints, altered FTS options and
    // broken triggers; column-name checks alone would accept those corruptions.
    let expected = Connection::open_in_memory().map_err(|_| SCHEMA_ERROR)?;
    for sql in SQL.iter().take(version.max(1) as usize) {
        expected.execute_batch(sql).map_err(|_| SCHEMA_ERROR)?;
    }
    if actual != schema_objects(&expected).map_err(|_| SCHEMA_ERROR)? {
        return Err(SCHEMA_ERROR.into());
    }
    let binding = if version <= 1 {
        "SELECT count(*)=1 AND coalesce(min(owner=? AND version=1),0) FROM metadata"
    } else {
        "SELECT count(*)=1 AND coalesce(min(owner=? AND singleton=1),0) FROM account_binding"
    };
    let valid: bool = db
        .query_row(binding, [owner], |row| row.get(0))
        .map_err(|_| SCHEMA_ERROR)?;
    if !valid {
        return Err(SCHEMA_ERROR.into());
    }
    Ok(false)
}

fn schema_objects(db: &Connection) -> rusqlite::Result<Vec<(String, String, String)>> {
    let mut statement = db.prepare(
        "SELECT type,name,sql FROM sqlite_schema
         WHERE sql IS NOT NULL AND name NOT GLOB 'sqlite_*'
           AND name NOT IN (
               SELECT name FROM pragma_table_list WHERE schema='main' AND type='shadow'
           )
         ORDER BY type,name",
    )?;
    statement
        .query_map([], |row| {
            let sql: String = row.get(2)?;
            Ok((row.get(0)?, row.get(1)?, normalize_sql(&sql)))
        })?
        .collect()
}

/// Ignore formatting outside literals/quoted identifiers, preserving FTS options.
fn normalize_sql(sql: &str) -> String {
    let mut tokens = Vec::new();
    let mut chars = sql.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_ascii_whitespace() {
            continue;
        }
        let mut token = String::new();
        if matches!(ch, '\'' | '"' | '`' | '[') {
            token.push(ch);
            let end = if ch == '[' { ']' } else { ch };
            while let Some(ch) = chars.next() {
                token.push(ch);
                if ch == end {
                    if chars.peek() == Some(&end) {
                        token.push(chars.next().expect("peeked quoted character"));
                    } else {
                        break;
                    }
                }
            }
        } else {
            token.push(ch.to_ascii_lowercase());
            let is_word = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '$');
            if is_word(ch) {
                while chars.peek().is_some_and(|ch| is_word(*ch)) {
                    token.push(
                        chars
                            .next()
                            .expect("peeked word character")
                            .to_ascii_lowercase(),
                    );
                }
            }
        }
        tokens.push(token);
    }
    tokens.join(" ")
}

#[cfg(test)]
#[path = "migrations_tests.rs"]
mod tests;
