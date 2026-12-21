use crate::index::{Index, IndexConfig, MailError, now, unavailable};
use rusqlite::{Connection, limits::Limit};

const OWNER: &str = "synthetic-schema-owner";
const KEY: [u8; 32] = [41; 32];

fn configuration(root: &std::path::Path) -> IndexConfig {
    IndexConfig {
        database_file: root.join("encrypted.db"),
        key_file: root.join("key"),
        status_file: root.join("status.json"),
        ..IndexConfig::default()
    }
}

fn connection(config: &IndexConfig) -> Connection {
    let db = Connection::open(&config.database_file).unwrap();
    let key_hex = KEY.iter().map(|b| format!("{b:02x}")).collect::<String>();
    db.pragma_update(None, "key", format!("x'{key_hex}'"))
        .unwrap();
    db
}

async fn populated_database(config: &IndexConfig) {
    std::fs::write(&config.key_file, KEY).unwrap();
    drop(Index::open(config.clone(), OWNER.into()).await.unwrap());
    let db = connection(config);
    db.execute("INSERT INTO folders(name,generation,next_uid,expected,last_synced,upper_uid) VALUES('INBOX',7,300,5,1234,900)", [])
        .unwrap();
    db.execute(
        "INSERT INTO documents(folder,generation,uid,subject,sender,recipients,body,truncated,failed)
         VALUES('INBOX',7,900,'Synthetic','sender@example.invalid','reader@example.invalid',
                'EncryptedSchemaMarker café insurance',0,0),
               ('INBOX',7,800,'Other synthetic','','','Partial message',1,0)",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO documents(folder,generation,uid,subject,sender,recipients,body,truncated,failed,failed_at)
         VALUES('INBOX',7,700,'','','','',0,1,?)",
        [now()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO sessions(id,folder,generation,filter,expires,candidates)
         VALUES(77,'INBOX',7,'prior-search',?,'[900]')",
        [now() + 3600],
    )
    .unwrap();
}

#[tokio::test]
async fn encrypted_reopens_preserve_content_checkpoints_and_search() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    populated_database(&config).await;
    for _ in 0..2 {
        let index = Index::open(config.clone(), OWNER.into()).await.unwrap();
        let search = crate::index::Search::test("INBOX", 7, "query", "CAFE insurance");
        let id = index.snapshot(&search).await.unwrap();
        let page = index.page(&search, id, None, 20).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].uid, 900);
        assert!(
            index
                .snippets(&search, vec![page.items[0].uid])
                .await
                .unwrap()[0]
                .as_deref()
                .unwrap()
                .contains("EncryptedSchemaMarker")
        );
        assert_eq!(
            (
                page.coverage.indexed,
                page.coverage.pending,
                page.coverage.truncated,
                page.coverage.failed
            ),
            (2, 2, 1, 1)
        );
        assert_eq!(page.coverage.last_synced_at, Some(1234));
        assert_eq!(index.fresh_boundary("INBOX".into(), 7).await.unwrap(), 900);
        let next: u32 = index
            .run(|db, _| {
                db.query_row(
                    "SELECT next_uid FROM folders WHERE name='INBOX'",
                    [],
                    |row| row.get(0),
                )
                .map_err(unavailable)
            })
            .await
            .unwrap();
        assert_eq!(next, 300);
        assert!(matches!(
            index
                .page(
                    &crate::index::Search::test("INBOX", 7, "prior-search", "test"),
                    77,
                    None,
                    20
                )
                .await,
            Err(MailError::CursorExpired)
        ));
        drop(index);
        let bytes = std::fs::read(&config.database_file).unwrap();
        assert!(!bytes.starts_with(b"SQLite format 3"));
        assert!(
            !bytes
                .windows(b"EncryptedSchemaMarker".len())
                .any(|part| part == b"EncryptedSchemaMarker")
        );
        assert_eq!(std::fs::read(&config.key_file).unwrap(), KEY);
    }
}

#[tokio::test]
async fn altered_schema_or_account_is_rejected_without_writing() {
    for modification in [
        "DROP TRIGGER documents_au",
        "DROP TRIGGER documents_au;
         CREATE TRIGGER documents_au AFTER UPDATE ON documents BEGIN SELECT 1; END;",
        "ALTER TABLE documents DROP COLUMN failed_at",
        "DELETE FROM account_binding",
        "DELETE FROM index_content",
        "PRAGMA ignore_check_constraints=ON; INSERT INTO index_content VALUES (2,1)",
        "UPDATE index_content SET version=999",
        "UPDATE index_content SET version=1; UPDATE account_binding SET owner='other'",
        "UPDATE account_binding SET owner='different-owner'",
        "CREATE TABLE sqliteExtra(value)",
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = configuration(root.path());
        populated_database(&config).await;
        connection(&config).execute_batch(modification).unwrap();
        let before = std::fs::read(&config.database_file).unwrap();
        assert!(
            Index::open(config.clone(), OWNER.into()).await.is_err(),
            "accepted mutation: {modification}"
        );
        assert_eq!(std::fs::read(&config.database_file).unwrap(), before);
    }
}

#[tokio::test]
async fn unsupported_versions_are_rejected_without_changing_content_or_sessions() {
    for version in [0, 1, 2, 3, 4, 5, 7, i32::MAX] {
        let root = tempfile::tempdir().unwrap();
        let config = configuration(root.path());
        populated_database(&config).await;
        connection(&config)
            .pragma_update(None, "user_version", version)
            .unwrap();
        let before = std::fs::read(&config.database_file).unwrap();
        assert!(Index::open(config.clone(), OWNER.into()).await.is_err());
        assert_eq!(std::fs::read(&config.database_file).unwrap(), before);
    }
}

