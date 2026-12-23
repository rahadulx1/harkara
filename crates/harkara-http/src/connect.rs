use crate::{
    body::Body, h1::H1, h2_client, h3_client, tls, Error, EventSink, Exchange, HttpVersion,
    Payload, Proxy, Request, Settings, Timing,
};
use base64::{prelude::BASE64_STANDARD, Engine};
use bytes::Bytes;
use futures_util::{stream::FuturesUnordered, StreamExt};
use harkara_model::url::WireUrl;
use rustls::{pki_types::ServerName, ClientConfig};
use std::{
    collections::HashMap, io, net::SocketAddr, sync::Arc, sync::Mutex, time::Duration,
    time::Instant,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// A connection to a server, encrypted or not.
pub trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}
pub type Stream = Box<dyn Io>;

const IDLE_LIMIT: Duration = Duration::from_secs(60);
const IDLE_PER_HOST: usize = 8;
/// Head start for each address before the next one is tried as well.
const ADDRESS_STAGGER: Duration = Duration::from_millis(250);

/// Everything that makes two connections interchangeable.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    origin: String,
    socket: Option<String>,
    tls: Option<TlsKey>,
    proxy: Option<(String, Option<(String, String)>)>,
    private: Option<String>,
    version: HttpVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TlsKey {
    verify: bool,
    ca: Option<String>,
    client: Option<(String, String)>,
    version: HttpVersion,
}

enum Wire {
    H1(H1),
    H2(h2::client::SendRequest<Bytes>),
    H3(h3_client::Sender, quinn::Connection),
}

pub(crate) struct Connection {
    wire: Wire,
    key: Key,
    /// Credentials for a plain HTTP proxy, which reads them from each request.
    forward_proxy: Option<Proxy>,
    pub timing: Timing,
    pub remote: Option<SocketAddr>,
    pub reused: bool,
    pub tls: Option<String>,
}

struct Dialed {
    stream: Stream,
    use_h2: bool,
    forward_proxy: Option<Proxy>,
    timing: Timing,
    remote: Option<SocketAddr>,
    tls: Option<String>,
}

struct Idle {
    connection: Connection,
    since: Instant,
}

#[derive(Default)]
pub(crate) struct Pool {
    idle: Mutex<HashMap<Key, Vec<Idle>>>,
    tls: Mutex<HashMap<TlsKey, Arc<ClientConfig>>>,
}

fn bypassed(proxy: &Proxy, host: &str) -> bool {
    let matches = |rule: &String| {
        let rule = rule.trim_start_matches("*.").trim_start_matches('.');
        rule == "*" || host == rule || host.strip_suffix(rule).is_some_and(|h| h.ends_with('.'))
    };
    proxy.bypass.iter().any(matches)
}

impl Pool {
    pub async fn get(&self, url: &WireUrl, s: &Settings) -> Result<Connection, Error> {
        let (port, key, proxy) = Self::key(url, s)?;
        match self.take(&key) {
            Some(c) => Ok(c),
            None => self.open(url, port, key, proxy, s).await,
        }
    }

