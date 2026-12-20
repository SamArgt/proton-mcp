use crate::observability as obs;
use tracing::Instrument;
mod events;
mod smtp;
mod writing;
use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use async_imap::{
    Client, Session,
    imap_proto::{MessageSection, Response, SectionPath, Status},
    types::{Fetch, NameAttribute},
};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use chrono::NaiveDate;
use futures_util::TryStreamExt;
use rustls::{ClientConfig, pki_types::ServerName};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

use super::{
    refs::{Reference, References},
    *,
};

type Connection =
    Session<super::wire::GuardStream<BudgetStream<TlsStream<BudgetStream<TcpStream>>>>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    username: String,
    password: String,
}

/// One configured mailbox owner. Each operation owns and drops its own session.
#[derive(Clone)]
pub struct MailAdapter {
    config: BridgeConfig,
    credential: Arc<Credential>,
    tls: TlsConnector,
    references: References,
    limits: Limits,
    index: Option<Arc<crate::index::Index>>,
    writes: Option<Arc<writing::Writes>>,
    write_gate: Arc<tokio::sync::RwLock<()>>,
}

impl MailAdapter {
    pub fn new(
        config: BridgeConfig,
        owner: String,
        reference_key: Vec<u8>,
    ) -> Result<Self, String> {
        Self::new_configured(config, owner, reference_key, MailLimits::default())
    }

    pub fn new_configured(
        config: BridgeConfig,
        owner: String,
        reference_key: Vec<u8>,
        settings: MailLimits,
    ) -> Result<Self, String> {
        settings.validate()?;
        let material = BridgeMaterial::load(&config, &settings)?;
        Self::from_material(config, owner, reference_key, settings, material)
    }

