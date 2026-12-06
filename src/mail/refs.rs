use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use super::MailError;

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
    IndexCursor {
        folder: String,
        generation: u32,
        filter: String,
        nonce: String,
        session: i64,
        offset: usize,
    },
    Cursor {
        folder: String,
        generation: u32,
        filter: String,
        next_uid: u32,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    version: u8,
    owner: String,
    reference: Reference,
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
    pub fn sign(&self, reference: Reference) -> String {
        let payload = serde_json::to_vec(&Payload {
            version: 1,
            owner: self.owner.clone(),
            reference,
        })
        .expect("reference serializes");
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC accepts any key size");
        mac.update(&payload);
        format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(&payload),
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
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
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC accepts any key size");
        mac.update(&body);
        mac.verify_slice(&signature)
            .map_err(|_| MailError::InvalidReference)?;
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
    fn indexed_cursors_require_the_instance_nonce() {
        let refs = References::new("owner".into(), vec![7; 32]).unwrap();
        let token = refs.sign(Reference::IndexCursor {
            folder: "INBOX".into(),
            generation: 1,
            filter: "query".into(),
            nonce: "instance".into(),
            session: 1,
            offset: 0,
        });
        let (body, _) = token.split_once('.').unwrap();
        let mut payload: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap();
        payload["reference"]
            .as_object_mut()
            .unwrap()
            .remove("nonce");
        let body = serde_json::to_vec(&payload).unwrap();
        let mut mac = Hmac::<Sha256>::new_from_slice(&[7; 32]).unwrap();
        mac.update(&body);
        let malformed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(&body),
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        );
        assert!(matches!(
            refs.verify(&malformed),
            Err(MailError::InvalidReference)
        ));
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
