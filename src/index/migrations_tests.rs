use crate::index::{Document, Index, IndexConfig, MailError, now, unavailable};
use rusqlite::Connection;

const LEGACY_SCHEMA: &str = include_str!("../../tests/fixtures/index_v1.sql");
const OWNER: &str = "synthetic-migration-owner";
const KEY: [u8; 32] = [41; 32];

fn configuration(root: &std::path::Path) -> IndexConfig {
    IndexConfig {
        enabled: true,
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

fn legacy_database(config: &IndexConfig) {
    legacy_database_with_schema(config, LEGACY_SCHEMA);
}

fn legacy_database_with_schema(config: &IndexConfig, schema: &str) {
    std::fs::write(&config.key_file, KEY).unwrap();
    let db = connection(config);
    db.execute_batch(schema).unwrap();
    db.execute("INSERT INTO metadata VALUES(?,1)", [OWNER])
        .unwrap();
    db.execute("INSERT INTO folders VALUES('INBOX',7,300,5,1234,900)", [])
        .unwrap();
    db.execute(
        "INSERT INTO documents(folder,generation,uid,subject,sender,recipients,body,truncated,failed)
         VALUES('INBOX',7,900,'Legacy synthetic','sender@example.invalid','reader@example.invalid',
                'EncryptedMigrationMarker café insurance',0,0),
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
        "INSERT INTO sessions(id,folder,generation,filter,expires,uids)
         VALUES(77,'INBOX',7,'old-search',?,'[900]')",
        [now() + 3600],
    )
    .unwrap();
    let version: u32 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 0);
}

fn assert_encrypted(config: &IndexConfig) {
    let bytes = std::fs::read(&config.database_file).unwrap();
    assert!(!bytes.starts_with(b"SQLite format 3"));
    assert!(
        !bytes
            .windows(b"EncryptedMigrationMarker".len())
            .any(|part| part == b"EncryptedMigrationMarker")
    );
}

#[tokio::test]
async fn encrypted_legacy_upgrade_preserves_content_checkpoints_and_search() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    legacy_database(&config);
    assert_encrypted(&config);

    for _ in 0..2 {
        let index = Index::open(config.clone(), OWNER.into()).await.unwrap();
        let id = index
            .snapshot("INBOX".into(), 7, "query".into(), "CAFE insurance".into())
            .await
            .unwrap();
        let page = index
            .page(id, "INBOX".into(), 7, "query".into(), 0, 20)
            .await
            .unwrap();
        assert_eq!(
            page.items.iter().map(|item| item.uid).collect::<Vec<_>>(),
            vec![900]
        );
        assert!(page.items[0].snippet.contains("EncryptedMigrationMarker"));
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
                .page(77, "INBOX".into(), 7, "old-search".into(), 0, 20)
                .await,
            Err(MailError::CursorExpired)
        ));
        let version: u32 = index
            .run(|db, _| {
                db.pragma_query_value(None, "user_version", |row| row.get(0))
                    .map_err(unavailable)
            })
            .await
            .unwrap();
        assert!(version > 0);
        let binding: String = index
            .run(|db, _| {
                db.query_row("SELECT owner FROM account_binding", [], |row| row.get(0))
                    .map_err(unavailable)
            })
            .await
            .unwrap();
        assert_eq!(binding, OWNER);
        drop(index);
        assert_encrypted(&config);
        assert_eq!(std::fs::read(&config.key_file).unwrap(), KEY);
    }

    let index = Index::open(config.clone(), OWNER.into()).await.unwrap();
    index
        .put(
            "INBOX".into(),
            7,
            Document {
                uid: 901,
                subject: "After migration".into(),
                sender: String::new(),
                recipients: String::new(),
                body: "Fresh café insurance".into(),
                truncated: false,
            },
        )
        .await
        .unwrap();
    let id = index
        .snapshot("INBOX".into(), 7, "query".into(), "CAFE insurance".into())
        .await
        .unwrap();
    let page = index
        .page(id, "INBOX".into(), 7, "query".into(), 0, 20)
        .await
        .unwrap();
    assert_eq!(
        page.items.iter().map(|item| item.uid).collect::<Vec<_>>(),
        vec![901, 900]
    );
}

#[tokio::test]
async fn rejected_legacy_databases_keep_their_contents_and_unset_migration_version() {
    for modification in [
        "DROP TRIGGER documents_au",
        "DROP TRIGGER documents_au;
         CREATE TRIGGER documents_au AFTER UPDATE ON documents BEGIN SELECT 1; END;",
        "ALTER TABLE documents DROP COLUMN failed_at",
        "UPDATE metadata SET version=99",
        "INSERT INTO metadata VALUES('duplicate-owner',1)",
        "CREATE TABLE sqliteExtra(value)",
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = configuration(root.path());
        legacy_database(&config);
        connection(&config).execute_batch(modification).unwrap();
        let before = std::fs::read(&config.database_file).unwrap();
        assert!(
            Index::open(config.clone(), OWNER.into()).await.is_err(),
            "accepted legacy mutation: {modification}"
        );
        assert_eq!(std::fs::read(&config.database_file).unwrap(), before);
        let db = connection(&config);
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            db.query_row("SELECT body FROM documents WHERE uid=900", [], |row| row
                .get::<_, String>(
                0
            ))
            .unwrap(),
            "EncryptedMigrationMarker café insurance"
        );
    }
}