    pub(crate) fn from_material(
        config: BridgeConfig,
        owner: String,
        reference_key: Vec<u8>,
        settings: MailLimits,
        material: BridgeMaterial,
    ) -> Result<Self, String> {
        settings.validate()?;
        let address: SocketAddr = config
            .address
            .parse()
            .map_err(|_| "invalid bridge.address: require a loopback socket address")?;
        if !address.ip().is_loopback() {
            return Err("invalid bridge.address: require loopback".into());
        }
        ServerName::try_from(config.tls_server_name.clone())
            .map_err(|_| "invalid bridge.tls_server_name")?;
        let verifier = super::tls::BridgeCertificate::from_pem(
            &material.certificate,
            settings.certificate_count,
        )?;
        let credential_bytes = material.credential;
        let credential: Credential = toml::from_str(
            std::str::from_utf8(&credential_bytes).map_err(|_| "invalid bridge.credential_file")?,
        )
        .map_err(|_| "invalid bridge.credential_file")?;
        if credential.username.is_empty()
            || credential.password.is_empty()
            || credential.username.len() > settings.credential_field_bytes
            || credential.password.len() > settings.credential_field_bytes
            || credential.username.contains(['\r', '\n', '\0'])
            || credential.password.contains(['\r', '\n', '\0'])
        {
            return Err("invalid bridge.credential_file".into());
        }
        let tls =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|_| "invalid Bridge TLS configuration")?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth();
        Ok(Self {
            config,
            credential: Arc::new(credential),
            tls: TlsConnector::from(Arc::new(tls)),
            references: References::new(owner, reference_key)?.with_limit(settings.reference_bytes),
            limits: Limits::new(settings),
            index: None,
            writes: None,
            write_gate: Arc::new(tokio::sync::RwLock::new(())),
        })
    }

    pub fn with_index(mut self, index: Arc<crate::index::Index>) -> Self {
        self.index = Some(index);
        self
    }

    async fn bounded<T>(
        &self,
        future: impl Future<Output = Result<T, MailError>>,
    ) -> Result<T, MailError> {
        tokio::time::timeout(self.limits.deadline, async {
            let _permit = obs::stage("mail_permit", self.limits.semaphore.acquire())
                .await
                .map_err(|_| MailError::Unavailable)?;
            obs::stage("imap_operation", future).await
        })
        .await
        .map_err(|_| {
            obs::metrics().event("mail_deadline", "expired");
            MailError::Unavailable
        })?
    }

    async fn connect(&self) -> Result<Connection, MailError> {
        let stream = obs::stage("imap_connect", TcpStream::connect(&self.config.address))
            .await
            .map_err(unavailable)?;
        let mut client = Client::new(super::wire::GuardStream::configured(
            BudgetStream::new(stream, self.limits.settings.wire_bytes),
            &self.limits.settings,
        ));
        let greeting = obs::stage("imap_greeting", client.read_response())
            .await
            .map_err(unavailable)?
            .ok_or(MailError::Unavailable)?;
        if !matches!(
            greeting.parsed(),
            Response::Data {
                status: Status::Ok,
                ..
            }
        ) {
            return Err(MailError::Unavailable);
        }
        obs::stage(
            "imap_starttls",
            client.run_command_and_check_ok("STARTTLS", None),
        )
        .await
        .map_err(unavailable)?;
        let name =
            ServerName::try_from(self.config.tls_server_name.clone()).map_err(unavailable)?;
        let tls = obs::stage(
            "imap_tls",
            self.tls
                .connect(name, client.into_inner().into_inner().map_err(unavailable)?),
        )
        .await
        .map_err(unavailable)?;
        obs::stage(
            "imap_login",
            Client::new(super::wire::GuardStream::configured(
                BudgetStream::new(tls, self.limits.settings.wire_bytes),
                &self.limits.settings,
            ))
            .login(&self.credential.username, &self.credential.password),
        )
        .await
        .map_err(|_| MailError::Unavailable)
    }

    async fn folders_checked(&self, session: &mut Connection) -> Result<Vec<String>, MailError> {
        let names = session
            .list(Some(""), Some("*"))
            .await
            .map_err(unavailable)?
            .try_collect::<Vec<_>>()
            .await
            .map_err(unavailable)?;
        if names.len() > self.limits.settings.max_folders {
            return Err(MailError::Unavailable);
        }
        names
            .into_iter()
            .filter(|n| !n.attributes().contains(&NameAttribute::NoSelect))
            .map(|n| {
                if n.name().len() > self.limits.settings.folder_name_bytes
                    || n.name().chars().any(char::is_control)
                {
                    Err(MailError::Unavailable)
                } else {
                    Ok(n.name().to_owned())
                }
            })
            .collect()
    }
    pub async fn list_folders(&self) -> Result<Folders, MailError> {
        self.bounded(async {
            let mut session = self.connect().await?;
            let names = self.folders_checked(&mut session).await?;
            let folders = names
                .into_iter()
                .map(|name| {
                    let (kind, role) = writing::folder_kind(&name);
                    Ok(Folder {
                        kind,
                        role,
                        name: decode_folder(&name)?,
                        folder_ref: self.references.sign(Reference::Folder { folder: name }),
                    })
                })
                .collect::<Result<Vec<_>, MailError>>()?;
            Ok(Folders { folders })
        })
        .await
    }

    pub async fn search(&self, input: SearchInput) -> Result<SearchResult, MailError> {
        if input.query.is_some() {
            return self.search_index(input).await;
        }
        let folder = self.references.folder(input.folder_ref.as_deref())?;
        let (filters, digest, limit) = search_filters_configured(&input, &self.limits.settings)?;
        let header_bytes = self.limits.settings.header_bytes;
        let cursor = input
            .cursor
            .as_deref()
            .map(|c| self.references.verify(c))
            .transpose()?;
        let previous = match cursor {
            Some(Reference::Cursor {
                folder: ref cursor_folder,
                generation,
                ref filter,
                next_uid,
            }) if *cursor_folder == folder && *filter == digest && next_uid > 0 => {
                Some((generation, next_uid))
            }
            None => None,
            _ => return Err(MailError::InvalidReference),
        };
        self.bounded(async {
            let mut session = self.connect().await?;
            let mailbox = session.examine(&folder).await.map_err(unavailable)?;
            let generation = mailbox
                .uid_validity
                .filter(|g| *g > 0)
                .ok_or(MailError::Unavailable)?;
            let mut next = match previous {
                Some((old_generation, next)) if old_generation == generation => next,
                Some(_) => return Err(MailError::StaleReference),
                None if mailbox.exists == 0 => 0,
                None => mailbox
                    .uid_next
                    .ok_or(MailError::Unavailable)?
                    .saturating_sub(1),
            };
            let mut messages = Vec::new();
            for _ in 0..self.limits.settings.scan_ranges {
                if next == 0 || messages.len() == limit {
                    break;
                }
                let low = next
                    .saturating_sub(self.limits.settings.scan_range - 1)
                    .max(1);
                let query = format!("CHARSET UTF-8 UID {low}:{next} {filters}");
                let mut uids: Vec<_> = session
                    .uid_search(query)
                    .await
                    .map_err(unavailable)?
                    .into_iter()
                    .filter(|uid| *uid >= low && *uid <= next)
                    .collect();
                uids.sort_unstable_by(|a, b| b.cmp(a));
                // Only fetch the page's candidate headers; disappeared UIDs are harmless.
                let mut reached_limit = false;
                let mut candidate = 0;
                while candidate < uids.len() {
                    let count = (limit - messages.len())
                        .min(self.limits.settings.fetch_batch)
                        .min(uids.len() - candidate);
                    let batch = &uids[candidate..candidate + count];
                    candidate += count;
                    if batch.is_empty() {
                        break;
                    }
                    let set = batch
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(",");
                    let query = format!("(UID INTERNALDATE BODY.PEEK[HEADER]<0.{header_bytes}>)");
                    let mut fetched = fetch(&mut session, &set, &query)
                        .await
                        .map_err(unavailable)?;
                    fetched.sort_unstable_by_key(|f| std::cmp::Reverse(f.uid.unwrap_or(0)));
                    for entry in fetched {
                        let uid = entry.uid.ok_or(MailError::Unavailable)?;
                        if !batch.contains(&uid) {
                            return Err(MailError::Unavailable);
                        }
                        let header = entry.header().ok_or(MailError::Unavailable)?;
                        if header.len() > header_bytes {
                            return Err(MailError::Unavailable);
                        }
                        let envelope = mime::envelope(header);
                        messages.push(SearchMessage {
                            message_ref: self.references.sign(Reference::Message {
                                folder: folder.clone(),
                                generation,
                                uid,
                            }),
                            sender: envelope.sender,
                            subject: envelope.subject,
                            received_at: entry.internal_date().map(|d| d.to_rfc3339()),
                            snippet: None,
                        });
                        if messages.len() == limit {
                            next = uid.saturating_sub(1);
                            reached_limit = true;
                            break;
                        }
                    }
                    if reached_limit {
                        break;
                    }
                }
                if reached_limit {
                    break;
                }
                next = low.saturating_sub(1);
            }
            let next_cursor = (next > 0).then(|| {
                self.references.sign(Reference::Cursor {
                    folder,
                    generation,
                    filter: digest,
                    next_uid: next,
                })
            });
            Ok(SearchResult {
                messages,
                next_cursor,
                index: None,
            })
        })
        .await
    }

    pub async fn read(&self, input: MessageInput) -> Result<ReadResult, MailError> {
        let text_fetch_bytes = self.limits.settings.text_fetch_bytes;
        let (folder, generation, uid) = self.references.message(&input.message_ref)?;
        let header_bytes = self.limits.settings.header_bytes;
        self.bounded(async {
            let mut session = self.connect().await?;
            check_generation(&mut session, &folder, generation).await?;
            let entry = fetch_one(&mut session, uid, &format!("(UID BODYSTRUCTURE BODY.PEEK[HEADER]<0.{header_bytes}>)")).await?;
            let headers = entry.header().ok_or(MailError::Unavailable)?;
            if headers.len() > header_bytes { return Err(MailError::Unavailable); }
            let envelope = mime::envelope(headers);
            let parts = mime::parts_configured(entry.bodystructure().ok_or(MailError::Unavailable)?, &self.limits.settings)?;
            let mut text = String::new();
            let mut truncated = headers.len() == header_bytes;
            if let Some(part) = mime::selected_text(&parts) {
                let path = part.path_string();
                let entry = fetch_one(&mut session, uid, &format!("(UID BODY.PEEK[{path}.MIME]<0.{header_bytes}> BODY.PEEK[{path}]<0.{text_fetch_bytes}>)")).await?;
                let headers = entry.section(&SectionPath::Part(part.path.clone(), Some(MessageSection::Mime))).ok_or(MailError::Unavailable)?;
                let body = entry.section(&SectionPath::Part(part.path.clone(), None)).ok_or(MailError::Unavailable)?;
                if headers.len() > header_bytes || body.len() > text_fetch_bytes { return Err(MailError::Unavailable); }
                let (decoded, partial) = mime::text_bounded(headers, body, self.limits.settings.text_output_bytes);
                text = decoded;
                truncated |= partial || part.size as usize > body.len() || headers.len() == header_bytes;
            }
            obs::metrics().bytes("mail_text_decoded", text.len());
            if truncated { obs::metrics().event("mail_text", "truncated"); }
            Ok(ReadResult { message_ref: input.message_ref, envelope, text, truncated })
        }).await
    }

    pub async fn list_attachments(&self, input: MessageInput) -> Result<Attachments, MailError> {
        let (folder, generation, uid) = self.references.message(&input.message_ref)?;
        let header_bytes = self.limits.settings.header_bytes;
        self.bounded(async {
            let mut session = self.connect().await?;
            check_generation(&mut session, &folder, generation).await?;
            let entry = fetch_one(&mut session, uid, "(UID BODYSTRUCTURE)").await?;
            let parts = mime::parts_configured(
                entry.bodystructure().ok_or(MailError::Unavailable)?,
                &self.limits.settings,
            )?;
            let mut attachments = Vec::new();
            for part in parts.into_iter().filter(|p| p.attachment) {
                let path = part.path_string();
                let entry = fetch_one(
                    &mut session,
                    uid,
                    &format!("(UID BODY.PEEK[{path}.MIME]<0.{header_bytes}>)"),
                )
                .await?;
                let headers = entry
                    .section(&SectionPath::Part(part.path, Some(MessageSection::Mime)))
                    .ok_or(MailError::Unavailable)?;
                if headers.len() >= header_bytes {
                    return Err(MailError::Unavailable);
                }
                attachments.push(Attachment {
                    part_ref: self.references.sign(Reference::Part {
                        folder: folder.clone(),
                        generation,
                        uid,
                        path,
                    }),
                    filename: mime::filename(headers),
                    mime_type: part.mime_type,
                    size_bytes: part.size,
                });
            }
            Ok(Attachments { attachments })
        })
        .await
    }

    pub async fn get_attachment(&self, input: PartInput) -> Result<AttachmentFile, MailError> {
        self.bounded(self.fetch_attachment(input)).await
    }

    pub async fn read_attachment(&self, input: PartInput) -> Result<AttachmentPreview, MailError> {
        self.bounded(async {
            let file = self.fetch_attachment(input).await?;
            attachment::preview(file, &self.limits.settings).await
        })
        .await
    }

    async fn fetch_attachment(&self, input: PartInput) -> Result<AttachmentFile, MailError> {
        let (folder, generation, uid, path) = self.references.part(&input.part_ref)?;
        let limits = &self.limits.settings;
        let mut session = self.connect().await?;
        check_generation(&mut session, &folder, generation).await?;
        let entry = fetch_one(&mut session, uid, "(UID BODYSTRUCTURE)").await?;
        let parts =
            mime::parts_configured(entry.bodystructure().ok_or(MailError::Unavailable)?, limits)?;
        let part = parts
            .into_iter()
            .find(|p| p.attachment && p.path_string() == path)
            .ok_or(MailError::InvalidReference)?;
        if part.size as usize > limits.attachment_fetch_bytes {
            obs::metrics().event("attachment_limit", "transfer");
            return Err(MailError::AttachmentTooLarge);
        }
        let header_bytes = limits.header_bytes;
        // Request one extra byte so a lying BODYSTRUCTURE cannot silently produce a partial file.
        let fetch_bytes = part.size as usize + 1;
        let entry = fetch_one(
            &mut session,
            uid,
            &format!(
                "(UID BODY.PEEK[{path}.MIME]<0.{header_bytes}> BODY.PEEK[{path}]<0.{fetch_bytes}>)"
            ),
        )
        .await?;
        let headers = entry
            .section(&SectionPath::Part(
                part.path.clone(),
                Some(MessageSection::Mime),
            ))
            .ok_or(MailError::Unavailable)?;
        let body = entry
            .section(&SectionPath::Part(part.path, None))
            .ok_or(MailError::Unavailable)?;
        if headers.len() >= header_bytes || body.len() != part.size as usize {
            return Err(MailError::InvalidAttachment);
        }
        obs::metrics().bytes("attachment_transfer", body.len());
        let (bytes, charset) = attachment::decode(headers, body, limits.attachment_decoded_bytes)
            .inspect_err(|error| {
            obs::metrics().event("attachment_decode", obs::outcome(error.code()));
        })?;
        obs::metrics().bytes("attachment_decoded", bytes.len());
        Ok(AttachmentFile {
            uri: attachment_uri(&input.part_ref),
            part_ref: input.part_ref,
            filename: mime::filename(headers),
            mime_type: part.mime_type,
            size_bytes: bytes.len(),
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            bytes,
            charset,
        })
    }
}

