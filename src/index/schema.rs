//! Initialize and validate the current encrypted search-cache schema.
use rusqlite::Connection;

const VERSION: i64 = 6;
// Version 1 predates attachment hints. Bump only when historical mail needs re-extraction.
pub(super) const CONTENT_VERSION: i64 = 2;
const CONTENT: &str = "CREATE TABLE index_content (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    version INTEGER NOT NULL CHECK(version>0)
) STRICT";
const COVERAGE: &str = include_str!("coverage.sql");
const ADD_ATTACHMENTS: &str = "ALTER TABLE documents ADD COLUMN has_attachments INTEGER";
const SQL: &str = include_str!("schema.sql");
const SCHEMA_ERROR: &str = "search index schema or account binding is invalid; restore matching state or rebuild the index";

pub(super) fn initialize(db: &mut Connection, owner: &str, existing: bool) -> Result<(), String> {
    let version = validate(db, owner, existing)?;
    if version == VERSION {
        return Ok(());
    }
    let mut create = || -> rusqlite::Result<()> {
        let transaction = db.transaction()?;
        if version == 0 {
            transaction.execute_batch(SQL)?;
            transaction.execute(
                "INSERT INTO account_binding(singleton,owner) VALUES(1,?)",
                [owner],
            )?;
        }
        if version < 4 {
            transaction.execute_batch(ADD_ATTACHMENTS)?;
        }
        if version < 5 {
            transaction.execute_batch(COVERAGE)?;
        }
        transaction.execute_batch(CONTENT)?;
        transaction.execute("INSERT INTO index_content VALUES (1,?)", [CONTENT_VERSION])?;
        transaction.pragma_update(None, "user_version", VERSION)?;
        transaction.commit()
    };
    create().map_err(|error| {
        if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
            "search index storage full during initialization; increase index.max_database_bytes or free disk space and restart MCP; schema and account binding were rolled back".to_owned()
        } else {
            "search index initialization failed; schema and account binding were rolled back".to_owned()
        }
    })
}

/// Read-only preflight, also used before changing any persistent SQLite PRAGMA.
pub(super) fn validate(db: &Connection, owner: &str, existing: bool) -> Result<i64, String> {
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| SCHEMA_ERROR)?;
    let actual = schema_objects(db).map_err(|_| SCHEMA_ERROR)?;
    // An empty file left by interrupted initialization can safely retry.
    if version == 0 && actual.is_empty() {
        return Ok(0);
    }
    if !existing || !matches!(version, 3..=VERSION) {
        return Err(SCHEMA_ERROR.into());
    }

    // Compare definitions, including constraints, FTS options and triggers.
    let expected = Connection::open_in_memory().map_err(|_| SCHEMA_ERROR)?;
    expected.execute_batch(SQL).map_err(|_| SCHEMA_ERROR)?;
    if version >= 4 {
        expected
            .execute_batch(ADD_ATTACHMENTS)
            .map_err(|_| SCHEMA_ERROR)?;
    }
    if version >= 5 {
        expected.execute_batch(COVERAGE).map_err(|_| SCHEMA_ERROR)?;
    }
    if version >= 6 {
        expected.execute_batch(CONTENT).map_err(|_| SCHEMA_ERROR)?;
    }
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
    Ok(version)
}

/// Only called after validating the exact schema and account. A failed
/// compatibility check must never be treated as permission to discard mail data.
pub(super) fn content_version(db: &Connection, schema: i64) -> Result<i64, String> {
    let query = match schema {
        0 => return Ok(CONTENT_VERSION),
        3 => "SELECT EXISTS(SELECT 1 FROM documents WHERE failed=0)",
        4 => "SELECT EXISTS(SELECT 1 FROM documents WHERE failed=0 AND has_attachments IS NULL)",
        5 => {
            "SELECT EXISTS(SELECT 1 FROM documents WHERE failed=0 AND header_only=0 AND has_attachments IS NULL)"
        }
        _ => {
            let version: i64 = db
                .query_row(
                    "SELECT min(version) FROM index_content HAVING count(*)=1 AND min(singleton)=1",
                    [],
                    |row| row.get(0),
                )
                .map_err(|_| SCHEMA_ERROR)?;
            return (1..=CONTENT_VERSION)
                .contains(&version)
                .then_some(version)
                .ok_or_else(|| SCHEMA_ERROR.into());
        }
    };
    // Compatible legacy data is always v2, even after future content bumps.
    db.query_row(query, [], |row| {
        Ok(if row.get::<_, bool>(0)? { 1 } else { 2 })
    })
    .map_err(|_| "cannot check legacy search content compatibility".into())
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
