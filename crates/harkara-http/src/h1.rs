use crate::{
    body::{Body, Decoder},
    connect::{each_chunk, Stream},
    find, Error, EventSink, Exchange, Headers, Payload,
};
use bytes::{Buf, BytesMut};
use std::{pin::pin, time::Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::Mutex;

const MAX_HEAD: usize = 1024 * 1024;

/// An HTTP/1.1 connection that writes headers exactly as given.
pub(crate) struct H1 {
    input: Input,
    write: WriteHalf<Stream>,
}

struct Input {
    read: ReadHalf<Stream>,
    buffer: BytesMut,
}

struct Head {
    minor: u8,
    status: u16,
    reason: String,
    headers: Headers,
}

enum Framing {
    Empty,
    Length(u64),
    Chunked,
    UntilClose,
}

impl H1 {
    pub fn new(stream: Stream) -> Self {
        let (read, write) = tokio::io::split(stream);
        Self {
            input: Input {
                read,
                buffer: BytesMut::new(),
            },
            write,
        }
    }

    /// False when the server closed the connection or sent something unexpected.
    pub fn is_alive(&mut self) -> bool {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let mut byte = [0; 1];
        let mut buf = tokio::io::ReadBuf::new(&mut byte);
        let read = std::pin::Pin::new(&mut self.input.read);
        self.input.buffer.is_empty()
            && tokio::io::AsyncRead::poll_read(read, &mut cx, &mut buf).is_pending()
    }

    /// Opens a CONNECT tunnel and returns the raw stream.
    pub async fn tunnel(
        mut self,
        target: &str,
        authorization: Option<String>,
    ) -> Result<Stream, Error> {
        let mut head = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
        if let Some(a) = authorization {
            head.push_str(&format!("Proxy-Authorization: {a}\r\n"));
        }
        head.push_str("\r\n");
        self.write.write_all(head.as_bytes()).await?;
        self.write.flush().await?;
        let head = self.input.head().await?;
        if !(200..300).contains(&head.status) {
            return Err(Error::Proxy(format!("{} {}", head.status, head.reason)));
        }
        Ok(self.input.read.unsplit(self.write))
    }

    /// Returns the body and whether the connection can be used again.
    pub async fn run(
        &mut self,
        target: &str,
        payload: &Payload,
        exchange: &mut Exchange,
        events: Option<&EventSink>,
    ) -> Result<(Body, bool), Error> {
        let mut text = format!("{} {target} HTTP/1.1\r\n", exchange.method);
        for (k, v) in &exchange.request_headers {
            text.push_str(&format!("{k}: {v}\r\n"));
        }
        text.push_str("\r\n");
        let has = |name: &str| find(&exchange.request_headers, name);
        let chunked = has("content-length").is_none()
            && has("transfer-encoding").is_some_and(|v| v.to_lowercase().ends_with("chunked"));
        // The server may answer before the upload ends, so read and write at the same time. Some
        // stop reading until their answer is read.
        let writer = Mutex::new(&mut self.write);
        let mut write = pin!(async {
            let mut first = text.into_bytes();
            match payload {
                Payload::Bytes(b) if !chunked => first.extend_from_slice(b),
                Payload::Bytes(b) if !b.is_empty() => {
                    first.extend_from_slice(format!("{:x}\r\n", b.len()).as_bytes());
                    first.extend_from_slice(b);
                    first.extend_from_slice(b"\r\n");
                }
                _ => {}
            }
            writer.lock().await.write_all(&first).await?;
            if let Payload::Segments(_) = payload {
                let send = |chunk: bytes::Bytes| async {
                    let chunk = chunk;
                    let mut writer = writer.lock().await;
                    if chunked && !chunk.is_empty() {
                        let size = format!("{:x}\r\n", chunk.len());
                        writer.write_all(size.as_bytes()).await?;
                        writer.write_all(&chunk).await?;
                        return Ok(writer.write_all(b"\r\n").await?);
                    }
                    Ok(writer.write_all(&chunk).await?)
                };
                each_chunk(payload, send).await?;
            }
            if chunked {
                writer.lock().await.write_all(b"0\r\n\r\n").await?;
            }
            writer.lock().await.flush().await?;
            Ok::<_, Error>(())
        });
        let mut read = pin!(self.input.response(exchange, events));
        let (mut sent, mut write_error) = (false, None);
        loop {
            tokio::select! {
                result = &mut write, if !sent && write_error.is_none() => match result {
                    Ok(()) => sent = true,
                    // A response may still be waiting, for example "413 Too Large".
                    Err(e) => write_error = Some(e),
                },
                done = &mut read => return match (done, write_error) {
                    (Err(Error::Incomplete | Error::Io(_)), Some(e)) => Err(e),
                    (done, _) => done.map(|(body, reusable)| (body, reusable && sent)),
                },
            }
        }
    }
}

impl Input {
    async fn head(&mut self) -> Result<Head, Error> {
        read_head(&mut self.read, &mut self.buffer).await
    }

    /// Reads a response into the exchange.
    async fn response(
        &mut self,
        exchange: &mut Exchange,
        events: Option<&EventSink>,
    ) -> Result<(Body, bool), Error> {
        let start = Instant::now();
        let head = self.head().await?;
        exchange.timing.wait = start.elapsed();
        exchange.status = head.status;
        exchange.reason = head.reason;
        exchange.response_headers = head.headers;
        exchange.version = if head.minor == 0 {
            "HTTP/1.0"
        } else {
            "HTTP/1.1"
        };

        let start = Instant::now();
        let framing = framing(exchange)?;
        let mut decoder = Decoder::new(exchange, events)?;
        let mut size = 0u64;
        let mut reusable = head.minor == 1 && head.status != 101;
        match framing {
            Framing::Empty => {}
            Framing::Length(mut left) => {
                while left > 0 {
                    if self.buffer.is_empty() && self.fill().await? == 0 {
                        return Err(Error::Incomplete);
                    }
                    let n = self.buffer.len().min(left.try_into().unwrap_or(usize::MAX));
                    decoder.push(&self.buffer[..n])?;
                    self.buffer.advance(n);
                    left -= n as u64;
                    size += n as u64;
                }
            }
            Framing::Chunked => size = self.chunked(&mut decoder).await?,
            Framing::UntilClose => {
                reusable = false;
                loop {
                    decoder.push(&self.buffer)?;
                    size += self.buffer.len() as u64;
                    self.buffer.clear();
                    match self.fill().await {
                        Ok(0) => break,
                        // Many servers skip the TLS close message.
                        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                        r => r?,
                    };
                }
            }
        }
        let closing = |headers: &Headers| {
            find(headers, "connection").is_some_and(|v| v.eq_ignore_ascii_case("close"))
        };
        reusable &= !closing(&exchange.response_headers) && !closing(&exchange.request_headers);
        exchange.encoded_size = size;
        let body = decoder.finish(size > 0)?;
        exchange.timing.download = start.elapsed();
        Ok((body, reusable))
    }

    async fn fill(&mut self) -> std::io::Result<usize> {
        self.buffer.reserve(64 * 1024);
        self.read.read_buf(&mut self.buffer).await
    }

    async fn line(&mut self) -> Result<Vec<u8>, Error> {
        loop {
            if let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                let line = self.buffer.split_to(end + 1);
                return Ok(line.trim_ascii_end().to_vec());
            }
            if self.buffer.len() > MAX_HEAD || self.fill().await? == 0 {
                return Err(Error::Incomplete);
            }
        }
    }

    async fn chunked(&mut self, decoder: &mut Decoder) -> Result<u64, Error> {
        let mut total = 0;
        loop {
            let line = self.line().await?;
            let digits = line
                .split(|b| *b == b';')
                .next()
                .unwrap_or_default()
                .trim_ascii();
            let size = std::str::from_utf8(digits)
                .ok()
                .and_then(|d| u64::from_str_radix(d, 16).ok());
            let Some(mut left) = size else {
                return Err(Error::Malformed {
                    message: "invalid chunk size".into(),
                    raw: line,
                });
            };
            if left == 0 {
                while !self.line().await?.is_empty() {}
                return Ok(total);
            }
            total += left;
            while left > 0 {
                if self.buffer.is_empty() && self.fill().await? == 0 {
                    return Err(Error::Incomplete);
                }
                let n = self.buffer.len().min(left.try_into().unwrap_or(usize::MAX));
                decoder.push(&self.buffer[..n])?;
                self.buffer.advance(n);
                left -= n as u64;
            }
            self.line().await?;
        }
    }
}

