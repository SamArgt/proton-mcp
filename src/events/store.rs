use super::{
    Filters, LIMIT, Scan, Target, Watch, busy, now, obs, unavailable,
    webhook::{self, Outcome},
};
use rmcp::ErrorData;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Mutex;

const SCHEMA: &str = include_str!("schema.sql");
const MAX_PENDING: i64 = 4096;
const INIT_ERROR: &str =
    "cannot open encrypted event store (check ownership, schema, account and key)";
type Result<T> = std::result::Result<T, ErrorData>;

pub(super) struct Store {
    db: Arc<Mutex<Database>>,
    principal: String,
}
struct Database {
    db: Connection,
    _lock: File,
}

fn private(path: &Path, directory: bool) -> std::io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || (if directory {
            !m.is_dir()
        } else {
            !m.is_file() || m.nlink() != 1
        })
    {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn definitions(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare("SELECT sql FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*' AND sql IS NOT NULL ORDER BY name")?
        .query_map([],|row| row.get(0))?.collect()
}

fn open_db(
    dir: &Path,
    key: &Path,
    owner: &str,
    principal: &str,
) -> std::result::Result<Database, Box<dyn std::error::Error>> {
    let parent = dir.parent().ok_or(INIT_ERROR)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    private(parent, true)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    private(dir, true)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("lock"))?;
    lock.try_lock()?;
    let path = dir.join("events.db");
    if path.try_exists()? {
        private(&path, false)?;
        private(key, false)?;
    } else {
        crate::guided::ensure_key(key)?;
        private(key, false)?;
        File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
    }
    let bytes = crate::config::read_bounded(key, 64, "events key")?;
    if bytes.len() != 64 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err(INIT_ERROR.into());
    }
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.pragma_update(None, "key", format!("x'{}'", std::str::from_utf8(&bytes)?))?;
    let cipher: String = db.pragma_query_value(None, "cipher_version", |r| r.get(0))?;
    if cipher.is_empty() {
        return Err(INIT_ERROR.into());
    }
    db.execute_batch(
        "PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY; PRAGMA secure_delete=ON;
        PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA max_page_count=32768;",
    )?;
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let actual = definitions(&db)?;
    if version == 0 && actual.is_empty() {
        let tx = db.transaction()?;
        tx.execute_batch(SCHEMA)?;
        tx.execute("INSERT INTO account_binding VALUES (1,?)", [owner])?;
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()?;
    } else {
        let expected = Connection::open_in_memory()?;
        expected.execute_batch(SCHEMA)?;
        if version != 1
            || actual != definitions(&expected)?
            || !db.query_row(
                "SELECT owner=? FROM account_binding WHERE singleton=1",
                [owner],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(INIT_ERROR.into());
        }
    }
    // A changed auth mode, subject, resource or static credential ends the old grant.
    db.execute("DELETE FROM subscriptions WHERE principal<>?", [principal])?;
    // A restart must not send old queued metadata before the first successful
    // EXAMINE. This table is connection-local and only contains internal keys.
    db.execute_batch(
        "CREATE TEMP TABLE live (subscription INTEGER PRIMARY KEY, until_ms INTEGER NOT NULL)",
    )?;
    Ok(Database { db, _lock: lock })
}

pub(super) struct Pending {
    pub id: String,
    pub target: Target,
    pub body: Vec<u8>,
    pub attempts: u32,
    pub expires: i64,
}

