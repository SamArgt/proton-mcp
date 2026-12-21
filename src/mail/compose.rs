//! Plain-text MIME only: header values cannot inject headers; SMTP omits Bcc.
use super::{
    MailError,
    write::{DraftContent, WriteConfig},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use mail_parser::{MessageParser, MimeHeaders};

pub(super) fn encode(content: &DraftContent, sender: &str, id: &str, draft: bool) -> Vec<u8> {
    let mut output = format!(
        "From: {sender}\r\nDate: {}\r\nMessage-ID: <{id}@proton-mcp.invalid>\r\n",
        chrono::Utc::now().to_rfc2822()
    );
    for (name, addresses) in [
        ("To", &content.to),
        ("Cc", &content.cc),
        ("Bcc", &content.bcc),
    ] {
        if name == "Bcc" && !draft {
            continue;
        }
        if !addresses.is_empty() {
            output.push_str(&format!("{name}: {}\r\n", addresses.join(",\r\n ")));
        }
    }
    output.push_str("Subject:");
    // Each encoded word stays below RFC 2047's 75-character limit.
    let mut chunk = String::new();
    for c in content.subject.chars() {
        if chunk.len() + c.len_utf8() > 42 {
            output.push_str(&format!(
                "\r\n =?UTF-8?B?{}?=",
                STANDARD.encode(chunk.as_bytes())
            ));
            chunk.clear();
        }
        chunk.push(c);
    }
    if !chunk.is_empty() {
        output.push_str(&format!(
            "\r\n =?UTF-8?B?{}?=",
            STANDARD.encode(chunk.as_bytes())
        ));
    }
    output.push_str("\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
    let body = STANDARD.encode(content.body.as_bytes());
    for line in body.as_bytes().chunks(76) {
        output.push_str(std::str::from_utf8(line).unwrap());
        output.push_str("\r\n");
    }
    output.into_bytes()
}

pub(super) fn decode(
    raw: &[u8],
    limits: &WriteConfig,
    sender: &str,
) -> Result<DraftContent, MailError> {
    let fail = MailError::UnsupportedOperation;
    let msg = MessageParser::default().parse(raw).ok_or(fail)?;
    if msg.parts.len() != 1
        || !msg.attachments.is_empty()
        || msg.parts[0].is_encoding_problem
        || !msg.parts[0].content_type().is_some_and(|t| {
            t.attribute("charset").is_none_or(|charset| {
                matches!(charset.to_ascii_lowercase().as_str(), "utf-8" | "us-ascii")
            }) && t.c_type.eq_ignore_ascii_case("text")
                && t.c_subtype
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("plain"))
        })
    {
        return Err(fail);
    }
    // Refuse to silently discard thread, reply, or custom composition semantics.
    for header in [
        "Reply-To",
        "In-Reply-To",
        "Resent-From",
        "Disposition-Notification-To",
    ] {
        if msg.header(header).is_some() {
            return Err(fail);
        }
    }
    for name in [
        "From",
        "To",
        "Cc",
        "Bcc",
        "Subject",
        "Content-Type",
        "Content-Transfer-Encoding",
        "References",
        "X-Pm-Internal-Id",
    ] {
        if msg.header_values(name).nth(1).is_some() {
            return Err(fail);
        }
    }
    // Bridge adds the draft's own ID even to standalone messages. Check the
    // entire raw field so an extra parent or malformed token cannot be lost.
    if msg.header("References").is_some() {
        let id = msg.header_raw("X-Pm-Internal-Id").ok_or(fail)?.trim_ascii();
        let references = msg.header_raw("References").ok_or(fail)?.trim_ascii();
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_+/=".contains(&b))
            || references != format!("<{id}@protonmail.internalid>")
        {
            return Err(fail);
        }
    }
    // Bridge supplies the account display name. Only the mailbox determines
    // whether the configured sender can replace this draft.
    let Some([from]) = msg.from().and_then(|a| a.as_list()) else {
        return Err(fail);
    };
    if from.address() != Some(sender) {
        return Err(fail);
    }
    let addresses = |value: Option<&mail_parser::Address<'_>>| -> Result<Vec<String>, MailError> {
        value
            .map(|a| {
                a.iter()
                    .map(|a| {
                        if a.name.is_some() {
                            return Err(fail);
                        }
                        a.address.as_ref().map(|v| v.to_string()).ok_or(fail)
                    })
                    .collect()
            })
            .unwrap_or(Ok(Vec::new()))
    };
    let part = &msg.parts[0];
    let headers = raw.get(..part.offset_body as usize).ok_or(fail)?;
    let transfer = raw
        .get(part.offset_body as usize..part.offset_end as usize)
        .ok_or(fail)?;
    let (body, charset) =
        super::attachment::decode(headers, transfer, limits.message_bytes).map_err(|_| fail)?;
    if charset
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("us-ascii"))
        && !body.is_ascii()
    {
        return Err(fail);
    }
    // Validate bytes, not the presence of U+FFFD: that character can be intentional.
    let body = String::from_utf8(body).map_err(|_| fail)?;
    let content = DraftContent {
        to: addresses(msg.to())?,
        cc: addresses(msg.cc())?,
        bcc: addresses(msg.bcc())?,
        subject: msg.subject().unwrap_or_default().into(),
        body,
    };
    if content.subject.contains('\u{fffd}') {
        validate_unicode_subject(msg.header_raw("Subject").ok_or(fail)?)?;
    }
    content.validate(limits, false).map_err(|_| fail)?;
    Ok(content)
}