#[tokio::test]
async fn account_rejection_precedes_legacy_adoption() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    legacy_database(&config);
    let before = std::fs::read(&config.database_file).unwrap();
    assert!(
        Index::open(config.clone(), "different-owner".into())
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&config.database_file).unwrap(), before);
    let db = connection(&config);
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn token_boundaries_preserve_legacy_constraints_during_validation() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    // This is valid SQLite SQL, but TEXTNOTNULL is a type name and does not
    // constrain owner to be non-null. Removing whitespace would hide that drift.
    let schema = LEGACY_SCHEMA.replace("owner TEXT NOT NULL", "owner TEXTNOTNULL");
    legacy_database_with_schema(&config, &schema);
    let before = std::fs::read(&config.database_file).unwrap();
    assert!(Index::open(config.clone(), OWNER.into()).await.is_err());
    assert_eq!(std::fs::read(&config.database_file).unwrap(), before);
    let db = connection(&config);
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn explicitly_versioned_baseline_upgrades_without_replaying_initialization() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    legacy_database(&config);
    connection(&config)
        .pragma_update(None, "user_version", 1)
        .unwrap();
    let index = Index::open(config.clone(), OWNER.into()).await.unwrap();
    let id = index
        .snapshot("INBOX".into(), 7, "query".into(), "cafe".into())
        .await
        .unwrap();
    let page = index
        .page(id, "INBOX".into(), 7, "query".into(), 0, 20)
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].uid, 900);
    let binding: (u32, String) = index
        .run(|db, _| {
            db.query_row("SELECT singleton,owner FROM account_binding", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(unavailable)
        })
        .await
        .unwrap();
    assert_eq!(binding, (1, OWNER.to_owned()));
    let version: u32 = index
        .run(|db, _| {
            db.pragma_query_value(None, "user_version", |row| row.get(0))
                .map_err(unavailable)
        })
        .await
        .unwrap();
    assert!(version >= 2);
    drop(index);
    assert_encrypted(&config);
}

#[tokio::test]
async fn newer_database_version_is_rejected_without_downgrade_or_session_changes() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    drop(Index::open(config.clone(), OWNER.into()).await.unwrap());
    // The production-generated key is used for this connection.
    let key = std::fs::read(&config.key_file).unwrap();
    let db = Connection::open(&config.database_file).unwrap();
    let key_hex = key.iter().map(|b| format!("{b:02x}")).collect::<String>();
    db.pragma_update(None, "key", format!("x'{key_hex}'"))
        .unwrap();
    db.pragma_update(None, "user_version", i32::MAX).unwrap();
    db.execute(
        "INSERT INTO sessions VALUES(77,'INBOX',7,'future-session',?,'[900]')",
        [now() + 3600],
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(&config.database_file).unwrap();
    assert!(Index::open(config.clone(), OWNER.into()).await.is_err());
    assert_eq!(std::fs::read(&config.database_file).unwrap(), before);
}

#[test]
fn failed_encrypted_upgrade_rolls_back_schema_content_binding_and_version() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    legacy_database(&config);
    let mut db = connection(&config);
    let mut migrations = super::migration_steps(OWNER, false);
    migrations.push(rusqlite_migration::M::up(
        "ALTER TABLE folders ADD COLUMN rollback_probe INTEGER;
         UPDATE documents SET body='MigrationShouldRollBack';
         INSERT INTO missing_migration_fixture VALUES(1);",
    ));
    assert!(super::apply(&mut db, OWNER, true, migrations).is_err());
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT owner,version FROM metadata", [], |row| Ok((
            row.get::<_, String>(0)?,
            row.get::<_, u32>(1)?
        )))
        .unwrap(),
        (OWNER.to_owned(), 1)
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='account_binding'",
            [],
            |row| row.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pragma_table_info('folders') WHERE name='rollback_probe'",
            [],
            |row| row.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT body FROM documents WHERE uid=900", [], |row| row
            .get::<_, String>(
            0
        ))
        .unwrap(),
        "EncryptedMigrationMarker café insurance"
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM sessions WHERE id=77", [], |row| row
            .get::<_, u32>(
            0
        ))
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM documents_fts WHERE documents_fts MATCH 'café'",
            [],
            |row| row.get::<_, u32>(0)
        )
        .unwrap(),
        1
    );
    drop(db);
    assert_encrypted(&config);
}

#[tokio::test]
async fn failed_fresh_initialization_leaves_no_partial_account_or_schema_and_can_retry() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    std::fs::write(&config.key_file, KEY).unwrap();
    let mut db = connection(&config);
    let mut migrations = super::migration_steps(OWNER, true);
    migrations.push(rusqlite_migration::M::up(
        "INSERT INTO missing_migration_fixture VALUES(1);",
    ));
    assert!(super::apply(&mut db, OWNER, false, migrations).is_err());
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'",
            [],
            |row| row.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    drop(db);
    let index = Index::open(config, OWNER.into()).await.unwrap();
    let binding: String = index
        .run(|db, _| {
            db.query_row("SELECT owner FROM account_binding", [], |row| row.get(0))
                .map_err(unavailable)
        })
        .await
        .unwrap();
    assert_eq!(binding, OWNER);
}
