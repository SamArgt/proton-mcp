use async_imap::imap_proto::{BodyContentCommon, BodyStructure};
use mail_parser::{MessageParser, MimeHeaders};

use super::{Envelope, MailError, MailLimits};

#[derive(Debug, Clone)]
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

pub fn parts_configured(
    structure: &BodyStructure<'_>,
    limits: &MailLimits,
) -> Result<Vec<Part>, MailError> {
    let mut result = Vec::new();
    walk(structure, Vec::new(), false, &mut result, limits)?;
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
    limits: &MailLimits,
) -> Result<(), MailError> {
    if path.len() > limits.mime_depth || result.len() >= limits.mime_parts {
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
                    limits,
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

#[cfg(test)]
pub(super) fn text(headers: &[u8], body: &[u8]) -> (String, bool) {
    text_bounded(headers, body, MailLimits::default().text_output_bytes)
}
pub(super) fn text_bounded(headers: &[u8], body: &[u8], output_bytes: usize) -> (String, bool) {
    text_checked(headers, body, output_bytes).unwrap_or_default()
}
pub(super) fn text_checked(
    headers: &[u8],
    body: &[u8],
    output_bytes: usize,
) -> Result<(String, bool), MailError> {
    let mut raw = headers.to_vec();
    if !raw.ends_with(b"\r\n\r\n") && !raw.ends_with(b"\n\n") {
        if !raw.ends_with(b"\n") {
            raw.extend_from_slice(b"\r\n");
        }
        raw.extend_from_slice(b"\r\n");
    }
    raw.extend_from_slice(body);
    let message = MessageParser::default()
        .parse(&raw)
        .ok_or(MailError::Unavailable)?;
    let decoded = message.body_text(0).ok_or(MailError::Unavailable)?;
    let mut text = if message.is_content_type("text", "html") {
        collapse_html_padding(&decoded)
    } else {
        decoded.into_owned()
    };
    let truncated = text.len() > output_bytes;
    if truncated {
        let mut end = output_bytes;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    Ok((text, truncated))
}

// HTML preheaders commonly alternate invisible controls and spaces to fill
// a client's preview. Preserve isolated joiners, spacing and ordinary line breaks.
fn collapse_html_padding(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let mut padding = 0;
    for (i, ch) in text
        .char_indices()
        .chain(std::iter::once((text.len(), '\0')))
    {
        if matches!(
            ch,
            '\u{a0}' | '\u{ad}' | '\u{34f}' | '\u{2000}'
                ..='\u{200f}' | '\u{202f}' | '\u{2060}' | '\u{2800}' | '\u{3164}' | '\u{feff}'
        ) {
            padding += 1;
        } else if !ch.is_whitespace() {
            if padding >= 8 {
                if !out.is_empty() && i < text.len() {
                    out.push(if text[start..i].contains('\n') {
                        '\n'
                    } else {
                        ' '
                    });
                }
            } else {
                out.push_str(&text[start..i]);
            }
            if i < text.len() {
                out.push(ch);
            }
            start = i + ch.len_utf8();
            padding = 0;
        }
    }
    out
}

pub fn index_parts<'a>(
    structure: &'a BodyStructure<'a>,
    limits: &MailLimits,
) -> Result<(Vec<Part>, bool), MailError> {
    #[derive(Default)]
    struct Scan {
        leaves: usize,
        has_attachments: bool,
    }
    fn select<'a>(
        node: &'a BodyStructure<'a>,
        path: Vec<u32>,
        attachment: bool,
        out: &mut Vec<Part>,
        limits: &MailLimits,
        scan: &mut Scan,
    ) -> Result<(), MailError> {
        if path.len() > limits.mime_depth || out.len() >= limits.mime_parts {
            return Err(MailError::Unavailable);
        }
        if let BodyStructure::Multipart { common, bodies, .. } = node {
            let attachment = attachment || is_attachment(common);
            if common.ty.subtype.eq_ignore_ascii_case("alternative") {
                let mut options = Vec::new();
                for (i, body) in bodies.iter().enumerate() {
                    let mut p = path.clone();
                    p.push(i as u32 + 1);
                    let mut parts = Vec::new();
                    select(body, p, attachment, &mut parts, limits, scan)?;
                    options.push(parts);
                }
                if let Some(selected) = options
                    .iter()
                    .find(|p| {
                        p.iter()
                            .any(|p| p.mime_type == "text/plain" && !p.attachment)
                    })
                    .or_else(|| options.iter().find(|p| p.iter().any(|p| !p.attachment)))
                {
                    out.extend(selected.iter().cloned());
                }
            } else {
                for (i, body) in bodies.iter().enumerate() {
                    let mut p = path.clone();
                    p.push(i as u32 + 1);
                    select(body, p, attachment, out, limits, scan)?;
                }
            }
        } else {
            scan.leaves += 1;
            if scan.leaves > limits.mime_parts {
                return Err(MailError::Unavailable);
            }
            walk(node, path, attachment, out, limits)?;
            scan.has_attachments |= out.last().is_some_and(|part| part.attachment);
        }
        if out.len() > limits.mime_parts {
            return Err(MailError::Unavailable);
        }
        Ok(())
    }
    let mut out = Vec::new();
    let mut scan = Scan::default();
    select(structure, Vec::new(), false, &mut out, limits, &mut scan)?;
    out.retain(|p| !p.attachment);
    Ok((out, scan.has_attachments))
}

#[cfg(test)]
mod indexing_tests {
    use super::*;
    use async_imap::imap_proto::{AttributeValue, Response};

    #[test]
    fn indexing_keeps_mixed_bodies_and_one_alternative_without_attachments() {
        let plain = r#"("TEXT" "PLAIN" NIL NIL NIL "7BIT" 5 1)"#;
        let html = r#"("TEXT" "HTML" NIL NIL NIL "7BIT" 12 1)"#;
        let attachment = r#"("TEXT" "PLAIN" ("NAME" "notes.txt") NIL NIL "7BIT" 100 1 NIL ("ATTACHMENT" ("FILENAME" "notes.txt")))"#;
        let raw = format!(
            "* 1 FETCH (BODYSTRUCTURE (({plain}{html} \"ALTERNATIVE\"){plain}{attachment} \"MIXED\"))\r\n"
        );
        let (_, response) = Response::parse(raw.as_bytes()).unwrap();
        let Response::Fetch(_, attributes) = response else {
            panic!("fixture response")
        };
        let AttributeValue::BodyStructure(structure) = &attributes[0] else {
            panic!("fixture structure")
        };
        let (parts, has_attachments) = index_parts(structure, &MailLimits::default()).unwrap();
        assert!(has_attachments);
        assert_eq!(
            parts.iter().map(Part::path_string).collect::<Vec<_>>(),
            ["1.1", "2"]
        );
        let limits = MailLimits {
            mime_depth: 1,
            ..Default::default()
        };
        assert!(index_parts(structure, &limits).is_err());
        let limits = MailLimits {
            mime_parts: 2,
            ..Default::default()
        };
        assert!(index_parts(structure, &limits).is_err());
    }

    #[test]
    fn index_output_limit_is_independent_of_public_read_limit() {
        let source = "readable ".repeat(20000);
        let headers = b"Content-Type: text/plain; charset=utf-8\r\n\r\n";
        let (body, partial) = text_checked(headers, source.as_bytes(), 1_048_576).unwrap();
        assert_eq!(body, source);
        assert!(!partial);
        let (_, partial) = text(headers, source.as_bytes());
        assert!(partial);
        let (body, partial) = text_checked(headers, source.as_bytes(), 100).unwrap();
        assert_eq!(body.len(), 100);
        assert!(partial);
    }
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
    fn only_long_html_padding_runs_are_collapsed_before_utf8_budgeting() {
        let html = b"Content-Type: text/html; charset=utf-8\r\n\r\n";
        let plain = b"Content-Type: text/plain; charset=utf-8\r\n\r\n";
        let padding = "\u{200c}\u{a0}\u{34f}\u{ad}\u{200b}\u{2060}\u{feff}".repeat(4000);
        let useful = "Café 👩‍💻 می\u{200c}خواهم 12\u{202f}€";
        let source = format!("{padding}{useful}");
        assert_eq!(
            text_bounded(html, source.as_bytes(), useful.len()),
            (useful.into(), false)
        );
        assert_eq!(
            text_checked(plain, source.as_bytes(), source.len()).unwrap(),
            (source, false)
        );
        let body = format!(
            "<p>Header</p>{}<p>December</p>",
            "&nbsp;&#8204;".repeat(200)
        );
        let (actual, partial) = text_bounded(html, body.as_bytes(), 30);
        assert!(actual.contains("Header") && actual.contains("December") && !partial);
        let body = format!("A{padding}B");
        assert_eq!(
            text_bounded(html, body.as_bytes(), 10),
            ("A B".into(), false)
        );
    }

    #[test]
    fn decoded_text_limit_preserves_utf8() {
        let body = "é".repeat(MailLimits::default().text_output_bytes);
        let (text, truncated) = text(
            b"Content-Type: text/plain; charset=utf-8\r\n\r\n",
            body.as_bytes(),
        );
        assert!(truncated);
        assert_eq!(text.len(), MailLimits::default().text_output_bytes);
    }
}