impl Store {
    pub(super) async fn open(
        dir: PathBuf,
        key: PathBuf,
        owner: String,
        principal: String,
    ) -> std::result::Result<Self, String> {
        let binding = principal.clone();
        let db = tokio::task::spawn_blocking(move || {
            open_db(&dir, &key, &owner, &binding).map_err(|_| INIT_ERROR)
        })
        .await
        .map_err(|_| INIT_ERROR)??;
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            principal,
        })
    }

    // Only one blocking job at a time, including after cancellation of its caller.
    pub(super) async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        let mut guard = self.db.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || -> rusqlite::Result<T> {
            let tx = guard.db.transaction()?;
            let at = now();
            let expired = tx.execute("DELETE FROM subscriptions WHERE expires<=?", [at])?;
            tx.execute("DELETE FROM live WHERE until_ms<=? OR subscription NOT IN (SELECT seq FROM subscriptions)", [at])?;
            tx.execute(
                "UPDATE subscriptions SET previous=NULL, rotation_until=NULL WHERE rotation_until<=?",
                [at],
            )?;
            let value = f(&tx)?;
            let (active, queued): (i64, i64) = tx.query_row(
                "SELECT count(*),(SELECT count(*) FROM outbox) FROM subscriptions",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            tx.commit()?;
            let metrics = obs::metrics();
            metrics.value("events", "subscriptions", active);
            metrics.value("events", "pending", queued);
            for _ in 0..expired {
                metrics.event("subscription", "expired");
            }
            Ok(value)
        }).await.map_err(|_| unavailable())?.map_err(|_| {
            obs::metrics().event("event_store", "error");
            unavailable()
        })
    }

    pub(super) async fn status(&self, target: &Target) -> Result<(bool, Option<i64>)> {
        let (id, url, secret) = (target.id.clone(), target.url.clone(), target.secret.clone());
        let (count, exists, verified): (i64, bool, Option<i64>) = self
            .run(move |tx| {
                tx.query_row(
                    "SELECT count(*),exists(SELECT 1 FROM subscriptions WHERE id=?1),
                (SELECT max(verified) FROM subscriptions WHERE url=?2 AND secret=?3 AND verified>?4)
                FROM subscriptions",
                    params![id, url, secret, now() - 300_000],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .await?;
        if !exists && count >= LIMIT as i64 {
            return Err(busy());
        }
        Ok((exists, verified))
    }

    pub(super) async fn remove(&self, id: String) -> Result<()> {
        self.run(move |tx| {
            tx.execute("DELETE FROM subscriptions WHERE id=?", [id])
                .map(|_| ())
        })
        .await
    }

    pub(super) async fn save(
        &self,
        target: Target,
        arguments: String,
        folder: String,
        baseline: Option<(u32, u32)>,
        verified: i64,
        expires: i64,
    ) -> Result<()> {
        let principal = self.principal.clone();
        self.run(move |tx| {
            if expires <= now() {
                return Err(rusqlite::Error::InvalidQuery);
            }
            if let Some((generation, next)) = baseline {
                tx.execute(
                    "INSERT INTO subscriptions(id,url,secret,arguments,verified,expires,principal)
                    VALUES(?,?,?,?,?,?,?)",
                    params![
                        target.id,
                        target.url,
                        target.secret,
                        arguments,
                        verified,
                        expires,
                        principal
                    ],
                )?;
                tx.execute(
                    "INSERT INTO checkpoints VALUES(?,?,?,?)",
                    params![tx.last_insert_rowid(), folder, generation, next],
                )?;
            } else if tx.execute(
                "UPDATE subscriptions SET
                previous=CASE WHEN secret<>?1 THEN secret ELSE previous END,
                rotation_until=CASE WHEN secret<>?1 THEN ?2 ELSE rotation_until END,
                secret=?1,verified=?3,expires=?4 WHERE id=?5",
                params![target.secret, now() + 300_000, verified, expires, target.id],
            )? != 1
            {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn watches(&self) -> Result<BTreeMap<String, Vec<Watch>>> {
        self.run(|tx| {
            let mut stmt = tx.prepare(
                "SELECT folder,seq,generation,next_uid,arguments,expires FROM subscriptions
                  JOIN checkpoints ON subscription=seq",
            )?;
            let mut rows = stmt.query([])?;
            let mut folders = BTreeMap::<String, Vec<Watch>>::new();
            while let Some(r) = rows.next()? {
                let filters: Filters = serde_json::from_str(&r.get::<_, String>(4)?)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                folders.entry(r.get(0)?).or_default().push(Watch {
                    seq: r.get(1)?,
                    generation: r.get(2)?,
                    next: r.get(3)?,
                    search: filters.search(),
                    expires: r.get(5)?,
                });
            }
            Ok(folders)
        })
        .await
    }

    pub(super) async fn enqueue(&self, watches: Vec<Watch>, scan: Scan) -> Result<(usize, bool)> {
        self.run(move |tx| {
            let mut added = 0;
            let mut room = MAX_PENDING
                - tx.query_row("SELECT count(*) FROM outbox", [], |r| r.get::<_, i64>(0))?;
            let timestamp = chrono::Utc::now().to_rfc3339();
            for w in watches {
                // A scan started before unsubscribe must never affect a recreated subscription.
                tx.execute(
                    "INSERT OR REPLACE INTO live SELECT seq,? FROM subscriptions WHERE seq=?",
                    params![now() + super::worker::INTERVAL.as_millis() as i64, w.seq],
                )?;
                if w.generation != scan.generation {
                    room += tx.execute("DELETE FROM outbox WHERE subscription=?", [w.seq])? as i64;
                    tx.execute(
                        "UPDATE checkpoints SET generation=?,next_uid=? WHERE subscription=?",
                        params![scan.generation, scan.ceiling, w.seq],
                    )?;
                    continue;
                }
                if scan.next <= w.next {
                    continue;
                }
                let mut next = scan.next;
                for (uid, message, matching) in &scan.items {
                    if *uid < w.next || !matching.contains(&w.seq) {
                        continue;
                    }
                    if room <= 0 {
                        next = *uid;
                        break;
                    }
                    let id = format!(
                        "evt_{}",
                        webhook::random_id().map_err(|_| rusqlite::Error::InvalidQuery)?
                    );
                    let body = json!({
                        "eventId":id, "name":super::EVENT,
                        "timestamp":timestamp, "data":message, "cursor":null
                    })
                    .to_string()
                    .into_bytes();
                    let inserted = tx.execute(
                        "INSERT INTO outbox(id,subscription,generation,uid,body,due)
                        SELECT ?,seq,?,?,?,? FROM subscriptions WHERE seq=? AND expires>?",
                        params![id, scan.generation, uid, body, now(), w.seq, now()],
                    )?;
                    added += inserted;
                    room -= inserted as i64;
                }
                tx.execute(
                    "UPDATE checkpoints SET next_uid=? WHERE subscription=? AND next_uid=?",
                    params![next, w.seq, w.next],
                )?;
            }
            Ok((added, room > 0))
        })
        .await
    }

    pub(super) async fn next_delay(&self) -> Result<u64> {
        self.run(|tx| {
            let next: Option<i64> = tx.query_row(
                "SELECT min(t) FROM (SELECT min(due) AS t FROM outbox JOIN live USING(subscription)
                    UNION ALL SELECT min(expires) FROM subscriptions)",
                [],
                |r| r.get(0),
            )?;
            Ok(next.map_or(180, |at| {
                ((at - now()).max(0) as u64).div_ceil(1000).min(180)
            }))
        })
        .await
    }

    pub(super) async fn pending(&self) -> Result<Option<Pending>> {
        self.run(|tx| {
            tx.query_row(
                "SELECT o.id,body,attempts,s.id,url,secret,previous,expires FROM outbox o
                JOIN live USING(subscription) JOIN subscriptions s ON subscription=seq
                WHERE due<=? ORDER BY due LIMIT 1",
                [now()],
                |r| {
                    Ok(Pending {
                        id: r.get(0)?,
                        body: r.get(1)?,
                        attempts: r.get(2)?,
                        target: Target {
                            id: r.get(3)?,
                            url: r.get(4)?,
                            secret: r.get(5)?,
                            previous: r.get(6)?,
                        },
                        expires: r.get(7)?,
                    })
                },
            )
            .optional()
        })
        .await
    }

    pub(super) async fn finish(&self, p: Pending, outcome: Outcome) -> Result<()> {
        let label = self
            .run(move |tx| {
                match outcome {
                    Outcome::Gone => {
                        tx.execute("DELETE FROM subscriptions WHERE id=?", [p.target.id])?;
                        return Ok("gone");
                    }
                    Outcome::Retry(after) if p.attempts < 7 => {
                        let secs = (5u32 << p.attempts).max(after).min(3600);
                        tx.execute(
                            "UPDATE outbox SET attempts=attempts+1,due=? WHERE id=?",
                            params![now() + i64::from(secs) * 1000, p.id],
                        )?;
                        return Ok("retry");
                    }
                    _ => {}
                }
                tx.execute("DELETE FROM outbox WHERE id=?", [p.id])?;
                Ok(if outcome == Outcome::Accepted {
                    "accepted"
                } else {
                    "failed"
                })
            })
            .await?;
        obs::metrics().event("webhook_delivery", label);
        Ok(())
    }
}
