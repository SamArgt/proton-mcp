//! Encrypted, account-bound, disposable search cache. Only the mail adapter can feed it.
mod rebuild;
mod schema;
mod search;
use crate::mail::MailError;
use crate::observability as obs;
use rusqlite::{Connection, OptionalExtension, params};
pub(crate) use search::{Position, Search};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct IndexConfig {
    pub rebuild_generation: u64,
    pub database_file: PathBuf,
    pub key_file: PathBuf,
    pub status_file: PathBuf,
    pub poll_seconds: u64,
    pub status_interval_seconds: u64,
    pub bridge_version: Option<String>,
    pub batch_size: u32,
    pub batches_per_cycle: usize,
    pub max_consecutive_failures: usize,
    pub fetch_bytes: usize,
    pub output_bytes: usize,
    pub max_database_bytes: u64,
    pub max_results: usize,
    pub max_sessions: usize,
    pub session_ttl_seconds: u64,
    pub query_bytes: usize,
    pub query_terms: usize,
    pub snippet_bytes: usize,
    pub operation_timeout_seconds: u64,
    pub queue_capacity: usize,
}
impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            rebuild_generation: 0,
            database_file: "/var/lib/proton-mcp/index/search.db".into(),
            key_file: "/etc/proton-mcp/index-key".into(),
            status_file: "/run/index-status/status.json".into(),
            poll_seconds: 30,
            status_interval_seconds: 3,
            bridge_version: None,
            batch_size: 512,
            batches_per_cycle: 8,
            max_consecutive_failures: 3,
            fetch_bytes: 2097152,
            output_bytes: 1048576,
            max_database_bytes: 1073741824,
            max_results: 10000,
            max_sessions: 32,
            session_ttl_seconds: 300,
            query_bytes: 1024,
            query_terms: 32,
            snippet_bytes: 512,
            operation_timeout_seconds: 30,
            queue_capacity: 8,
        }
    }
}
impl IndexConfig {
    pub fn validate(&self) -> Result<(), String> {
        if [
            self.poll_seconds,
            self.status_interval_seconds,
            self.session_ttl_seconds,
            self.operation_timeout_seconds,
        ]
        .iter()
        .any(|v| *v == 0 || *v > 86400)
            || self.batch_size == 0
            || self.batch_size > i32::MAX as u32
            || [
                self.max_consecutive_failures,
                self.batches_per_cycle,
                self.fetch_bytes,
                self.output_bytes,
                self.max_results,
                self.max_sessions,
                self.query_bytes,
                self.query_terms,
                self.snippet_bytes,
                self.queue_capacity,
            ]
            .iter()
            .any(|v| *v == 0 || *v > i32::MAX as usize)
            || self.max_database_bytes < 1048576
            || self.max_database_bytes > i64::MAX as u64
            || self.database_file == self.key_file
            || self.database_file == self.status_file
            || self.key_file == self.status_file
        {
            return Err("invalid index configuration: paths must differ and limits must be positive and bounded".into());
        }
        Ok(())
    }
}
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    #[default]
    Indexing,
    Synchronized,
    Degraded,
    StorageFull,
    Stale,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct IndexStatus {
    pub state: String,
    #[serde(default)]
    pub sync_state: SyncState,
    #[serde(default)]
    pub header_only: u64,
    pub updated_at: i64,
    pub indexed: u64,
    pub pending: u64,
    pub truncated: u64,
    pub failed: u64,
    pub last_synced_at: Option<i64>,
    pub storage: IndexStorage,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct IndexStorage {
    /// Allocated main-database bytes, including reusable pages; excludes journals.
    pub database_bytes: u64,
    pub max_database_bytes: u64,
    /// SQLite reported SQLITE_FULL (configured page budget or filesystem capacity).
    pub full: bool,
}
pub type Coverage = IndexStatus;

// Explicitly unlock when the last owning task exits. Concurrent process spawning
// can briefly inherit a descriptor before exec closes it; close alone retains flock.
struct IndexLock(std::fs::File);
impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Clone)]
pub struct Index {
    pub config: IndexConfig,
    cursor_nonce: [u8; 32],
    db: Arc<Mutex<Connection>>,
    _lock: Arc<IndexLock>,
    queue: Arc<Semaphore>,
    last_status: Arc<Mutex<Option<(Instant, bool)>>>,
    status_gate: Arc<Semaphore>,
    revision: Arc<AtomicU64>,
    worker_revision: Option<u64>,
    storage_full: Arc<AtomicBool>,
}
#[derive(Debug)]
pub(crate) struct Document {
    pub received_at: Option<i64>,
    pub uid: u32,
    pub subject: String,
    pub sender: String,
    pub recipients: String,
    pub body: String,
    pub truncated: bool,
    pub has_attachments: bool,
}
fn unavailable<E>(_: E) -> MailError {
    MailError::IndexUnavailable
}
fn sql_error(error: rusqlite::Error) -> MailError {
    if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
        MailError::IndexStorageFull
    } else {
        MailError::IndexUnavailable
    }
}
pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Index {
    #[cfg(test)]
    pub(crate) async fn for_test(root: &std::path::Path, owner: &str) -> Arc<Self> {
        Self::open(
            IndexConfig {
                database_file: root.join("test-index.db"),
                key_file: root.join("test-index.key"),
                status_file: root.join("test-status.json"),
                ..Default::default()
            },
            owner.into(),
        )
        .await
        .unwrap()
    }
    pub async fn open(config: IndexConfig, owner: String) -> Result<Arc<Self>, String> {
        config.validate()?;
        let c = config.clone();
        let (db, lock, cursor_nonce) = tokio::task::spawn_blocking(move || {
            let mut nonce = [0u8; 32];
            std::fs::File::open("/dev/urandom")
                .and_then(|mut source| source.read_exact(&mut nonce))
                .map_err(|_| "cannot generate index cursor nonce")?;
            let (db, lock) = open_database(&c, &owner)?;

            Ok::<_, String>((db, lock, nonce))
        })
        .await
        .map_err(|_| "index initialization task failed")??;
        Ok(Arc::new(Self {
            queue: Arc::new(Semaphore::new(config.queue_capacity)),
            config,
            cursor_nonce,
            db: Arc::new(Mutex::new(db)),
            _lock: Arc::new(lock),
            last_status: Arc::new(Mutex::new(None)),
            status_gate: Arc::new(Semaphore::new(1)),
            revision: Arc::new(AtomicU64::new(0)),
            worker_revision: None,
            storage_full: Arc::new(AtomicBool::new(false)),
        }))
    }
    /// A worker pass must not commit work captured before a local mailbox write.
    /// A new pass reuses all committed content and checkpoints.
    pub(crate) fn worker_view(&self) -> Arc<Self> {
        let mut worker = self.clone();
        worker.worker_revision = Some(self.revision.load(Ordering::Acquire));
        Arc::new(worker)
    }

    /// Keep a restored or rebuilt database's reused session IDs from reviving old cursors.
    pub(crate) fn cursor_nonce(&self) -> [u8; 32] {
        self.cursor_nonce
    }

    #[cfg(test)]
    pub(crate) async fn simulate_old_content(&self) {
        self.run(|db, _| {
            db.execute("UPDATE index_content SET version=1", [])
                .map_err(unavailable)?;
            Ok(())
        })
        .await
        .unwrap();
    }

    #[cfg(test)]
    pub(crate) async fn simulate_migrated_v5(&self) {
        self.run(|db, _| {
            db.execute_batch(
                "DROP TABLE index_content;
                UPDATE documents SET has_attachments=NULL;
                PRAGMA user_version=5;",
            )
            .map_err(unavailable)
        })
        .await
        .unwrap();
    }

    async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection, &IndexConfig) -> Result<T, MailError> + Send + 'static,
    ) -> Result<T, MailError> {
        let permit = self.queue.clone().try_acquire_owned().map_err(|_| {
            obs::metrics().event("index_queue", "full");
            MailError::IndexUnavailable
        })?;
        let db = self.db.clone();
        let lock = self._lock.clone();
        let config = self.config.clone();
        let storage_full = self.storage_full.clone();
        let revision = self.revision.clone();
        let worker_revision = self.worker_revision;
        let status_writer = self.clone();
        let timeout = Duration::from_secs(config.operation_timeout_seconds);
        let deadline = Instant::now() + timeout;
        let cancelled = CancellationToken::new();
        let _cancel_on_drop = cancelled.clone().drop_guard();
        let background = obs::workload() == "index";
        let mut operation = obs::Operation::stage("index_database");
        let span = if background {
            tracing::Span::current()
        } else {
            operation.span.clone()
        };
        let result = tokio::time::timeout(
            timeout,
            tokio::task::spawn_blocking(move || span.in_scope(|| obs::BACKGROUND.sync_scope(background, || {
                let _permit = permit;
                // A cancelled async caller can leave this blocking operation running.
                // Retain the writer lock until it finishes, even if Index is dropped.
                let _lock = lock;
                let mut wait = obs::Operation::stage("index_database_lock");
                let mut connection = db.lock().map_err(unavailable)?;
                wait.finish("ok"); drop(wait);
                if cancelled.is_cancelled() || Instant::now() >= deadline
                    || worker_revision.is_some_and(|expected| revision.load(Ordering::Acquire) != expected) {
                    return Err(MailError::IndexUnavailable);
                }
                connection
                    .progress_handler(
                        1000,
                        Some(move || cancelled.is_cancelled() || Instant::now() >= deadline),
                    )
                    .map_err(unavailable)?;
                let result = f(&mut connection, &config);
                let failed_status = if matches!(&result, Err(MailError::IndexStorageFull)) {
                    if !storage_full.swap(true, Ordering::Relaxed) {
                        tracing::warn!(max_database_bytes = config.max_database_bytes,
                            "Search index storage full: increase index.max_database_bytes or free disk space, then restart MCP; no rebuild required");
                    }
                    coverage(&connection, &config, None, true).ok()
                } else { None };
                connection.progress_handler(0, None::<fn() -> bool>).map_err(unavailable)?;
                drop(connection);
                // Best-effort error reporting never waits behind the status filesystem
                // and never runs filesystem publication under the database mutex.
                if let Some(status) = failed_status
                    && let Ok(permit) = status_writer.status_gate.clone().try_acquire_owned()
                {
                    status_writer.persist_status(status, true, permit);
                }
                result
            }))),
        )
        .await
        .map_err(unavailable)
        .and_then(|r| r.map_err(unavailable)).and_then(|r| r);
        operation.finish(
            result
                .as_ref()
                .map(|_| "ok")
                .unwrap_or_else(|e| obs::outcome(e.code())),
        );
        result
    }
    /// A generation change removes every old document/session in one transaction.
    pub(crate) async fn prepare_folder(
        &self,
        folder: String,
        generation: u32,
        upper: u32,
        exists: u32,
    ) -> Result<u32, MailError> {
        self.run(move |db, _| {
            let tx = db.transaction().map_err(sql_error)?;
            let previous: Option<(u32, u32)> = tx
                .query_row(
                    "SELECT generation,next_uid FROM folders WHERE name=?",
                    [&folder],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sql_error)?;
            let next = match previous {
                Some((g, n)) if g == generation => {
                    if n == 0 {
                        upper
                    } else {
                        n.min(upper)
                    }
                }
                _ => {
                    tx.execute("DELETE FROM documents WHERE folder=?", [&folder])
                        .map_err(sql_error)?;
                    tx.execute("DELETE FROM sessions WHERE folder=?", [&folder])
                        .map_err(sql_error)?;
                    tx.execute("DELETE FROM folders WHERE name=?", [&folder])
                        .map_err(sql_error)?;
                    upper
                }
            };
            tx.execute(
                "INSERT INTO folders(name,generation,next_uid,expected,upper_uid)
                 VALUES(?,?,?,?,?) ON CONFLICT(name) DO UPDATE SET
                     next_uid=excluded.next_uid,expected=excluded.expected",
                params![folder, generation, next, exists, upper],
            )
            .map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            Ok(next)
        })
        .await
    }
    pub(crate) async fn known(
        &self,
        folder: String,
        generation: u32,
        low: u32,
        high: u32,
    ) -> Result<Vec<u32>, MailError> {
        self.run(move |db, c| {
            require_folder(db, &folder, generation)?;
            let mut q = db
                .prepare(
                    "SELECT uid FROM documents
                     WHERE folder=? AND generation=? AND uid BETWEEN ? AND ?
                         AND ((failed=0 AND header_only=0) OR (
                            (?5 IS NULL OR retry_bridge IS ?5)
                            AND failed_at + CASE retry_stage
                                WHEN 4 THEN 86400 WHEN 3 THEN 7200 WHEN 2 THEN 1800 ELSE 300
                            END > ?6))",
                )
                .map_err(sql_error)?;
            q.query_map(
                params![folder, generation, low, high, c.bridge_version, now()],
                |r| r.get(0),
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)
        })
        .await
    }
    pub(crate) async fn put(
        &self,
        folder: String,
        generation: u32,
        document: Document,
    ) -> Result<(), MailError> {
        self.run(move |db, _| {
            require_folder(db, &folder, generation)?;
            // A retry only repairs text. The initial metadata and monotonic ID
            // remain stable throughout this UID's lifetime, including on failure.
            db.execute(
                "INSERT INTO documents(
                     folder,generation,uid,received_at,subject,sender,recipients,body,truncated,failed,has_attachments
                 ) VALUES(?,?,?,?,?,?,?,?,?,0,?)
                 ON CONFLICT(folder,generation,uid) DO UPDATE SET
                     subject=excluded.subject,sender=excluded.sender,
                     recipients=excluded.recipients,body=excluded.body,
                     has_attachments=excluded.has_attachments,
                     truncated=excluded.truncated,failed=0,failed_at=NULL,
                     header_only=0,retry_stage=0,retry_bridge=NULL",
                params![
                    folder,
                    generation,
                    document.uid,
                    document.received_at,
                    document.subject,
                    document.sender,
                    document.recipients,
                    document.body,
                    document.truncated,
                    document.has_attachments
                ],
            )
            .map_err(sql_error)?;
            Ok(())
        })
        .await
    }
    #[cfg(test)]
    pub(crate) async fn failed(
        &self,
        folder: String,
        generation: u32,
        uid: u32,
        received_at: Option<i64>,
    ) -> Result<(), MailError> {
        self.incomplete(folder, generation, uid, received_at, None)
            .await
    }

    /// Keep a recovered header through later transient failures. A retry never
    /// changes the snapshot ID, initial received date or UID generation.
    pub(crate) async fn incomplete(
        &self,
        folder: String,
        generation: u32,
        uid: u32,
        received_at: Option<i64>,
        headers: Option<crate::mail::Envelope>,
    ) -> Result<(), MailError> {
        let header_only = headers.is_some();
        let headers = headers.unwrap_or_default();
        self.run(move |db, c| {
            require_folder(db, &folder, generation)?;
            db.execute(
                "INSERT INTO documents(
                     folder,generation,uid,received_at,subject,sender,recipients,body,truncated,
                     failed,failed_at,header_only,retry_stage,retry_bridge
                 ) VALUES(?,?,?,?,?,?,?,'',0,?,?,?,1,?)
                 ON CONFLICT(folder,generation,uid) DO UPDATE SET
                     subject=CASE WHEN excluded.header_only THEN excluded.subject ELSE subject END,
                     sender=CASE WHEN excluded.header_only THEN excluded.sender ELSE sender END,
                     recipients=CASE WHEN excluded.header_only THEN excluded.recipients ELSE recipients END,
                     body='',truncated=0,has_attachments=NULL,
                     header_only=max(header_only,excluded.header_only),
                     failed=NOT (header_only OR excluded.header_only),failed_at=excluded.failed_at,
                     retry_stage=CASE WHEN excluded.retry_bridge IS NOT NULL AND retry_bridge IS NOT excluded.retry_bridge
                         THEN 1 ELSE min(4,max(1,retry_stage)+1) END,
                     retry_bridge=coalesce(excluded.retry_bridge,retry_bridge)",
                params![
                    folder, generation, uid, received_at,
                    headers.subject.unwrap_or_default(), headers.sender.unwrap_or_default(),
                    headers.recipients.join(" "), !header_only, now(), header_only, c.bridge_version,
                ],
            )
            .map_err(sql_error)?;
            Ok(())
        })
        .await
    }
    /// Highest UID already covered by the separate arrival scan.
    pub(crate) async fn fresh_boundary(
        &self,
        folder: String,
        generation: u32,
    ) -> Result<u32, MailError> {
        self.run(move |db, _| {
            db.query_row(
                "SELECT upper_uid FROM folders WHERE name=? AND generation=?",
                params![folder, generation],
                |r| r.get(0),
            )
            .map_err(sql_error)
        })
        .await
    }
    pub(crate) async fn finish_fresh_range(
        &self,
        folder: String,
        generation: u32,
        low: u32,
        high: u32,
        present: Vec<u32>,
    ) -> Result<(), MailError> {
        self.finish_range_kind(folder, generation, low, high, present, true)
            .await
    }
    pub(crate) async fn finish_range(
        &self,
        folder: String,
        generation: u32,
        low: u32,
        high: u32,
        present: Vec<u32>,
    ) -> Result<(), MailError> {
        self.finish_range_kind(folder, generation, low, high, present, false)
            .await
    }
    async fn finish_range_kind(
        &self,
        folder: String,
        generation: u32,
        low: u32,
        high: u32,
        present: Vec<u32>,
        fresh: bool,
    ) -> Result<(), MailError> {
        self.run(move |db, _| {
            require_folder(db, &folder, generation)?;
            let tx = db.transaction().map_err(sql_error)?;
            let old: Vec<u32> = {
                let mut q = tx
                    .prepare(
                        "SELECT uid FROM documents
                         WHERE folder=? AND generation=? AND uid BETWEEN ? AND ?",
                    )
                    .map_err(sql_error)?;
                q.query_map(params![folder, generation, low, high], |r| r.get(0))
                    .map_err(sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql_error)?
            };
            let present: std::collections::HashSet<_> = present.into_iter().collect();
            for uid in old {
                if !present.contains(&uid) {
                    tx.execute(
                        "DELETE FROM documents
                         WHERE folder=? AND generation=? AND uid=?",
                        params![folder, generation, uid],
                    )
                    .map_err(sql_error)?;
                }
            }
            if fresh {
                tx.execute(
                    "UPDATE folders SET upper_uid=? WHERE name=? AND generation=?",
                    params![high, folder, generation],
                )
                .map_err(sql_error)?;
            } else {
                tx.execute(
                    "UPDATE folders SET next_uid=?,
                         last_synced=CASE WHEN ?=1 THEN ? ELSE last_synced END
                     WHERE name=? AND generation=?",
                    params![low.saturating_sub(1), low, now(), folder, generation],
                )
                .map_err(sql_error)?;
            }
            tx.commit().map_err(sql_error)
        })
        .await
    }
    pub(crate) async fn invalidate(&self, folders: Vec<String>) -> Result<(), MailError> {
        let revision = self.revision.clone();
        self.run(move |db, _| {
            let tx = db.transaction().map_err(sql_error)?;
            for folder in folders {
                // Membership is checked live for every search candidate. Keep
                // text, snapshots and backfill progress; arrivals and bounded
                // reconciliation discover additions and remove absent UIDs.
                tx.execute(
                    "UPDATE folders SET last_synced=NULL WHERE name=?",
                    [&folder],
                )
                .map_err(sql_error)?;
            }
            tx.commit().map_err(sql_error)?;
            revision.fetch_add(1, Ordering::Release);
            Ok(())
        })
        .await
    }
    pub(crate) async fn prune_folders(&self, folders: Vec<String>) -> Result<(), MailError> {
        self.run(move |db, _| {
            let tx = db.transaction().map_err(sql_error)?;
            let old: Vec<String> = {
                let mut q = tx.prepare("SELECT name FROM folders").map_err(sql_error)?;
                q.query_map([], |r| r.get(0))
                    .map_err(sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql_error)?
            };
            for folder in old {
                if !folders.contains(&folder) {
                    tx.execute("DELETE FROM documents WHERE folder=?", [&folder])
                        .map_err(sql_error)?;
                    tx.execute("DELETE FROM sessions WHERE folder=?", [&folder])
                        .map_err(sql_error)?;
                    tx.execute("DELETE FROM folders WHERE name=?", [&folder])
                        .map_err(sql_error)?;
                }
            }
            tx.commit().map_err(sql_error)
        })
        .await
    }
    pub(crate) async fn close_snapshot(&self, id: i64) -> Result<(), MailError> {
        self.run(move |db, _| {
            db.execute("DELETE FROM sessions WHERE id=?", [id])
                .map_err(sql_error)?;
            Ok(())
        })
        .await
    }
    pub async fn publish_status(&self, degraded: bool) -> Result<(), MailError> {
        self.publish(degraded, false).await
    }

    // A quick cycle can finish inside the progress throttle window. Always
    // publish its final health so the dashboard doesn't stay on "Indexing".
    pub(crate) async fn publish_cycle_status(&self, degraded: bool) -> Result<(), MailError> {
        self.publish(degraded, true).await
    }

    async fn publish(&self, degraded: bool, final_status: bool) -> Result<(), MailError> {
        let timeout = Duration::from_secs(self.config.operation_timeout_seconds);
        tokio::time::timeout(timeout, async {
            // Status serialization is independent of database access. Only the
            // short coverage query below acquires the database mutex.
            let permit = self
                .status_gate
                .clone()
                .acquire_owned()
                .await
                .map_err(unavailable)?;
            let degraded = degraded || self.storage_full.load(Ordering::Relaxed);
            if !final_status
                && !degraded
                && self
                    .last_status
                    .lock()
                    .map_err(unavailable)?
                    .is_some_and(|(at, previous)| {
                        !previous
                            && at.elapsed()
                                < Duration::from_secs(self.config.status_interval_seconds)
                    })
            {
                return Ok(());
            }
            let storage_full = self.storage_full.clone();
            let status = self
                .run(move |db, c| coverage(db, c, None, storage_full.load(Ordering::Relaxed)))
                .await?;
            self.persist_status(status, degraded, permit)
                .await
                .map_err(unavailable)?
        })
        .await
        .map_err(unavailable)?
    }

    fn persist_status(
        &self,
        mut status: IndexStatus,
        degraded: bool,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> tokio::task::JoinHandle<Result<(), MailError>> {
        let config = self.config.clone();
        let last = self.last_status.clone();
        let full = self.storage_full.clone();
        let lock = self._lock.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            // Prevent an offline rebuild/new instance racing a cancelled publisher.
            let _lock = lock;
            if full.load(Ordering::Relaxed) {
                status.storage.full = true;
                status.sync_state = SyncState::StorageFull;
                status.state = "storage_full".into();
            } else if degraded {
                status.sync_state = SyncState::Degraded;
                status.state = "degraded".into();
            }
            let result = write_status(&config, &status);
            *last.lock().map_err(unavailable)? = result
                .as_ref()
                .ok()
                .map(|_| (Instant::now(), degraded || status.storage.full));
            result
        })
    }
}
// Folder generation checks complement the worker revision checked under the DB mutex.
fn require_folder(db: &Connection, folder: &str, generation: u32) -> Result<(), MailError> {
    let present: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM folders WHERE name=? AND generation=?)",
            params![folder, generation],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if present {
        Ok(())
    } else {
        Err(MailError::IndexUnavailable)
    }
}

