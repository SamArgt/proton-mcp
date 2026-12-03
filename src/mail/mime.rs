use async_imap::imap_proto::{BodyContentCommon, BodyStructure};
use mail_parser::{MessageParser, MimeHeaders};

use super::{Envelope, MailError, TEXT_OUTPUT_BYTES};

#[derive(Debug)]
pub(super) struct Part {
    pub path: Vec<u32>,
    pub mime_type: String,
    pub size: u32,
    pub attachment: bool,
}
impl Part {
    pub fn path_string(&self) -> String {
        self.path
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(".")
    }
}

pub(super) fn parts(structure: &BodyStructure<'_>) -> Result<Vec<Part>, MailError> {
    let mut result = Vec::new();
    walk(structure, Vec::new(), false, &mut result)?;
    Ok(result)
}

fn is_attachment(common: &BodyContentCommon<'_>) -> bool {
    common.disposition.as_ref().is_some_and(|d| {
        d.ty.eq_ignore_ascii_case("attachment")
            || d.params.as_ref().is_some_and(|p| {
                p.iter()
                    .any(|(k, _)| k.to_ascii_lowercase().starts_with("filename"))
            })
    }) || common.ty.params.as_ref().is_some_and(|p| {
        p.iter()
            .any(|(k, _)| k.to_ascii_lowercase().starts_with("name"))
    })
}

fn walk(
    structure: &BodyStructure<'_>,
    path: Vec<u32>,
    inherited_attachment: bool,
    result: &mut Vec<Part>,
) -> Result<(), MailError> {
    if path.len() > 32 || result.len() >= 128 {
        return Err(MailError::Unavailable);
    }
    match structure {
        BodyStructure::Multipart { common, bodies, .. } => {
            for (i, body) in bodies.iter().enumerate() {
                let mut child = path.clone();
                child.push(i as u32 + 1);
                walk(
                    body,
                    child,
                    inherited_attachment || is_attachment(common),
                    result,
                )?;
            }
        }
        BodyStructure::Basic { common, other, .. }
        | BodyStructure::Text { common, other, .. }
        | BodyStructure::Message { common, other, .. } => {
            let mime_type = format!(
                "{}/{}",
                common.ty.ty.to_ascii_lowercase(),
                common.ty.subtype.to_ascii_lowercase()
            );
            let attachment = inherited_attachment
                || is_attachment(common)
                || !matches!(mime_type.as_str(), "text/plain" | "text/html");
            result.push(Part {
                path: if path.is_empty() { vec![1] } else { path },
                mime_type,
                size: other.octets,
                attachment,
            });
        }
    }
    Ok(())
}

pub(super) fn selected_text(parts: &[Part]) -> Option<&Part> {
    parts
        .iter()
        .find(|p| !p.attachment && p.mime_type == "text/plain")
        .or_else(|| {
            parts
                .iter()
                .find(|p| !p.attachment && p.mime_type == "text/html")
        })
}

pub(super) fn envelope(headers: &[u8]) -> Envelope {
    let Some(message) = MessageParser::default().parse_headers(headers) else {
        return Envelope::default();
    };
    Envelope {
        sender: message
            .from()
            .and_then(|a| a.first())
            .and_then(|a| a.address())
            .map(str::to_owned),
        recipients: message
            .to()
            .into_iter()
            .chain(message.cc())
            .flat_map(|a| a.iter())
            .filter_map(|a| a.address().map(str::to_owned))
            .collect(),
        subject: message.subject().map(str::to_owned),
        date: message.date().map(|d| d.to_rfc3339()),
    }
}

pub(super) fn filename(headers: &[u8]) -> Option<String> {
    MessageParser::default()
        .parse_headers(headers)
        .and_then(|m| m.attachment_name().map(str::to_owned))
}

pub(super) fn text(headers: &[u8], body: &[u8]) -> (String, bool) {
    let mut raw = headers.to_vec();
    if !raw.ends_with(b"\r\n\r\n") && !raw.ends_with(b"\n\n") {
        if !raw.ends_with(b"\n") {
            raw.extend_from_slice(b"\r\n");
        }
        raw.extend_from_slice(b"\r\n");
    }
    raw.extend_from_slice(body);
    let mut text = MessageParser::default()
        .parse(&raw)
        .and_then(|m| m.body_text(0).map(|t| t.into_owned()))
        .unwrap_or_default();
    let truncated = text.len() > TEXT_OUTPUT_BYTES;
    if truncated {
        let mut end = TEXT_OUTPUT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    (text, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_headers_filename_and_text_without_remote_content() {
        let envelope = envelope(b"From: Robot <robot@example.org>\r\nTo: Person <person@example.org>\r\nSubject: =?UTF-8?B?RmFjdHVyZSDDqQ==?=\r\n\r\n");
        assert_eq!(envelope.subject.as_deref(), Some("Facture é"));
        assert_eq!(envelope.sender.as_deref(), Some("robot@example.org"));
        assert_eq!(
            filename(
                b"Content-Disposition: attachment; filename*=utf-8''facture-%C3%A9.pdf\r\n\r\n"
            )
            .as_deref(),
            Some("facture-é.pdf")
        );
        let (body, truncated) = text(
            b"Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n",
            b"Qm9uam91ciDDqQ==",
        );
        assert_eq!(body, "Bonjour é");
        assert!(!truncated);
        let (html, _) = text(
            b"Content-Type: text/html; charset=utf-8\r\n\r\n",
            b"<p>Hello</p><img src=\"https://example.org/tracker\">",
        );
        assert!(html.contains("Hello"));
        assert!(!html.contains("<img"));
    }
    #[test]
    fn decoded_text_limit_preserves_utf8() {
        let body = "é".repeat(TEXT_OUTPUT_BYTES);
        let (text, truncated) = text(
            b"Content-Type: text/plain; charset=utf-8\r\n\r\n",
            body.as_bytes(),
        );
        assert!(truncated);
        assert_eq!(text.len(), TEXT_OUTPUT_BYTES);
    }
}
