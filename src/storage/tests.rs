use super::*;
use std::os::unix::fs::PermissionsExt;

const OWNER: &str = "synthetic-owner";
const TOKEN: &str = "synthetic-send-key";

struct Files {
    _root: tempfile::TempDir,
    dir: PathBuf,
    key: PathBuf,
}

impl Files {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        Self {
            dir: root.path().join("state"),
            key: root.path().join("keys/state-key"),
            _root: root,
        }
    }

    fn open(&self) -> Result<Database, Error> {
        open_db(&self.dir, &self.key, OWNER)
    }
}

#[test]
fn shared_state_is_private_exclusive_and_durable() {
    let files = Files::new();
    {
        let db = files.open().unwrap();
        assert!(files.open().is_err());
        db.connection.execute_batch(
            "INSERT INTO subscriptions VALUES(7,'sub','https://example.test',x'42',NULL,NULL,'{}',1,9000000000000,'grant');
             INSERT INTO checkpoints VALUES(7,'INBOX',42,91);
             INSERT INTO outbox VALUES('queued',7,42,90,x'01',3,123);"
        ).unwrap();
        db.connection
            .execute(
                "INSERT INTO send_receipts VALUES(?,?,'accepted')",
                [TOKEN, &"a".repeat(64)],
            )
            .unwrap();
    }
    let path = files.dir.join("state.db");
    let bytes = fs::read(&path).unwrap();
    assert!(!bytes.starts_with(b"SQLite format"));
    assert!(!String::from_utf8_lossy(&bytes).contains(TOKEN));
    for file in [&path, &files.key] {
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let db = files.open().unwrap();
    let attempts: i64 = db.connection.query_row(
        "SELECT attempts FROM subscriptions s JOIN checkpoints c ON c.subscription=s.seq
         JOIN outbox o ON o.subscription=s.seq WHERE s.id='sub' AND c.next_uid=91 AND o.id='queued' AND o.due=123",
        [], |r| r.get(0)).unwrap();
    assert_eq!(attempts, 3);
    db.connection
        .execute("DELETE FROM subscriptions", [])
        .unwrap();
    let counts: (i64, i64, i64) = db
        .connection
        .query_row(
            "SELECT count(*),(SELECT count(*) FROM outbox),(SELECT count(*) FROM checkpoints)
         FROM send_receipts WHERE idempotency_key=? AND outcome='accepted'",
            [TOKEN],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(counts, (1, 0, 0));
}

#[test]
fn interrupted_initialization_resumes_before_or_after_schema_commit() {
    let files = Files::new();
    let pending = files.key.with_file_name("state-key.pending");
    crate::guided::ensure_key(&pending).unwrap();
    let key = fs::read(&pending).unwrap();
    let path = files.dir.join("state.db");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&files.dir)
        .unwrap();
    File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    drop(files.open().unwrap());
    assert_eq!(fs::read(&files.key).unwrap(), key);
    fs::rename(&files.key, &pending).unwrap();
    assert!(open_db(&files.dir, &files.key, "other").is_err());
    assert!(pending.exists() && !files.key.exists());
    drop(files.open().unwrap());
    assert_eq!(fs::read(&files.key).unwrap(), key);
    assert!(!pending.exists());
}

#[test]
fn insufficient_space_rolls_back_schema_and_version_before_retry() {
    let mut db = Connection::open_in_memory().unwrap();
    let version = |db: &Connection| {
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap()
    };
    db.execute_batch("PRAGMA max_page_count=2").unwrap();
    assert!(migrations::apply(&mut db, OWNER, true).is_err());
    assert_eq!(version(&db), 0);
    db.execute_batch("PRAGMA max_page_count=1000").unwrap();
    migrations::apply(&mut db, OWNER, true).unwrap();
    assert_eq!(version(&db), 1);
}

#[test]
fn refuses_missing_truncated_foreign_or_unrecognized_state() {
    let files = Files::new();
    drop(files.open().unwrap());
    assert!(open_db(&files.dir, &files.key, "other").is_err());
    let path = files.dir.join("state.db");
    let original = fs::read(&path).unwrap();
    let backup = files.dir.join("saved-key");
    fs::copy(&files.key, &backup).unwrap();
    fs::write(&files.key, "f".repeat(64)).unwrap();
    assert!(files.open().is_err());
    fs::remove_file(&files.key).unwrap();
    assert!(files.open().is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    fs::rename(backup, &files.key).unwrap();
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
