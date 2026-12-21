//! Scoped Bridge access. No caller-supplied identity or connection settings enter this module.
mod attachment;
mod bridge;
mod compose;
mod mime;
mod receipts;
mod refs;
mod tls;
mod wire;
pub mod write;

use std::{path::PathBuf, sync::Arc, time::Duration};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

pub use bridge::MailAdapter;
#[cfg(test)]
pub(crate) use bridge::tests::Fixture as TestMailbox;

/// Armed only in a dedicated subprocess by the integration runner.
#[cfg(test)]
pub(crate) static EXIT_AT: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[cfg(test)]
pub(crate) fn interrupt_at(step: &str) {
    if EXIT_AT.get().is_some_and(|target| target == step) {
        // Skip all destructors, including normal receipt and index cleanup.
        std::process::exit(86);
    }
}

/// One completely loaded Bridge credential/certificate generation.
pub(crate) struct BridgeMaterial {
    certificate: Vec<u8>,
    credential: Vec<u8>,
}
impl BridgeMaterial {
    pub(crate) fn load(config: &BridgeConfig, limits: &MailLimits) -> Result<Self, String> {
        Ok(Self {
            certificate: crate::config::read_bounded(
                &config.certificate_file,
                limits.certificate_bytes,
                "bridge.certificate_file",
            )?,
            credential: crate::config::read_bounded(
                &config.credential_file,
                limits.credential_file_bytes,
                "bridge.credential_file",
            )?,
        })
    }
}

