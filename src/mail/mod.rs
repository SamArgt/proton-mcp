//! Read-only Bridge access. No caller-supplied identity or connection settings enter this module.
mod bridge;
mod mime;
mod refs;
mod tls;
mod wire;

use std::{path::PathBuf, sync::Arc, time::Duration};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

pub use bridge::MailAdapter;

pub(crate) const DEADLINE: Duration = Duration::from_secs(30);
pub(crate) const HEADER_BYTES: usize = 64 * 1024;
pub(crate) const TEXT_FETCH_BYTES: usize = 256 * 1024;
pub(crate) const TEXT_OUTPUT_BYTES: usize = 64 * 1024;
pub(crate) const WIRE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const SCAN_RANGE: u32 = 512;
pub(crate) const SCAN_RANGES: usize = 8;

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
    InvalidArguments,
    InvalidReference,
    StaleReference,
    MessageNotFound,
    Unavailable,
}

impl MailError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidArguments => "invalid_arguments",
            Self::InvalidReference => "invalid_reference",
            Self::StaleReference => "stale_reference",
            Self::MessageNotFound => "message_not_found",
            Self::Unavailable => "mail_unavailable",
        }
    }
}
impl std::fmt::Display for MailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidArguments => "Input violates the mail tool contract.",
            Self::InvalidReference => "The reference is invalid for this mailbox owner or search.",
            Self::StaleReference => "The folder generation changed; repeat the search.",
            Self::MessageNotFound => "The message is no longer in this folder.",
            Self::Unavailable => {
                "The mail adapter could not complete the read; retry with backoff."
            }
        })
    }
}
impl std::error::Error for MailError {}

#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchInput {
    pub folder_ref: Option<String>,
    pub sender: Option<String>,
    pub recipient: Option<String>,
    pub subject: Option<String>,
    pub since: Option<String>,
    pub before: Option<String>,
    pub unread: Option<bool>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessageInput {
    pub message_ref: String,
}

#[derive(Debug, Serialize)]
pub struct Folders {
    pub folders: Vec<Folder>,
}
#[derive(Debug, Serialize)]
pub struct Folder {
    pub folder_ref: String,
    pub name: String,
}
#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub messages: Vec<SearchMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct SearchMessage {
    pub message_ref: String,
    pub sender: Option<String>,
    pub subject: Option<String>,
    pub received_at: Option<String>,
}
#[derive(Debug, Default, Serialize)]
pub struct Envelope {
    pub sender: Option<String>,
    pub recipients: Vec<String>,
    pub subject: Option<String>,
    pub date: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct ReadResult {
    pub message_ref: String,
    pub envelope: Envelope,
    pub text: String,
    pub truncated: bool,
}
#[derive(Debug, Serialize)]
pub struct Attachments {
    pub attachments: Vec<Attachment>,
}
#[derive(Debug, Serialize)]
pub struct Attachment {
    pub part_ref: String,
    pub filename: Option<String>,
    pub mime_type: String,
    pub size_bytes: u32,
}

#[derive(Clone)]
pub(crate) struct Limits {
    pub semaphore: Arc<Semaphore>,
    pub deadline: Duration,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(4)),
            deadline: DEADLINE,
        }
    }
}
