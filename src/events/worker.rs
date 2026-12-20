use super::{Events, now, obs};
use std::collections::BTreeMap;
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub(super) const INTERVAL: Duration = Duration::from_secs(180);

type Backoff = BTreeMap<String, (Instant, Duration)>;

impl Events {
    pub(crate) async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        obs::EVENTS
            .scope((), async {
                tokio::select! {
                    biased;
                    _=shutdown.cancelled()=>{},
                    _=self.monitor()=>{},
                    _=self.deliveries()=>{},
                }
            })
            .await
    }

    async fn monitor(&self) {
        let mut failures = Backoff::new();
        loop {
            let started = Instant::now();
            if self.poll(&mut failures).await.is_err() {
                obs::metrics().event("mail_scan", "failed");
            }
            tokio::time::sleep_until(started + INTERVAL).await;
        }
    }

    #[cfg(test)]
    pub(super) async fn scan(&self) -> Result<(), ()> {
        self.poll(&mut Backoff::new()).await
    }

    async fn poll(&self, failures: &mut Backoff) -> Result<(), ()> {
        let folders = self.store.watches().await.map_err(|_| ())?;
        obs::metrics().value("events", "folders", folders.len() as i64);
        failures.retain(|folder, _| folders.contains_key(folder));
        for (folder, mut watches) in folders {
            // A missing label must not slow down other folders.
            if failures
                .get(&folder)
                .is_some_and(|(next, _)| *next > Instant::now())
            {
                continue;
            }
            for _ in 0..8 {
                watches.retain(|w| w.expires > now());
                if watches.is_empty() {
                    break;
                }
                let Ok(scan) =
                    obs::stage("event_scan", self.mail.event_scan(&folder, &watches)).await
                else {
                    obs::metrics().event("mail_scan", "failed");
                    let delay = failures
                        .get(&folder)
                        .map_or(INTERVAL * 2, |(_, last)| *last * 2)
                        .min(Duration::from_secs(1800));
                    failures.insert(folder.clone(), (Instant::now() + delay, delay));
                    break;
                };
                failures.remove(&folder);
                let more = scan.next < scan.ceiling;
                let (added, space) = self.store.enqueue(watches, scan).await.map_err(|_| ())?;
                self.queued.notify_one();
                for _ in 0..added {
                    obs::metrics().event("mail_received", "queued");
                }
                if !space {
                    obs::metrics().event("event_store", "full");
                    break;
                }
                if !more {
                    break;
                }
                let Some(current) = self.store.watches().await.map_err(|_| ())?.remove(&folder)
                else {
                    break;
                };
                watches = current;
            }
        }
        Ok(())
    }

    async fn deliveries(&self) {
        loop {
            let delay = match self.deliver_one().await {
                Ok(true) => continue,
                Ok(false) => self.store.next_delay().await.unwrap_or(30),
                Err(_) => 30,
            };
            tokio::select! {
                _=self.queued.notified()=>{},
                _=tokio::time::sleep(Duration::from_secs(delay))=>{},
            }
        }
    }

    pub(super) async fn deliver_one(&self) -> Result<bool, rmcp::ErrorData> {
        // Unsubscribe and key rotation wait for at most one bounded in-flight delivery.
        let _guard = self.delivery.lock().await;
        let Some(mut item) = self.store.pending().await? else {
            return Ok(false);
        };
        let remaining = item.expires - now();
        if remaining <= 0 {
            return Ok(true);
        }
        let body = std::mem::take(&mut item.body);
        let request = item.target.deliver(&self.client, &item.id, body);
        if let Ok(outcome) =
            tokio::time::timeout(Duration::from_millis(remaining as u64), request).await
        {
            self.store.finish(item, outcome).await?;
        }
        Ok(true)
    }
}
