use base64::{prelude::BASE64_STANDARD, Engine};
use harkara_auth::{sign, AuthError, Signable};
use harkara_http::{self as http, HttpVersion, Multipart, Payload, Proxy};
use harkara_model::{graphql_body, url::Url, Auth, Body, BodyMode, FormPart, KeyValue, Request};
use harkara_vars::Variables;
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Settings that apply to every request. A request's own settings win where they overlap.
#[derive(Debug, Clone)]
pub struct Settings {
    pub verify_tls: bool,
    pub follow_redirects: bool,
    pub request_timeout: Option<Duration>,
    pub script_timeout: Option<Duration>,
    pub proxy: Option<Proxy>,
    pub extra_ca_pem: Option<String>,
    pub client_certs: Vec<http::ClientCert>,
    /// Base for relative file paths in request bodies.
    pub working_dir: PathBuf,
    /// When set, bodies may only read these files, named as in the resolved request, and
    /// requests may only use Unix sockets on this list.
    pub approved_files: Option<Vec<String>>,
    /// Allow bodies to read files outside `working_dir`.
    pub allow_outside_files: bool,
    /// Hears about server-sent events while their response is open.
    pub on_event: Option<http::EventSink>,
}

impl Settings {
    /// For connections of other protocols, which have no settings of their own.
    pub fn connection(&self) -> http::Settings {
        http::Settings {
            verify_tls: self.verify_tls,
            extra_ca_pem: self.extra_ca_pem.clone(),
            client_certs: self.client_certs.clone(),
            proxy: self.proxy.clone(),
            timeout: self.request_timeout,
            unix_sockets: self.approved_files.clone(),
            ..Default::default()
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            verify_tls: true,
            follow_redirects: true,
            request_timeout: None,
            script_timeout: None,
            proxy: None,
            extra_ca_pem: None,
            client_certs: vec![],
            working_dir: PathBuf::from("."),
            approved_files: None,
            allow_outside_files: true,
            on_event: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error("could not read {path}: {source}")]
    File {
        path: String,
        source: std::io::Error,
    },
    #[error("{0} is outside the working directory")]
    OutsideFile(String),
    #[error("{0} was not approved for sending")]
    UnapprovedFile(String),
}

const USER_AGENT: &str = concat!("HarkaraRuntime/", env!("CARGO_PKG_VERSION"));
const METHODS_WITHOUT_BODY: &[&str] = &["GET", "COPY", "HEAD", "PURGE", "UNLOCK"];

/// Resolves variables. Dynamic ones get their value here, so this must happen once per send.
pub fn resolve(
    request: &Value,
    auth: Option<&Auth>,
    variables: &Variables,
) -> (Request, Option<Auth>) {
    let mut typed = Request::from_value(&variables.resolve_value(request));
    // The URL is resolved as text and parsed again, because a variable may hold any part of it.
    typed.url = Url::parse(&variables.resolve(&Url::from_value(&request["url"]).to_string()));
    let auth = auth.map(|a| Auth {
        kind: a.kind.clone(),
        params: a
            .params
            .iter()
            .map(|(k, v)| (k.clone(), variables.resolve_value(v)))
            .collect(),
    });
    (typed, auth)
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < bytes.len() {
        let hex = text.get(i + 1..i + 3).filter(|_| bytes[i] == b'%');
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

/// The files that a resolved request would read, and the Unix socket it would use.
pub fn local_files(request: &Request) -> Vec<String> {
    let files = match request.body.as_ref().map(|b| &b.mode) {
        Some(BodyMode::File {
            src: Some(src),
            content: None,
        }) => vec![src.clone()],
        Some(BodyMode::FormData(parts)) => {
            let files = parts.iter().filter(|p| p.is_file && !p.disabled);
            files.flat_map(|p| p.src.clone()).collect()
        }
        _ => vec![],
    };
    let all = files.into_iter().chain(request.url.to_wire(false).socket);
    all.filter(|f| !f.is_empty()).collect()
}

/// Signs a resolved request and adds the automatic headers.
pub fn build(
    mut typed: Request,
    auth: Option<&Auth>,
    behavior: &Value,
    s: &Settings,
) -> Result<(http::Request, http::Settings), BuildError> {
    let mut headers: Vec<KeyValue> = std::mem::take(&mut typed.headers)
        .into_iter()
        .filter(|h| !h.disabled && !h.key.is_empty())
        .collect();
    let prune = behavior["disableBodyPruning"] != true
        && METHODS_WITHOUT_BODY.contains(&typed.method.as_str());
    let content_type = headers
        .iter()
        .rev()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"));
    let content_type = content_type.map(|h| h.value.clone());
    let (mut payload, body_type) = match typed.body.as_ref().filter(|_| !prune) {
        Some(b) => payload(b, content_type.as_deref(), s)?,
        None => (Payload::Empty, None),
    };

    let raw_url = behavior["disableUrlEncoding"] == true;
    let disabled = |name: &str| {
        let list = behavior["disabledSystemHeaders"].as_object();
        list.is_some_and(|l| {
            l.iter()
                .any(|(k, v)| k.eq_ignore_ascii_case(name) && v == true)
        })
    };
    // Postman adds the type of JSON bodies before signing, so signatures may cover it.
    if let (
        Some(kind),
        Some(Body {
            mode: BodyMode::Raw(_),
            language: Some(l),
            ..
        }),
    ) = (&body_type, &typed.body)
    {
        if l == "json" && content_type.is_none() && !disabled("content-type") {
            headers.push(KeyValue::new("Content-Type", kind));
        }
    }
    if let Some(auth) = auth {
        if let (
            Payload::Segments(_),
            Some(Body {
                mode: BodyMode::File { src: Some(src), .. },
                ..
            }),
            true,
        ) = (&payload, &typed.body, signs_body(auth))
        {
            let read = std::fs::read(locate(src, s)?);
            payload = Payload::Bytes(read.map_err(|source| BuildError::File {
                path: src.clone(),
                source,
            })?);
        }
        let body = match &payload {
            Payload::Empty => Some(&[][..]),
            Payload::Bytes(b) => Some(b.as_slice()),
            Payload::Segments(_) => None,
        };
        let form = match typed.body.as_ref().filter(|_| !prune).map(|b| &b.mode) {
            Some(BodyMode::UrlEncoded(pairs)) => {
                Some(pairs.iter().filter(|p| !p.disabled).cloned().collect())
            }
            _ => None,
        };
        let mut signable = Signable {
            method: &typed.method,
            url: typed.url,
            headers,
            body,
            form: Clone::clone(&form),
            raw_url,
        };
        sign(auth, &mut signable)?;
        let signed: Option<Vec<KeyValue>> = signable.form;
        (typed.url, headers) = (signable.url, signable.headers);
        if signed != form {
            let pairs = signed.unwrap_or_default();
            payload =
                Payload::Bytes(form_urlencode(&pairs.iter().collect::<Vec<_>>()).into_bytes());
        }
    }

    let url = typed.url.to_wire(raw_url);
    let length = payload.len();
    let sends_length =
        !payload.is_empty() || !METHODS_WITHOUT_BODY.contains(&typed.method.as_str());
    let chunked = headers
        .iter()
        .any(|h| h.key.eq_ignore_ascii_case("transfer-encoding"));
    // `postman-request` sets the type of forms itself, after the automatic headers.
    let (early, late) = match &typed.body {
        Some(Body {
            mode: BodyMode::UrlEncoded(_) | BodyMode::FormData(_),
            ..
        }) => (None, body_type),
        _ => (body_type, None),
    };
    if let Some(t) = early.filter(|_| !disabled("content-type")) {
        if !headers
            .iter()
            .any(|h| h.key.eq_ignore_ascii_case("content-type"))
        {
            headers.push(KeyValue::new("Content-Type", t));
        }
    }
    let mut add = |name: &str, value: String| {
        if !disabled(name) && !headers.iter().any(|h| h.key.eq_ignore_ascii_case(name)) {
            headers.push(KeyValue::new(name, value));
        }
    };
    add("User-Agent", USER_AGENT.into());
    add("Accept", "*/*".into());
    add("Cache-Control", "no-cache".into());
    add("Host", url.authority.clone());
    add("Accept-Encoding", "gzip, deflate, br".into());
    add("Connection", "keep-alive".into());
    if let Some(t) = late {
        add("Content-Type", t);
    }
    if sends_length && !chunked {
        add("Content-Length", length.to_string());
    }

    let has_auth = headers
        .iter()
        .any(|h| h.key.eq_ignore_ascii_case("authorization"));
    if let Some(info) = url.user_info.as_ref().filter(|_| !has_auth) {
        let mut login = percent_decode(info);
        if !login.contains(&b':') {
            login.push(b':');
        }
        let value = format!("Basic {}", BASE64_STANDARD.encode(login));
        headers.push(KeyValue::new("Authorization", value));
    }

    let flag = |name: &str, default: bool| behavior[name].as_bool().unwrap_or(default);
    let settings = http::Settings {
        version: match behavior["protocolVersion"].as_str() {
            Some("http2") => HttpVersion::Http2,
            Some("http3") => HttpVersion::Http3,
            Some("auto") => HttpVersion::Auto,
            _ => HttpVersion::Http1,
        },
        verify_tls: flag("strictSSL", s.verify_tls),
        extra_ca_pem: s.extra_ca_pem.clone(),
        client_certs: s.client_certs.clone(),
        proxy: s.proxy.clone(),
        follow_redirects: flag("followRedirects", s.follow_redirects),
        max_redirects: behavior["maxRedirects"].as_u64().map_or(10, |n| n as usize),
        follow_original_method: flag("followOriginalHttpMethod", false),
        keep_auth_on_redirect: flag("followAuthorizationHeader", false),
        send_referer: !flag("removeRefererHeaderOnRedirect", false),
        raw_url,
        omit_host: disabled("host"),
        timeout: s.request_timeout,
        private_connection: None,
        on_event: s.on_event.clone(),
        unix_sockets: s.approved_files.clone(),
    };
    let headers = headers.into_iter().map(|h| (h.key, h.value)).collect();
    Ok((
        http::Request {
            method: typed.method,
            url,
            headers,
            payload,
        },
        settings,
    ))
}

/// Whether the signature covers the body, which then has to be read into memory.
fn signs_body(auth: &Auth) -> bool {
    match auth.kind.as_str() {
        "awsv4" | "aws4" | "edgegrid" => true,
        "hawk" => auth.flag("includePayloadHash"),
        "oauth1" => auth.flag("includeBodyHash"),
        "digest" => auth.get("qop") == "auth-int",
        _ => false,
    }
}

/// The body and the content type it implies.
fn payload(
    body: &Body,
    content_type: Option<&str>,
    s: &Settings,
) -> Result<(Payload, Option<String>), BuildError> {
    let text = |t: String, kind: &str| (Payload::Bytes(t.into_bytes()), Some(kind.to_owned()));
    Ok(match &body.mode {
        BodyMode::Raw(raw) if raw.is_empty() => (Payload::Empty, None),
        BodyMode::Raw(raw) => {
            let language = body.language.as_deref();
            let is_json = match (language, content_type) {
                (Some(l), _) => l == "json",
                (None, Some(c)) => {
                    let kind = c.split(';').next().unwrap_or_default().trim();
                    kind.starts_with("application/")
                        && (kind == "application/json" || kind.ends_with("+json"))
                }
                _ => false,
            };
            let raw = if is_json {
                strip_comments(raw)
            } else {
                raw.clone()
            };
            let kind = match language {
                Some("json") => "application/json",
                Some("xml") => "application/xml",
                Some("html") => "text/html",
                Some("javascript") => "application/javascript",
                _ => "text/plain",
            };
            text(raw, kind)
        }
        BodyMode::UrlEncoded(pairs) => {
            let pairs: Vec<_> = pairs.iter().filter(|p| !p.disabled).collect();
            if pairs.is_empty() {
                return Ok((Payload::Empty, None));
            }
            text(form_urlencode(&pairs), "application/x-www-form-urlencoded")
        }
        BodyMode::FormData(parts) => {
            let parts: Vec<_> = parts.iter().filter(|p| !p.disabled).collect();
            if parts.is_empty() {
                return Ok((Payload::Empty, None));
            }
            let boundary = content_type.filter(|c| c.starts_with("multipart/form-data"));
            let boundary = boundary
                .and_then(|c| c.split_once("boundary="))
                .map(|(_, b)| {
                    b.split(';')
                        .next()
                        .unwrap_or_default()
                        .trim_matches('"')
                        .to_owned()
                });
            let mut form =
                boundary.map_or_else(Multipart::default, |b| Multipart::with_boundary(&b));
            for p in parts {
                add_part(&mut form, p, s)?;
            }
            let kind = format!("multipart/form-data; boundary={}", form.boundary());
            (form.finish(), Some(kind))
        }
        BodyMode::File {
            content: Some(c), ..
        } => (Payload::Bytes(c.clone().into_bytes()), None),
        BodyMode::File { src: Some(src), .. } if !src.is_empty() => {
            let path = locate(src, s)?;
            (
                Payload::file(&path).map_err(|source| BuildError::File {
                    path: src.clone(),
                    source,
                })?,
                None,
            )
        }
        BodyMode::GraphQl(fields) if fields.is_empty() => (Payload::Empty, None),
        BodyMode::GraphQl(fields) => text(graphql_body(fields), "application/json"),
        BodyMode::File { .. } | BodyMode::Other(_) => (Payload::Empty, None),
    })
}

fn add_part(form: &mut Multipart, p: &FormPart, s: &Settings) -> Result<(), BuildError> {
    if !p.is_file {
        form.text(&p.key, &p.value, p.content_type.as_deref());
    } else if p.src.is_empty() {
        form.empty_file(&p.key);
    }
    for src in p.src.iter().filter(|_| p.is_file) {
        let path = locate(src, s)?;
        form.file(
            &p.key,
            &path,
            p.file_name.as_deref(),
            p.content_type.as_deref(),
        )
        .map_err(|source| BuildError::File {
            path: src.clone(),
            source,
        })?;
    }
    Ok(())
}

/// Finds a body file and enforces the working directory limit, also through symlinks and `..`.
fn locate(src: &str, s: &Settings) -> Result<PathBuf, BuildError> {
    let approved = s.approved_files.as_ref();
    if approved.is_some_and(|list| !list.iter().any(|a| a == src)) {
        return Err(BuildError::UnapprovedFile(src.to_owned()));
    }
    let path = s.working_dir.join(src);
    if s.allow_outside_files {
        return Ok(path);
    }
    let outside = || BuildError::OutsideFile(src.to_owned());
    if Path::new(src)
        .components()
        .any(|c| c == Component::ParentDir)
    {
        return Err(outside());
    }
    let read = |source| BuildError::File {
        path: src.to_owned(),
        source,
    };
    let root = s.working_dir.canonicalize().map_err(read)?;
    let real = path.canonicalize().map_err(read)?;
    if real.starts_with(root) {
        Ok(real)
    } else {
        Err(outside())
    }
}

/// Encodes a form as Node's `querystring` does. Repeated keys are grouped at the first one, and
/// keys that look like array indexes come first, because Postman collects the form in an object.
fn form_urlencode(pairs: &[&KeyValue]) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = vec![];
    for p in pairs {
        match groups.iter_mut().find(|(k, _)| *k == p.key) {
            Some((_, values)) => values.push(&p.value),
            None => groups.push((&p.key, vec![&p.value])),
        }
    }
    let index = |k: &str| {
        k.parse::<u32>()
            .ok()
            .filter(|n| n.to_string() == k && *n != u32::MAX)
    };
    groups.sort_by_key(|(k, _)| index(k).map_or((1, 0), |n| (0, n)));
    let mut out = String::new();
    for (key, values) in groups {
        for value in values {
            if !out.is_empty() {
                out.push('&');
            }
            component(key, &mut out);
            out.push('=');
            component(value, &mut out);
        }
    }
    out
}

fn component(s: &str, out: &mut String) {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
}

/// Removes `//` and `/* */` comments outside strings.
fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        match (in_string, c, chars.peek()) {
            (true, '\\', _) => {
                out.push(c);
                out.extend(chars.next());
                continue;
            }
            (_, '"', _) => in_string = !in_string,
            (false, '/', Some('/')) => {
                while chars.peek().is_some_and(|c| !matches!(c, '\n' | '\r')) {
                    chars.next();
                }
                continue;
            }
            (false, '/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
    out
}