fn write_status(c: &IndexConfig, status: &IndexStatus) -> Result<(), MailError> {
    obs::metrics().index(status);
    let parent = c.status_file.parent().ok_or(MailError::IndexUnavailable)?;
    std::fs::create_dir_all(parent).map_err(unavailable)?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(unavailable)?;
    serde_json::to_writer(&mut file, status).map_err(unavailable)?;
    file.as_file().sync_all().map_err(unavailable)?;
    file.persist(&c.status_file).map_err(unavailable)?;
    Ok(())
}

fn coverage(
    db: &Connection,
    c: &IndexConfig,
    folder: Option<&str>,
    full: bool,
) -> Result<Coverage, MailError> {
    let pages: u32 = db
        .pragma_query_value(None, "page_count", |r| r.get(0))
        .map_err(sql_error)?;
    let page_size: String = db
        .pragma_query_value(None, "cipher_page_size", |r| r.get(0))
        .map_err(sql_error)?;
    let page_size: u32 = page_size.parse().map_err(unavailable)?;
    // Document triggers keep these totals current in the same transaction as
    // the FTS postings. Opening a first page never scans the folder's messages.
    let totals = "SELECT coalesce(sum(indexed_count),0),coalesce(sum(truncated_count),0),
                  coalesce(sum(failed_count),0),coalesce(sum(expected),0),
                  coalesce(sum(next_uid>0 OR last_synced IS NULL),0),min(last_synced),coalesce(sum(header_only_count),0)
                  FROM folders";
    let sql = if folder.is_some() {
        format!("{totals} WHERE name=?")
    } else {
        totals.into()
    };
    let (indexed, truncated, failed, expected, unfinished, last, header_only): (
        i64,
        i64,
        i64,
        i64,
        i64,
        Option<i64>,
        i64,
    ) = db
        .query_row(&sql, rusqlite::params_from_iter(folder), |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .map_err(sql_error)?;
    let pending = expected.saturating_sub(indexed + failed).max(0) as u64;
    let (sync_state, state) = if full {
        (SyncState::StorageFull, "storage_full")
    } else if unfinished > 0 || last.is_none() || pending > 0 {
        (SyncState::Indexing, "indexing")
    } else if failed > 0 || truncated > 0 || header_only > 0 {
        (SyncState::Synchronized, "partial")
    } else {
        (SyncState::Synchronized, "ready")
    };
    Ok(Coverage {
        sync_state,
        state: state.into(),
        header_only: header_only as u64,
        updated_at: now(),
        indexed: (indexed - header_only) as u64,
        pending,
        truncated: truncated as u64,
        failed: failed as u64,
        last_synced_at: last,
        storage: IndexStorage {
            database_bytes: u64::from(pages) * u64::from(page_size),
            max_database_bytes: c.max_database_bytes,
            full,
        },
    })
}
fn open_database(c: &IndexConfig, owner: &str) -> Result<(Connection, IndexLock), String> {
    let error = |_| {
        "cannot initialize encrypted search index (key, account, schema or storage mismatch)"
            .to_owned()
    };
    let parent = c
        .database_file
        .parent()
        .ok_or("invalid index database path")?;
    std::fs::create_dir_all(parent).map_err(error)?;
    let lock = acquire_lock(c)?;
    let generation = rebuild::applied_generation(c)?;
    if c.rebuild_generation < generation {
        return Err("index.rebuild_generation is lower than the applied generation; restore the configured generation or increment it to request a rebuild".into());
    }
    let key_parent = c.key_file.parent().ok_or("invalid index key path")?;
    std::fs::create_dir_all(key_parent).map_err(error)?;
    if !c.key_file.try_exists().map_err(error)? {
        if c.database_file.try_exists().map_err(error)? {
            return Err("existing index is missing its encryption key".into());
        }
        let mut key = [0u8; 32];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut key))
            .map_err(error)?;
        let mut f = tempfile::NamedTempFile::new_in(key_parent).map_err(error)?;
        f.write_all(&key)
            .and_then(|_| f.as_file().sync_all())
            .map_err(error)?;
        match f.persist_noclobber(&c.key_file) {
            Ok(_) => (),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(_) => return Err("cannot persist index key".into()),
        }
    }
    let key = crate::config::read_bounded(&c.key_file, 32, "index.key_file")?;
    if key.len() != 32 {
        return Err("index.key_file must contain 32 random bytes".into());
    }
    if c.rebuild_generation > generation {
        rebuild::remove_cache(c)?;
        tracing::info!(
            rebuild_generation = c.rebuild_generation,
            "Rebuilding search index by operator request"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(c.operation_timeout_seconds);
    let (mut db, mut existing, content) = open_cache(c, owner, &key, deadline)?;
    if content < schema::CONTENT_VERSION {
        tracing::info!(
            previous_content_version = content,
            content_version = schema::CONTENT_VERSION,
            "Rebuilding search index for updated message extraction"
        );
        db.close()
            .map_err(|_| "cannot close outdated search index")?;
        rebuild::remove_cache(c)?;
        (db, existing, _) = open_cache(c, owner, &key, deadline)?;
    }
    schema::initialize(&mut db, owner, existing)?;
    // Sessions are process-lifetime snapshots; no stale cursors survive restart.
    db.execute("DELETE FROM sessions", [])
        .map_err(|_| "cannot expire index sessions")?;
    db.progress_handler(0, None::<fn() -> bool>)
        .map_err(|_| "cannot reset index initialization deadline")?;
    #[cfg(test)]
    crate::mail::interrupt_at("index-initialized");
    if c.rebuild_generation > generation {
        rebuild::record_generation(c)?;
    }
    Ok((db, lock))
}

fn open_cache(
    c: &IndexConfig,
    owner: &str,
    key: &[u8],
    deadline: Instant,
) -> Result<(Connection, bool, i64), String> {
    let error = |_| "cannot access index database".to_owned();
    let existing = c.database_file.try_exists().map_err(error)?;
    let mut db = Connection::open(&c.database_file).map_err(|_| "cannot open search index")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&c.database_file, std::fs::Permissions::from_mode(0o600))
            .map_err(error)?;
    }
    let key_hex = key.iter().map(|b| format!("{b:02x}")).collect::<String>();
    db.pragma_update(None, "key", format!("x'{key_hex}'"))
        .map_err(|_| "cannot unlock search index")?;
    let cipher: String = db
        .pragma_query_value(None, "cipher_version", |r| r.get(0))
        .map_err(|_| "SQLCipher encryption is unavailable")?;
    if cipher.is_empty() {
        return Err("SQLCipher encryption is unavailable".into());
    }
    db.busy_timeout(Duration::from_secs(c.operation_timeout_seconds))
        .map_err(|_| "cannot bound index initialization")?;
    db.progress_handler(1000, Some(move || Instant::now() >= deadline))
        .map_err(|_| "cannot bound index initialization")?;
    // Reject another account or unsupported schema before persistent PRAGMAs.
    let version = schema::validate(&db, owner, existing)?;
    let content = schema::content_version(&db, version)?;
    let init = || -> rusqlite::Result<()> {
        db.pragma_update(None, "temp_store", "MEMORY")?;
        db.pragma_update(None, "secure_delete", true)?;
        // DELETE journaling caps sidecar growth; short serialized operations avoid writer contention.
        db.pragma_update(None, "journal_mode", "DELETE")?;
        let page_size: String = db.pragma_query_value(None, "cipher_page_size", |r| r.get(0))?;
        let page_size: i64 = page_size
            .parse()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        if page_size <= 0 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let max_pages = c.max_database_bytes as i64 / page_size;
        let current_pages: i64 = db.pragma_query_value(None, "page_count", |r| r.get(0))?;
        if current_pages > max_pages {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
                None,
            ));
        }
        db.pragma_update(None, "max_page_count", max_pages)?;
        Ok(())
    };
    init().map_err(|error| {
        if sql_error(error) == MailError::IndexStorageFull {
            if let Ok(status) = coverage(&db, c, None, true) { let _ = write_status(c, &status); }
            "search index exceeds index.max_database_bytes or storage is full; increase the limit or free disk space and restart MCP; no rebuild required"
        } else {
            "cannot configure encrypted search storage"
        }
    })?;
    Ok((db, existing, content))
}

