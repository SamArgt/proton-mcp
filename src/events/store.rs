use super::{
    Filters, LIMIT, Scan, Target, Watch, busy, now, obs, unavailable,
    webhook::{self, Outcome},
};
use crate::storage::State;
use rmcp::ErrorData;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::json;
use std::collections::BTreeMap;

const MAX_PENDING: i64 = 4096;
type Result<T> = std::result::Result<T, ErrorData>;

pub(super) struct Store {
    db: State,
    principal: String,
}

pub(super) struct Pending {
    pub id: String,
    pub target: Target,
    pub body: Vec<u8>,
    pub attempts: u32,
    pub expires: i64,
}

impl Store {
    pub(super) async fn open(db: State, principal: String) -> std::result::Result<Self, String> {
        let binding = principal.clone();
        let error = "cannot initialize event subscriptions";
        db.run("event_lock", move |db| {
            // Previous grants end on credential change. Send receipts are account-bound.
            db.execute("DELETE FROM subscriptions WHERE principal<>?", [binding])?;
            // Require a successful scan after restart before delivering old queued metadata.
            db.execute_batch(
                "CREATE TEMP TABLE live (subscription INTEGER PRIMARY KEY, until_ms INTEGER NOT NULL)",
            )
        }).await.map_err(|_| error)?.map_err(|_| error)?;
        Ok(Self { db, principal })
    }

    pub(super) async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        self.db.run("event_lock", move |db| -> rusqlite::Result<T> {
            let tx = db.transaction()?;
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
