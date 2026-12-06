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
        "References",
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
    ] {
        if msg
            .headers_raw()
            .filter(|(field, _)| field.eq_ignore_ascii_case(name))
            .count()
            > 1
        {
            return Err(fail);
        }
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
    if addresses(msg.from())? != vec![sender.to_owned()] {
        return Err(fail);
    }
    let body = msg.body_text(0).ok_or(fail)?;
    if body.contains('\u{fffd}') {
        return Err(fail);
    }
    let content = DraftContent {
        to: addresses(msg.to())?,
        cc: addresses(msg.cc())?,
        bcc: addresses(msg.bcc())?,
        subject: msg.subject().unwrap_or_default().into(),
        body: body.into_owned(),
    };
    if content.subject.contains('\u{fffd}') {
        return Err(fail);
    }
    content.validate(limits, false).map_err(|_| fail)?;
    Ok(content)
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
}

#[cfg(test)]
mod unsupported_tests {
    use super::*;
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
