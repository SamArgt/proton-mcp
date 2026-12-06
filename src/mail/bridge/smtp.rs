//! One bounded SMTP transaction over pinned STARTTLS; never retries a submission.
use super::*;
use crate::mail::{
    compose, receipts,
    write::{SendInput, SendOutcome, SendResult},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Smtp<T> {
    stream: T,
    remaining: usize,
}
impl<T: AsyncRead + AsyncWrite + Unpin> Smtp<T> {
    async fn reply(&mut self) -> Result<(u16, Vec<String>), ()> {
        let mut lines = Vec::new();
        let mut code = None;
        loop {
            let mut line = Vec::new();
            loop {
                if self.remaining == 0 || line.len() >= 512 {
                    return Err(());
                }
                self.remaining -= 1;
                let c = self.stream.read_u8().await.map_err(|_| ())?;
                line.push(c);
                if c == b'\n' {
                    break;
                }
            }
            if line.len() < 6
                || !line.ends_with(b"\r\n")
                || !line[..3].iter().all(u8::is_ascii_digit)
            {
                return Err(());
            }
            let n = std::str::from_utf8(&line[..3])
                .map_err(|_| ())?
                .parse::<u16>()
                .map_err(|_| ())?;
            if code.is_some_and(|c| c != n) || !matches!(line[3], b' ' | b'-') {
                return Err(());
            }
            code = Some(n);
            lines.push(String::from_utf8_lossy(&line[4..line.len() - 2]).into_owned());
            if line[3] == b' ' {
                return Ok((n, lines));
            }
            if lines.len() > 100 {
                return Err(());
            }
        }
    }
    async fn command(&mut self, command: &str) -> Result<(u16, Vec<String>), ()> {
        self.stream
            .write_all(command.as_bytes())
            .await
            .map_err(|_| ())?;
        self.stream.write_all(b"\r\n").await.map_err(|_| ())?;
        self.stream.flush().await.map_err(|_| ())?;
        self.reply().await
    }
}
impl MailAdapter {
    pub async fn send(&self, input: SendInput) -> Result<SendResult, MailError> {
        let w = self.writes.as_deref().ok_or(MailError::PermissionDenied)?;
        if !w.config.permissions.send {
            return Err(MailError::PermissionDenied);
        }
        input.content.validate(&w.config, true)?;
        if !(16..=128).contains(&input.idempotency_key.len())
            || !input
                .idempotency_key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        {
            return Err(MailError::InvalidArguments);
        }
        let digest = receipts::digest(
            &w.key,
            &w.owner,
            &w.config.sender,
            &serde_json::to_vec(&input.content).map_err(|_| MailError::InvalidArguments)?,
        );
        let transaction = async {
            let mut store = w
                .receipts
                .as_ref()
                .ok_or(MailError::ReceiptUnavailable)?
                .lock()
                .await;
            // Replays bypass rate limits, but never perform network work.
            if let Some(outcome) = store.lookup(&input.idempotency_key, &digest)? {
                return Ok(SendResult {
                    outcome,
                    replayed: true,
                });
            }
            w.rate(true)?;
            let _permit = self
                .limits
                .semaphore
                .acquire()
                .await
                .map_err(|_| MailError::Unavailable)?;
            store.begin(&input.idempotency_key, &digest)?;
            let message_id = receipts::digest(
                &w.key,
                &w.owner,
                &w.config.sender,
                format!("{}\0{digest}", input.idempotency_key).as_bytes(),
            );
            let raw = compose::encode(&input.content, &w.config.sender, &message_id, false);
            let outcome = self.smtp_send(&input, &raw).await;
            if store
                .finish(&input.idempotency_key, outcome.clone())
                .is_err()
            {
                return Ok(SendResult {
                    outcome: SendOutcome::Unknown,
                    replayed: false,
                });
            }
            Ok(SendResult {
                outcome,
                replayed: false,
            })
        };
        tokio::time::timeout(self.limits.deadline, transaction)
            .await
            .map_err(|_| MailError::OutcomeUnknown)?
    }
    async fn smtp_send(&self, input: &SendInput, raw: &[u8]) -> SendOutcome {
        let w = self.writes.as_ref().unwrap();
        let prepare = async {
            let stream = TcpStream::connect(&w.config.smtp_address)
                .await
                .map_err(|_| ())?;
            let mut plain = Smtp {
                stream,
                remaining: 65536,
            };
            if plain.reply().await?.0 != 220 {
                return Err(());
            }
            let (code, caps) = plain.command("EHLO proton-mcp.invalid").await?;
            if code != 250 || !caps.iter().any(|c| c.eq_ignore_ascii_case("STARTTLS")) {
                return Err(());
            }
            if plain.command("STARTTLS").await?.0 != 220 {
                return Err(());
            }
            let server_name =
                ServerName::try_from(self.config.tls_server_name.clone()).map_err(|_| ())?;
            let stream = self
                .tls
                .connect(server_name, plain.stream)
                .await
                .map_err(|_| ())?;
            let mut smtp = Smtp {
                stream,
                remaining: 65536,
            };
            let (code, caps) = smtp.command("EHLO proton-mcp.invalid").await?;
            if code != 250
                || !caps.iter().any(|c| {
                    c.to_ascii_uppercase()
                        .strip_prefix("AUTH ")
                        .is_some_and(|methods| {
                            methods.split_ascii_whitespace().any(|m| m == "PLAIN")
                        })
                })
            {
                return Err(());
            }
            let auth = STANDARD.encode(format!(
                "\0{}\0{}",
                self.credential.username, self.credential.password
            ));
            let status = smtp.command(&format!("AUTH PLAIN {auth}")).await?.0;
            let status = if status == 334 {
                smtp.command(&auth).await?.0
            } else {
                status
            };
            if status != 235 {
                return Err(());
            }
            if smtp
                .command(&format!("MAIL FROM:<{}>", w.config.sender))
                .await?
                .0
                != 250
            {
                return Err(());
            }
            let mut recipients = std::collections::BTreeSet::new();
            for recipient in input
                .content
                .to
                .iter()
                .chain(&input.content.cc)
                .chain(&input.content.bcc)
            {
                if recipients.insert(recipient)
                    && !matches!(
                        smtp.command(&format!("RCPT TO:<{recipient}>")).await?.0,
                        250 | 251
                    )
                {
                    return Err(());
                }
            }
            if smtp.command("DATA").await?.0 != 354 {
                return Err(());
            }
            Ok(smtp)
        }
        .await;
        let Ok(mut smtp) = prepare else {
            return SendOutcome::Rejected;
        };
        // MIME headers/body contain no lines beginning '.', so no dot-stuffing is needed.
        if smtp.stream.write_all(raw).await.is_err()
            || smtp.stream.write_all(b".\r\n").await.is_err()
            || smtp.stream.flush().await.is_err()
        {
            return SendOutcome::Unknown;
        }
        match smtp.reply().await {
            Ok((250, _)) => SendOutcome::Accepted,
            Ok((400..=599, _)) => SendOutcome::Rejected,
            _ => SendOutcome::Unknown,
        }
    }
}
