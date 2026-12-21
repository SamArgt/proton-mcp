//! Explicit, bounded write contracts. Existing read tools remain side-effect free.
use super::MailError;
use crate::auth::Permissions;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone)]
pub struct WriteConfig {
    pub permissions: Permissions,
    pub smtp_address: String,
    pub sender: String,
    pub message_bytes: usize,
    pub recipients: usize,
    pub labels: usize,
    pub writes_per_minute: usize,
    pub sends_per_minute: usize,
}
impl Default for WriteConfig {
    fn default() -> Self {
        Self {
            permissions: Permissions::default(),
            smtp_address: "127.0.0.1:1025".into(),
            sender: String::new(),
            message_bytes: 32768,
            recipients: 50,
            labels: 16,
            writes_per_minute: 60,
            sends_per_minute: 10,
        }
    }
}
impl WriteConfig {
    pub fn validate(&self) -> Result<(), String> {
        if [
            self.message_bytes,
            self.recipients,
            self.labels,
            self.writes_per_minute,
            self.sends_per_minute,
        ]
        .iter()
        .any(|v| *v == 0 || *v > 1_000_000)
        {
            return Err("write limits must be between 1 and 1000000".into());
        }
        let address: std::net::SocketAddr = self
            .smtp_address
            .parse()
            .map_err(|_| "invalid SMTP address")?;
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err("SMTP address must use loopback and a nonzero port".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftContent {
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
}
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DraftPatch {
    pub to: Option<Vec<String>>,
    pub cc: Option<Vec<String>>,
    pub bcc: Option<Vec<String>>,
    pub subject: Option<String>,
    pub body: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateDraftInput {
    pub message_ref: String,
    pub expected_revision: String,
    pub patch: DraftPatch,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendInput {
    /// Use 16–128 ASCII letters, digits, hyphens or underscores.
    #[schemars(length(min = 16, max = 128), regex(pattern = "^[A-Za-z0-9_-]+$"))]
    pub idempotency_key: String,
    pub content: DraftContent,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadInput {
    pub message_ref: String,
    #[serde(default)]
    pub draft: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadStateInput {
    pub message_ref: String,
    pub read: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StarredInput {
    pub message_ref: String,
    pub starred: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveInput {
    pub message_ref: String,
    pub destination_ref: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LabelsInput {
    pub message_ref: String,
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct DraftView {
    pub starred: bool,
    pub message_ref: String,
    pub revision: String,
    pub content: DraftContent,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct WriteResult {
    /// Use this reference for subsequent calls. Label removal can replace the original
    /// folder UID, even if a later label change fails. Discard the old reference if changed.
    pub message_ref: String,
    /// applied, unchanged, partial, or unknown. Never blindly retry partial/unknown.
    pub outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub previous_message_ref: Option<String>,
}
impl WriteResult {
    pub(crate) fn applied(message_ref: String) -> Self {
        Self {
            message_ref,
            outcome: "applied",
            revision: None,
            previous_message_ref: None,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SendOutcome {
    Accepted,
    Rejected,
    Unknown,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct SendResult {
    pub outcome: SendOutcome,
    pub replayed: bool,
}

/// Restrict this first version to literal ASCII mailbox addresses, without display names.
pub(crate) fn address(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && value.len() <= 254
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&c))
        && domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}
impl DraftContent {
    // Bridge may translate LF into CRLF during APPEND. Keep send digests and raw
    // draft revisions byte-exact and preserve lone CR and trailing newlines.
    pub(super) fn same_draft(&self, other: &Self) -> bool {
        self.to == other.to
            && self.cc == other.cc
            && self.bcc == other.bcc
            && self.subject == other.subject
            && self.body.replace("\r\n", "\n") == other.body.replace("\r\n", "\n")
    }

    pub(crate) fn validate(&self, limits: &WriteConfig, sending: bool) -> Result<(), MailError> {
        let count = self.to.len() + self.cc.len() + self.bcc.len();
        if count > limits.recipients
            || (sending && count == 0)
            || self
                .to
                .iter()
                .chain(&self.cc)
                .chain(&self.bcc)
                .any(|s| !address(s))
            || self.subject.contains(['\r', '\n', '\0'])
            || self.subject.len() > 512
            || self.body.contains('\0')
            || serde_json::to_vec(self)
                .map_err(|_| MailError::InvalidArguments)?
                .len()
                > limits.message_bytes
        {
            return Err(MailError::InvalidArguments);
        }
        Ok(())
    }
    pub(crate) fn patch(&mut self, patch: DraftPatch) {
        if let Some(v) = patch.to {
            self.to = v;
        }
        if let Some(v) = patch.cc {
            self.cc = v;
        }
        if let Some(v) = patch.bcc {
            self.bcc = v;
        }
        if let Some(v) = patch.subject {
            self.subject = v;
        }
        if let Some(v) = patch.body {
            self.body = v;
        }
    }
}

pub fn valid_sender(value: &str) -> bool {
    address(value)
}
