//! A proxy that records the requests of other programs, HTTPS included.

use crate::{Answer, BODY_LIMIT};
use harkara_http::{Client, Payload, Request as Outgoing, Settings};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    header::{HeaderName, HeaderValue},
    server::conn::http1,
    service::service_fn,
    Method, Request, Response, StatusCode,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::{
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    fs,
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use time::OffsetDateTime;
use tokio::net::TcpListener;

/// Headers between two neighbors on the way, which must not be passed on.
const HOP: [&str; 8] = [
    "connection",
    "proxy-connection",
    "keep-alive",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "proxy-authorization",
];

/// Signs certificates for the hosts that programs connect to. Programs have to trust it first.
pub struct Authority {
    certificate: String,
    issuer: Issuer<'static, KeyPair>,
    hosts: Mutex<HashMap<String, Arc<ServerConfig>>>,
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn authority_params() -> CertificateParams {
    let mut p = CertificateParams::default();
    p.distinguished_name
        .push(DnType::CommonName, "Harkara capture on this computer");
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let now = OffsetDateTime::now_utc();
    p.not_before = now - time::Duration::days(1);
    p.not_after = now + time::Duration::days(3650);
    p
}

/// Only the user may read the file, from the first moment on.
fn write_private(path: &Path, content: &str) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(content.as_bytes())
}

impl Authority {
    /// Reads the certificate and key in the folder, or creates them.
    pub fn open(folder: &Path) -> Result<Self, String> {
        let (cert, key) = (folder.join("ca.pem"), folder.join("ca-key.pem"));
        let failed = |e: std::io::Error| format!("{}: {e}", folder.display());
        if !cert.exists() && !key.exists() {
            fs::create_dir_all(folder).map_err(failed)?;
            let new = KeyPair::generate().map_err(text)?;
            let signed = authority_params().self_signed(&new).map_err(text)?;
            write_private(&key, &new.serialize_pem()).map_err(failed)?;
            fs::write(&cert, signed.pem()).map_err(failed)?;
        }
        let certificate = fs::read_to_string(&cert).map_err(failed)?;
        let key = KeyPair::from_pem(&fs::read_to_string(&key).map_err(failed)?).map_err(text)?;
        Ok(Self {
            certificate,
            // Only the name and the key matter here, and both are those of the saved certificate.
            issuer: Issuer::new(authority_params(), key),
            hosts: Mutex::default(),
        })
    }

    pub fn certificate_pem(&self) -> &str {
        &self.certificate
    }

    /// Settings of a server that identifies as `host`.
    pub fn server_config(&self, host: &str) -> Result<Arc<ServerConfig>, String> {
        let mut hosts = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = hosts.get(host) {
            return Ok(c.clone());
        }
        let key = KeyPair::generate().map_err(text)?;
        let mut p = CertificateParams::new(vec![host.to_owned()]).map_err(text)?;
        // A name of more than 64 characters is not allowed here. Programs read the list anyway.
        if host.len() <= 64 {
            p.distinguished_name.push(DnType::CommonName, host);
        }
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        p.use_authority_key_identifier_extension = true;
        // Apple's systems refuse certificates that are valid for more than 398 days.
        let now = OffsetDateTime::now_utc();
        p.not_before = now - time::Duration::days(1);
        p.not_after = now + time::Duration::days(365);
        let cert = p.signed_by(&key, &self.issuer).map_err(text)?;
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(text)?
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], key)
            .map_err(text)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let config = Arc::new(config);
        if hosts.len() >= 1000 {
            hosts.clear();
        }
        hosts.insert(host.to_owned(), config.clone());
        Ok(config)
    }
}

/// A request that went through the proxy.
#[derive(Debug, Clone)]
pub struct Captured {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// `None` when the server did not answer.
    pub status: Option<u16>,
}

/// A Postman collection of the captured requests.
pub fn collection(name: &str, requests: &[Captured]) -> Value {
    let item = |c: &Captured| {
        let path = c.url.split_once("://").map_or("", |(_, rest)| rest);
        let path = path.find('/').map_or("/", |i| &path[i..]);
        let path = path.split('?').next().unwrap_or_default();
        // Written again for each request.
        let own = |k: &str| !["host", "content-length"].contains(&k);
        let headers = c.headers.iter().filter(|(k, _)| own(k));
        let headers: Vec<_> = headers
            .map(|(k, v)| json!({"key": k, "value": v}))
            .collect();
        let mut request = json!({"method": c.method, "header": headers, "url": c.url});
        if !c.body.is_empty() {
            match std::str::from_utf8(&c.body) {
                Ok(raw) => {
                    request["body"] = json!({"mode": "raw", "raw": raw});
                    if serde_json::from_str::<Value>(raw).is_ok() {
                        request["body"]["options"] = json!({"raw": {"language": "json"}});
                    }
                }
                Err(_) => {
                    let note = format!(
                        "The body of {} bytes is not text and was left out.",
                        c.body.len()
                    );
                    request["description"] = note.into();
                }
            }
        }
        json!({"name": format!("{} {path}", c.method), "request": request})
    };
    let items: Vec<_> = requests.iter().map(item).collect();
    let schema = "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";
    json!({"info": {"name": name, "schema": schema}, "item": items})
}

type Log = Arc<dyn Fn(Captured) + Send + Sync>;

struct Shared {
    authority: Arc<Authority>,
    client: Client,
    settings: Settings,
    log: Log,
}

fn answer(status: StatusCode, message: String) -> Answer {
    let mut a = Response::new(Full::from(message));
    *a.status_mut() = status;
    let plain = HeaderValue::from_static("text/plain; charset=utf-8");
    a.headers_mut().insert("content-type", plain);
    a
}

