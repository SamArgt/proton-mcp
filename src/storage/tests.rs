use super::*;
use std::os::unix::fs::PermissionsExt;

const OWNER: &str = "synthetic-owner";
const TOKEN: &str = "synthetic-send-key";
const V1: &str = include_str!("migrations/001_events.sql");

struct Files {
    _root: tempfile::TempDir,
    dir: PathBuf,
    key: PathBuf,
}

impl Files {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        Self {
            dir: root.path().join("sends"),
            key: root.path().join("keys/state-key"),
            _root: root,
        }
    }

    fn open(&self) -> Result<Database, Error> {
        open_db(&self.dir, &self.key, OWNER)
    }

    fn legacy_events(&self) -> PathBuf {
        let old = self.dir.join("events");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&old)
            .unwrap();
        let db_path = old.join("events.db");
        let key = self.key.with_file_name("events-key");
        crate::guided::ensure_key(&key).unwrap();
        File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&db_path)
            .unwrap();
        let db = connect(&db_path, &key).unwrap();
        db.execute_batch(V1).unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        db.execute("INSERT INTO account_binding VALUES(1,?)", [OWNER])
            .unwrap();
        db.execute_batch(
            "INSERT INTO subscriptions VALUES(7,'sub','https://example.test',x'42',NULL,NULL,'{}',1,9000000000000,'grant');
             INSERT INTO checkpoints VALUES(7,'INBOX',42,91);
             INSERT INTO outbox VALUES('queued',7,42,90,x'01',3,123);"
        ).unwrap();
        db_path
    }

    fn receipts(&self, owner: &str) -> PathBuf {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .unwrap();
        let file = self.dir.join("receipts.json");
        let mut output = File::options()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&file)
            .unwrap();
        let mut entries = serde_json::Map::new();
        for outcome in ["accepted", "pending", "unknown", "rejected"] {
            entries.insert(
                format!("{TOKEN}-{outcome}"),
                serde_json::json!({"digest":"a".repeat(64),"outcome":outcome}),
            );
        }
        serde_json::to_writer(
            &mut output,
            &serde_json::json!({"owner":owner,"entries":entries}),
        )
        .unwrap();
        file
    }
}

#[test]
fn encrypted_upgrade_preserves_both_stores_and_never_reimports() {
    let files = Files::new();
    let old = files.legacy_events();
    let original = fs::read(&old).unwrap();
    let receipts = files.receipts(OWNER);
    {
        let db = files.open().unwrap();
        assert_eq!(migrations::version(&db.connection).unwrap(), 2);
        assert!(files.open().is_err());
        let attempts: i64 = db.connection.query_row(
            "SELECT attempts FROM subscriptions s JOIN checkpoints c ON c.subscription=s.seq
             JOIN outbox o ON o.subscription=s.seq WHERE s.id='sub' AND c.next_uid=91 AND o.id='queued' AND o.due=123",
            [], |r| r.get(0)).unwrap();
        assert_eq!(attempts, 3);
        for outcome in ["accepted", "pending", "unknown", "rejected"] {
            let value: String = db
                .connection
                .query_row(
                    "SELECT outcome FROM send_receipts WHERE idempotency_key=? AND digest=?",
                    [format!("{TOKEN}-{outcome}"), "a".repeat(64)],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(value, outcome);
        }
        db.connection
            .execute("DELETE FROM subscriptions", [])
            .unwrap();
    }
    assert_eq!(original, fs::read(old).unwrap());
    let path = files.dir.join("state.db");
    let bytes = fs::read(&path).unwrap();
    assert!(!bytes.starts_with(b"SQLite format"));
    assert!(!String::from_utf8_lossy(&bytes).contains(TOKEN));
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // Stale inputs cannot override a completed upgrade.
    fs::write(receipts, "obsolete").unwrap();
    let db = files.open().unwrap();
    let counts: (i64, i64, i64) = db.connection.query_row(
        "SELECT count(*),(SELECT count(*) FROM outbox),(SELECT count(*) FROM checkpoints) FROM send_receipts",
        [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(counts, (4, 0, 0));
}

#[test]
fn failed_import_rolls_back_schema_rows_and_version_then_retries() {
    let files = Files::new();
    let legacy = files.legacy_events();
    let receipts = files.receipts("different-account");
    let previous = fs::read(&legacy).unwrap();
    assert!(files.open().is_err());
    assert!(!files.dir.join("state.db").exists() && !files.key.exists());
    assert_eq!(fs::read(&legacy).unwrap(), previous);
    // Exercise the same migration on a published v1 DB to check the transaction itself.
    fs::rename(legacy, files.dir.join("state.db")).unwrap();
    fs::rename(files.key.with_file_name("events-key"), &files.key).unwrap();
    for malformed in [
        "{}",
        "not JSON",
        r#"{"owner":"synthetic-owner","entries":{"short":{"digest":"bad","outcome":"accepted"}}}"#,
    ] {
        fs::write(&receipts, malformed).unwrap();
        assert!(files.open().is_err());
        let db = connect(&files.dir.join("state.db"), &files.key).unwrap();
        assert_eq!(migrations::version(&db).unwrap(), 1);
        assert!(db.prepare("SELECT * FROM send_receipts").is_err());
        assert_eq!(
            db.query_row("SELECT count(*) FROM outbox", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    files.receipts(OWNER);
    assert_eq!(
        migrations::version(&files.open().unwrap().connection).unwrap(),
        2
    );
}

#[test]
fn refuses_missing_truncated_foreign_or_unrecognized_state() {
    let files = Files::new();
    files.receipts(OWNER);
    drop(files.open().unwrap());
    assert!(open_db(&files.dir, &files.key, "other").is_err());
    let path = files.dir.join("state.db");
    let original = fs::read(&path).unwrap();
    let key = fs::read(&files.key).unwrap();
    fs::write(&files.key, "f".repeat(64)).unwrap();
    assert!(files.open().is_err());
    fs::remove_file(&files.key).unwrap();
    assert!(files.open().is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    // Restart at the boundary between publishing the DB and its key.
    let pending = files.key.with_file_name("state-key.pending");
    let mut output = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&pending)
        .unwrap();
    output.write_all(&key).unwrap();
    drop(output);
    drop(files.open().unwrap());
    assert!(files.key.exists() && !pending.exists());
    for sql in [
        "PRAGMA user_version=999",
        "PRAGMA user_version=0",
        "ALTER TABLE send_receipts ADD COLUMN wrong TEXT",
    ] {
        connect(&path, &files.key)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        let before = fs::read(&path).unwrap();
        assert!(files.open().is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::write(&path, &original).unwrap();
    }
    fs::write(&path, []).unwrap();
    assert!(files.open().is_err());
    fs::remove_file(&path).unwrap();
    assert!(files.open().is_err());
    assert!(!path.exists());
}

#[test]
fn old_event_lock_binding_and_key_are_required_before_copying() {
    let files = Files::new();
    let path = files.legacy_events();
    let guard = lock(path.parent().unwrap()).unwrap();
    assert!(files.open().is_err());
    drop(guard);
    assert!(open_db(&files.dir, &files.key, "other").is_err());
    fs::remove_file(files.key.with_file_name("events-key")).unwrap();
    assert!(files.open().is_err());
    assert!(!files.dir.join("state.db").exists());
}
