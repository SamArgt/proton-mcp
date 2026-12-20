//! One private SQLCipher connection shared by events and durable send receipts.
mod migrations;
#[cfg(test)]
mod tests;

use crate::observability as obs;
use rusqlite::Connection;
use std::{
    fs::{self, File},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Mutex;

type Error = Box<dyn std::error::Error>;
const INIT_ERROR: &str = "cannot open or migrate state.db; check permissions, disk space, schema, account and matching keys";

struct Database {
    connection: Connection,
    _lock: File,
}

#[derive(Clone)]
pub(crate) struct State(Arc<Mutex<Database>>);

impl State {
    pub(crate) async fn open(dir: PathBuf, key: PathBuf, owner: String) -> Result<Self, String> {
        tokio::task::spawn_blocking(move || {
            open_db(&dir, &key, &owner)
                .map(|db| Self(Arc::new(Mutex::new(db))))
                .map_err(|_| INIT_ERROR.to_owned())
        })
        .await
        .map_err(|_| INIT_ERROR)?
    }

    // Cancellation while waiting drops the waiter. Once dispatched, the blocking
    // job owns both the connection and process lock until the operation finishes.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        stage: &'static str,
        operation: impl FnOnce(&mut Connection) -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        let mut guard = obs::wait(stage, self.0.clone().lock_owned()).await;
        let span = tracing::Span::current();
        tokio::task::spawn_blocking(move || span.in_scope(|| operation(&mut guard.connection)))
            .await
    }
}

fn private(path: &Path, directory: bool) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || (if directory {
            !m.is_dir()
        } else {
            !m.is_file() || m.nlink() != 1
        })
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn present(path: &Path) -> io::Result<bool> {
    match private(path, false) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn lock(dir: &Path) -> io::Result<File> {
    private(dir, true)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("lock"))?;
    file.try_lock().map_err(io::Error::from)?;
    Ok(file)
}

fn connect(path: &Path, key: &Path) -> Result<Connection, Error> {
    private(path, false)?;
    private(key, false)?;
    let bytes = crate::config::read_bounded(key, 64, "state key")?;
    if bytes.len() != 64 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err(INIT_ERROR.into());
    }
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.pragma_update(None, "key", format!("x'{}'", std::str::from_utf8(&bytes)?))?;
    let cipher: String = db.pragma_query_value(None, "cipher_version", |r| r.get(0))?;
    if cipher.is_empty() {
        return Err(INIT_ERROR.into());
    }
    db.execute_batch(
        "PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY; PRAGMA secure_delete=ON;
         PRAGMA synchronous=FULL;",
    )?;
    Ok(db)
}

fn open_db(dir: &Path, key: &Path, owner: &str) -> Result<Database, Error> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let guard = lock(dir)?;
    let path = dir.join("state.db");
    let pending = key.with_file_name("state-key.pending");
    let initialized = present(key)?;
    if !present(&path)? {
        // A published key without its database means durable state was lost.
        if initialized {
            return Err(INIT_ERROR.into());
        }
        crate::guided::ensure_key(&pending)?;
        File::open(key.parent().ok_or(INIT_ERROR)?)?.sync_all()?;
        File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
    }
    let mut db = connect(&path, if initialized { key } else { &pending })?;
    migrations::apply(&mut db, owner, !initialized)?;
    if !initialized {
        // Publish the key only after the database and its directory entry are durable.
        File::open(dir)?.sync_all()?;
        fs::rename(&pending, key)?;
        File::open(key.parent().ok_or(INIT_ERROR)?)?.sync_all()?;
    }
    let count = db.query_row("SELECT count(*) FROM send_receipts", [], |row| row.get(0))?;
    obs::metrics().value("receipts", "count", count);
    Ok(Database {
        connection: db,
        _lock: guard,
    })
}