/// When the permissive header parser reports U+FFFD, verify the original UTF-8
/// encoded words so actual corruption remains unsupported. Other subjects keep
/// the parser's existing charset support and folding behavior.
fn validate_unicode_subject(mut raw: &str) -> Result<(), MailError> {
    let fail = MailError::UnsupportedOperation;
    while let Some((_, rest)) = raw.split_once("=?") {
        let Some((word, tail)) = rest.split_once("?=") else {
            break;
        };
        let mut fields = word.splitn(3, '?');
        let charset = fields.next().ok_or(fail)?;
        let encoding = fields.next().ok_or(fail)?;
        let data = fields.next().ok_or(fail)?;
        let (header, data) = match encoding {
            "b" | "B" => (
                b"Content-Transfer-Encoding: base64\r\n\r\n".as_slice(),
                data.to_owned(),
            ),
            "q" | "Q" => (
                b"Content-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(),
                data.replace('_', " "),
            ),
            _ => return Err(fail),
        };
        let (decoded, _) =
            super::attachment::decode(header, data.as_bytes(), raw.len()).map_err(|_| fail)?;
        match charset
            .split('*')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "utf-8" | "utf8" => {
                std::str::from_utf8(&decoded).map_err(|_| fail)?;
            }
            "us-ascii" | "ascii" if decoded.is_ascii() => (),
            _ => return Err(fail),
        }
        raw = tail;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plain_text_roundtrip_and_bcc_boundary() {
        let c = DraftContent {
            to: vec!["to@example.org".into()],
            cc: vec![],
            bcc: vec!["private@example.org".into()],
            subject: "Très long sujet 📨".repeat(15),
            body: "Hello\n.\nUnicode é\r\n".into(),
        };
        let raw = encode(&c, "me@example.org", "test", true);
        let decoded = decode(&raw, &WriteConfig::default(), "me@example.org").unwrap();
        assert_eq!(decoded.subject, c.subject);
        assert_eq!(decoded.body, c.body);
        assert_eq!(decoded.bcc, c.bcc);
        let sent = String::from_utf8(encode(&c, "me@example.org", "test", false)).unwrap();
        assert!(!sent.contains("private@example.org"));
        assert!(!sent.contains("Bcc:"));
        let mut bad = c.clone();
        bad.subject = "Hello\r\nBcc: other@example.org".into();
        assert!(bad.validate(&WriteConfig::default(), true).is_err());
    }

    #[test]
    fn literal_replacement_characters_and_empty_content_roundtrip() {
        for text in ["", "A literal � is valid Unicode 📨"] {
            let content = DraftContent {
                to: vec!["to@example.org".into()],
                cc: vec![],
                bcc: vec![],
                subject: text.into(),
                body: text.into(),
            };
            let raw = encode(&content, "me@example.org", "test", true);
            assert_eq!(
                decode(&raw, &WriteConfig::default(), "me@example.org").unwrap(),
                content
            );
        }
        for subject in ["A literal �", "=?UTF-8?Q?A_literal_=EF=BF=BD?="] {
            let raw = format!(
                "From: me@example.org\r\nSubject: {subject}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nA literal �"
            );
            let content =
                decode(raw.as_bytes(), &WriteConfig::default(), "me@example.org").unwrap();
            assert_eq!(content.subject, "A literal �");
            assert_eq!(content.body, "A literal �");
        }
    }

    #[test]
    fn corrupted_text_still_cannot_be_edited() {
        for (subject, charset, encoding, body) in [
            ("Synthetic", "utf-8", "base64", "/w=="),
            ("Synthetic", "utf-8", "quoted-printable", "=FF"),
            ("Synthetic", "us-ascii", "base64", "77+9"),
            ("=?UTF-8?B?/w==?=", "utf-8", "base64", "Ym9keQ=="),
            ("=?UTF-8?Q?=FF?=", "utf-8", "base64", "Ym9keQ=="),
        ] {
            let raw = format!(
                "From: me@example.org\r\nSubject: {subject}\r\nContent-Type: text/plain; charset={charset}\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n{body}"
            );
            assert_eq!(
                decode(raw.as_bytes(), &WriteConfig::default(), "me@example.org"),
                Err(MailError::UnsupportedOperation)
            );
        }
        let raw = b"From: me@example.org\r\nSubject: \xff\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nbody";
        assert_eq!(
            decode(raw, &WriteConfig::default(), "me@example.org"),
            Err(MailError::UnsupportedOperation)
        );
    }
}

