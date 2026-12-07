//! Bounded, atomic send receipts. No mail content or identifying headers are persisted.
use super::{MailError, write::SendOutcome};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    digest: String,
    outcome: SendOutcome,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    owner: String,
    entries: BTreeMap<String, Receipt>,
}
pub(super) struct Receipts {
    directory: PathBuf,
    state: State,
    cap: usize,
    healthy: bool,
    _lock: ReceiptLock,
}
struct ReceiptLock(File);
impl Drop for ReceiptLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
impl Receipts {
    pub fn open(directory: PathBuf, owner: String, cap: usize) -> Result<Self, String> {
        if !directory.exists() {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .map_err(|_| "cannot create send receipt directory")?;
        }
        let meta = fs::symlink_metadata(&directory)
            .map_err(|_| "cannot inspect send receipt directory")?;
        if !meta.is_dir()
            || meta.permissions().mode() & 0o077 != 0
            || meta.uid() != unsafe { libc::geteuid() }
        {
            return Err(
                "send receipt directory must be owned by this process user and private (0700)"
                    .into(),
            );
        }
        use std::os::unix::fs::OpenOptionsExt;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(directory.join("lock"))
            .map_err(|_| "cannot open send receipt lock")?;
        lock.try_lock()
            .map_err(|_| "send receipts already in use")?;
        let lock = ReceiptLock(lock);
        let path = directory.join("receipts.json");
        let state = if path.exists() {
            let meta = fs::symlink_metadata(&path).map_err(|_| "cannot inspect send receipts")?;
            if !meta.is_file()
                || meta.permissions().mode() & 0o077 != 0
                || meta.uid() != unsafe { libc::geteuid() }
            {
                return Err("send receipts must be a private regular file".into());
            }
            let raw = crate::config::read_bounded(
                &path,
                cap.saturating_mul(512).saturating_add(1024),
                "send receipts",
            )?;
            let state: State = serde_json::from_slice(&raw).map_err(|_| "invalid send receipts")?;
            if state.owner != owner || state.entries.len() > cap {
                return Err("send receipt account or capacity mismatch".into());
            }
            state
        } else {
            State {
                owner,
                entries: BTreeMap::new(),
            }
        };
        let mut result = Self {
            directory,
            state,
            cap,
            healthy: true,
            _lock: lock,
        };
        result
            .persist()
            .map_err(|_| "cannot persist send receipts")?;
        Ok(result)
    }
    fn persist(&mut self) -> Result<(), MailError> {
        crate::observability::metrics().event("receipt_persist", "attempt");
        crate::observability::metrics().value("receipts", "count", self.state.entries.len() as i64);
        crate::observability::metrics().value("receipts", "limit", self.cap as i64);
        let save = || -> Result<(), ()> {
            let mut file = tempfile::NamedTempFile::new_in(&self.directory).map_err(|_| ())?;
            serde_json::to_writer(&mut file, &self.state).map_err(|_| ())?;
            file.flush()
                .and_then(|_| file.as_file().sync_all())
                .map_err(|_| ())?;
            file.persist(self.directory.join("receipts.json"))
                .map_err(|_| ())?;
            File::open(&self.directory)
                .and_then(|f| f.sync_all())
                .map_err(|_| ())?;
            Ok(())
        };
        if save().is_err() {
            crate::observability::metrics().event("receipt_persist", "error");
            self.healthy = false;
            return Err(MailError::ReceiptUnavailable);
        }
        Ok(())
    }
    pub fn lookup(&self, key: &str, digest: &str) -> Result<Option<SendOutcome>, MailError> {
        if !self.healthy {
            return Err(MailError::ReceiptUnavailable);
        }
        if let Some(record) = self.state.entries.get(key) {
            if record.digest != digest {
                return Err(MailError::ReceiptConflict);
            }
            return Ok(Some(if record.outcome == SendOutcome::Pending {
                SendOutcome::Unknown
            } else {
                record.outcome.clone()
            }));
        }
        Ok(None)
    }
    pub fn begin(&mut self, key: &str, digest: &str) -> Result<Option<SendOutcome>, MailError> {
        crate::observability::metrics().value("receipts", "limit", self.cap as i64);
        if let Some(outcome) = self.lookup(key, digest)? {
            return Ok(Some(outcome));
        }
        if self.state.entries.len() >= self.cap {
            crate::observability::metrics().event("receipts", "full");
            return Err(MailError::ReceiptUnavailable);
        }
        self.state.entries.insert(
            key.into(),
            Receipt {
                digest: digest.into(),
                outcome: SendOutcome::Pending,
            },
        );
        self.persist()?;
        Ok(None)
    }
    pub fn finish(&mut self, key: &str, outcome: SendOutcome) -> Result<(), MailError> {
        self.state
            .entries
            .get_mut(key)
            .ok_or(MailError::ReceiptUnavailable)?
            .outcome = outcome;
        self.persist()
    }
}
pub(super) fn digest(key: &[u8], owner: &str, sender: &str, content: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC key");
    mac.update(b"proton-mcp-send-v1\0");
    mac.update(owner.as_bytes());
    mac.update(&[0]);
    mac.update(sender.as_bytes());
    mac.update(&[0]);
    mac.update(content);
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crash_replay_conflict_cap_and_exclusive_owner() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = Receipts::open(dir.path().join("receipts"), "test-owner".into(), 2).unwrap();
        assert!(Receipts::open(dir.path().join("receipts"), "test-owner".into(), 2).is_err());
        assert_eq!(r.begin("one", "digest").unwrap(), None);
        drop(r);
        let mut r = Receipts::open(dir.path().join("receipts"), "test-owner".into(), 2).unwrap();
        assert_eq!(
            r.begin("one", "digest").unwrap(),
            Some(SendOutcome::Unknown)
        );
        assert_eq!(r.begin("one", "changed"), Err(MailError::ReceiptConflict));
        r.begin("two", "digest2").unwrap();
        r.finish("two", SendOutcome::Accepted).unwrap();
        assert_eq!(
            r.begin("two", "digest2").unwrap(),
            Some(SendOutcome::Accepted)
        );
        assert_eq!(
            r.begin("three", "digest3"),
            Err(MailError::ReceiptUnavailable)
        );
        drop(r);
        assert!(Receipts::open(dir.path().join("receipts"), "other-owner".into(), 2).is_err());
    }
}
