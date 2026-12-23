//! A server that reports exactly what it received: header case, header order and body bytes.
//!
//! It parses requests by hand, because an HTTP library would normalize the details under test.

use base64::{prelude::BASE64_STANDARD, Engine};
use serde_json::{json, Value};
use std::io::Write;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

#[derive(Debug, Clone)]
pub struct Received {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Which TCP connection carried the request, from 0.
    pub connection: usize,
}

pub type Log = Arc<Mutex<Vec<Received>>>;

impl Received {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn to_json(&self) -> Value {
        json!({
            "method": self.method, "path": self.path, "headers": self.headers,
            "body": String::from_utf8_lossy(&self.body), "bodyBase64": BASE64_STANDARD.encode(&self.body),
        })
    }
}

/// Starts on a free port of 127.0.0.1 and returns `host:port` with the request log.
pub async fn start() -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address").to_string();
    let log = Log::default();
    tokio::spawn(serve(listener, log.clone()));
    (address, log)
}

pub async fn serve(listener: TcpListener, log: Log) {
    let mut connection = 0;
    while let Ok((stream, _)) = listener.accept().await {
        let _ = stream.set_nodelay(true);
        tokio::spawn(handle(stream, log.clone(), connection));
        connection += 1;
    }
}

/// Serves one connection until it closes.
pub async fn handle(stream: impl AsyncRead + AsyncWrite + Unpin, log: Log, connection: usize) {
    let mut stream = BufReader::new(stream);
    while let Some(request) = read_request(&mut stream, connection).await {
        // The log is for tests; helper endpoints would only add noise.
        if request.path != "/__log" {
            log.lock().expect("log").push(request.clone());
        }
        let (bytes, close) = respond(&request, &log).await;
        if stream.write_all(&bytes).await.is_err() || stream.flush().await.is_err() || close {
            break;
        }
    }
    let _ = stream.shutdown().await;
}