    fn key<'a>(url: &WireUrl, s: &'a Settings) -> Result<(u16, Key, Option<&'a Proxy>), Error> {
        let secure = url.scheme == "https";
        let port = match &url.port {
            Some(p) => p.parse().map_err(|_| Error::InvalidUrl(url.href.clone()))?,
            None if secure => 443,
            None => 80,
        };
        if let (Some(socket), Some(allowed)) = (&url.socket, &s.unix_sockets) {
            if !allowed.contains(socket) {
                return Err(Error::Socket(socket.clone()));
            }
        }
        let proxy = s.proxy.as_ref().filter(|p| !bypassed(p, &url.host));
        let proxy = proxy.filter(|_| url.socket.is_none());
        let client = s.client_certs.iter().filter(|_| secure);
        let client = client.into_iter().find(|c| c.matches(&url.host, port));
        let client = client.map(|c| c.identity.clone()).transpose();
        let client = client.map_err(Error::Certificate)?;
        let tls = secure.then(|| TlsKey {
            verify: s.verify_tls,
            ca: s.extra_ca_pem.clone(),
            client,
            version: s.version,
        });
        let key = Key {
            origin: format!("{}://{}:{port}", url.scheme, url.host),
            socket: url.socket.clone(),
            tls,
            proxy: proxy.map(|p| (p.address.clone(), p.credentials.clone())),
            version: s.version,
            private: s.private_connection.clone(),
        };
        Ok((port, key, proxy))
    }

    fn take(&self, key: &Key) -> Option<Connection> {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        let list = idle.get_mut(key)?;
        while let Some(mut found) = list.pop() {
            if found.since.elapsed() < IDLE_LIMIT && found.connection.is_alive() {
                found.connection.reused = true;
                found.connection.timing = Timing::default();
                return Some(found.connection);
            }
        }
        None
    }

    fn put(&self, connection: Connection) {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        // Also ends connections that nobody will ask for again.
        idle.retain(|_, list| {
            list.retain(|i| i.since.elapsed() < IDLE_LIMIT);
            !list.is_empty()
        });
        let list = idle.entry(connection.key.clone()).or_default();
        if list.len() < IDLE_PER_HOST {
            list.push(Idle {
                connection,
                since: Instant::now(),
            });
        }
    }

    fn tls_config(&self, key: &TlsKey, s: &Settings) -> Result<Arc<ClientConfig>, Error> {
        let mut cache = self.tls.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = cache.get(key) {
            return Ok(c.clone());
        }
        let config = Arc::new(tls::config(s, key.client.as_ref())?);
        cache.insert(key.clone(), config.clone());
        Ok(config)
    }

    /// A new connection for a protocol that takes it over. A proxy only passes the bytes on.
    pub async fn raw(&self, url: &WireUrl, s: &Settings) -> Result<Stream, Error> {
        let s = Settings {
            version: match s.version {
                HttpVersion::Auto | HttpVersion::Http3 => HttpVersion::Http1,
                v => v,
            },
            ..s.clone()
        };
        let (port, key, proxy) = Self::key(url, &s)?;
        let dialed = self.dial(url, port, &key, proxy, &s, true).await?;
        Ok(dialed.stream)
    }

    async fn open(
        &self,
        url: &WireUrl,
        port: u16,
        key: Key,
        proxy: Option<&Proxy>,
        s: &Settings,
    ) -> Result<Connection, Error> {
        if s.version == HttpVersion::Http3 {
            return self.open_h3(url, port, key, s).await;
        }
        let d = self.dial(url, port, &key, proxy, s, false).await?;
        let wire = if d.use_h2 {
            Wire::H2(h2_client::handshake(d.stream).await?)
        } else {
            Wire::H1(H1::new(d.stream))
        };
        Ok(Connection {
            wire,
            key,
            forward_proxy: d.forward_proxy,
            timing: d.timing,
            remote: d.remote,
            reused: false,
            tls: d.tls,
        })
    }

    async fn open_h3(
        &self,
        url: &WireUrl,
        port: u16,
        key: Key,
        s: &Settings,
    ) -> Result<Connection, Error> {
        let refused = |why: &str| Err(Error::Http3(why.into()));
        let tls = match &key.tls {
            None => return refused("it needs an https address"),
            Some(_) if key.proxy.is_some() => return refused("it does not work through a proxy"),
            Some(_) if key.socket.is_some() => return refused("it does not use Unix sockets"),
            Some(tls) => h3_client::quic_config(&*self.tls_config(tls, s)?)?,
        };
        let mut timing = Timing::default();
        let addresses = look_up(&url.host, port, &mut timing).await?;
        let start = Instant::now();
        let connect = |address| h3_client::connect(address, &url.host, tls.clone());
        let connection = race(&addresses, connect).await.map_err(|source| {
            let host = url.host.clone();
            match source.kind() {
                io::ErrorKind::InvalidData => Error::Tls { host, source },
                _ => Error::Connect {
                    address: format!("{host}:{port}"),
                    source,
                },
            }
        })?;
        // QUIC does both in one go.
        timing.tls = Some(start.elapsed());
        let remote = Some(connection.remote_address());
        let sender = h3_client::handshake(connection.clone()).await?;
        Ok(Connection {
            wire: Wire::H3(sender, connection),
            key,
            forward_proxy: None,
            timing,
            remote,
            reused: false,
            tls: Some("TLSv1.3".into()),
        })
    }

    async fn dial(
        &self,
        url: &WireUrl,
        port: u16,
        key: &Key,
        proxy: Option<&Proxy>,
        s: &Settings,
        always_tunnel: bool,
    ) -> Result<Dialed, Error> {
        let mut timing = Timing::default();
        let (host, dial_port) = match proxy {
            Some(p) => {
                let (h, port) = p.address.rsplit_once(':').unwrap_or((&p.address, "8080"));
                (
                    h,
                    port.parse()
                        .map_err(|_| Error::Proxy(format!("invalid address {}", p.address)))?,
                )
            }
            None => (url.host.as_str(), port),
        };
        let failed = |address: String| move |source| Error::Connect { address, source };
        let mut remote = None;
        let mut stream: Stream = if let Some(socket) = &url.socket {
            let start = Instant::now();
            let stream = dial_socket(socket).await.map_err(failed(socket.clone()))?;
            timing.connect = Some(start.elapsed());
            stream
        } else {
            let addresses = look_up(host, dial_port, &mut timing).await?;
            let start = Instant::now();
            let connected = race(&addresses, TcpStream::connect).await;
            let tcp = connected.map_err(failed(format!("{host}:{dial_port}")))?;
            timing.connect = Some(start.elapsed());
            tcp.set_nodelay(true)?;
            remote = tcp.peer_addr().ok();
            Box::new(tcp)
        };
        let mut forward_proxy = proxy.cloned();
        let mut tls_version = None;
        let mut use_h2 = false;
        if key.tls.is_some() || always_tunnel {
            if let Some(p) = forward_proxy.take() {
                let target = format!(
                    "{}:{port}",
                    url.authority.trim_end_matches(&format!(":{port}"))
                );
                stream = H1::new(stream)
                    .tunnel(&target, proxy_authorization(&p))
                    .await?;
            }
        }
        if let Some(tls_key) = &key.tls {
            let start = Instant::now();
            let failed = |source| Error::Tls {
                host: url.host.clone(),
                source,
            };
            let name = ServerName::try_from(url.host.clone())
                .map_err(|e| failed(io::Error::new(io::ErrorKind::InvalidInput, e)))?;
            let connector = tokio_rustls::TlsConnector::from(self.tls_config(tls_key, s)?);
            let secured = connector.connect(name, stream).await.map_err(failed)?;
            timing.tls = Some(start.elapsed());
            let session = secured.get_ref().1;
            tls_version = session
                .protocol_version()
                .and_then(|v| v.as_str())
                .map(|v| v.replace('_', "."));
            use_h2 = session.alpn_protocol() == Some(b"h2");
            stream = Box::new(secured);
        } else if s.version == HttpVersion::Http2 {
            use_h2 = true;
        }
        Ok(Dialed {
            stream,
            use_h2,
            forward_proxy,
            timing,
            remote,
            tls: tls_version,
        })
    }
}

