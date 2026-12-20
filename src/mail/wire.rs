//! Inspect IMAP framing before async-imap sees literal sizes and allocates buffers.
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::MailLimits;

pub(super) struct GuardStream<T> {
    inner: T,
    wire_remaining: usize,
    raw: Box<[u8; 8192]>,
    raw_start: usize,
    raw_end: usize,
    line: Vec<u8>,
    ready: Vec<u8>,
    ready_start: usize,
    literal_remaining: usize,
    depth: usize,
    line_limit: usize,
    depth_limit: usize,
}

impl<T> std::fmt::Debug for GuardStream<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GuardStream")
            .finish_non_exhaustive()
    }
}

impl<T> GuardStream<T> {
    /// STARTTLS must start at a protocol boundary with no buffered plaintext.
    pub fn into_inner(self) -> io::Result<T> {
        if self.raw_start != self.raw_end
            || !self.line.is_empty()
            || !self.ready.is_empty()
            || self.literal_remaining != 0
        {
            return Err(invalid());
        }
        Ok(self.inner)
    }

    #[cfg(test)]
    pub fn new(inner: T) -> Self {
        Self::configured(inner, &MailLimits::default())
    }

    pub fn configured(inner: T, limits: &MailLimits) -> Self {
        Self {
            inner,
            wire_remaining: limits.wire_bytes,
            raw: Box::new([0; 8192]),
            raw_start: 0,
            raw_end: 0,
            line: Vec::new(),
            ready: Vec::new(),
            ready_start: 0,
            literal_remaining: 0,
            depth: 0,
            line_limit: limits.wire_line_bytes,
            depth_limit: limits.wire_depth,
        }
    }

    fn validate_line(&mut self) -> io::Result<()> {
        let line = self.line.strip_suffix(b"\r\n").ok_or_else(invalid)?;
        let mut quoted = false;
        let mut escaped = false;
        for &byte in line {
            if escaped {
                escaped = false;
                continue;
            }
            if quoted && byte == b'\\' {
                escaped = true;
                continue;
            }
            if byte == b'"' {
                quoted = !quoted;
            }
            if quoted {
                continue;
            }
            match byte {
                b'(' => {
                    self.depth += 1;
                    if self.depth > self.depth_limit {
                        return Err(limit("wire_depth_limit"));
                    }
                }
                b')' => self.depth = self.depth.saturating_sub(1),
                _ => (),
            }
        }
        if !quoted && line.ends_with(b"}") {
            let open = line.iter().rposition(|b| *b == b'{').ok_or_else(invalid)?;
            let size = &line[open + 1..line.len() - 1];
            let size = size.strip_suffix(b"+").unwrap_or(size);
            if size.is_empty() || !size.iter().all(u8::is_ascii_digit) {
                return Err(invalid());
            }
            let size: usize = std::str::from_utf8(size)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(invalid)?;
            if size > self.wire_remaining + (self.raw_end - self.raw_start) {
                return Err(limit("wire_literal_limit"));
            }
            self.literal_remaining = size;
        } else {
            self.depth = 0;
        }
        Ok(())
    }
}

// Preserve the guard's decision across the IMAP library's I/O error boundary.
// No protocol bytes or dependency error strings are needed to identify it.
#[derive(Debug)]
pub(super) struct WireFailure(pub(super) &'static str);

impl std::fmt::Display for WireFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("mail response framing limit exceeded")
    }
}
impl std::error::Error for WireFailure {}

pub(super) fn limit(reason: &'static str) -> io::Error {
    io::Error::other(WireFailure(reason))
}

fn invalid() -> io::Error {
    limit("wire_framing")
}

impl<T: AsyncRead + Unpin> AsyncRead for GuardStream<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if output.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        loop {
            if this.ready_start < this.ready.len() {
                let count = output.remaining().min(this.ready.len() - this.ready_start);
                output.put_slice(&this.ready[this.ready_start..this.ready_start + count]);
                this.ready_start += count;
                if this.ready_start == this.ready.len() {
                    this.ready.clear();
                    this.ready_start = 0;
                }
                return Poll::Ready(Ok(()));
            }
            if this.raw_start < this.raw_end {
                if this.literal_remaining > 0 {
                    let count = output
                        .remaining()
                        .min(this.literal_remaining)
                        .min(this.raw_end - this.raw_start);
                    output.put_slice(&this.raw[this.raw_start..this.raw_start + count]);
                    this.raw_start += count;
                    this.literal_remaining -= count;
                    return Poll::Ready(Ok(()));
                }
                let available = &this.raw[this.raw_start..this.raw_end];
                let end = available.iter().position(|b| *b == b'\n');
                let count = end.map_or(available.len(), |index| index + 1);
                if this.line.len() + count > this.line_limit {
                    return Poll::Ready(Err(limit("wire_line_limit")));
                }
                this.line.extend_from_slice(&available[..count]);
                this.raw_start += count;
                if end.is_some() {
                    this.validate_line()?;
                    this.ready = std::mem::take(&mut this.line);
                }
                continue;
            }
            if this.wire_remaining == 0 {
                return Poll::Ready(Err(limit("wire_bytes_limit")));
            }
            let length = this.raw.len().min(this.wire_remaining);
            let mut input = ReadBuf::new(&mut this.raw[..length]);
            match Pin::new(&mut this.inner).poll_read(cx, &mut input) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Ready(Ok(())) => {
                    let count = input.filled().len();
                    if count == 0 {
                        return Poll::Ready(
                            if this.line.is_empty() && this.literal_remaining == 0 {
                                Ok(())
                            } else {
                                Err(limit("wire_incomplete"))
                            },
                        );
                    }
                    this.wire_remaining -= count;
                    this.raw_start = 0;
                    this.raw_end = count;
                }
            }
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for GuardStream<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, bytes)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn literal_payload_is_not_interpreted_as_protocol() {
        let payload = b"hello\r\n{999999999}\r\n(((((";
        let mut expected = format!("* 1 FETCH (BODY[1] {{{}}}\r\n", payload.len()).into_bytes();
        expected.extend_from_slice(payload);
        expected.extend_from_slice(b")\r\na1 OK done\r\n");
        let mut stream = GuardStream::new(expected.as_slice());
        let mut result = Vec::new();
        stream.read_to_end(&mut result).await.unwrap();
        assert_eq!(result, expected);
    }

    #[tokio::test]
    async fn split_oversized_literal_is_rejected_before_parser_observes_it() {
        let (mut sender, receiver) = tokio::io::duplex(16);
        let writer = tokio::spawn(async move {
            for byte in b"* 1 FETCH (BODY[1] {400000000}\r\n" {
                sender.write_all(&[*byte]).await.unwrap();
            }
        });
        let mut guarded = GuardStream::new(receiver);
        let mut result = Vec::new();
        assert!(guarded.read_to_end(&mut result).await.is_err());
        assert!(result.is_empty());
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn response_lines_and_structure_depth_are_bounded() {
        for data in [
            vec![b'x'; MailLimits::default().wire_line_bytes + 1],
            format!("{}\r\n", "(".repeat(65)).into_bytes(),
        ] {
            let mut stream = GuardStream::new(data.as_slice());
            assert!(stream.read_to_end(&mut Vec::new()).await.is_err());
        }
    }
}