async fn read_request(
    stream: &mut BufReader<impl AsyncRead + AsyncWrite + Unpin>,
    connection: usize,
) -> Option<Received> {
    let mut line = vec![];
    stream
        .read_until(b'\n', &mut line)
        .await
        .ok()
        .filter(|n| *n > 0)?;
    let first = String::from_utf8_lossy(&line).trim_end().to_owned();
    let mut parts = first.splitn(3, ' ');
    let (method, path) = (parts.next()?.to_owned(), parts.next()?.to_owned());
    let mut headers = vec![];
    loop {
        line.clear();
        stream.read_until(b'\n', &mut line).await.ok()?;
        let text = String::from_utf8_lossy(&line)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        if text.is_empty() {
            break;
        }
        let (k, v) = text.split_once(':')?;
        headers.push((k.to_owned(), v.strip_prefix(' ').unwrap_or(v).to_owned()));
    }
    let mut received = Received {
        method,
        path,
        headers,
        body: vec![],
        connection,
    };
    if received.header("expect").is_some() {
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .await
            .ok()?;
    }
    if let Some(n) = received
        .header("content-length")
        .and_then(|v| v.parse().ok())
    {
        received.body = vec![0; n];
        stream.read_exact(&mut received.body).await.ok()?;
    } else if received.header("transfer-encoding").is_some() {
        loop {
            line.clear();
            stream.read_until(b'\n', &mut line).await.ok()?;
            let n = usize::from_str_radix(String::from_utf8_lossy(&line).trim(), 16).ok()?;
            let mut chunk = vec![0; n + 2];
            stream.read_exact(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            received.body.extend_from_slice(&chunk[..n]);
        }
    }
    Some(received)
}

fn plain(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

fn query(path: &str, key: &str) -> Option<String> {
    let (_, q) = path.split_once('?')?;
    q.split('&')
        .find_map(|p| p.strip_prefix(key)?.strip_prefix('='))
        .map(str::to_owned)
}

async fn respond(r: &Received, log: &Log) -> (Vec<u8>, bool) {
    let echo = r.to_json().to_string().into_bytes();
    const JSON: &str = "Content-Type: application/json\r\n";
    let route = r.path.split('?').next().unwrap_or_default();
    let parts: Vec<_> = route.trim_start_matches('/').split('/').collect();
    let encoded = |name: &str, body: Vec<u8>| {
        plain(
            "200 OK",
            &format!("{JSON}Content-Encoding: {name}\r\n"),
            &body,
        )
    };
    let mut close = false;
    let bytes = match parts.as_slice() {
        ["redirect", code] => {
            // `to` is last, so it may contain its own query.
            let to = r.path.split_once("to=").map_or("/get", |(_, t)| t);
            plain(
                &format!("{code} Redirect"),
                &format!("Location: {to}\r\n"),
                b"",
            )
        }
        ["cookies", "set"] => {
            let q = r.path.split_once('?').map_or("", |(_, q)| q);
            let set: String = q
                .split('&')
                .map(|c| format!("Set-Cookie: {c}; Path=/\r\n"))
                .collect();
            plain("200 OK", &format!("{JSON}{set}"), &echo)
        }
        ["gzip"] => {
            let mut e = flate2::write::GzEncoder::new(vec![], Default::default());
            e.write_all(&echo).expect("gzip");
            encoded("gzip", e.finish().expect("gzip"))
        }
        ["deflate"] => {
            let mut e = flate2::write::ZlibEncoder::new(vec![], Default::default());
            e.write_all(&echo).expect("zlib");
            encoded("deflate", e.finish().expect("zlib"))
        }
        ["deflate-raw"] => {
            let mut e = flate2::write::DeflateEncoder::new(vec![], Default::default());
            e.write_all(&echo).expect("deflate");
            encoded("deflate", e.finish().expect("deflate"))
        }
        ["br"] => {
            let mut out = vec![];
            brotli::CompressorWriter::new(&mut out, 4096, 5, 22)
                .write_all(&echo)
                .expect("brotli");
            encoded("br", out)
        }
        ["zstd"] => encoded("zstd", zstd::encode_all(&echo[..], 0).expect("zstd")),
        ["bad-gzip"] => encoded("gzip", b"not gzip".to_vec()),
        ["delay", ms] => {
            tokio::time::sleep(std::time::Duration::from_millis(ms.parse().unwrap_or(0))).await;
            plain("200 OK", JSON, &echo)
        }
        ["status", code] => plain(&format!("{code} Custom Reason"), JSON, &echo),
        ["graphql"] if r.body.windows(8).any(|w| w == b"__schema") => {
            let text = r#"{"kind": "SCALAR", "name": "String"}"#;
            let user = r#"{"kind": "OBJECT", "name": "User"}"#;
            let answer = format!(
                r#"{{"data": {{"__schema": {{"queryType": {{"name": "Query"}}, "types": [
                {{"kind": "OBJECT", "name": "Query", "fields": [{{"name": "user", "type": {user},
                  "args": [{{"name": "id", "type": {text}}}]}}]}},
                {{"kind": "OBJECT", "name": "User", "fields": [{{"name": "email", "type": {text}, "args": []}}]}},
                {text}]}}}}}}"#
            );
            plain("200 OK", JSON, answer.as_bytes())
        }
        ["bytes", n] => plain("200 OK", "", &vec![b'x'; n.parse().unwrap_or(0)]),
        ["chunked"] => {
            let mut out =
                format!("HTTP/1.1 200 OK\r\n{JSON}Transfer-Encoding: chunked\r\n\r\n").into_bytes();
            for chunk in echo.chunks(7) {
                out.extend(format!("{:x};ext=1\r\n", chunk.len()).bytes());
                out.extend(chunk);
                out.extend(b"\r\n");
            }
            out.extend(b"0\r\nTrailer: x\r\n\r\n");
            out
        }
        ["until-close"] => {
            close = true;
            [format!("HTTP/1.1 200 OK\r\n{JSON}\r\n").as_bytes(), &echo].concat()
        }
        ["truncated"] => {
            close = true;
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort".to_vec()
        }
        ["malformed"] => {
            close = true;
            b"SPAM not http at all\r\n\r\n".to_vec()
        }
        ["early-hints"] => [
            &b"HTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n"[..],
            &plain("200 OK", JSON, &echo),
        ]
        .concat(),
        ["raw-headers"] => plain("200 OK", "X-CaSe: 1\r\nx-dup: a\r\nX-Dup: b\r\n", b""),
        ["basic"] if r.header("authorization").is_none() => plain(
            "401 Unauthorized",
            "WWW-Authenticate: Basic realm=\"r\"\r\n",
            b"",
        ),
        ["digest"]
            if !r.header("authorization").is_some_and(|a| {
                a.starts_with("Digest ") && !a.contains("username=\"nobody\"")
            }) =>
        {
            let qop = query(&r.path, "qop")
                .map(|q| format!(", qop=\"{q}\""))
                .unwrap_or_default();
            let algorithm = query(&r.path, "alg")
                .map(|a| format!(", algorithm={a}"))
                .unwrap_or_default();
            let h = format!("WWW-Authenticate: Digest realm=\"r\", nonce=\"abc\"{qop}, opaque=\"op\"{algorithm}\r\n");
            plain("401 Unauthorized", &h, b"")
        }
        ["oauth", "token"] => {
            let body = String::from_utf8_lossy(&r.body);
            let field = |name: &str| {
                body.split('&')
                    .find_map(|p| p.strip_prefix(name)?.strip_prefix('='))
            };
            let grant = field("grant_type").unwrap_or_default();
            if field("scope") == Some("refuse") {
                let error = json!({"error": "invalid_scope", "error_description": "not allowed"});
                plain("400 Bad Request", JSON, error.to_string().as_bytes())
            } else {
                let mut token = json!({"access_token": format!("at-{grant}"), "token_type": "Bearer", "expires_in": 3600});
                if grant != "refresh_token" {
                    token["refresh_token"] = json!("rt");
                }
                plain("200 OK", JSON, token.to_string().as_bytes())
            }
        }
        ["__log"] => {
            let taken = std::mem::take(&mut *log.lock().expect("log"));
            plain(
                "200 OK",
                JSON,
                Value::from_iter(taken.iter().map(Received::to_json))
                    .to_string()
                    .as_bytes(),
            )
        }
        _ => plain("200 OK", JSON, &echo),
    };
    if r.method == "HEAD" {
        let end = bytes
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map_or(bytes.len(), |i| i + 4);
        return (bytes[..end].to_vec(), close);
    }
    (bytes, close)
}