fn framing(e: &Exchange) -> Result<Framing, Error> {
    if e.method == "HEAD" || matches!(e.status, 101 | 204 | 304) {
        return Ok(Framing::Empty);
    }
    if find(&e.response_headers, "transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().ends_with("chunked"))
    {
        return Ok(Framing::Chunked);
    }
    match find(&e.response_headers, "content-length") {
        Some(v) => v
            .trim()
            .parse()
            .map(Framing::Length)
            .map_err(|_| Error::Malformed {
                message: "invalid Content-Length".into(),
                raw: v.as_bytes().to_vec(),
            }),
        None => Ok(Framing::UntilClose),
    }
}

/// Reads the final response head and skips 1xx ones.
async fn read_head(read: &mut ReadHalf<Stream>, buffer: &mut BytesMut) -> Result<Head, Error> {
    loop {
        let malformed = |message: String, buffer: &BytesMut| Error::Malformed {
            message,
            raw: buffer.to_vec(),
        };
        let parsed = {
            let mut slots = vec![httparse::EMPTY_HEADER; 256];
            let mut response = httparse::Response::new(&mut slots);
            let mut config = httparse::ParserConfig::default();
            config.allow_spaces_after_header_name_in_responses(true);
            config.allow_obsolete_multiline_headers_in_responses(true);
            match config.parse_response(&mut response, buffer) {
                Ok(httparse::Status::Complete(n)) => {
                    let text = |b: &[u8]| match std::str::from_utf8(b) {
                        Ok(s) => s.to_owned(),
                        Err(_) => b.iter().map(|b| *b as char).collect(),
                    };
                    let headers = response
                        .headers
                        .iter()
                        .map(|h| (h.name.to_owned(), text(h.value)))
                        .collect();
                    let head = Head {
                        minor: response.version.unwrap_or(1),
                        status: response.code.unwrap_or(0),
                        reason: response.reason.unwrap_or_default().to_owned(),
                        headers,
                    };
                    Some((n, head))
                }
                Ok(httparse::Status::Partial) => None,
                Err(e) => return Err(malformed(e.to_string(), buffer)),
            }
        };
        match parsed {
            Some((n, head)) => {
                buffer.advance(n);
                if !(100..200).contains(&head.status) || head.status == 101 {
                    return Ok(head);
                }
            }
            None if buffer.len() > MAX_HEAD => {
                return Err(malformed("the headers are too large".into(), buffer))
            }
            None => {
                buffer.reserve(16 * 1024);
                if read.read_buf(buffer).await? == 0 {
                    return Err(match buffer.is_empty() {
                        true => Error::Incomplete,
                        false => malformed("the headers are incomplete".into(), buffer),
                    });
                }
            }
        }
    }
}
