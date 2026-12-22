//! Attachment transfer decoding and bounded previews. Original bytes never pass through
//! charset conversion; previews do. No parser diagnostics or filenames are logged.
use std::process::Stdio;

use base64::{Engine, engine::general_purpose::STANDARD};
use mail_parser::{
    MessageParser,
    decoders::{charsets::charset_decoder, html::html_to_text},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use super::{AttachmentFile, AttachmentPreview, MailError, MailLimits};

pub(super) fn decode(
    headers: &[u8],
    body: &[u8],
    max_bytes: usize,
) -> Result<(Vec<u8>, Option<String>), MailError> {
    let message = MessageParser::default()
        .parse_headers(headers)
        .ok_or(MailError::InvalidAttachment)?;
    let encoding = message
        .root_part()
        .content_transfer_encoding()
        .unwrap_or("7bit")
        .trim()
        .to_ascii_lowercase();
    let bytes = match encoding.as_str() {
        "7bit" | "8bit" | "binary" => body.to_vec(),
        "base64" => {
            let encoded: Vec<_> = body
                .iter()
                .copied()
                .filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                .collect();
            STANDARD
                .decode(encoded)
                .map_err(|_| MailError::InvalidAttachment)?
        }
        "quoted-printable" => quoted_printable(body)?,
        _ => return Err(MailError::InvalidAttachment),
    };
    if bytes.len() > max_bytes {
        return Err(MailError::AttachmentTooLarge);
    }
    let charset = message
        .content_type()
        .and_then(|c| c.attribute("charset"))
        .map(str::to_owned);
    Ok((bytes, charset))
}

fn quoted_printable(body: &[u8]) -> Result<Vec<u8>, MailError> {
    let mut out = Vec::with_capacity(body.len());
    let mut pos = 0;
    while pos < body.len() {
        if body[pos] != b'=' {
            out.push(body[pos]);
            pos += 1;
        } else if body.get(pos + 1..pos + 3) == Some(b"\r\n") {
            pos += 3;
        } else if body.get(pos + 1) == Some(&b'\n') {
            pos += 2;
        } else {
            let pair = body
                .get(pos + 1..pos + 3)
                .ok_or(MailError::InvalidAttachment)?;
            let high = (pair[0] as char)
                .to_digit(16)
                .ok_or(MailError::InvalidAttachment)?;
            let low = (pair[1] as char)
                .to_digit(16)
                .ok_or(MailError::InvalidAttachment)?;
            out.push((high * 16 + low) as u8);
            pos += 3;
        }
    }
    Ok(out)
}

pub(super) async fn preview(
    file: AttachmentFile,
    limits: &MailLimits,
) -> Result<AttachmentPreview, MailError> {
    let (text, truncated, needs_ocr) = match file.mime_type.as_str() {
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" => (None, false, false),
        "application/pdf" => {
            let (text, truncated) = crate::observability::stage("pdf_extraction", async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(limits.attachment_extract_seconds),
                    pdf_text(&file.bytes, limits),
                )
                .await
                .map_err(|_| {
                    crate::observability::metrics().event("pdf_extraction", "timeout");
                    MailError::ExtractionUnavailable
                })?
            })
            .await?;
            let needs_ocr = text.trim().is_empty();
            (Some(text), truncated, needs_ocr)
        }
        mime if mime.starts_with("text/")
            || matches!(
                mime,
                "application/json" | "application/xml" | "application/xhtml+xml"
            ) =>
        {
            let charset = file.charset.as_deref().unwrap_or("utf-8");
            let mut text = if charset.eq_ignore_ascii_case("utf-8")
                || charset.eq_ignore_ascii_case("utf8")
            {
                String::from_utf8(file.bytes.clone()).map_err(|_| MailError::InvalidAttachment)?
            } else {
                let decoder =
                    charset_decoder(charset.as_bytes()).ok_or(MailError::UnsupportedAttachment)?;
                decoder(&file.bytes)
            };
            if matches!(mime, "text/html" | "application/xhtml+xml") {
                text = html_to_text(&text);
            }
            let truncated = truncate(&mut text, limits.attachment_text_bytes);
            (Some(text), truncated, false)
        }
        _ => return Err(MailError::UnsupportedAttachment),
    };
    if truncated {
        crate::observability::metrics().event("attachment_preview", "truncated");
    }
    if let Some(text) = &text {
        crate::observability::metrics().bytes("attachment_preview", text.len());
    }
    Ok(AttachmentPreview {
        file,
        text,
        truncated,
        needs_ocr,
    })
}

