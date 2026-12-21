//! Bounded, read-only arrival scans. No search-index or MIME extraction dependency.
use super::*;
use crate::events::{Scan, Watch};
use std::collections::BTreeMap;

async fn boundary(session: &mut Connection, folder: &str) -> Result<(u32, u32), MailError> {
    let m = session.examine(folder).await.map_err(unavailable)?;
    let required = |n: Option<u32>| n.filter(|v| *v != 0).ok_or(MailError::Unavailable);
    Ok((required(m.uid_validity)?, required(m.uid_next)?))
}

impl MailAdapter {
    pub(crate) fn event_folder(&self, search: &SearchInput) -> Result<String, MailError> {
        search_filters_configured(search, &self.limits.settings, HeaderMatch::Imap)?;
        self.references.folder(search.folder_ref.as_deref())
    }

    pub(crate) async fn event_baseline(&self, folder: &str) -> Result<(u32, u32), MailError> {
        self.event_read(async {
            let mut session = self.connect().await?;
            boundary(&mut session, folder).await
        })
        .await
    }

    async fn event_read<T>(
        &self,
        future: impl Future<Output = Result<T, MailError>>,
    ) -> Result<T, MailError> {
        tokio::time::timeout(self.limits.deadline, async {
            let _guard = self.write_gate.read().await;
            self.bounded(future).await
        })
        .await
        .map_err(|_| MailError::Unavailable)?
    }

    pub(crate) async fn event_scan(
        &self,
        folder: &str,
        watches: &[Watch],
    ) -> Result<Scan, MailError> {
        self.event_read(async {
            let mut session = self.connect().await?;
            let (generation, ceiling) = boundary(&mut session, folder).await?;
            let limits = &self.limits.settings;
            let low = watches
                .iter()
                .filter(|w| w.generation == generation)
                .map(|w| w.next)
                .min()
                .unwrap_or(ceiling);
            let mut scan = Scan {
                generation,
                ceiling,
                next: ceiling,
                items: vec![],
            };
            if low >= ceiling {
                return Ok(scan);
            }
            scan.next = ceiling.min(low.saturating_add(limits.scan_range));
            let mut searches = BTreeMap::<String, Vec<i64>>::new();
            for w in watches
                .iter()
                .filter(|w| w.generation == generation && w.next < scan.next)
            {
                let (filters, _) = search_filters_configured(&w.search, limits, HeaderMatch::Imap)?;
                searches.entry(filters).or_default().push(w.seq);
            }
            // Share identical predicates and fetch each matching header only once.
            let mut hits = BTreeMap::<u32, Vec<i64>>::new();
            for (filter, ids) in searches {
                let command = format!("CHARSET UTF-8 UID {low}:{} {filter}", scan.next - 1);
                for uid in session.uid_search(command).await.map_err(unavailable)? {
                    if (low..scan.next).contains(&uid) {
                        hits.entry(uid).or_default().extend(&ids);
                    }
                }
            }
            if hits.is_empty() {
                return Ok(scan);
            }
            if let Some(&first_unprocessed) = hits.keys().nth(limits.fetch_batch) {
                scan.next = first_unprocessed;
            }
            let set = hits
                .keys()
                .take(limits.fetch_batch)
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let query = format!(
                "(UID INTERNALDATE BODY.PEEK[HEADER]<0.{}>)",
                limits.header_bytes
            );
            for entry in fetch(&mut session, &set, &query)
                .await
                .map_err(unavailable)?
            {
                let uid = entry
                    .uid
                    .filter(|uid| *uid < scan.next)
                    .ok_or(MailError::Unavailable)?;
                let matching = hits.remove(&uid).ok_or(MailError::Unavailable)?;
                let header = entry
                    .header()
                    .filter(|h| h.len() <= limits.header_bytes)
                    .ok_or(MailError::Unavailable)?;
                let envelope = mime::envelope(header);
                let message = SearchMessage {
                    message_ref: self.references.sign(Reference::Message {
                        folder: folder.into(),
                        generation,
                        uid,
                    }),
                    sender: envelope.sender,
                    subject: envelope.subject,
                    received_at: entry.internal_date().map(|d| d.to_rfc3339()),
                    snippet: None,
                    details: None,
                };
                scan.items.push((uid, message, matching));
            }
            scan.items.sort_by_key(|item| item.0);
            Ok(scan)
        })
        .await
    }
}
