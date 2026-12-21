//! Index integration owns live validation; SQLite never authorizes mailbox access.
use super::*;
use crate::index::{Document, Index, Search};
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

// Keep only fixed codes and counts. Flush even when a batch stops early.
#[derive(Default)]
struct ExtractionFailures(BTreeMap<&'static str, u64>);

impl ExtractionFailures {
    fn record(&mut self, reason: &'static str) {
        *self.0.entry(reason).or_default() += 1;
        obs::metrics().event("index_extraction_failure", reason);
    }
}

impl Drop for ExtractionFailures {
    fn drop(&mut self) {
        for (&reason, &count) in &self.0 {
            let message = match reason {
                "header_response" => {
                    "Could not process the Bridge header and BODYSTRUCTURE response. Check IMAP compatibility."
                }
                "part_response" => "Could not process the Bridge text part response.",
                "structure_missing" => "Bridge returned no usable BODYSTRUCTURE.",
                _ => "Index extraction failed. Affected entries will be retried.",
            };
            tracing::warn!(
                event = "index_extraction_failure",
                workload = "index",
                outcome = reason,
                result_count = count,
                message,
            );
        }
    }
}

// Both the outer read deadline and the inner mail deadline can cancel extraction.
// Replace the default only when a specific operation actually returns an error.
struct ExtractionReason(&'static str);

enum Extracted {
    Full(Document),
    Headers(Envelope),
}

impl ExtractionReason {
    fn error(&mut self, code: &'static str, error: MailError) -> MailError {
        self.0 = code;
        error
    }

    fn unavailable(&mut self, code: &'static str) -> MailError {
        self.error(code, MailError::Unavailable)
    }

    fn fetch_error(
        &mut self,
        response: &'static str,
        error: async_imap::error::Error,
    ) -> MailError {
        use async_imap::error::Error;
        // Parser errors can contain the complete response, including mail.
        // Only inspect typed variants, never format or search the error text.
        let code = match error {
            Error::Io(e) => match e
                .get_ref()
                .and_then(|e| e.downcast_ref::<wire::WireFailure>())
            {
                Some(guard) => guard.0,
                // async-imap also uses Other for decoding and buffer errors.
                None if e.kind() == io::ErrorKind::Other => response,
                None => "fetch_io",
            },
            Error::Parse(_) => response,
            Error::ConnectionLost => "fetch_io",
            Error::Bad(_) | Error::No(_) => "fetch_rejected",
            _ => "fetch_other",
        };
        self.unavailable(code)
    }
}

// Coalesce bursts without spawning extra workers. Overflow is covered by the
// normal mailbox scan, which also handles virtual views and delayed delivery.
#[derive(Default)]
pub(super) struct FolderRefresh {
    pending: std::sync::Mutex<std::collections::VecDeque<String>>,
    wake: tokio::sync::Notify,
}

impl FolderRefresh {
    pub(super) fn request(&self, folders: impl IntoIterator<Item = String>) {
        let mut pending = self.pending.lock().unwrap();
        for folder in folders {
            if pending.len() < 64 && !pending.contains(&folder) {
                pending.push_back(folder);
            }
        }
        self.wake.notify_one();
    }

    pub(super) fn pop(&self) -> Option<String> {
        self.pending.lock().unwrap().pop_front()
    }
}

impl MailAdapter {
    async fn refresh_folder(&self, folder: String) {
        if self
            .index_folder(&self.index.worker_view(), folder)
            .await
            .is_err()
        {
            tracing::warn!("Targeted index refresh incomplete; regular synchronization will retry");
        }
    }

    async fn wait_for_cycle(&self, interval: Duration) {
        let next = tokio::time::Instant::now() + interval;
        loop {
            if tokio::time::Instant::now() >= next {
                return;
            }
            if let Some(folder) = self.refresh.pop() {
                self.refresh_folder(folder).await;
            } else {
                tokio::select! {
                    _ = tokio::time::sleep_until(next) => return,
                    _ = self.refresh.wake.notified() => (),
                }
            }
        }
    }

    pub async fn run_indexer(self, shutdown: CancellationToken) {
        obs::BACKGROUND
            .scope(true, self.run_indexer_inner(shutdown))
            .await;
    }
    async fn run_indexer_inner(self, shutdown: CancellationToken) {
        let index = self.index.clone();
        loop {
            let mut operation = obs::Operation::new("index_cycle");
            let cycle = tokio::select! {
                _ = shutdown.cancelled() => return,
                result = self.index_cycle(&index).instrument(operation.span.clone()) => result,
            };
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = index.publish_cycle_status(cycle.is_err()) => (),
            }
            operation.finish(
                cycle
                    .as_ref()
                    .map(|_| "ok")
                    .unwrap_or_else(|e| obs::outcome(e.code())),
            );
            if cycle.is_ok() {
                obs::metrics().value(
                    "index",
                    "last_cycle_success_timestamp_seconds",
                    chrono::Utc::now().timestamp(),
                );
            }
            drop(operation);
            if cycle.is_err() && cycle != Err(MailError::IndexStorageFull) {
                tracing::warn!("Search index synchronization incomplete; retrying");
            }
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = self.wait_for_cycle(Duration::from_secs(index.config.poll_seconds)) => (),
            }
        }
    }

    // Keep the lock before the semaphore everywhere. Starting this deadline
    // first also bounds searches queued behind a writer.
    async fn index_read<T>(
        &self,
        future: impl Future<Output = Result<T, MailError>>,
    ) -> Result<T, MailError> {
        tokio::time::timeout(self.limits.deadline, async {
            let _guard = obs::wait("index_read_lock", self.write_gate.read()).await;
            future.await
        })
        .await
        .map_err(|_| MailError::Unavailable)?
    }

    pub(crate) async fn index_cycle(&self, index: &Arc<Index>) -> Result<(), MailError> {
        let names = self
            .index_read(async {
                let folders = self.list_folders().await?;
                let names = folders
                    .folders
                    .iter()
                    .map(|f| self.references.folder(Some(&f.folder_ref)))
                    .collect::<Result<Vec<_>, _>>()?;
                index.worker_view().prune_folders(names.clone()).await?;
                Ok(names)
            })
            .await?;
        let mut failure = None;
        for folder in names {
            // Service one priority request between folders during a long scan.
            if let Some(priority) = self.refresh.pop()
                && priority != folder
            {
                self.refresh_folder(priority).await;
            }
            if let Err(error) = self.index_folder(&index.worker_view(), folder).await {
                failure = Some(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    async fn index_folder(&self, index: &Arc<Index>, folder: String) -> Result<(), MailError> {
        let (generation, upper, mut next, mut fresh) = self
            .index_read(async {
                let (generation, upper, exists) = self
                    .bounded(async {
                        let mut session = self.connect().await?;
                        let mailbox = session.examine(&folder).await.map_err(unavailable)?;
                        Ok((
                            mailbox
                                .uid_validity
                                .filter(|g| *g > 0)
                                .ok_or(MailError::Unavailable)?,
                            mailbox
                                .uid_next
                                .ok_or(MailError::Unavailable)?
                                .saturating_sub(1),
                            mailbox.exists,
                        ))
                    })
                    .await?;
                let next = index
                    .prepare_folder(folder.clone(), generation, upper, exists)
                    .await?;
                if exists == 0 {
                    index
                        .finish_range(folder.clone(), generation, 1, u32::MAX, Vec::new())
                        .await?;
                    return Ok((generation, upper, 0, upper));
                }
                let fresh = index.fresh_boundary(folder.clone(), generation).await?;
                Ok((generation, upper, next, fresh))
            })
            .await?;
        // Fresh arrivals get a separate bounded pass, without resetting historical progress.
        for _ in 0..index.config.batches_per_cycle {
            if fresh >= upper {
                break;
            }
            let low = fresh + 1;
            let high = fresh.saturating_add(index.config.batch_size).min(upper);
            let uids = self
                .index_range(index, &folder, generation, low, high)
                .await?;
            self.index_read(index.finish_fresh_range(folder.clone(), generation, low, high, uids))
                .await?;
            fresh = high;
        }
        for _ in 0..index.config.batches_per_cycle {
            if next == 0 {
                break;
            }
            let low = next.saturating_sub(index.config.batch_size - 1).max(1);
            let uids = self
                .index_range(index, &folder, generation, low, next)
                .await?;
            self.index_read(index.finish_range(folder.clone(), generation, low, next, uids))
                .await?;
            next = low.saturating_sub(1);
            let _ = index.publish_status(false).await;
        }
        Ok(())
    }
    async fn index_range(
        &self,
        index: &Arc<Index>,
        folder: &str,
        generation: u32,
        low: u32,
        high: u32,
    ) -> Result<Vec<u32>, MailError> {
        // Capture folder membership and INTERNALDATE independently of MIME.
        // A malformed body must not hide an otherwise browsable message.
        let (dates, known) = self
            .index_read(async {
                let dates = self
                    .bounded(async {
                        let mut session = self.connect().await?;
                        check_generation(&mut session, folder, generation).await?;
                        let mut dates = BTreeMap::new();
                        for entry in
                            fetch(&mut session, &format!("{low}:{high}"), "(UID INTERNALDATE)")
                                .await
                                .map_err(unavailable)?
                        {
                            let uid = entry
                                .uid
                                .filter(|uid| (low..=high).contains(uid))
                                .ok_or(MailError::Unavailable)?;
                            if dates
                                .insert(uid, entry.internal_date().map(|d| d.timestamp()))
                                .is_some()
                            {
                                return Err(MailError::Unavailable);
                            }
                        }
                        Ok(dates)
                    })
                    .await?;
                let known = index
                    .known(folder.to_owned(), generation, low, high)
                    .await?;
                Ok((dates, known))
            })
            .await?;
        let known: std::collections::HashSet<_> = known.into_iter().collect();
        let mut failures = ExtractionFailures::default();
        let mut consecutive_failures = 0;
        for (uid, &received_at) in dates.iter().rev() {
            if known.contains(uid) {
                continue;
            }
            let mut reason = ExtractionReason("deadline");
            let document = self
                .index_read(async {
                    // A write may have invalidated this folder since enumeration.
                    index.fresh_boundary(folder.to_owned(), generation).await?;
                    match self
                        .index_document(folder, generation, *uid, received_at, index, &mut reason)
                        .await
                    {
                        Ok(document) => Ok(Extracted::Full(document)),
                        Err(MailError::Unavailable)
                            if matches!(reason.0, "header_response" | "structure_missing") =>
                        {
                            // Drop the failed parser/session before retrying. The same outer
                            // index_read deadline and write gate cover both connections.
                            self.recover_headers(folder, generation, *uid)
                                .await
                                .map(Extracted::Headers)
                        }
                        Err(error) => Err(error),
                    }
                })
                .await;
            // Commit separately so even a timed-out extraction can be recorded.
            // Each SQL operation checks the worker revision: a write between
            // extraction and commit must not let stale work advance the cache.
            let succeeded = match document {
                Ok(Extracted::Full(document)) => {
                    self.index_read(index.put(folder.to_owned(), generation, document))
                        .await?;
                    #[cfg(test)]
                    crate::mail::interrupt_at("index-put");
                    true
                }
                Ok(Extracted::Headers(headers)) => {
                    self.index_read(index.incomplete(
                        folder.to_owned(),
                        generation,
                        *uid,
                        received_at,
                        Some(headers),
                    ))
                    .await?;
                    failures.record(reason.0);
                    // Recovery made progress. Do not stop a batch of recoverable messages.
                    true
                }
                Err(
                    error @ (MailError::StaleReference
                    | MailError::IndexUnavailable
                    | MailError::IndexStorageFull),
                ) => {
                    return Err(error);
                }
                Err(error) => {
                    self.index_read(index.incomplete(
                        folder.to_owned(),
                        generation,
                        *uid,
                        received_at,
                        None,
                    ))
                    .await?;
                    failures.record(if error == MailError::MessageNotFound {
                        "message_missing"
                    } else {
                        reason.0
                    });
                    false
                }
            };
            consecutive_failures = if succeeded {
                0
            } else {
                consecutive_failures + 1
            };
            let _ = index.publish_status(false).await;
            if consecutive_failures >= index.config.max_consecutive_failures {
                return Err(MailError::Unavailable);
            }
            tokio::task::yield_now().await;
        }
        Ok(dates.into_keys().collect())
    }
    async fn recover_headers(
        &self,
        folder: &str,
        generation: u32,
        uid: u32,
    ) -> Result<Envelope, MailError> {
        self.bounded(async {
            let mut session = self.connect().await?;
            check_generation(&mut session, folder, generation).await?;
            let limit = self.limits.settings.header_bytes;
            let query = format!("(UID BODY.PEEK[HEADER]<0.{limit}>)");
            let entry = fetch_one(&mut session, uid, &query).await?;
            let raw = entry
                .header()
                .filter(|h| h.len() <= limit)
                .ok_or(MailError::Unavailable)?;
            let headers = mime::envelope(raw);
            if headers.sender.is_none()
                && headers.subject.is_none()
                && headers.recipients.is_empty()
            {
                return Err(MailError::Unavailable);
            }
            Ok(headers)
        })
        .await
    }

    async fn index_document(
        &self,
        folder: &str,
        generation: u32,
        uid: u32,
        received_at: Option<i64>,
        index: &Index,
        reason: &mut ExtractionReason,
    ) -> Result<Document, MailError> {
        self.bounded(async {
            let mut session = self
                .connect()
                .await
                .map_err(|e| reason.error("connect", e))?;
            check_generation(&mut session, folder, generation)
                .await
                .map_err(|e| reason.error("examine", e))?;
            let header_bytes = self.limits.settings.header_bytes;
            let query = format!("(UID BODYSTRUCTURE BODY.PEEK[HEADER]<0.{header_bytes}>)");
            let entry = fetch_one_with(&mut session, uid, &query, |e| {
                reason.fetch_error("header_response", e)
            })
            .await?;
            let headers = entry
                .header()
                .ok_or_else(|| reason.unavailable("header_missing"))?;
            if headers.len() > header_bytes {
                return Err(reason.unavailable("header_limit"));
            }
            let envelope = mime::envelope(headers);
            let (parts, has_attachments) = mime::index_parts(
                entry
                    .bodystructure()
                    .ok_or_else(|| reason.unavailable("structure_missing"))?,
                &self.limits.settings,
            )
            .map_err(|e| reason.error("mime_structure_limit", e))?;
            let mut body = String::new();
            let mut truncated = headers.len() == header_bytes;
            let mut remaining = index.config.fetch_bytes;
            for part in parts {
                if remaining == 0 || body.len() >= index.config.output_bytes {
                    truncated = true;
                    break;
                }
                let path = part.path_string();
                let count = (part.size as usize).min(remaining);
                if count == 0 {
                    continue;
                }
                let mime_query = format!("BODY.PEEK[{path}.MIME]<0.{header_bytes}>");
                let body_query = format!("BODY.PEEK[{path}]<0.{count}>");
                let query = format!("(UID {mime_query} {body_query})");
                let entry = fetch_one_with(&mut session, uid, &query, |e| {
                    reason.fetch_error("part_response", e)
                })
                .await?;
                let headers = entry
                    .section(&SectionPath::Part(
                        part.path.clone(),
                        Some(MessageSection::Mime),
                    ))
                    .ok_or_else(|| reason.unavailable("mime_header_missing"))?;
                let bytes = entry
                    .section(&SectionPath::Part(part.path, None))
                    .ok_or_else(|| reason.unavailable("body_missing"))?;
                if bytes.len() > count || headers.len() > header_bytes {
                    return Err(reason.unavailable("part_limit"));
                }
                remaining = remaining.saturating_sub(bytes.len());
                let (decoded, partial) =
                    mime::text_checked(headers, bytes, index.config.output_bytes - body.len())
                        .map_err(|e| reason.error("text_decode", e))?;
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(&decoded);
                truncated |= partial
                    || bytes.len() < part.size as usize
                    || headers.len() == header_bytes
                    || body.len() > index.config.output_bytes;
                crate::index::truncate(&mut body, index.config.output_bytes);
            }
            Ok(Document {
                received_at,
                uid,
                subject: envelope.subject.unwrap_or_default(),
                sender: envelope.sender.unwrap_or_default(),
                recipients: envelope.recipients.join(" "),
                body,
                truncated,
                has_attachments,
            })
        })
        .await
    }

    pub async fn search(&self, input: SearchInput) -> Result<SearchResult, MailError> {
        // Keep the large IMAP future out of each enclosing HTTP dispatch frame.
        self.index_read(Box::pin(self.search_index_locked(input)))
            .await
    }

    async fn search_index_locked(&self, input: SearchInput) -> Result<SearchResult, MailError> {
        let index = &self.index;
        let folder = match (input.folder_role, input.folder_ref.as_deref()) {
            (Some(_), Some(_)) => {
                return Err(MailError::InvalidField(
                    "folder_role",
                    "Use either folder_role or folder_ref.",
                ));
            }
            (Some(role), None) => writing::SYSTEM_FOLDERS
                .iter()
                .find(|(candidate, _)| *candidate == role)
                .map(|(_, name)| (*name).to_owned())
                .ok_or(MailError::Unavailable)?,
            (None, reference) => self.references.folder(reference)?,
        };
        // Bridge FROM can also match display names. Compare the decoded fields
        // ourselves, and leave the remaining live predicates to IMAP.
        let (filters, limit) =
            search_filters_configured(&input, &self.limits.settings, HeaderMatch::Decoded)?;
        let query = input.query;
        let sort = match (input.sort, query.is_some()) {
            (Some(SearchSort::Relevance), false) => {
                return Err(MailError::InvalidField(
                    "sort",
                    "Relevance requires a query. Supply query or use received_desc.",
                ));
            }
            (Some(sort), _) => sort,
            (None, true) => SearchSort::Relevance,
            (None, false) => SearchSort::ReceivedDesc,
        };
        let terms = (
            &folder,
            &query,
            &filters,
            &input.sender,
            &input.subject,
            sort,
        );
        // Keep the original cursor binding when no attachment filter is supplied.
        let encoded = match input.has_attachments {
            None => serde_json::to_vec(&terms),
            Some(required) => serde_json::to_vec(&(terms, required)),
        }
        .map_err(unavailable)?;
        let binding: [u8; 32] = Sha256::digest(encoded).into();
        let digest = STANDARD_NO_PAD.encode(binding);
        let previous = input
            .cursor
            .as_deref()
            .map(|c| self.references.verify_cursor(c, &binding))
            .transpose()?;
        if previous
            .as_ref()
            .is_some_and(|c| c.nonce != index.cursor_nonce())
        {
            return Err(MailError::CursorExpired);
        }
        self.bounded(async {
            // Every page requires live mailbox access, even if SQLite already has cached text.
            let mut session = self.connect().await?;
            if input.folder_role.is_some()
                && !self.folders_checked(&mut session).await?.contains(&folder)
            {
                return Err(MailError::InvalidField(
                    "folder_role",
                    "This folder is unavailable. Use mail_list_folders to select an available folder.",
                ));
            }
            let mailbox = session.examine(&folder).await.map_err(unavailable)?;
            let generation = mailbox
                .uid_validity
                .filter(|g| *g > 0)
                .ok_or(MailError::Unavailable)?;
            let search = Search {
                folder: folder.clone(),
                generation,
                filter: digest,
                sender: input.sender.map(|s| s.to_lowercase()),
                subject: input.subject.map(|s| s.to_lowercase()),
                query,
                sort,
                upper_uid: mailbox
                    .uid_next
                    .filter(|n| *n > 0)
                    .ok_or(MailError::Unavailable)?
                    - 1,
                exists: mailbox.exists,
            };
            let (id, mut position) = match previous {
                Some(c) if c.generation == generation => (c.session, Some(c.position)),
                Some(_) => return Err(MailError::StaleReference),
                None => (index.snapshot(&search).await?, None),
            };
            let limits = &self.limits.settings;
            let count = if search.query.is_some() {
                limits.text_scan_range
            } else {
                limits.scan_range as usize
            };
            let mut hits = Vec::with_capacity(limit);
            let mut unknown_skipped = 0;
            let mut rounds = limits.search_rounds;
            let (coverage, continuation) = loop {
                let snapshot = index.page(&search, id, position, count).await?;
                if snapshot.items.is_empty() {
                    break (snapshot.coverage, None);
                }
                let set = snapshot
                    .items
                    .iter()
                    .filter(|c| c.check_live)
                    .map(|c| c.uid.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                let live = if set.is_empty() {
                    Default::default()
                } else {
                    session
                        .uid_search(format!("CHARSET UTF-8 UID {set} {filters}"))
                        .await
                        .map_err(unavailable)?
                };
                rounds -= 1;

                // Consume trailing nonmatches too, but never advance past
                // the first live candidate that won't fit on this page.
                let mut selected = Vec::new();
                let mut more = snapshot.more;
                for candidate in &snapshot.items {
                    if candidate.check_live && live.contains(&candidate.uid) {
                        if hits.len() + selected.len() == limit {
                            more = true;
                            break;
                        }
                        selected.push(candidate.uid);
                    }
                    position = Some(candidate.position);
                }
                // Only count unknowns after all live predicates pass. Filtering
                // here lets the next bounded round refill a sparse page.
                let batch = self.search_headers(&mut session, &search, &selected).await?;
                if !batch.is_empty() {
                    let uids = batch.iter().map(|(uid, _)| *uid).collect();
                    let hints = index.search_hints(&search, uids).await?;
                    for ((uid, mut message), hint) in batch.into_iter().zip(hints) {
                        (message.has_attachments, message.header_only) = hint;
                        if let Some(required) = input.has_attachments {
                            let Some(present) = message.has_attachments else {
                                unknown_skipped += 1;
                                continue;
                            };
                            if present != required {
                                continue;
                            }
                        }
                        hits.push((uid, message));
                    }
                }
                if !more {
                    break (snapshot.coverage, None);
                }
                // A UID can vanish between SEARCH and FETCH. Resume from the
                // last examined candidate, using the same round budget.
                if hits.len() == limit || rounds == 0 {
                    break (snapshot.coverage, position);
                }
            };
            let (uids, mut messages): (Vec<_>, Vec<_>) = hits.into_iter().unzip();
            if search.query.is_some() && !uids.is_empty() {
                let snippets = index.snippets(&search, uids).await?;
                for (message, snippet) in messages.iter_mut().zip(snippets) {
                    message.snippet = snippet.filter(|s| !s.trim().is_empty());
                }
            }
            let next_cursor = if let Some(position) = continuation {
                Some(self.references.sign_cursor(crate::mail::refs::Cursor {
                    generation,
                    nonce: index.cursor_nonce(),
                    session: id,
                    position,
                }, &binding))
            } else {
                index.close_snapshot(id).await?;
                None
            };
            Ok(SearchResult {
                sort,
                messages,
                next_cursor,
                attachment_unknown_skipped: (unknown_skipped > 0).then_some(unknown_skipped),
                index: coverage,
            })
        })
        .await
    }

    async fn search_headers(
        &self,
        session: &mut Connection,
        search: &Search,
        selected: &[u32],
    ) -> Result<Vec<(u32, SearchMessage)>, MailError> {
        let header_bytes = self.limits.settings.header_bytes;
        let query = format!("(UID FLAGS INTERNALDATE BODY.PEEK[HEADER]<0.{header_bytes}>)");
        let mut hits = Vec::with_capacity(selected.len());
        for batch in selected.chunks(self.limits.settings.fetch_batch) {
            let set = batch
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let mut fetched = BTreeMap::new();
            for entry in fetch(session, &set, &query).await.map_err(unavailable)? {
                let uid = entry.uid.ok_or(MailError::Unavailable)?;
                if !batch.contains(&uid) || fetched.insert(uid, entry).is_some() {
                    return Err(MailError::Unavailable);
                }
            }
            // IMAP can return a different order or lose a UID after SEARCH.
            for &uid in batch {
                let Some(entry) = fetched.remove(&uid) else {
                    continue;
                };
                let headers = entry.header().ok_or(MailError::Unavailable)?;
                if headers.len() > header_bytes {
                    return Err(MailError::Unavailable);
                }
                let envelope = mime::envelope(headers);
                if !search.matches_headers(envelope.sender.as_deref(), envelope.subject.as_deref())
                {
                    continue;
                }
                hits.push((
                    uid,
                    SearchMessage {
                        message_ref: self.references.sign(Reference::Message {
                            folder: search.folder.clone(),
                            generation: search.generation,
                            uid,
                        }),
                        sender: envelope.sender,
                        subject: envelope.subject,
                        received_at: entry.internal_date().map(|d| d.to_rfc3339()),
                        snippet: None,
                        unread: !entry
                            .flags()
                            .any(|f| matches!(f, async_imap::types::Flag::Seen)),
                        starred: entry
                            .flags()
                            .any(|f| matches!(f, async_imap::types::Flag::Flagged)),
                        has_attachments: None,
                        header_only: false,
                    },
                ));
            }
        }
        Ok(hits)
    }
}
