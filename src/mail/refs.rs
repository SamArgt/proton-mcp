use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use super::MailError;
use crate::index::Position;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub(super) enum Reference {
    Folder {
        folder: String,
    },
    Message {
        folder: String,
        generation: u32,
        uid: u32,
    },
    Part {
        folder: String,
        generation: u32,
        uid: u32,
        path: String,
    },
}

#[derive(Debug)]
pub(super) struct Cursor {
    pub generation: u32,
    pub nonce: [u8; 32],
    pub session: i64,
    pub position: Position,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    version: u8,
    owner: String,
    reference: Reference,
}

// v2: version, kind, big-endian folder byte length, wire folder, then
// generation and UID for messages/parts, followed by the part path for parts.
const COMPACT: u8 = 2;
const FOLDER: u8 = 1;
const MESSAGE: u8 = 2;
const PART: u8 = 3;
const CURSOR: u8 = 4;

impl Reference {
    fn compact(&self) -> Option<Vec<u8>> {
        let (kind, folder) = match self {
            Self::Folder { folder } => (FOLDER, folder),
            Self::Message { folder, .. } => (MESSAGE, folder),
            Self::Part { folder, .. } => (PART, folder),
        };
        let mut bytes = vec![COMPACT, kind];
        bytes.extend(u16::try_from(folder.len()).ok()?.to_be_bytes());
        bytes.extend(folder.as_bytes());
        if let Self::Message {
            generation, uid, ..
        }
        | Self::Part {
            generation, uid, ..
        } = self
        {
            bytes.extend(generation.to_be_bytes());
            bytes.extend(uid.to_be_bytes());
        }
        if let Self::Part { path, .. } = self {
            bytes.extend(path.as_bytes());
        }
        Some(bytes)
    }

