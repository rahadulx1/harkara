//! The HTTP engine.
//!
//! HTTP/1.1 requests are serialized here rather than by hyper, because header names, header order
//! and paths must reach the server exactly as the user typed them. HTTP/2 uses the `h2` crate.

mod body;
mod connect;
mod cookies;
mod h1;
mod h2_client;
mod h3_client;
mod multipart;
mod sse;
mod tls;

pub use body::Body;
pub use connect::{Io, Stream};
pub use cookies::{Cookie, CookieJar, SetCookie};
pub use multipart::Multipart;
pub use sse::{EventSink, ServerEvent};

use connect::{Connection, Pool};
use harkara_model::url::{resolve_relative, Url, WireUrl};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
    time::Instant,
};

pub type Headers = Vec<(String, String)>;

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub url: WireUrl,
    pub headers: Headers,
    pub payload: Payload,
}

impl Request {
    pub fn new(method: &str, url: &str) -> Self {
        let url = Url::parse(url).to_wire(false);
        Self {
            method: method.into(),
            url,
            headers: vec![],
            payload: Payload::Empty,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub enum Payload {
    #[default]
    Empty,
    Bytes(Vec<u8>),
    /// Files are read while sending, so large uploads do not fill memory.
    Segments(Vec<Segment>),
}

#[derive(Debug, Clone)]
pub enum Segment {
    Bytes(Vec<u8>),
    File { path: PathBuf, len: u64 },
}

impl Payload {
    pub fn file(path: impl Into<PathBuf>) -> std::io::Result<Self> {
        let path = path.into();
        let len = std::fs::metadata(&path)?.len();
        Ok(Self::Segments(vec![Segment::File { path, len }]))
    }

    pub fn len(&self) -> u64 {
        match self {
            Self::Empty => 0,
            Self::Bytes(b) => b.len() as u64,
            Self::Segments(s) => s
                .iter()
                .map(|s| match s {
                    Segment::Bytes(b) => b.len() as u64,
                    Segment::File { len, .. } => *len,
                })
                .sum(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HttpVersion {
    /// Newman's default, and the one that keeps header case.
    #[default]
    Http1,
    Http2,
    /// Lets the server choose during the TLS handshake.
    Auto,
    /// Over QUIC. Never chosen by itself.
    Http3,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Proxy {
    /// `host:port`
    pub address: String,
    pub credentials: Option<(String, String)>,
    /// Hosts to reach directly. A name also covers its subdomains.
    pub bypass: Vec<String>,
}

/// A certificate that identifies the user to some hosts.
#[derive(Clone)]
pub struct ClientCert {
    /// `host`, `host:port` or `*.domain`; the port is 443 when it is missing. `*` is every host.
    pub host: String,
    /// Certificate chain and private key in PEM, or why they could not be read. The error only
    /// matters to requests that need this certificate.
    pub identity: Result<(String, String), String>,
}

impl std::fmt::Debug for ClientCert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ClientCert({})", self.host)
    }
}

impl ClientCert {
    /// Reads PEM files, or a `.pfx` or `.p12` file that also holds the key.
    pub fn from_files(host: &str, cert: &Path, key: Option<&Path>, passphrase: &str) -> Self {
        let read =
            |p: &Path| std::fs::read(p).map_err(|e| format!("could not read {}: {e}", p.display()));
        let text = |p: &Path| {
            String::from_utf8(read(p)?).map_err(|_| format!("{} is not a PEM file", p.display()))
        };
        let extension = cert.extension().unwrap_or_default().to_ascii_lowercase();
        let identity = if extension == "pfx" || extension == "p12" {
            read(cert).and_then(|data| {
                tls::read_pfx(&data, passphrase).map_err(|e| format!("{}: {e}", cert.display()))
            })
        } else {
            // Both may be in one file.
            text(cert).and_then(|c| Ok((c, text(key.unwrap_or(cert))?)))
        };
        Self {
            host: host.into(),
            identity,
        }
    }

    pub(crate) fn matches(&self, host: &str, port: u16) -> bool {
        if self.host == "*" {
            return true;
        }
        let (name, wanted) = match self.host.rsplit_once(':') {
            Some((name, p)) if p.bytes().all(|b| b.is_ascii_digit()) => (name, p.parse().ok()),
            _ => (self.host.as_str(), Some(443)),
        };
        let name = name.to_ascii_lowercase();
        let host = host.to_ascii_lowercase();
        let fits = match name.strip_prefix("*.") {
            Some(domain) => host.strip_suffix(domain).is_some_and(|h| h.ends_with('.')),
            None => host == name,
        };
        fits && wanted == Some(port)
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub version: HttpVersion,
    pub verify_tls: bool,
    pub extra_ca_pem: Option<String>,
    /// The first one that matches the host is used.
    pub client_certs: Vec<ClientCert>,
    pub proxy: Option<Proxy>,
    pub follow_redirects: bool,
    pub max_redirects: usize,
    pub follow_original_method: bool,
    pub keep_auth_on_redirect: bool,
    pub send_referer: bool,
    /// Skip encoding of redirect URLs.
    pub raw_url: bool,
    /// Do not add a `Host` header when the request has none.
    pub omit_host: bool,
    pub timeout: Option<Duration>,
    /// Keeps connections apart from all others. For logins that belong to a connection, as in NTLM.
    pub private_connection: Option<String>,
    pub on_event: Option<EventSink>,
    /// When set, only these Unix sockets may be used.
    pub unix_sockets: Option<Vec<String>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: HttpVersion::default(),
            verify_tls: true,
            extra_ca_pem: None,
            client_certs: vec![],
            proxy: None,
            follow_redirects: true,
            max_redirects: 10,
            follow_original_method: false,
            keep_auth_on_redirect: false,
            send_referer: true,
            raw_url: false,
            omit_host: false,
            timeout: None,
            private_connection: None,
            on_event: None,
            unix_sockets: None,
        }
    }
}

/// Phase durations. `None` means the phase did not happen, for example on a reused connection.
#[derive(Debug, Clone, Copy, Default)]
pub struct Timing {
    pub dns: Option<Duration>,
    pub connect: Option<Duration>,
    pub tls: Option<Duration>,
    /// From the start of the request to the first response byte.
    pub wait: Duration,
    pub download: Duration,
    pub total: Duration,
}

/// One request and response. A redirect chain has several.
#[derive(Debug, Clone)]
pub struct Exchange {
    pub method: String,
    pub url: String,
    pub version: &'static str,
    pub request_headers: Headers,
    pub request_size: u64,
    pub status: u16,
    pub reason: String,
    pub response_headers: Headers,
    /// Body bytes on the wire, before decompression.
    pub encoded_size: u64,
    pub timing: Timing,
    pub remote: Option<SocketAddr>,
    pub reused: bool,
    pub tls: Option<String>,
}

impl Exchange {
    pub fn header(&self, name: &str) -> Option<&str> {
        find(&self.response_headers, name)
    }
}

#[derive(Debug)]
pub struct Response {
    /// In order; never empty.
    pub exchanges: Vec<Exchange>,
    pub body: Body,
}

impl Response {
    /// The exchange that produced the body.
    pub fn last(&self) -> &Exchange {
        self.exchanges
            .last()
            .expect("a response has at least one exchange")
    }

    pub fn total_time(&self) -> Duration {
        self.exchanges.iter().map(|e| e.timing.total).sum()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("invalid header: {0}")]
    InvalidHeader(String),
    #[error("could not find the host {host}: {source}")]
    Dns {
        host: String,
        source: std::io::Error,
    },
    #[error("could not connect to {address}: {source}")]
    Connect {
        address: String,
        source: std::io::Error,
    },
    #[error("the Unix socket {0} needs your approval")]
    Socket(String),
    #[error("the proxy refused the connection: {0}")]
    Proxy(String),
    #[error("TLS handshake with {host} failed: {source}")]
    Tls {
        host: String,
        source: std::io::Error,
    },
    #[error("certificate problem: {0}")]
    Certificate(String),
    #[error("the server sent a malformed response: {message}")]
    Malformed { message: String, raw: Vec<u8> },
    #[error("the connection closed before the response was complete")]
    Incomplete,
    #[error("could not decompress the response: {0}")]
    Decode(std::io::Error),
    #[error("HTTP/2 error: {0}")]
    Http2(#[from] h2::Error),
    #[error("HTTP/3 error: {0}")]
    Http3(String),
    #[error("stopped after {0} redirects")]
    TooManyRedirects(usize),
    #[error("no response within {0:?}")]
    Timeout(Duration),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

pub(crate) fn find<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// A cheap handle to a connection pool.
#[derive(Clone, Default)]
pub struct Client {
    pool: Arc<Pool>,
}

impl Client {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sends a request and follows redirects. Dropping the future cancels it.
    pub async fn send(
        &self,
        request: Request,
        settings: &Settings,
        jar: Option<&CookieJar>,
    ) -> Result<Response, Error> {
        let work = self.follow(request, settings, jar);
        match settings.timeout {
            Some(t) => tokio::time::timeout(t, work)
                .await
                .map_err(|_| Error::Timeout(t))?,
            None => work.await,
        }
    }

    /// Opens a connection to the host of an `http` or `https` address, for protocols that take it
    /// over. Proxy, certificates and addresses are handled as for requests.
    pub async fn open(&self, url: &WireUrl, settings: &Settings) -> Result<Stream, Error> {
        self.pool.raw(url, settings).await
    }

    async fn follow(
        &self,
        mut request: Request,
        s: &Settings,
        jar: Option<&CookieJar>,
    ) -> Result<Response, Error> {
        let mut exchanges: Vec<Exchange> = vec![];
        loop {
            let (exchange, body) = self.once(&request, s, jar).await?;
            if let Some(jar) = jar {
                let cookies = exchange
                    .response_headers
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"));
                for (_, value) in cookies {
                    jar.store(value, &request.url.href);
                }
            }
            let location = exchange.header("location").map(str::to_owned);
            let status = exchange.status;
            exchanges.push(exchange);
            let location = match location {
                Some(l) if s.follow_redirects && (300..400).contains(&status) => l,
                _ => return Ok(Response { exchanges, body }),
            };
            if exchanges.len() > s.max_redirects {
                return Err(Error::TooManyRedirects(s.max_redirects));
            }
            let socket = request.url.socket.clone();
            redirect(&mut request, &location, status, s);
            if let Some(other) = request
                .url
                .socket
                .take_if(|new| Some(&*new) != socket.as_ref())
            {
                return Err(Error::Socket(other));
            }
        }
    }

    async fn once(
        &self,
        request: &Request,
        s: &Settings,
        jar: Option<&CookieJar>,
    ) -> Result<(Exchange, Body), Error> {
        let start = Instant::now();
        let url = &request.url;
        if url.host.is_empty() || !matches!(url.scheme.as_str(), "http" | "https") {
            return Err(Error::InvalidUrl(url.href.clone()));
        }
        let mut headers = request.headers.clone();
        // Header order follows `postman-request`, which adds each of these at a different stage.
        if let Some(cookies) = jar.map(|j| j.header(&url.href)).filter(|c| !c.is_empty()) {
            let find = |name: &str| {
                headers
                    .iter()
                    .position(|(k, _)| k.eq_ignore_ascii_case(name))
            };
            if let Some(own) = find("cookie") {
                let value = &mut headers[own].1;
                *value = format!("{value}; {cookies}");
            } else {
                let redirected = find("referer").filter(|i| i + 1 == headers.len());
                let sized_late =
                    request.payload.is_empty() || matches!(request.payload, Payload::Segments(_));
                let length = find("content-length").filter(|_| sized_late);
                let at = length.or(redirected).unwrap_or(headers.len());
                headers.insert(at, ("Cookie".into(), cookies));
            }
        }
        if !s.omit_host && find(&headers, "host").is_none() {
            headers.push(("Host".into(), url.authority.clone()));
        }
        for (k, v) in &headers {
            let bad_name = k.is_empty() || k.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b':');
            if bad_name || v.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
                return Err(Error::InvalidHeader(k.clone()));
            }
        }
        // Anything else here would end the first line early and start another header.
        let is_token = |b: u8| b.is_ascii_graphic();
        if !request.method.bytes().all(is_token)
            || url.path_and_query.bytes().any(|b| b <= 0x20 || b == 0x7f)
        {
            return Err(Error::InvalidUrl(url.href.clone()));
        }
        // A pooled connection may have been closed by the server a moment ago. Retrying is only
        // safe when repeating the request cannot repeat an action.
        let repeatable = matches!(
            request.method.as_str(),
            "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE" | "TRACE"
        );
        loop {
            let connection = self.pool.get(url, s).await?;
            let reused = connection.reused;
            match self.exchange(connection, request, &headers, start, s).await {
                Err(Error::Incomplete | Error::Io(_)) if reused && repeatable => continue,
                other => return other,
            }
        }
    }

    async fn exchange(
        &self,
        connection: Connection,
        request: &Request,
        headers: &Headers,
        start: Instant,
        s: &Settings,
    ) -> Result<(Exchange, Body), Error> {
        let mut exchange = Exchange {
            method: request.method.clone(),
            url: request.url.href.clone(),
            version: "HTTP/1.1",
            request_headers: headers.clone(),
            request_size: request.payload.len(),
            status: 0,
            reason: String::new(),
            response_headers: vec![],
            encoded_size: 0,
            timing: connection.timing,
            remote: connection.remote,
            reused: connection.reused,
            tls: connection.tls.clone(),
        };
        let body = connection
            .run(&self.pool, request, &mut exchange, s.on_event.as_ref())
            .await?;
        exchange.timing.total = start.elapsed();
        Ok((exchange, body))
    }
}

/// The address without its password and fragment.
fn referer(url: &WireUrl) -> String {
    let href = url.href.split('#').next().unwrap_or_default();
    match (&url.user_info, href.split_once("://")) {
        (Some(_), Some((scheme, rest))) => {
            let host = rest.find(['/', '?']).unwrap_or(rest.len());
            let start = rest[..host].rfind('@').map_or(0, |i| i + 1);
            format!("{scheme}://{}", &rest[start..])
        }
        _ => href.to_owned(),
    }
}

/// Prepares the next request of a redirect chain, following `postman-request`.
fn redirect(request: &mut Request, location: &str, status: u16, s: &Settings) {
    let previous = request.url.clone();
    let target = if location.starts_with("http:") || location.starts_with("https:") {
        location.to_owned()
    } else {
        resolve_relative(&previous.href, location)
    };
    request.url = Url::parse(&target).to_wire(s.raw_url);
    let mut remove = vec!["host"];
    if previous.host != request.url.host && !s.keep_auth_on_redirect {
        remove.extend(["authorization", "cookie"]);
    }
    if !s.follow_original_method && !matches!(status, 307 | 308) {
        if request.method != "HEAD" {
            request.method = "GET".into();
        }
        request.payload = Payload::Empty;
        remove.extend(["content-type", "content-length", "transfer-encoding"]);
    }
    if s.send_referer {
        remove.push("referer");
    }
    request
        .headers
        .retain(|(k, _)| !remove.iter().any(|r| k.eq_ignore_ascii_case(r)));
    if s.send_referer {
        request.headers.push(("Referer".into(), referer(&previous)));
    }
}
