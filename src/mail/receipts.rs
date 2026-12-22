//! The process-exclusive state connection serializes lookups and reservations.
//! Each INSERT/UPDATE commits with synchronous=FULL before returning to SMTP.
use super::{MailError, write::SendOutcome};
use crate::{observability as obs, storage::State};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::Sha256;

pub(super) struct ReceiptStore(pub(super) State);
pub(super) struct Receipts<'a>(&'a Connection);

impl ReceiptStore {
    pub async fn run<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Receipts<'_>) -> Result<T, MailError> + Send + 'static,
    ) -> Result<T, MailError> {
        self.0
            .run("receipt_lock", move |db| operation(&Receipts(db)))
            .await
            .map_err(|_| MailError::ReceiptUnavailable)?
    }
}

impl Receipts<'_> {
    pub fn lookup(&self, key: &str, digest: &str) -> Result<Option<SendOutcome>, MailError> {
        let row: Option<(String, String)> = self
            .0
            .query_row(
                "SELECT digest,outcome FROM send_receipts WHERE idempotency_key=?",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| MailError::ReceiptUnavailable)?;
        let Some((saved, outcome)) = row else {
            return Ok(None);
        };
        if saved != digest {
            return Err(MailError::ReceiptConflict);
        }
        Ok(Some(match outcome.as_str() {
            "pending" | "unknown" => SendOutcome::Unknown,
            "accepted" => SendOutcome::Accepted,
            "rejected" => SendOutcome::Rejected,
            _ => return Err(MailError::ReceiptUnavailable),
        }))
    }

    // The caller rechecks the key and rate limit under this same connection lock.
    pub fn begin(&self, key: &str, digest: &str) -> Result<(), MailError> {
        self.persist(
            "INSERT INTO send_receipts(idempotency_key,digest,outcome) VALUES(?1,?2,'pending')",
            key,
            digest,
        )?;
        obs::metrics().receipt_added();
        Ok(())
    }

    pub fn finish(&self, key: &str, outcome: SendOutcome) -> Result<(), MailError> {
        let outcome = match outcome {
            SendOutcome::Accepted => "accepted",
            SendOutcome::Rejected => "rejected",
            SendOutcome::Unknown => "unknown",
        };
        self.persist(
            "UPDATE send_receipts SET outcome=?2 WHERE idempotency_key=?1 AND outcome='pending'",
            key,
            outcome,
        )
    }

    fn persist(&self, sql: &str, key: &str, value: &str) -> Result<(), MailError> {
        obs::metrics().event("receipt_persist", "attempt");
        if !matches!(self.0.execute(sql, params![key, value]), Ok(1)) {
            obs::metrics().event("receipt_persist", "error");
            return Err(MailError::ReceiptUnavailable);
        }
        Ok(())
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

    #[tokio::test]
    async fn large_receipt_history_allows_reservations_and_replay_after_restart() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("state");
        let open = || {
            State::open(
                dir.clone(),
                root.path().join("keys/state-key"),
                "owner".into(),
            )
        };
        let store = ReceiptStore(open().await.unwrap());
        store.0.run("receipt_lock", |db| {
            db.execute(
                "WITH RECURSIVE seq(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM seq WHERE n<11999)
                 INSERT INTO send_receipts
                 SELECT printf('synthetic-key-%05d',n),?,CASE WHEN n=0 THEN 'pending' ELSE 'accepted' END FROM seq",
                ["a".repeat(64)],
            ).unwrap();
        }).await.unwrap();
        store
            .run(|r| {
                assert_eq!(
                    r.lookup("synthetic-key-00000", &"a".repeat(64))?,
                    Some(SendOutcome::Unknown)
                );
                assert_eq!(
                    r.lookup("synthetic-key-11999", &"a".repeat(64))?,
                    Some(SendOutcome::Accepted)
                );
                assert_eq!(
                    r.lookup("synthetic-key-00000", "changed"),
                    Err(MailError::ReceiptConflict)
                );
                r.begin("synthetic-key-12000", &"b".repeat(64))?;
                r.finish("synthetic-key-12000", SendOutcome::Rejected)
            })
            .await
            .unwrap();
        drop(store);
        let reopened = ReceiptStore(open().await.unwrap());
        let result = reopened
            .run(|r| r.lookup("synthetic-key-12000", &"b".repeat(64)))
            .await
            .unwrap();
        assert_eq!(result, Some(SendOutcome::Rejected));
    }

    #[tokio::test]
    async fn cancelled_request_keeps_exclusive_ownership_until_reservation_is_durable() {
        let root = tempfile::tempdir().unwrap();
        let open = || {
            State::open(
                root.path().join("state"),
                root.path().join("keys/state-key"),
                "owner".into(),
            )
        };
        let store = ReceiptStore(open().await.unwrap());
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let held = tokio::spawn(async move {
            store
                .run(move |r| {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    r.begin("synthetic-key-00001", &"a".repeat(64))
                })
                .await
        });
        entered_rx.await.unwrap();
        held.abort();
        assert!(held.await.unwrap_err().is_cancelled());
        assert!(open().await.is_err());
        release_tx.send(()).unwrap();
        let reopened = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Ok(db) = open().await {
                    break ReceiptStore(db);
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let result = reopened
            .run(|r| r.lookup("synthetic-key-00001", &"a".repeat(64)))
            .await
            .unwrap();
        assert_eq!(result, Some(SendOutcome::Unknown));
    }
}