#[cfg(test)]
mod unsupported_tests {
    use super::*;
    #[test]
    fn only_a_single_matching_bridge_self_reference_is_editable() {
        let check = |headers: &str| {
            let raw = format!(
                "From: me@example.org\r\n{headers}\r\nContent-Type: text/plain\r\n\r\nbody"
            );
            decode(raw.as_bytes(), &WriteConfig::default(), "me@example.org")
        };
        let id = "X-Pm-Internal-Id: abc-123_==";
        let reference = "References: <abc-123_==@protonmail.internalid>";
        assert!(check(&format!("{id}\r\n{reference}")).is_ok());
        for headers in [
            reference.to_owned(),
            format!("{id}\r\nReferences: <other@protonmail.internalid>"),
            format!("{id}\r\nReferences: <abc-123_==@example.org>"),
            format!("{id}\r\n{reference}\r\n <parent@example.org>"),
            format!("{id}\r\nReferences: <parent@example.org>\r\n{reference}"),
            format!("{id}\r\n{reference}\r\nIn-Reply-To: <parent@example.org>"),
            format!("{id}\r\n{reference}\r\nReply-To: other@example.org"),
            format!("{id}\r\n{reference}\r\n{reference}"),
            format!("{id}\r\n{reference}\r\nx-pm-internal-id: other"),
            "X-Pm-Internal-Id: \r\nReferences: <@protonmail.internalid>".into(),
            "X-Pm-Internal-Id: a@b> <c\r\nReferences: <a@b> <c@protonmail.internalid>".into(),
        ] {
            assert_eq!(
                check(&headers),
                Err(MailError::UnsupportedOperation),
                "{headers}"
            );
        }
    }

    #[test]
    fn display_name_is_allowed_only_on_the_single_configured_sender() {
        let check = |addresses: &str| {
            let raw = format!("From: {addresses}\r\nContent-Type: text/plain\r\n\r\nbody");
            decode(raw.as_bytes(), &WriteConfig::default(), "me@example.org")
        };
        assert!(check("Example <me@example.org>").is_ok());
        for addresses in [
            "Example <other@example.org>",
            "Example <me@example.org>, other@example.org",
            "Example <me@example.org>\r\nFrom: me@example.org",
            "me@example.org\r\nTo: Example <other@example.org>",
            "me@example.org\r\nCc: Example <other@example.org>",
            "me@example.org\r\nBcc: Example <other@example.org>",
        ] {
            assert_eq!(
                check(addresses),
                Err(MailError::UnsupportedOperation),
                "{addresses}"
            );
        }
    }

    #[test]
    fn edits_refuse_attachments_duplicate_headers_and_thread_semantics() {
        for raw in [
            "From: me@example.org\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nbody\r\n--x\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment\r\n\r\nsynthetic\r\n--x--\r\n",
            "From: me@example.org\r\nTo: one@example.org\r\nTo: two@example.org\r\nContent-Type: text/plain\r\n\r\nbody",
            "From: me@example.org\r\nReferences: <prior@example.org>\r\nContent-Type: text/plain\r\n\r\nbody",
        ] {
            assert_eq!(
                decode(raw.as_bytes(), &WriteConfig::default(), "me@example.org"),
                Err(MailError::UnsupportedOperation)
            );
        }
    }
}