/// Operator-tunable mail resource limits. Defaults are documented in config.toml.
#[derive(Debug, Clone)]
pub struct MailLimits {
    pub deadline_seconds: u64,
    pub concurrent_sessions: usize,
    pub header_bytes: usize,
    pub text_fetch_bytes: usize,
    pub text_output_bytes: usize,
    pub attachment_fetch_bytes: usize,
    pub attachment_decoded_bytes: usize,
    pub attachment_text_bytes: usize,
    pub attachment_extract_seconds: u64,
    pub attachment_pdf_memory_bytes: usize,
    pub wire_bytes: usize,
    pub wire_line_bytes: usize,
    pub wire_depth: usize,
    pub scan_range: u32,
    pub text_scan_range: usize,
    pub search_rounds: usize,
    pub fetch_batch: usize,
    pub default_page_size: u32,
    pub max_page_size: u32,
    pub max_folders: usize,
    pub folder_name_bytes: usize,
    pub filter_bytes: usize,
    pub mime_parts: usize,
    pub mime_depth: usize,
    pub reference_bytes: usize,
    pub certificate_bytes: usize,
    pub certificate_count: usize,
    pub credential_file_bytes: usize,
    pub credential_field_bytes: usize,
}
impl Default for MailLimits {
    fn default() -> Self {
        Self {
            deadline_seconds: 30,
            concurrent_sessions: 4,
            header_bytes: 65536,
            text_fetch_bytes: 262144,
            text_output_bytes: 65536,
            attachment_fetch_bytes: 3145728,
            attachment_decoded_bytes: 2097152,
            attachment_text_bytes: 65536,
            attachment_extract_seconds: 10,
            attachment_pdf_memory_bytes: 536870912,
            wire_bytes: 4194304,
            wire_line_bytes: 65536,
            wire_depth: 64,
            scan_range: 512,
            text_scan_range: 64,
            search_rounds: 8,
            fetch_batch: 10,
            default_page_size: 10,
            max_page_size: 50,
            max_folders: 4096,
            folder_name_bytes: 1024,
            filter_bytes: 1024,
            mime_parts: 128,
            mime_depth: 32,
            reference_bytes: 16384,
            certificate_bytes: 1048576,
            certificate_count: 8,
            credential_file_bytes: 16384,
            credential_field_bytes: 4096,
        }
    }
}
impl MailLimits {
    pub fn validate(&self) -> Result<(), String> {
        let values = [
            self.concurrent_sessions,
            self.header_bytes,
            self.text_fetch_bytes,
            self.text_output_bytes,
            self.attachment_fetch_bytes,
            self.attachment_decoded_bytes,
            self.attachment_text_bytes,
            self.attachment_pdf_memory_bytes,
            self.wire_bytes,
            self.wire_line_bytes,
            self.wire_depth,
            self.text_scan_range,
            self.search_rounds,
            self.fetch_batch,
            self.max_folders,
            self.folder_name_bytes,
            self.filter_bytes,
            self.mime_parts,
            self.mime_depth,
            self.reference_bytes,
            self.certificate_bytes,
            self.certificate_count,
            self.credential_file_bytes,
            self.credential_field_bytes,
        ];
        if self.deadline_seconds == 0
            || self.deadline_seconds > 86400
            || self.attachment_extract_seconds == 0
            || self.attachment_extract_seconds > 86400
            || values.contains(&0)
            || self.scan_range == 0
            || self.default_page_size == 0
            || self.default_page_size > self.max_page_size
            || self.header_bytes > self.wire_bytes
            || self.text_fetch_bytes > self.wire_bytes
            || self.attachment_fetch_bytes >= self.wire_bytes
            || self.wire_line_bytes > self.wire_bytes
            || self.fetch_batch > self.max_page_size as usize
            || values.iter().any(|v| *v > i32::MAX as usize)
        {
            return Err("invalid mail limits: require positive, consistent bounded values".into());
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeConfig {
    pub address: String,
    pub tls_server_name: String,
    pub certificate_file: PathBuf,
    pub credential_file: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailError {
    PermissionDenied,
    UnsupportedOperation,
    DraftConflict,
    OutcomeUnknown,
    RateLimited,
    ReceiptConflict,
    ReceiptUnavailable,
    InvalidArguments,
    InvalidField(&'static str, &'static str),
    InvalidReference,
    StaleReference,
    MessageNotFound,
    Unavailable,
    IndexUnavailable,
    IndexStorageFull,
    SearchTooBroad,
    CursorExpired,
    AttachmentTooLarge,
    UnsupportedAttachment,
    InvalidAttachment,
    ExtractionUnavailable,
}

impl MailError {
    pub fn code(self) -> &'static str {
        match self {
            Self::PermissionDenied => "permission_denied",
            Self::UnsupportedOperation => "unsupported_operation",
            Self::DraftConflict => "draft_conflict",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::RateLimited => "rate_limited",
            Self::ReceiptConflict => "idempotency_conflict",
            Self::ReceiptUnavailable => "receipt_unavailable",
            Self::InvalidArguments | Self::InvalidField(..) => "invalid_arguments",
            Self::InvalidReference => "invalid_reference",
            Self::StaleReference => "stale_reference",
            Self::MessageNotFound => "message_not_found",
            Self::Unavailable => "mail_unavailable",
            Self::IndexUnavailable => "index_unavailable",
            Self::IndexStorageFull => "index_storage_full",
            Self::SearchTooBroad => "search_too_broad",
            Self::CursorExpired => "cursor_expired",
            Self::AttachmentTooLarge => "attachment_too_large",
            Self::UnsupportedAttachment => "unsupported_attachment",
            Self::InvalidAttachment => "invalid_attachment",
            Self::ExtractionUnavailable => "extraction_unavailable",
        }
    }
}
impl std::fmt::Display for MailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::PermissionDenied => "This capability is not authorized.",
            Self::UnsupportedOperation => {
                "Bridge cannot safely perform this operation on this message or folder."
            }
            Self::DraftConflict => "The draft revision changed. Read the complete draft again.",
            Self::OutcomeUnknown => {
                "The operation may have taken effect. Inspect mailbox state before any new request."
            }
            Self::RateLimited => "The configured write rate limit was reached.",
            Self::ReceiptConflict => {
                "This idempotency key was already used with different content."
            }
            Self::ReceiptUnavailable => {
                "Durable send receipts are unavailable. No new send was started."
            }
            Self::InvalidField(_, message) => message,
            Self::InvalidArguments => "Input violates the mail tool contract.",
            Self::InvalidReference => "The reference is invalid for this mailbox owner or search.",
            Self::StaleReference => "The folder generation changed; repeat the search.",
            Self::MessageNotFound => "The message is no longer in this folder.",
            Self::IndexUnavailable => "The search index is unavailable or not ready.",
            Self::IndexStorageFull => "Search index storage is full. Increase index.max_database_bytes or free disk space, then restart MCP. No rebuild is required.",
            Self::SearchTooBroad => {
                "Narrow the search; the result snapshot exceeds its configured limit."
            }
            Self::CursorExpired => "The search session expired; repeat the search.",
            Self::AttachmentTooLarge => {
                "The attachment exceeds the configured transfer or decoded-size limit."
            }
            Self::UnsupportedAttachment => {
                "This attachment format cannot be previewed; retrieve the original file instead."
            }
            Self::InvalidAttachment => {
                "The attachment encoding or document is invalid or cannot be decoded."
            }
            Self::ExtractionUnavailable => {
                "Document extraction is unavailable or exceeded its resource limits."
            }
            Self::Unavailable => {
                "The mail adapter could not complete the read; retry with backoff."
            }
        })
    }
}
impl std::error::Error for MailError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchSort {
    ReceivedDesc,
    Relevance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FolderRole {
    Inbox,
    Drafts,
    Sent,
    Archive,
    Trash,
    Spam,
    All,
    Starred,
}

#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchInput {
    /// Defaults to relevance with a query and received_desc otherwise. Relevance requires a query.
    pub sort: Option<SearchSort>,
    pub query: Option<String>,
    pub folder_ref: Option<String>,
    /// Use instead of folder_ref. Omitting both selects Inbox.
    pub folder_role: Option<FolderRole>,
    pub sender: Option<String>,
    pub recipient: Option<String>,
    pub subject: Option<String>,
    /// Inclusive lower bound on the IMAP internal date (YYYY-MM-DD).
    #[schemars(regex(pattern = "^[0-9]{4}-[0-9]{2}-[0-9]{2}$"))]
    pub since: Option<String>,
    /// Exclusive upper bound on the IMAP internal date (YYYY-MM-DD).
    #[schemars(regex(pattern = "^[0-9]{4}-[0-9]{2}-[0-9]{2}$"))]
    pub before: Option<String>,
    pub unread: Option<bool>,
    /// Match known attachment presence or absence. Both values skip unknowns and report attachment_unknown_skipped on affected pages.
    pub has_attachments: Option<bool>,
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessageInput {
    pub message_ref: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PartInput {
    pub part_ref: String,
}

pub const ATTACHMENT_URI_PREFIX: &str = "proton-mail://attachment/";

pub fn attachment_uri(part_ref: &str) -> String {
    format!("{ATTACHMENT_URI_PREFIX}{part_ref}")
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AttachmentFile {
    pub part_ref: String,
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub filename: Option<String>,
    pub mime_type: String,
    /// File size in decoded octets after MIME transfer decoding.
    pub size_bytes: usize,
    pub sha256: String,
    #[serde(skip)]
    pub bytes: Vec<u8>,
    #[serde(skip)]
    pub(crate) charset: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AttachmentPreview {
    #[serde(flatten)]
    pub file: AttachmentFile,
    pub text: Option<String>,
    pub truncated: bool,
    /// An empty PDF text layer is not proof of an empty document.
    pub needs_ocr: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Folders {
    pub folders: Vec<Folder>,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct Folder {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "FolderRole")]
    pub role: Option<FolderRole>,
    pub folder_ref: String,
    pub name: String,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchResult {
    pub sort: SearchSort,
    pub messages: Vec<SearchMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub next_cursor: Option<String>,
    /// Live matches skipped on this page because attachment status was unknown. Omitted when zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "usize")]
    pub attachment_unknown_skipped: Option<usize>,
    pub index: crate::index::Coverage,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchMessage {
    pub message_ref: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub sender: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub received_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub snippet: Option<String>,
    pub unread: bool,
    pub starred: bool,
    /// A null value means unknown. Use mail_list_attachments to verify.
    pub has_attachments: Option<bool>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub header_only: bool,
}
#[derive(Debug, Default, Serialize, JsonSchema)]
pub struct Envelope {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub sender: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recipients: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub date: Option<String>,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct ReadResult {
    pub message_ref: String,
    pub envelope: Envelope,
    pub text: String,
    pub truncated: bool,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct Attachments {
    pub attachments: Vec<Attachment>,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct Attachment {
    pub part_ref: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub filename: Option<String>,
    pub mime_type: String,
    /// IMAP body size in transfer-encoded octets before MIME decoding.
    pub size_bytes: u32,
}

#[derive(Clone)]
pub(crate) struct Limits {
    pub semaphore: Arc<Semaphore>,
    pub deadline: Duration,
    pub settings: MailLimits,
}
impl Default for Limits {
    fn default() -> Self {
        Self::new(MailLimits::default())
    }
}

impl Limits {
    fn new(settings: MailLimits) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(settings.concurrent_sessions)),
            deadline: Duration::from_secs(settings.deadline_seconds),
            settings,
        }
    }
}
