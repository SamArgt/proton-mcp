//! Proton-specific writes. No EXPUNGE, CLOSE, Deleted flag, or arbitrary commands.
use super::*;
use crate::mail::{
    compose,
    receipts::{self, ReceiptStore},
    write::*,
};
use async_imap::{
    imap_proto::{RequestId, ResponseCode, rfc4315::UidSetMember},
    types::Flag,
};
use std::time::Instant;
use tokio::io::AsyncWriteExt;

pub(super) struct Writes {
    pub config: WriteConfig,
    pub owner: String,
    pub key: Vec<u8>,
    pub receipts: Option<ReceiptStore>,
    rate: std::sync::Mutex<(Instant, usize, usize)>,
}
impl Writes {
    pub fn rate(&self, send: bool) -> Result<(), MailError> {
        let mut rate = self.rate.lock().map_err(|_| MailError::Unavailable)?;
        if rate.0.elapsed() >= Duration::from_secs(60) {
            *rate = (Instant::now(), 0, 0);
        }
        let (count, limit) = if send {
            (&mut rate.2, self.config.sends_per_minute)
        } else {
            (&mut rate.1, self.config.writes_per_minute)
        };
        if *count >= limit {
            return Err(MailError::RateLimited);
        }
        *count += 1;
        Ok(())
    }
}

/// Bridge's fixed English system names. Keep list and search resolution identical.
pub(super) const SYSTEM_FOLDERS: &[(FolderRole, &str)] = &[
    (FolderRole::Inbox, "INBOX"),
    (FolderRole::Drafts, "Drafts"),
    (FolderRole::Sent, "Sent"),
    (FolderRole::Archive, "Archive"),
    (FolderRole::Trash, "Trash"),
    (FolderRole::Spam, "Spam"),
    (FolderRole::All, "All Mail"),
    (FolderRole::Starred, "Starred"),
];