async fn check_generation(
    session: &mut Connection,
    folder: &str,
    generation: u32,
) -> Result<(), MailError> {
    let mailbox = session.examine(folder).await.map_err(unavailable)?;
    if mailbox.uid_validity.ok_or(MailError::Unavailable)? != generation {
        return Err(MailError::StaleReference);
    }
    Ok(())
}
async fn fetch(
    session: &mut Connection,
    uids: &str,
    query: &str,
) -> async_imap::error::Result<Vec<Fetch>> {
    session.uid_fetch(uids, query).await?.try_collect().await
}
async fn fetch_one(session: &mut Connection, uid: u32, query: &str) -> Result<Fetch, MailError> {
    fetch_one_with(session, uid, query, unavailable).await
}
async fn fetch_one_with(
    session: &mut Connection,
    uid: u32,
    query: &str,
    map_error: impl FnOnce(async_imap::error::Error) -> MailError,
) -> Result<Fetch, MailError> {
    fetch(session, &uid.to_string(), query)
        .await
        .map_err(map_error)?
        .into_iter()
        .find(|f| f.uid == Some(uid))
        .ok_or(MailError::MessageNotFound)
}
fn unavailable<E>(_: E) -> MailError {
    MailError::Unavailable
}

#[cfg(test)]
fn search_filters(input: &SearchInput) -> Result<(String, String, usize), MailError> {
    search_filters_configured(input, &MailLimits::default())
}
fn search_filters_configured(
    input: &SearchInput,
    limits: &MailLimits,
) -> Result<(String, String, usize), MailError> {
    let limit = input.limit.unwrap_or(limits.default_page_size);
    if !(1..=limits.max_page_size).contains(&limit) {
        return Err(MailError::InvalidArguments);
    }
    let mut filters = Vec::new();
    for (field, value) in [("FROM", &input.sender), ("SUBJECT", &input.subject)] {
        if let Some(value) = value {
            filters.push(format!(
                "{field} {}",
                quote_configured(value, limits.filter_bytes)?
            ));
        }
    }
    if let Some(value) = &input.recipient {
        let quoted = quote_configured(value, limits.filter_bytes)?;
        filters.push(format!("OR TO {quoted} CC {quoted}"));
    }
    let since = input.since.as_deref().map(date).transpose()?;
    let before = input.before.as_deref().map(date).transpose()?;
    if since.zip(before).is_some_and(|(s, b)| s >= b) {
        return Err(MailError::InvalidArguments);
    }
    if let Some(date) = since {
        filters.push(format!("SINCE {}", date.format("%d-%b-%Y")));
    }
    if let Some(date) = before {
        filters.push(format!("BEFORE {}", date.format("%d-%b-%Y")));
    }
    if let Some(unread) = input.unread {
        filters.push(if unread { "UNSEEN" } else { "SEEN" }.into());
    }
    if filters.is_empty() {
        filters.push("ALL".into());
    }
    let filters = filters.join(" ");
    let digest = STANDARD_NO_PAD.encode(Sha256::digest(filters.as_bytes()));
    Ok((filters, digest, limit as usize))
}
#[cfg(test)]
fn quote(value: &str) -> Result<String, MailError> {
    quote_configured(value, MailLimits::default().filter_bytes)
}
fn quote_configured(value: &str, max_bytes: usize) -> Result<String, MailError> {
    if value.is_empty() || value.len() > max_bytes || value.contains(['\0', '\r', '\n']) {
        return Err(MailError::InvalidArguments);
    }
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}
fn date(value: &str) -> Result<NaiveDate, MailError> {
    if value.len() != 10 {
        return Err(MailError::InvalidArguments);
    }
    let date =
        NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| MailError::InvalidArguments)?;
    if date.format("%Y-%m-%d").to_string() != value {
        return Err(MailError::InvalidArguments);
    }
    Ok(date)
}

