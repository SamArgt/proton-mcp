//! Atomic search-cache migrations and read-only startup checks.
use rusqlite::{Connection, Transaction};
use rusqlite_migration::{Error, M, Migrations, SchemaVersion};

const SQL: &str = include_str!("migrations/001_index.sql");
// Independent of the schema. Bump when historical mail needs re-extraction.
pub(super) const CONTENT_VERSION: i64 = 2;
const SCHEMA_ERROR: &str = "search index schema or account binding is invalid; restore matching state or rebuild the index";

fn migrations(owner: &str) -> Migrations<'static> {
    let owner = owner.to_owned();
    Migrations::new(vec![M::up_with_hook(SQL, move |tx: &Transaction| {
        tx.execute("INSERT INTO account_binding VALUES(1,?)", [&owner])?;
        tx.execute("INSERT INTO index_content VALUES(1,?)", [CONTENT_VERSION])?;
        Ok(())
    })])
}

/// Apply only after preflight and storage limits are in place.
pub(super) fn initialize(db: &mut Connection, owner: &str) -> Result<(), String> {
    migrations(owner).to_latest(db).map_err(|error| {
        if matches!(error, Error::RusqliteError { err, .. } if err.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull)) {
            "search index storage full during initialization; increase index.max_database_bytes or free disk space and restart MCP; schema and account binding were rolled back".to_owned()
        } else {
            "search index initialization failed; schema and account binding were rolled back".to_owned()
        }
    })
}

/// Check the exact schema and account before trusting the content version
/// or changing persistent SQLite settings.
pub(super) fn validate(db: &Connection, owner: &str, existing: bool) -> Result<i64, String> {
    let migrations = migrations(owner);
    let actual = schema_objects(db).map_err(|_| SCHEMA_ERROR)?;
    let version = match migrations.current_version(db).map_err(|_| SCHEMA_ERROR)? {
        SchemaVersion::NoneSet if actual.is_empty() => return Ok(CONTENT_VERSION),
        SchemaVersion::Inside(version) if existing => version,
        _ => return Err(SCHEMA_ERROR.into()),
    };
    let mut expected = Connection::open_in_memory().map_err(|_| SCHEMA_ERROR)?;
    migrations
        .to_version(&mut expected, version.get())
        .map_err(|_| SCHEMA_ERROR)?;
    if actual != schema_objects(&expected).map_err(|_| SCHEMA_ERROR)? {
        return Err(SCHEMA_ERROR.into());
    }
    let valid: bool = db
        .query_row(
            "SELECT count(*)=1 AND coalesce(min(owner=? AND singleton=1),0) FROM account_binding",
            [owner],
            |row| row.get(0),
        )
        .map_err(|_| SCHEMA_ERROR)?;
    if !valid {
        return Err(SCHEMA_ERROR.into());
    }
    let content: i64 = db
        .query_row(
            "SELECT min(version) FROM index_content HAVING count(*)=1 AND min(singleton)=1",
            [],
            |row| row.get(0),
        )
        .map_err(|_| SCHEMA_ERROR)?;
    (1..=CONTENT_VERSION)
        .contains(&content)
        .then_some(content)
        .ok_or_else(|| SCHEMA_ERROR.into())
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
#[path = "schema_tests.rs"]
mod tests;