pub(super) fn folder_kind(name: &str) -> (&'static str, Option<FolderRole>) {
    if let Some(&(role, _)) = SYSTEM_FOLDERS.iter().find(|(_, wire)| *wire == name) {
        let kind = match role {
            FolderRole::All | FolderRole::Starred => "virtual",
            _ => "folder",
        };
        return (kind, Some(role));
    }
    match name {
        "All Drafts" | "All Sent" | "Scheduled" => ("virtual", None),
        n if n.starts_with("Labels/") => ("label", None),
        n if n.starts_with("Folders/") => ("folder", None),
        _ => ("unknown", None),
    }
}
fn quote(value: &str) -> Result<String, MailError> {
    if value.contains(['\r', '\n', '\0']) {
        return Err(MailError::InvalidReference);
    }
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}
impl MailAdapter {
    pub(crate) fn with_writes(
        mut self,
        config: WriteConfig,
        owner: String,
        key: Vec<u8>,
        state: Option<crate::storage::State>,
    ) -> Result<Self, String> {
        config.validate()?;
        if config.permissions.any() && !address(&config.sender) {
            return Err("a valid write.sender is required".into());
        }
        if config.message_bytes.saturating_mul(2).saturating_add(8192)
            > self.limits.settings.wire_bytes
        {
            return Err("write.message_bytes is too large for mail.wire_bytes".into());
        }
        let receipts = if config.permissions.send {
            Some(ReceiptStore(
                state.ok_or("sending requires persistent state")?,
            ))
        } else {
            None
        };
        self.writes = Some(Arc::new(Writes {
            config,
            owner,
            key,
            receipts,
            rate: std::sync::Mutex::new((Instant::now(), 0, 0)),
        }));
        Ok(self)
    }
    fn writes(&self, tool: &str) -> Result<&Writes, MailError> {
        let w = self.writes.as_deref().ok_or(MailError::PermissionDenied)?;
        if !w.config.permissions.allows(tool) {
            return Err(MailError::PermissionDenied);
        }
        Ok(w)
    }
    async fn writable(
        &self,
        session: &mut Connection,
        folder: &str,
        generation: u32,
        uid: u32,
    ) -> Result<Fetch, MailError> {
        let mailbox = session.select(folder).await.map_err(unavailable)?;
        if mailbox.uid_validity != Some(generation) {
            return Err(MailError::StaleReference);
        }
        fetch_one(session, uid, "(UID FLAGS)").await
    }
    async fn supports_move(&self, session: &mut Connection) -> Result<(), MailError> {
        let caps = session.capabilities().await.map_err(unavailable)?;
        if !caps.has_str("MOVE") || !caps.has_str("UIDPLUS") {
            return Err(MailError::UnsupportedOperation);
        }
        Ok(())
    }
    async fn invalidate(&self, folders: Vec<String>) -> Result<(), MailError> {
        self.index.invalidate(folders.clone()).await?;
        // Schedule before mutation so cancellation and partial writes also reconcile.
        // The worker needs the read gate and cannot proceed until this write ends.
        self.refresh.request(folders);
        Ok(())
    }
    pub async fn set_read_state(&self, input: ReadStateInput) -> Result<WriteResult, MailError> {
        self.set_flag(
            "mail_set_read_state",
            input.message_ref,
            input.read,
            "\\Seen",
        )
        .await
    }
    pub async fn set_starred(&self, input: StarredInput) -> Result<WriteResult, MailError> {
        self.set_flag(
            "mail_set_starred",
            input.message_ref,
            input.starred,
            "\\Flagged",
        )
        .await
    }
    async fn set_flag(
        &self,
        tool: &str,
        reference: String,
        value: bool,
        flag: &str,
    ) -> Result<WriteResult, MailError> {
        let w = self.writes(tool)?;
        let (folder, generation, uid) = self.references.message(&reference)?;
        self.write_bounded(async {
            w.rate(false)?;
            let mut session = self.connect().await?;
            let entry = self
                .writable(&mut session, &folder, generation, uid)
                .await?;
            let current = entry.flags().any(|f| {
                matches!(
                    (flag, f),
                    ("\\Seen", Flag::Seen) | ("\\Flagged", Flag::Flagged)
                )
            });
            let mut result = WriteResult::applied(reference);
            if current == value {
                result.outcome = "unchanged";
                return Ok(result);
            }
            // Seen is checked live, and neither flag changes cached message text.
            // Flagged can change membership only in Bridge's Starred view.
            if flag == "\\Flagged" {
                self.invalidate(vec!["Starred".into()]).await?;
            }
            session
                .uid_store(
                    uid.to_string(),
                    format!("{}FLAGS.SILENT ({flag})", if value { "+" } else { "-" }),
                )
                .await
                .map_err(|_| MailError::OutcomeUnknown)?
                .try_collect::<Vec<_>>()
                .await
                .map_err(|_| MailError::OutcomeUnknown)?;
            Ok(result)
        })
        .await
    }
    pub async fn move_message(&self, input: MoveInput) -> Result<WriteResult, MailError> {
        let w = self.writes("mail_move")?;
        let (folder, generation, uid) = self.references.message(&input.message_ref)?;
        let destination = self.references.folder(Some(&input.destination_ref))?;
        // A label reference is not the underlying folder; avoid removing labels accidentally.
        if folder_kind(&folder).0 != "folder"
            || folder_kind(&destination).0 != "folder"
            || destination == "Drafts"
        {
            return Err(MailError::UnsupportedOperation);
        }
        self.write_bounded(async {
            w.rate(false)?;
            let mut session = self.connect().await?;
            let folders = self.folders_checked(&mut session).await?;
            if !folders.contains(&destination) {
                return Err(MailError::InvalidReference);
            }
            self.writable(&mut session, &folder, generation, uid)
                .await?;
            if folder == destination {
                let mut r = WriteResult::applied(input.message_ref);
                r.outcome = "unchanged";
                return Ok(r);
            }
            self.supports_move(&mut session).await?;
            self.invalidate(vec![folder, destination.clone()]).await?;
            let (g, u) = mapped(&mut session, "MOVE", uid, &destination).await?;
            Ok(WriteResult::applied(self.references.sign(
                Reference::Message {
                    folder: destination,
                    generation: g,
                    uid: u,
                },
            )))
        })
        .await
    }
    pub async fn update_labels(&self, input: LabelsInput) -> Result<WriteResult, MailError> {
        let w = self.writes("mail_update_labels")?;
        let (folder, generation, uid) = self.references.message(&input.message_ref)?;
        if folder_kind(&folder).0 != "folder"
            || (!input.remove.is_empty() && matches!(folder.as_str(), "Trash" | "Drafts"))
        {
            return Err(MailError::UnsupportedOperation);
        }
        if input.add.len() + input.remove.len() == 0
            || input.add.len() + input.remove.len() > w.config.labels
        {
            return Err(MailError::InvalidArguments);
        }
        let mut labels = Vec::new();
        for (remove, refs) in [(false, &input.add), (true, &input.remove)] {
            for reference in refs {
                let name = self.references.folder(Some(reference))?;
                if folder_kind(&name).0 != "label" || labels.iter().any(|(_, n)| n == &name) {
                    return Err(MailError::InvalidArguments);
                }
                labels.push((remove, name));
            }
        }
        self.write_bounded(async {
            w.rate(false)?;
            let mut session = self.connect().await?;
            let folders = self.folders_checked(&mut session).await?;
            if labels.iter().any(|(_, name)| !folders.contains(name)) {
                return Err(MailError::InvalidReference);
            }
            self.supports_move(&mut session).await?;
            self.writable(&mut session, &folder, generation, uid)
                .await?;
            self.invalidate(
                labels
                    .iter()
                    .map(|(_, n)| n.clone())
                    .chain([folder.clone()])
                    .collect(),
            )
            .await?;
            let mut result = WriteResult::applied(input.message_ref);
            let (mut current_generation, mut current_uid) = (generation, uid);
            for (remove, label) in labels {
                // COPYUID identifies exactly this message in the label view, including if already present.
                let operation = async {
                    self.writable(&mut session, &folder, current_generation, current_uid)
                        .await?;
                    let (g, u) = mapped(&mut session, "COPY", current_uid, &label).await?;
                    if remove {
                        self.writable(&mut session, &label, g, u).await?;
                        (current_generation, current_uid) =
                            mapped(&mut session, "MOVE", u, &folder).await?;
                        result.message_ref = self.references.sign(Reference::Message {
                            folder: folder.clone(),
                            generation: current_generation,
                            uid: current_uid,
                        });
                    }
                    Ok::<_, MailError>(())
                }
                .await;
                if operation.is_err() {
                    result.outcome = "partial";
                    return Ok(result);
                }
            }
            Ok(result)
        })
        .await
    }
    async fn draft_view(
        &self,
        session: &mut Connection,
        reference: &str,
    ) -> Result<(DraftView, bool), MailError> {
        let w = self
            .writes
            .as_deref()
            .ok_or(MailError::UnsupportedOperation)?;
        let (folder, generation, uid) = self.references.message(reference)?;
        if folder != "Drafts" {
            return Err(MailError::UnsupportedOperation);
        }
        check_generation(session, &folder, generation).await?;
        let max = w
            .config
            .message_bytes
            .saturating_mul(2)
            .saturating_add(8192);
        let entry = fetch_one(
            session,
            uid,
            &format!("(UID FLAGS RFC822.SIZE BODY.PEEK[]<0.{}>)", max + 1),
        )
        .await?;
        let raw = entry.body().ok_or(MailError::Unavailable)?;
        if raw.len() > max || entry.size != Some(raw.len() as u32) {
            return Err(MailError::UnsupportedOperation);
        }
        // Stalwart derives this keyword from the body. The MIME decoder below
        // still rejects attachments, irrespective of any server flags.
        if entry.flags().any(|flag| match flag {
            Flag::Seen | Flag::Draft | Flag::Flagged | Flag::Recent => false,
            Flag::Custom(name) => !name.eq_ignore_ascii_case("$hasnoattachment"),
            _ => true,
        }) {
            return Err(MailError::UnsupportedOperation);
        }
        let starred = entry.flags().any(|f| matches!(f, Flag::Flagged));
        let content = compose::decode(raw, &w.config, &w.config.sender)?;
        let revision = receipts::digest(&w.key, &w.owner, reference, raw);
        let seen = entry.flags().any(|f| matches!(f, Flag::Seen));
        Ok((
            DraftView {
                starred,
                message_ref: reference.into(),
                revision,
                content,
            },
            seen,
        ))
    }
    pub async fn read_draft(&self, reference: String) -> Result<DraftView, MailError> {
        self.bounded(async {
            let mut session = self.connect().await?;
            self.draft_view(&mut session, &reference)
                .await
                .map(|(view, _)| view)
        })
        .await
    }
    pub async fn create_draft(&self, content: DraftContent) -> Result<WriteResult, MailError> {
        let w = self.writes("mail_create_draft")?;
        content.validate(&w.config, false)?;
        self.write_bounded(async {
            w.rate(false)?;
            let mut session = self.connect().await?;
            self.supports_move(&mut session).await?;
            if !self
                .folders_checked(&mut session)
                .await?
                .iter()
                .any(|n| n == "Drafts")
            {
                return Err(MailError::UnsupportedOperation);
            }
            self.invalidate(vec!["Drafts".into()]).await?;
            self.append_draft(&mut session, &content, false).await
        })
        .await
    }
    async fn append_draft(
        &self,
        session: &mut Connection,
        content: &DraftContent,
        starred: bool,
    ) -> Result<WriteResult, MailError> {
        let w = self.writes.as_ref().unwrap();
        let id = random_id()?;
        let raw = compose::encode(content, &w.config.sender, &id, true);
        let tag = session
            .run_command(format!(
                "APPEND \"Drafts\" (\\Draft \\Seen{}) {{{}}}",
                if starred { " \\Flagged" } else { "" },
                raw.len()
            ))
            .await
            .map_err(|_| MailError::OutcomeUnknown)?;
        let response = session
            .read_response()
            .await
            .map_err(|_| MailError::OutcomeUnknown)?
            .ok_or(MailError::OutcomeUnknown)?;
        if !matches!(response.parsed(), Response::Continue(_)) {
            return Err(MailError::OutcomeUnknown);
        }
        session
            .get_mut()
            .write_all(&raw)
            .await
            .map_err(|_| MailError::OutcomeUnknown)?;
        session
            .get_mut()
            .write_all(b"\r\n")
            .await
            .map_err(|_| MailError::OutcomeUnknown)?;
        session
            .get_mut()
            .flush()
            .await
            .map_err(|_| MailError::OutcomeUnknown)?;
        let (g, u) = completion(session, &tag, None).await?;
        let reference = self.references.sign(Reference::Message {
            folder: "Drafts".into(),
            generation: g,
            uid: u,
        });
        let mut result = WriteResult::applied(reference.clone());
        match self.draft_view(session, &reference).await {
            Ok((view, _)) if view.content.same_draft(content) && view.starred == starred => {
                result.revision = Some(view.revision)
            }
            _ => result.outcome = "partial",
        }
        Ok(result)
    }
    pub async fn update_draft(&self, input: UpdateDraftInput) -> Result<WriteResult, MailError> {
        let w = self.writes("mail_update_draft")?;
        self.write_bounded(async {
            w.rate(false)?;
            let mut session = self.connect().await?;
            self.supports_move(&mut session).await?;
            if !self
                .folders_checked(&mut session)
                .await?
                .iter()
                .any(|n| n == "Trash")
            {
                return Err(MailError::UnsupportedOperation);
            }
            let (mut view, seen) = self.draft_view(&mut session, &input.message_ref).await?;
            if view.revision != input.expected_revision {
                return Err(MailError::DraftConflict);
            }
            // Bridge imports drafts as read. Never replace an unread draft implicitly.
            if !seen {
                return Err(MailError::UnsupportedOperation);
            }
            let original = view.content.clone();
            view.content.patch(input.patch);
            if view.content.same_draft(&original) {
                let mut r = WriteResult::applied(input.message_ref);
                r.outcome = "unchanged";
                r.revision = Some(view.revision);
                return Ok(r);
            }
            view.content.validate(&w.config, false)?;
            self.invalidate(vec!["Drafts".into(), "Trash".into()])
                .await?;
            let mut result = self
                .append_draft(&mut session, &view.content, view.starred)
                .await?;
            result.previous_message_ref = Some(input.message_ref.clone());
            // The new copy must be readable before retiring the old one; never expunge.
            if result.outcome == "partial"
                || self
                    .references
                    .same_message(&result.message_ref, &input.message_ref)?
            {
                result.outcome = "partial";
                return Ok(result);
            }
            #[cfg(test)]
            crate::mail::interrupt_at("draft-appended");
            let retire = async {
                let (latest, seen) = self.draft_view(&mut session, &input.message_ref).await?;
                if latest.revision != input.expected_revision || !seen {
                    return Err(MailError::DraftConflict);
                }
                let (folder, generation, uid) = self.references.message(&input.message_ref)?;
                self.writable(&mut session, &folder, generation, uid)
                    .await?;
                mapped(&mut session, "MOVE", uid, "Trash").await
            }
            .await;
            match retire {
                Ok((g, u)) => {
                    result.previous_message_ref = Some(self.references.sign(Reference::Message {
                        folder: "Trash".into(),
                        generation: g,
                        uid: u,
                    }))
                }
                Err(_) => result.outcome = "partial",
            }
            Ok(result)
        })
        .await
    }
    async fn write_bounded<T>(
        &self,
        future: impl Future<Output = Result<T, MailError>>,
    ) -> Result<T, MailError> {
        // Cancellation after a command leaves its outcome unknown, never retryable by default.
        tokio::time::timeout(self.limits.deadline, async {
            let _guard = obs::wait("write_lock", self.write_gate.write()).await;
            let _permit = obs::stage("mail_permit", self.limits.semaphore.acquire())
                .await
                .map_err(|_| MailError::Unavailable)?;
            obs::stage("imap_write", future).await
        })
        .await
        .map_err(|_| {
            obs::metrics().event("write_deadline", "expired");
            MailError::OutcomeUnknown
        })?
    }
}
fn random_id() -> Result<String, MailError> {
    use std::io::Read;
    let mut bytes = [0u8; 24];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(unavailable)?;
    Ok(bytes.iter().map(|v| format!("{v:02x}")).collect())
}
fn single(set: &[UidSetMember]) -> Option<u32> {
    match set {
        [UidSetMember::Uid(u)] if *u > 0 => Some(*u),
        [UidSetMember::UidRange(r)] if r.start() == r.end() && *r.start() > 0 => Some(*r.start()),
        _ => None,
    }
}
async fn completion(
    session: &mut Connection,
    tag: &RequestId,
    source: Option<u32>,
) -> Result<(u32, u32), MailError> {
    let mut mapping = None;
    loop {
        let response = session
            .read_response()
            .await
            .map_err(|_| MailError::OutcomeUnknown)?
            .ok_or(MailError::OutcomeUnknown)?;
        let outcome = match response.parsed() {
            Response::Done { outcome, .. } | Response::Data { outcome, .. } => Some(outcome),
            _ => None,
        };
        if let Some(code) = outcome.and_then(|o| o.code.as_ref()) {
            match code {
                ResponseCode::AppendUid(g, dst) if source.is_none() && *g > 0 => {
                    mapping = single(dst).map(|u| (*g, u))
                }
                ResponseCode::CopyUid(g, src, dst)
                    if source.is_some() && single(src) == source && *g > 0 =>
                {
                    mapping = single(dst).map(|u| (*g, u))
                }
                _ => (),
            }
        }
        if let Response::Done {
            tag: response_tag,
            status,
            ..
        } = response.parsed()
        {
            if response_tag != tag || *status != Status::Ok {
                return Err(MailError::OutcomeUnknown);
            }
            return mapping.ok_or(MailError::OutcomeUnknown);
        }
    }
}
async fn mapped(
    session: &mut Connection,
    verb: &str,
    uid: u32,
    destination: &str,
) -> Result<(u32, u32), MailError> {
    let tag = session
        .run_command(format!("UID {verb} {uid} {}", quote(destination)?))
        .await
        .map_err(|_| MailError::OutcomeUnknown)?;
    completion(session, &tag, Some(uid)).await
}