async fn forward(shared: &Shared, url: String, request: Request<Incoming>) -> Answer {
    let (parts, body) = request.into_parts();
    if parts.headers.contains_key("upgrade") && parts.method == Method::GET {
        let message = "Harkara cannot capture WebSocket connections".into();
        return answer(StatusCode::NOT_IMPLEMENTED, message);
    }
    let Ok(body) = Limited::new(body, BODY_LIMIT).collect().await else {
        return answer(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The body is too large".into(),
        );
    };
    let body = body.to_bytes().to_vec();
    // The connection header may name more headers that end here.
    let named = parts.headers.get_all("connection").iter();
    let named: Vec<_> = named
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .collect();
    let passes =
        |k: &str| !HOP.contains(&k) && !named.iter().any(|n| n.trim().eq_ignore_ascii_case(k));
    let headers = parts.headers.iter().filter(|(k, _)| passes(k.as_str()));
    let mut headers: Vec<(String, String)> = headers
        .map(|(k, v)| {
            (
                k.to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let has_length = headers.iter().any(|(k, _)| k == "content-length");
    if !body.is_empty() && !has_length {
        headers.push(("content-length".into(), body.len().to_string()));
    }
    let mut outgoing = Outgoing::new(parts.method.as_str(), &url);
    outgoing.headers = headers.clone();
    if !body.is_empty() {
        outgoing.payload = Payload::Bytes(body.clone());
    }
    let result = shared.client.send(outgoing, &shared.settings, None).await;
    (shared.log)(Captured {
        method: parts.method.to_string(),
        url,
        headers,
        body,
        status: result.as_ref().ok().map(|r| r.last().status),
    });
    let response = match result {
        Ok(r) => r,
        Err(e) => return answer(StatusCode::BAD_GATEWAY, format!("Harkara: {e}")),
    };
    let last = response.last();
    let mut a = Response::new(Full::from(Bytes::copy_from_slice(&response.body)));
    *a.status_mut() = StatusCode::from_u16(last.status).unwrap_or(StatusCode::BAD_GATEWAY);
    for (k, v) in &last.response_headers {
        // The body was decompressed and is sent in one piece.
        let k = k.to_lowercase();
        let resized = ["content-length", "content-encoding"].contains(&k.as_str());
        if HOP.contains(&k.as_str()) || (resized && parts.method != Method::HEAD) {
            continue;
        }
        let pair = (
            HeaderName::try_from(k),
            HeaderValue::from_bytes(v.as_bytes()),
        );
        if let (Ok(k), Ok(v)) = pair {
            a.headers_mut().append(k, v);
        }
    }
    a
}

/// Answers a `CONNECT`: from now on the program talks TLS to a server that is really this proxy.
fn intercept(shared: Arc<Shared>, request: Request<Incoming>) -> Answer {
    let Some(target) = request.uri().authority().cloned() else {
        return answer(
            StatusCode::BAD_REQUEST,
            "CONNECT needs a host and port".into(),
        );
    };
    let host = target.host().trim_matches(['[', ']']);
    let config = match shared.authority.server_config(host) {
        Ok(c) => c,
        Err(e) => return answer(StatusCode::BAD_GATEWAY, format!("Harkara: {e}")),
    };
    tokio::spawn(async move {
        let Ok(stream) = hyper::upgrade::on(request).await else {
            return;
        };
        let acceptor = tokio_rustls::TlsAcceptor::from(config);
        // Fails when the program does not trust the authority. It then shows its own error.
        let Ok(stream) = acceptor.accept(TokioIo::new(stream)).await else {
            return;
        };
        let base = match target.as_str().strip_suffix(":443") {
            Some(host) => format!("https://{host}"),
            None => format!("https://{target}"),
        };
        let service = service_fn(|request: Request<Incoming>| async {
            let path = request.uri().path_and_query().map_or("/", |p| p.as_str());
            let url = format!("{base}{path}");
            Ok::<_, Infallible>(forward(&shared, url, request).await)
        });
        let _ = http1::Builder::new()
            .timer(TokioTimer::new())
            .serve_connection(TokioIo::new(stream), service)
            .await;
    });
    Response::new(Full::default())
}

async fn respond(shared: Arc<Shared>, request: Request<Incoming>) -> Answer {
    if request.method() == Method::CONNECT {
        return intercept(shared, request);
    }
    if request.uri().scheme().is_some() {
        let url = request.uri().to_string();
        return forward(&shared, url, request).await;
    }
    // Not a proxy request, but one to this address itself.
    match request.uri().path() {
        "/ca.pem" => {
            let mut a = Response::new(Full::from(shared.authority.certificate.clone()));
            let kind = HeaderValue::from_static("application/x-x509-ca-cert");
            a.headers_mut().insert("content-type", kind);
            a
        }
        _ => {
            let message = "This is the capture proxy of Harkara. Its certificate is at /ca.pem";
            answer(StatusCode::NOT_FOUND, message.into())
        }
    }
}

/// Runs until the future is dropped. `settings` are for the connections to the real servers.
pub async fn serve(listener: TcpListener, authority: Arc<Authority>, settings: Settings, log: Log) {
    let settings = Settings {
        follow_redirects: false,
        ..settings
    };
    let shared = Arc::new(Shared {
        authority,
        client: Client::new(),
        settings,
        log,
    });
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            // Out of file handles, for example. Waiting gives others time to close.
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        while connections.try_join_next().is_some() {}
        let shared = shared.clone();
        connections.spawn(async move {
            let service = service_fn(|request| async {
                Ok::<_, Infallible>(respond(shared.clone(), request).await)
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}