#[tokio::test]
async fn generation_rebuild_recovers_an_incompatible_schema() {
    let root = tempfile::tempdir().unwrap();
    let mut config = configuration(root.path());
    populated_database(&config).await;
    connection(&config)
        .pragma_update(None, "user_version", i32::MAX)
        .unwrap();
    assert!(Index::open(config.clone(), OWNER.into()).await.is_err());
    config.rebuild_generation = 1;
    let index = Index::open(config.clone(), OWNER.into()).await.unwrap();
    index
        .prepare_folder("INBOX".into(), 7, 900, 5)
        .await
        .unwrap();
    assert!(
        index
            .known("INBOX".into(), 7, 1, 900)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(std::fs::read(&config.key_file).unwrap(), KEY);
}

#[tokio::test]
async fn schema_validation_preserves_token_boundaries_in_constraints() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    std::fs::write(&config.key_file, KEY).unwrap();
    let db = connection(&config);
    // TEXTNOTNULL is a type name, not a NOT NULL constraint.
    db.execute_batch(&super::SQL.replace("owner TEXT NOT NULL", "owner TEXTNOTNULL"))
        .unwrap();
    db.execute("INSERT INTO account_binding VALUES(1,?)", [OWNER])
        .unwrap();
    db.execute_batch(super::ADD_ATTACHMENTS).unwrap();
    db.execute_batch(super::COVERAGE).unwrap();
    db.execute_batch(super::CONTENT).unwrap();
    db.execute("INSERT INTO index_content VALUES(1,2)", [])
        .unwrap();
    db.pragma_update(None, "user_version", super::VERSION)
        .unwrap();
    drop(db);
    let before = std::fs::read(&config.database_file).unwrap();
    assert!(Index::open(config.clone(), OWNER.into()).await.is_err());
    assert_eq!(std::fs::read(&config.database_file).unwrap(), before);
}

#[tokio::test]
async fn failed_account_binding_rolls_back_schema_and_version_and_can_retry() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    std::fs::write(&config.key_file, KEY).unwrap();
    let mut db = connection(&config);
    let limit = db.set_limit(Limit::SQLITE_LIMIT_LENGTH, 1024).unwrap();
    assert!(super::initialize(&mut db, &"x".repeat(2048), false).is_err());
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(super::schema_objects(&db).unwrap().is_empty());
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, limit).unwrap();
    drop(db);
    let index = Index::open(config.clone(), OWNER.into()).await.unwrap();
    drop(index);
    let db = connection(&config);
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        super::VERSION
    );
    assert_eq!(
        db.query_row("SELECT owner FROM account_binding", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        OWNER
    );
}

#[tokio::test]
async fn upgrade_rebuilds_only_stale_content_and_resumes_after_restart() {
    for (version, stale) in [
        (3, true),
        (4, true),
        (4, false),
        (5, true),
        (5, false),
        (6, true),
        (6, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = configuration(root.path());
        populated_database(&config).await;
        {
            let db = connection(&config);
            if version < 6 {
                db.execute_batch("DROP TABLE index_content").unwrap();
            } else if stale {
                db.execute_batch("UPDATE index_content SET version=1")
                    .unwrap();
            }
            if version < 5 {
                db.execute_batch("DROP TRIGGER header_only_ai; DROP TRIGGER header_only_ad; DROP TRIGGER header_only_au;
                ALTER TABLE documents DROP COLUMN header_only;
                ALTER TABLE documents DROP COLUMN retry_stage;
                ALTER TABLE documents DROP COLUMN retry_bridge;
                ALTER TABLE folders DROP COLUMN header_only_count;").unwrap();
            }
            if version == 3 {
                db.execute_batch("ALTER TABLE documents DROP COLUMN has_attachments")
                    .unwrap();
            } else if !stale {
                db.execute_batch("UPDATE documents SET has_attachments=0 WHERE failed=0")
                    .unwrap();
                if version >= 5 {
                    db.execute_batch(
                        "UPDATE documents SET header_only=1,has_attachments=NULL WHERE uid=800",
                    )
                    .unwrap();
                }
            }
            db.pragma_update(None, "user_version", version).unwrap();
        }
        let before = std::fs::read(&config.database_file).unwrap();
        assert!(Index::open(config.clone(), "other".into()).await.is_err());
        assert_eq!(std::fs::read(&config.database_file).unwrap(), before);
        drop(Index::open(config.clone(), OWNER.into()).await.unwrap());
        assert_eq!(std::fs::read(&config.key_file).unwrap(), KEY);
        {
            let db = connection(&config);
            let count: i64 = db
                .query_row("SELECT count(*) FROM documents", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, if stale { 0 } else { 3 }, "schema {version}");
            assert_eq!(
                super::content_version(&db, super::VERSION).unwrap(),
                super::CONTENT_VERSION
            );
            if stale {
                // Simulate a committed first batch before the next restart.
                db.execute_batch("INSERT INTO folders(name,generation,next_uid,expected,upper_uid) VALUES('INBOX',7,300,5,900);
                INSERT INTO documents(folder,generation,uid,subject,sender,recipients,body,truncated,failed,has_attachments)
                VALUES('INBOX',7,900,'','','','café insurance',0,0,1)").unwrap();
            }
        }
        let index = Index::open(config.clone(), OWNER.into()).await.unwrap();
        let search = crate::index::Search::test("INBOX", 7, "query", "CAFE insurance");
        let id = index.snapshot(&search).await.unwrap();
        let page = index.page(&search, id, None, 20).await.unwrap();
        assert_eq!(page.items[0].uid, 900);
        assert_eq!(
            index.search_hints(&search, vec![900]).await.unwrap(),
            [(Some(stale), false)]
        );
        assert_eq!(index.fresh_boundary("INBOX".into(), 7).await.unwrap(), 900);
    }
}