    fn from_compact(bytes: &[u8]) -> Option<Self> {
        let &[COMPACT, kind, hi, lo, ref rest @ ..] = bytes else {
            return None;
        };
        let (folder, rest) = rest.split_at_checked(u16::from_be_bytes([hi, lo]) as usize)?;
        let folder = str::from_utf8(folder).ok()?.to_owned();
        if folder.is_empty() {
            return None;
        }
        if kind == FOLDER && rest.is_empty() {
            return Some(Self::Folder { folder });
        }
        let (generation, rest) = rest.split_first_chunk()?;
        let (uid, path) = rest.split_first_chunk()?;
        let generation = u32::from_be_bytes(*generation);
        let uid = u32::from_be_bytes(*uid);
        match kind {
            MESSAGE if path.is_empty() => Some(Self::Message {
                folder,
                generation,
                uid,
            }),
            PART => Some(Self::Part {
                folder,
                generation,
                uid,
                path: str::from_utf8(path).ok()?.to_owned(),
            }),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(super) struct References {
    owner: String,
    key: Vec<u8>,
    max_bytes: usize,
}

impl References {
    pub fn new(owner: String, key: Vec<u8>) -> Result<Self, String> {
        if owner.is_empty() || owner.len() > 256 {
            return Err("invalid mailbox_owner".into());
        }
        if key.len() < 32 || key.len() > 4096 {
            return Err("invalid reference_key_file: require 32–4096 bytes".into());
        }
        Ok(Self {
            owner,
            key,
            max_bytes: super::MailLimits::default().reference_bytes,
        })
    }
    pub fn with_limit(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }
    fn mac(&self, body: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC accepts any key size");
        if body.first() == Some(&COMPACT) {
            // Authenticate the owner without repeating it on the wire. The
            // prefix separates this input from a v1 JSON payload.
            mac.update(b"proton-mcp/reference/v2\0");
            mac.update(&(self.owner.len() as u16).to_be_bytes());
            mac.update(self.owner.as_bytes());
        }
        mac.update(body);
        mac
    }

    // The caller repeats the search. Authenticate its digest (including the
    // folder) as associated data instead of echoing it in every cursor.
    pub fn sign_cursor(&self, cursor: Cursor, digest: &[u8; 32]) -> String {
        let mut body = vec![COMPACT, CURSOR];
        body.extend(cursor.generation.to_be_bytes());
        body.extend(cursor.nonce);
        body.extend(cursor.session.to_be_bytes());
        match cursor.position {
            Position::Offset(offset) => body.extend((offset as u64).to_be_bytes()),
            Position::Before(date, uid) => {
                body.extend(date.to_be_bytes());
                body.extend(uid.to_be_bytes());
            }
        }
        let mut mac = self.mac(&body);
        mac.update(digest);
        body.extend(mac.finalize().into_bytes());
        URL_SAFE_NO_PAD.encode(body)
    }

    pub fn verify_cursor(&self, input: &str, digest: &[u8; 32]) -> Result<Cursor, MailError> {
        let invalid = MailError::InvalidReference;
        if input.len() > self.max_bytes {
            return Err(invalid);
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(input)
            .map_err(|_| MailError::InvalidReference)?;
        let (body, tag) = bytes
            .split_last_chunk::<32>()
            .ok_or(MailError::InvalidReference)?;
        let mut mac = self.mac(body);
        mac.update(digest);
        mac.verify_slice(tag)
            .map_err(|_| MailError::InvalidReference)?;
        let [COMPACT, CURSOR, rest @ ..] = body else {
            return Err(invalid);
        };
        let (generation, rest) = rest
            .split_first_chunk()
            .ok_or(MailError::InvalidReference)?;
        let (nonce, rest) = rest
            .split_first_chunk()
            .ok_or(MailError::InvalidReference)?;
        let (session, rest) = rest
            .split_first_chunk()
            .ok_or(MailError::InvalidReference)?;
        let (value, rest) = rest
            .split_first_chunk()
            .ok_or(MailError::InvalidReference)?;
        let position = if rest.is_empty() {
            Position::Offset(
                usize::try_from(u64::from_be_bytes(*value))
                    .map_err(|_| MailError::InvalidReference)?,
            )
        } else {
            Position::Before(
                i64::from_be_bytes(*value),
                u32::from_be_bytes(rest.try_into().map_err(|_| MailError::InvalidReference)?),
            )
        };
        Ok(Cursor {
            generation: u32::from_be_bytes(*generation),
            nonce: *nonce,
            session: i64::from_be_bytes(*session),
            position,
        })
    }

    pub fn sign(&self, reference: Reference) -> String {
        let payload = reference.compact().unwrap_or_else(|| {
            serde_json::to_vec(&Payload {
                version: 1,
                owner: self.owner.clone(),
                reference,
            })
            .expect("reference serializes")
        });
        format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(&payload),
            URL_SAFE_NO_PAD.encode(self.mac(&payload).finalize().into_bytes())
        )
    }
    pub fn verify(&self, input: &str) -> Result<Reference, MailError> {
        if input.len() > self.max_bytes {
            return Err(MailError::InvalidReference);
        }
        let (body, signature) = input.split_once('.').ok_or(MailError::InvalidReference)?;
        let body = URL_SAFE_NO_PAD
            .decode(body)
            .map_err(|_| MailError::InvalidReference)?;
        let signature = URL_SAFE_NO_PAD
            .decode(signature)
            .map_err(|_| MailError::InvalidReference)?;
        self.mac(&body)
            .verify_slice(&signature)
            .map_err(|_| MailError::InvalidReference)?;
        if body.first() == Some(&COMPACT) {
            return Reference::from_compact(&body).ok_or(MailError::InvalidReference);
        }
        // Existing references use the original JSON format.
        let payload: Payload =
            serde_json::from_slice(&body).map_err(|_| MailError::InvalidReference)?;
        if payload.version != 1 || payload.owner != self.owner {
            return Err(MailError::InvalidReference);
        }
        Ok(payload.reference)
    }
    pub fn folder(&self, input: Option<&str>) -> Result<String, MailError> {
        match input {
            None => Ok("INBOX".to_owned()),
            Some(input) => match self.verify(input)? {
                Reference::Folder { folder } => Ok(folder),
                _ => Err(MailError::InvalidReference),
            },
        }
    }
    pub fn message(&self, input: &str) -> Result<(String, u32, u32), MailError> {
        match self.verify(input)? {
            Reference::Message {
                folder,
                generation,
                uid,
            } if uid > 0 && generation > 0 => Ok((folder, generation, uid)),
            _ => Err(MailError::InvalidReference),
        }
    }

    // A legacy and a compact reference can identify the same message.
    pub fn same_message(&self, a: &str, b: &str) -> Result<bool, MailError> {
        Ok(self.message(a)? == self.message(b)?)
    }

    pub fn part(&self, input: &str) -> Result<(String, u32, u32, String), MailError> {
        match self.verify(input)? {
            Reference::Part {
                folder,
                generation,
                uid,
                path,
            } if uid > 0
                && generation > 0
                && !path.is_empty()
                && path.split('.').all(|segment| {
                    segment.bytes().all(|b| b.is_ascii_digit())
                        && segment
                            .parse::<u32>()
                            .is_ok_and(|n| n > 0 && n.to_string() == segment)
                }) =>
            {
                Ok((folder, generation, uid, path))
            }
            _ => Err(MailError::InvalidReference),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_references_remain_usable_alongside_compact_references() {
        let refs = References::new("owner".into(), vec![7; 32]).unwrap();
        let legacy = |reference: &str| {
            let body = format!(r#"{{"version":1,"owner":"owner","reference":{reference}}}"#);
            let mut mac = Hmac::<Sha256>::new_from_slice(&[7; 32]).unwrap();
            mac.update(body.as_bytes());
            format!(
                "{}.{}",
                URL_SAFE_NO_PAD.encode(body),
                URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
            )
        };
        let folder = legacy(r#"{"type":"Folder","folder":"INBOX"}"#);
        let message = legacy(r#"{"type":"Message","folder":"INBOX","generation":7,"uid":42}"#);
        let part =
            legacy(r#"{"type":"Part","folder":"INBOX","generation":7,"uid":42,"path":"1.2"}"#);
        assert_eq!(refs.folder(Some(&folder)).unwrap(), "INBOX");
        assert_eq!(refs.message(&message).unwrap(), ("INBOX".into(), 7, 42));
        let replacement = |uid| {
            refs.sign(Reference::Message {
                folder: "INBOX".into(),
                generation: 7,
                uid,
            })
        };
        assert!(refs.same_message(&message, &replacement(42)).unwrap());
        assert!(!refs.same_message(&message, &replacement(43)).unwrap());
        assert_eq!(
            refs.part(&part).unwrap(),
            ("INBOX".into(), 7, 42, "1.2".into())
        );
        let other = References::new("other".into(), vec![7; 32]).unwrap();
        for token in [folder, message, part] {
            let compact = refs.sign(refs.verify(&token).unwrap());
            assert!(compact.len() * 2 < token.len());
            assert_eq!(refs.sign(refs.verify(&compact).unwrap()), compact);
            assert_eq!(
                other.verify(&token).unwrap_err(),
                MailError::InvalidReference
            );
            assert_eq!(
                other.verify(&compact).unwrap_err(),
                MailError::InvalidReference
            );
        }
    }

    #[test]
    fn compact_parts_preserve_multibyte_folders_and_reject_malformed_payloads() {
        let refs = References::new("owner".into(), vec![7; 32]).unwrap();
        let folder = "Folders/Café.旅行".to_owned();
        let token = refs.sign(Reference::Part {
            folder: folder.clone(),
            generation: u32::MAX,
            uid: 42,
            path: "10.2.3".into(),
        });
        assert_eq!(
            refs.part(&token).unwrap(),
            (folder, u32::MAX, 42, "10.2.3".into())
        );
        assert_eq!(
            refs.message(&token).unwrap_err(),
            MailError::InvalidReference
        );
        for body in [
            &[COMPACT, FOLDER, 0, 0][..],
            &[COMPACT, FOLDER, 0, 2, b'x'],
            &[COMPACT, FOLDER, 0, 1, 0xff],
            &[COMPACT, FOLDER, 0, 1, b'x', 0],
            &[COMPACT, MESSAGE, 0, 1, b'x', 0, 0, 0, 1],
            &[COMPACT, MESSAGE, 0, 1, b'x', 0, 0, 0, 1, 0, 0, 0, 2, 0],
            &[COMPACT, 99, 0, 1, b'x', 0, 0, 0, 1, 0, 0, 0, 2],
        ] {
            let signed = format!(
                "{}.{}",
                URL_SAFE_NO_PAD.encode(body),
                URL_SAFE_NO_PAD.encode(refs.mac(body).finalize().into_bytes())
            );
            assert_eq!(
                refs.verify(&signed).unwrap_err(),
                MailError::InvalidReference
            );
        }
    }

    #[test]
    fn cursors_bind_owner_search_and_position() {
        let refs = References::new("owner".into(), vec![7; 32]).unwrap();
        let other = References::new("other".into(), vec![7; 32]).unwrap();
        for position in [Position::Offset(100), Position::Before(-100, 42)] {
            let token = refs.sign_cursor(
                Cursor {
                    generation: 7,
                    nonce: [2; 32],
                    session: 8,
                    position,
                },
                &[1; 32],
            );
            assert!(token.len() <= 120);
            assert!(refs.verify(&token).is_err());
            assert!(other.verify_cursor(&token, &[1; 32]).is_err());
            assert!(refs.verify_cursor(&token, &[2; 32]).is_err());
            let cursor = refs.verify_cursor(&token, &[1; 32]).unwrap();
            assert_eq!(cursor.nonce, [2; 32]);
            assert_eq!(refs.sign_cursor(cursor, &[1; 32]), token);
        }
    }
    #[test]
    fn references_bind_owner_type_folder_generation_and_uid() {
        let refs = References::new("owner".into(), vec![7; 32]).unwrap();
        let token = refs.sign(Reference::Message {
            folder: "INBOX".into(),
            generation: 1,
            uid: 42,
        });
        assert_eq!(refs.message(&token).unwrap(), ("INBOX".into(), 1, 42));
        assert_eq!(
            refs.folder(Some(&token)).unwrap_err(),
            MailError::InvalidReference
        );
        let wrong = References::new("other-owner".into(), vec![7; 32]).unwrap();
        assert_eq!(
            wrong.message(&token).unwrap_err(),
            MailError::InvalidReference
        );
        let folder_token = refs.sign(Reference::Folder {
            folder: "INBOX".into(),
        });
        assert_eq!(
            refs.message(&folder_token).unwrap_err(),
            MailError::InvalidReference
        );
        let mut bytes = token.into_bytes();
        bytes[10] ^= 1;
        assert_eq!(
            refs.message(std::str::from_utf8(&bytes).unwrap())
                .unwrap_err(),
            MailError::InvalidReference
        );
    }
}