fn truncate(text: &mut String, limit: usize) -> bool {
    if text.len() <= limit {
        return false;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    true
}

async fn pdf_text(bytes: &[u8], limits: &MailLimits) -> Result<(String, bool), MailError> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(MailError::InvalidAttachment);
    }
    let mut command = Command::new("pdftotext");
    command
        .args(["-q", "-enc", "UTF-8", "-nopgbrk", "-", "-"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default());
    #[cfg(unix)]
    {
        let cpu_seconds = limits.attachment_extract_seconds;
        #[cfg(target_os = "linux")]
        let memory_bytes = limits.attachment_pdf_memory_bytes;
        // SAFETY: the post-fork closure only calls async-signal-safe setrlimit and
        // constructs an OS error on failure. It neither allocates nor takes locks.
        unsafe {
            command.pre_exec(move || {
                let cpu = libc::rlimit {
                    rlim_cur: cpu_seconds as libc::rlim_t,
                    rlim_max: cpu_seconds as libc::rlim_t,
                };
                if libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                #[cfg(target_os = "linux")]
                {
                    let memory = libc::rlimit {
                        rlim_cur: memory_bytes as libc::rlim_t,
                        rlim_max: memory_bytes as libc::rlim_t,
                    };
                    if libc::setrlimit(libc::RLIMIT_AS, &memory) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    extract_output(command, bytes, limits.attachment_text_bytes).await
}

async fn extract_output(
    mut command: Command,
    bytes: &[u8],
    output_bytes: usize,
) -> Result<(String, bool), MailError> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| MailError::ExtractionUnavailable)?;
    let mut stdin = child.stdin.take().ok_or(MailError::ExtractionUnavailable)?;
    let stdout = child
        .stdout
        .take()
        .ok_or(MailError::ExtractionUnavailable)?;
    let mut output = Vec::new();
    {
        let writing = async move {
            stdin.write_all(bytes).await?;
            stdin.shutdown().await
        };
        let reading = async {
            stdout
                .take(output_bytes as u64 + 1)
                .read_to_end(&mut output)
                .await
        };
        tokio::pin!(writing, reading);
        tokio::select! {
            result = &mut reading => { result.map_err(|_| MailError::ExtractionUnavailable)?; }
            result = &mut writing => {
                // A failed writer means the parser closed its input; its exit status
                // below determines whether the document was invalid.
                let _ = result;
                reading.await.map_err(|_| MailError::ExtractionUnavailable)?;
            }
        }
    }
    let truncated = output.len() > output_bytes;
    if truncated {
        child
            .kill()
            .await
            .map_err(|_| MailError::ExtractionUnavailable)?;
        output.truncate(output_bytes);
        // A byte-limited pipe read may end inside the last UTF-8 character.
        while std::str::from_utf8(&output).is_err_and(|e| e.error_len().is_none()) {
            output.pop();
        }
    } else if !child
        .wait()
        .await
        .map_err(|_| MailError::ExtractionUnavailable)?
        .success()
    {
        return Err(MailError::ExtractionUnavailable);
    }
    let text = String::from_utf8(output).map_err(|_| MailError::InvalidAttachment)?;
    Ok((text, truncated))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_and_cancellation_kill_the_extractor_process() {
        use std::time::Duration;
        for cancel in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("pid");
            let mut command = Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    "echo $$ > \"$1\"; exec sleep 30",
                    "synthetic-extractor",
                ])
                .arg(&pid_file);
            let task = tokio::spawn(async move {
                tokio::time::timeout(
                    Duration::from_secs(2),
                    extract_output(command, b"synthetic", 64),
                )
                .await
            });
            let pid: libc::pid_t = tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    if let Ok(value) = std::fs::read_to_string(&pid_file)
                        && let Ok(pid) = value.trim().parse()
                    {
                        break pid;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert!(pid > 0);
            if cancel {
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                assert!(
                    task.await.unwrap().is_err(),
                    "slow extractor did not time out"
                );
            }
            tokio::time::timeout(Duration::from_secs(2), async {
                // SAFETY: signal zero checks existence of our synthetic child's PID.
                while unsafe { libc::kill(pid, 0) } == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("extractor survived cancellation or timeout");
        }
        assert!(matches!(
            extract_output(Command::new("/nonexistent/synthetic-extractor"), b"", 64).await,
            Err(MailError::ExtractionUnavailable)
        ));
    }

    pub(crate) fn pdf(text: &str) -> Vec<u8> {
        // A complete, synthetic PDF with an xref table and one text layer.
        let content = format!("BT /F1 12 Tf 30 100 Td ({text}) Tj ET\n");
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_owned(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
        ];
        let mut pdf = "%PDF-1.4\n".to_owned();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
        }
        let xref = pdf.len();
        pdf.push_str("xref\n0 6\n0000000000 65535 f \n");
        for offset in offsets {
            pdf.push_str(&format!("{offset:010} 00000 n \n"));
        }
        pdf.push_str(&format!(
            "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        ));
        pdf.into_bytes()
    }

    fn file(mime: &str, bytes: Vec<u8>) -> AttachmentFile {
        AttachmentFile {
            part_ref: "synthetic".into(),
            uri: "proton-mail://attachment/synthetic".into(),
            filename: None,
            mime_type: mime.into(),
            size_bytes: bytes.len(),
            bytes,
            sha256: String::new(),
            charset: None,
        }
    }

    #[test]
    fn transfer_decoding_preserves_original_binary_bytes_and_rejects_damage() {
        let original = b"\x00\xff\r\n\x80=";
        let encoded = format!("{}\r\n", STANDARD.encode(original));
        let headers =
            b"Content-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\n";
        assert_eq!(
            decode(headers, encoded.as_bytes(), 100).unwrap().0,
            original
        );
        assert_eq!(
            decode(headers, encoded.as_bytes(), 3).unwrap_err(),
            MailError::AttachmentTooLarge
        );
        for body in ["YWJj!", "YQ=", "YQ==garbage"] {
            assert_eq!(
                decode(headers, body.as_bytes(), 100).unwrap_err(),
                MailError::InvalidAttachment
            );
        }
        let headers = b"Content-Type: text/plain; charset=iso-8859-1\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n";
        let (bytes, charset) = decode(headers, b"caf=E9=\r\n=00=3D\r\n", 100).unwrap();
        assert_eq!(bytes, b"caf\xe9\x00=\r\n");
        assert_eq!(charset.as_deref(), Some("iso-8859-1"));
        assert_eq!(
            decode(headers, b"abc=Z0", 100).unwrap_err(),
            MailError::InvalidAttachment
        );
        let headers = b"Content-Transfer-Encoding: x-unknown\r\n\r\n";
        assert_eq!(
            decode(headers, b"abc", 100).unwrap_err(),
            MailError::InvalidAttachment
        );
    }

    #[tokio::test]
    async fn text_preview_respects_charset_html_and_utf8_boundaries() {
        let limits = MailLimits {
            attachment_text_bytes: 4,
            ..Default::default()
        };
        let mut source = file("text/plain", b"caf\xe9".to_vec());
        source.charset = Some("iso-8859-1".into());
        let result = preview(source, &limits).await.unwrap();
        assert_eq!(result.file.bytes, b"caf\xe9");
        assert_eq!(result.text.as_deref(), Some("caf"));
        assert!(result.truncated);
        let result = preview(
            file(
                "text/html",
                b"<p>Hello</p><img src=\"https://example.org/tracker\">".to_vec(),
            ),
            &MailLimits::default(),
        )
        .await
        .unwrap();
        assert!(result.text.as_deref().unwrap().contains("Hello"));
        assert!(!result.text.unwrap().contains("<img"));
        assert!(matches!(
            preview(file("application/zip", vec![1]), &limits).await,
            Err(MailError::UnsupportedAttachment)
        ));
    }

    #[tokio::test]
    async fn pdf_extraction_is_bounded_and_identifies_an_empty_text_layer() {
        let source = pdf("Synthetic invoice 123");
        let result = preview(
            file("application/pdf", source.clone()),
            &MailLimits::default(),
        )
        .await
        .unwrap();
        assert_eq!(result.text.unwrap().trim(), "Synthetic invoice 123");
        assert!(!result.truncated);
        assert!(!result.needs_ocr);
        assert_eq!(result.file.bytes, source);
        let limits = MailLimits {
            attachment_text_bytes: 9,
            ..Default::default()
        };
        let result = preview(
            file("application/pdf", pdf("Synthetic invoice 123")),
            &limits,
        )
        .await
        .unwrap();
        assert_eq!(result.text.as_deref(), Some("Synthetic"));
        assert!(result.truncated);
        let result = preview(file("application/pdf", pdf("")), &limits)
            .await
            .unwrap();
        assert!(result.needs_ocr);
        assert!(matches!(
            preview(file("application/pdf", b"not a PDF".to_vec()), &limits).await,
            Err(MailError::InvalidAttachment)
        ));
    }
}