fn proxy_authorization(p: &Proxy) -> Option<String> {
    let (user, password) = p.credentials.as_ref()?;
    Some(format!(
        "Basic {}",
        BASE64_STANDARD.encode(format!("{user}:{password}"))
    ))
}

#[cfg(unix)]
async fn dial_socket(path: &str) -> io::Result<Stream> {
    Ok(Box::new(tokio::net::UnixStream::connect(path).await?))
}

#[cfg(not(unix))]
async fn dial_socket(_: &str) -> io::Result<Stream> {
    Err(io::ErrorKind::Unsupported.into())
}

async fn look_up(host: &str, port: u16, timing: &mut Timing) -> Result<Vec<SocketAddr>, Error> {
    let start = Instant::now();
    let found = tokio::net::lookup_host((host, port)).await;
    let found = found.map_err(|source| Error::Dns {
        host: host.into(),
        source,
    })?;
    timing.dns = Some(start.elapsed());
    Ok(found.collect())
}

/// Tries every address, starting the next one early when the first is slow.
async fn race<T, F>(addresses: &[SocketAddr], connect: impl Fn(SocketAddr) -> F) -> io::Result<T>
where
    F: std::future::Future<Output = io::Result<T>>,
{
    let mut attempts = FuturesUnordered::new();
    for (i, address) in addresses.iter().enumerate() {
        attempts.push(connect(*address));
        let more = i + 1 < addresses.len();
        loop {
            tokio::select! {
                result = attempts.next() => match result {
                    Some(Ok(stream)) => return Ok(stream),
                    // The server is there, but its certificate is not good.
                    Some(Err(e)) if e.kind() == io::ErrorKind::InvalidData => return Err(e),
                    Some(Err(e)) if attempts.is_empty() && !more => return Err(e),
                    Some(Err(_)) if attempts.is_empty() => break,
                    _ => {}
                },
                _ = tokio::time::sleep(ADDRESS_STAGGER), if more => break,
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "the name has no addresses",
    ))
}

impl Connection {
    fn is_alive(&mut self) -> bool {
        match &mut self.wire {
            Wire::H1(h) => h.is_alive(),
            Wire::H3(_, connection) => connection.close_reason().is_none(),
            Wire::H2(h) => {
                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                !matches!(h.poll_ready(&mut cx), std::task::Poll::Ready(Err(_)))
            }
        }
    }

    /// The same connection for other requests, which may use it while it is busy.
    fn share(&self, wire: Wire) -> Self {
        Self {
            wire,
            key: self.key.clone(),
            forward_proxy: None,
            timing: Timing::default(),
            remote: self.remote,
            reused: true,
            tls: self.tls.clone(),
        }
    }

    /// Sends one request, fills in the exchange, and returns the connection to the pool.
    pub async fn run(
        mut self,
        pool: &Pool,
        request: &Request,
        exchange: &mut Exchange,
        events: Option<&EventSink>,
    ) -> Result<Body, Error> {
        let body = match &mut self.wire {
            Wire::H1(h1) => {
                let mut target = request.url.path_and_query.clone();
                if let Some(p) = &self.forward_proxy {
                    target = format!("{}://{}{target}", request.url.scheme, request.url.authority);
                    if let Some(value) = proxy_authorization(p) {
                        exchange
                            .request_headers
                            .push(("Proxy-Authorization".into(), value));
                    }
                }
                let (body, reusable) = h1.run(&target, &request.payload, exchange, events).await?;
                if !reusable {
                    return Ok(body);
                }
                body
            }
            Wire::H2(sender) => {
                exchange.version = "HTTP/2";
                let sender = sender.clone();
                pool.put(self.share(Wire::H2(sender.clone())));
                return h2_client::run(sender, request, exchange, events).await;
            }
            Wire::H3(sender, connection) => {
                exchange.version = "HTTP/3";
                let (sender, connection) = (sender.clone(), connection.clone());
                pool.put(self.share(Wire::H3(sender.clone(), connection)));
                return h3_client::run(sender, request, exchange, events).await;
            }
        };
        pool.put(self);
        Ok(body)
    }
}

/// Reads a payload piece by piece.
pub(crate) async fn each_chunk<F, Fut>(payload: &Payload, mut send: F) -> Result<(), Error>
where
    F: FnMut(Bytes) -> Fut,
    Fut: std::future::Future<Output = Result<(), Error>>,
{
    use tokio::io::AsyncReadExt;
    let segments = match payload {
        Payload::Empty => return Ok(()),
        Payload::Bytes(b) => return send(Bytes::copy_from_slice(b)).await,
        Payload::Segments(s) => s,
    };
    for segment in segments {
        match segment {
            crate::Segment::Bytes(b) => send(Bytes::copy_from_slice(b)).await?,
            crate::Segment::File { path, len } => {
                // `take` keeps the promise made in Content-Length if the file grows.
                let mut file = tokio::fs::File::open(path).await?.take(*len);
                loop {
                    let mut chunk = bytes::BytesMut::with_capacity(64 * 1024);
                    if file.read_buf(&mut chunk).await? == 0 {
                        break;
                    }
                    send(chunk.freeze()).await?;
                }
            }
        }
    }
    Ok(())
}