pub(crate) fn truncate(s: &mut String, limit: usize) {
    if s.len() > limit {
        let mut n = limit;
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        s.truncate(n);
    }
}
fn expression(query: &str, c: &IndexConfig) -> Result<String, MailError> {
    if query.is_empty() || query.len() > c.query_bytes || query.chars().any(char::is_control) {
        return Err(MailError::InvalidArguments);
    }
    let mut terms = Vec::new();
    let mut chars = query.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        let mut term = String::new();
        if ch == '"' {
            let mut closed = false;
            for ch in chars.by_ref() {
                if ch == '"' {
                    closed = true;
                    break;
                }
                term.push(ch);
            }
            if !closed {
                return Err(MailError::InvalidArguments);
            }
        } else {
            term.push(ch);
            while chars
                .peek()
                .is_some_and(|c| !c.is_whitespace() && *c != '"')
            {
                term.push(chars.next().unwrap());
            }
        }
        if !term.chars().any(char::is_alphanumeric) {
            return Err(MailError::InvalidArguments);
        }
        terms.push(format!("\"{}\"", term.replace('"', "\"\"")));
        if terms.len() > c.query_terms {
            return Err(MailError::InvalidArguments);
        }
    }
    if terms.is_empty() {
        return Err(MailError::InvalidArguments);
    }
    Ok(terms.join(" AND "))
}

fn sidecar(c: &IndexConfig, suffix: &str) -> PathBuf {
    let mut name = c.database_file.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}
fn acquire_lock(c: &IndexConfig) -> Result<IndexLock, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(sidecar(c, ".lock"))
        .map_err(|_| "cannot open index lock")?;
    file.try_lock()
        .map_err(|_| "index is in use; stop MCP before rebuilding or starting another writer")?;
    Ok(IndexLock(file))
}
impl Index {
    /// Offline operator action. Remove only derived index data; retain its encryption key.
    pub async fn rebuild(config: IndexConfig) -> Result<(), String> {
        config.validate()?;
        tokio::task::spawn_blocking(move || {
            let parent = config
                .database_file
                .parent()
                .ok_or("invalid index database path")?;
            std::fs::create_dir_all(parent).map_err(|_| "cannot create index directory")?;
            let _lock = acquire_lock(&config)?;
            rebuild::remove_cache(&config)
        })
        .await
        .map_err(|_| "index rebuild task failed")?
    }
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