// LIST returns IMAP modified UTF-7 unless UTF8=ACCEPT was negotiated. Keep the
// original wire name in references and decode only the human-readable label.
fn decode_folder(input: &str) -> Result<String, MailError> {
    let mut rest = input;
    let mut output = String::new();
    while let Some(start) = rest.find('&') {
        output.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        let end = rest.find('-').ok_or(MailError::Unavailable)?;
        if end == 0 {
            output.push('&');
        } else {
            let bytes = STANDARD_NO_PAD
                .decode(rest[..end].replace(',', "/"))
                .map_err(unavailable)?;
            if bytes.len() % 2 != 0 {
                return Err(MailError::Unavailable);
            }
            let units: Vec<_> = bytes
                .chunks_exact(2)
                .map(|p| u16::from_be_bytes([p[0], p[1]]))
                .collect();
            output.push_str(&String::from_utf16(&units).map_err(unavailable)?);
        }
        rest = &rest[end + 1..];
    }
    output.push_str(rest);
    Ok(output)
}

/// Bound cumulative server bytes before the IMAP parser allocates from a literal.
#[derive(Debug)]
struct BudgetStream<T> {
    inner: T,
    remaining: usize,
}
impl<T> BudgetStream<T> {
    fn new(inner: T, budget: usize) -> Self {
        Self {
            inner,
            remaining: budget,
        }
    }
}
impl<T: AsyncRead + Unpin> AsyncRead for BudgetStream<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(Err(wire::limit("wire_bytes_limit")));
        }
        let max = buf.remaining().min(this.remaining);
        let mut limited = ReadBuf::new(buf.initialize_unfilled_to(max));
        match Pin::new(&mut this.inner).poll_read(cx, &mut limited) {
            Poll::Ready(Ok(())) => {
                let count = limited.filled().len();
                buf.advance(count);
                this.remaining -= count;
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for BudgetStream<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
pub(crate) mod tests;

mod indexing;

#[cfg(test)]
mod write_tests;
