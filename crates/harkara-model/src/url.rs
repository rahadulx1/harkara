//! URL parsing and encoding with Postman's rules.
//!
//! The `url` crate normalizes paths and escapes, which changes signed requests. This follows
//! `postman-url-encoder` instead: `..` stays, existing `%xx` stays, and `{{variables}}` may hold
//! any character.

use serde_json::{json, Map, Value};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Url {
    pub protocol: Option<String>,
    pub user: Option<String>,
    pub password: Option<String>,
    pub host: Option<String>,
    pub port: Option<String>,
    pub path: Option<Vec<String>>,
    pub query: Vec<Param>,
    pub hash: Option<String>,
    /// Path variables such as `:id`.
    pub variables: Vec<(String, String)>,
}

/// `None` differs from an empty string: `?a` against `?a=`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Param {
    pub key: Option<String>,
    pub value: Option<String>,
    pub disabled: bool,
}

/// A URL split and encoded for sending.
#[derive(Debug, Clone, PartialEq)]
pub struct WireUrl {
    pub scheme: String,
    pub user_info: Option<String>,
    /// Without IPv6 brackets.
    pub host: String,
    /// `host[:port]` as it appears in the `Host` header.
    pub authority: String,
    pub port: Option<String>,
    pub path_and_query: String,
    pub href: String,
    /// The Unix socket of `http://unix:SOCKET:PATH`.
    pub socket: Option<String>,
}

const RESERVED_IN_VARIABLE: &[char] = &['.', ':', '/', '?', '#', '@', '&', ']'];

/// Swaps variables that contain URL syntax for private-use characters, so splitting is safe.
struct Mask(Vec<String>);

impl Mask {
    const BASE: u32 = 0xF0000;

    fn apply(input: &str) -> (String, Self) {
        let (mut out, mut mask, mut rest) = (String::with_capacity(input.len()), vec![], input);
        while let Some(start) = rest.find("{{") {
            let body = &rest[start + 2..];
            let end = body.find(['{', '}']).unwrap_or(body.len());
            if body[end..].starts_with("}}") && body[..end].contains(RESERVED_IN_VARIABLE) {
                out.push_str(&rest[..start]);
                out.push(char::from_u32(Self::BASE + mask.len() as u32).unwrap_or('_'));
                mask.push(format!("{{{{{}}}}}", &body[..end]));
                rest = &body[end + 2..];
            } else {
                out.push_str(&rest[..start + 1]);
                rest = &rest[start + 1..];
            }
        }
        out.push_str(rest);
        (out, Self(mask))
    }

    fn undo(&self, s: &str) -> String {
        if self.0.is_empty() {
            return s.to_owned();
        }
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            let slot = (c as u32)
                .checked_sub(Self::BASE)
                .and_then(|i| self.0.get(i as usize));
            match slot {
                Some(v) => out.push_str(v),
                None => out.push(c),
            }
        }
        out
    }
}

fn path_variable(segment: &str) -> Option<&str> {
    let name = segment.strip_prefix(':')?;
    let name = name.split('.').next().unwrap_or(name);
    (!name.is_empty()).then_some(name)
}

impl Param {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: Some(key.into()),
            value: Some(value.into()),
            disabled: false,
        }
    }

    pub fn parse_list(query: &str) -> Vec<Self> {
        let parts: Vec<_> = query.split('&').collect();
        let last = parts.len() - 1;
        let parse = |(i, part): (usize, &&str)| match part.split_once('=') {
            _ if part.is_empty() && i != last => Self::default(),
            Some((k, v)) => Self::new(k, v),
            None => Self {
                key: Some(part.to_string()),
                value: None,
                disabled: false,
            },
        };
        parts.iter().enumerate().map(parse).collect()
    }

    fn from_value(v: &Value) -> Self {
        let text = |v: &Value| match v {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        };
        match v {
            Value::String(s) => Self::parse_list(s).pop().unwrap_or_default(),
            _ => Self {
                key: text(&v["key"]),
                value: text(&v["value"]),
                disabled: v["disabled"] == true,
            },
        }
    }

    fn write(&self, out: &mut String) {
        if let Some(k) = &self.key {
            escape_separators(k, true, out);
        }
        if let Some(v) = &self.value {
            out.push('=');
            escape_separators(v, false, out);
        }
    }
}

/// Escapes `&`, `#` and optionally `=`, except inside `{{variables}}`.
fn escape_separators(s: &str, equals: bool, out: &mut String) {
    let mut rest = s;
    while !rest.is_empty() {
        let variable = rest.strip_prefix("{{").and_then(|b| {
            let end = b.find(['{', '}'])?;
            b[end..].starts_with("}}").then_some(end + 4)
        });
        if let Some(len) = variable {
            out.push_str(&rest[..len]);
            rest = &rest[len..];
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        match c {
            '&' => out.push_str("%26"),
            '#' => out.push_str("%23"),
            '=' if equals => out.push_str("%3D"),
            c => out.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
}

impl Url {
    pub fn parse(input: &str) -> Self {
        let (masked, mask) = Mask::apply(input.trim_start());
        let mut rest = masked.as_str();
        let mut url = Self::default();

        if let Some((before, hash)) = rest.split_once('#') {
            url.hash = Some(mask.undo(hash));
            rest = before;
        }
        if let Some((before, query)) = rest.split_once('?') {
            url.query = Param::parse_list(query);
            for p in &mut url.query {
                p.key = p.key.take().map(|k| mask.undo(&k));
                p.value = p.value.take().map(|v| mask.undo(&v));
            }
            rest = before;
        }
        let slashed = rest.replace('\\', "/");
        let mut rest = slashed.as_str();
        let mut file_path = false;
        if let Some((protocol, after)) = rest.split_once("://") {
            url.protocol = Some(mask.undo(protocol));
            rest = after.trim_start_matches('/');
            file_path = protocol.eq_ignore_ascii_case("file") && after.starts_with('/');
        }
        if file_path {
            url.path = Some(rest.split('/').map(|s| mask.undo(s)).collect());
            rest = "";
        } else if let Some((before, path)) = rest.split_once('/') {
            url.path = Some(path.split('/').map(|s| mask.undo(s)).collect());
            rest = before;
        }
        if let Some((auth, host)) = rest.rsplit_once('@') {
            let (user, password) = match auth.split_once(':') {
                Some((u, p)) => (u, Some(p)),
                None => (auth, None),
            };
            url.user = Some(mask.undo(user));
            url.password = password.map(|p| mask.undo(p));
            rest = host;
        }
        if let Some((host, port)) = rest.rsplit_once(':').filter(|(_, p)| !p.contains(']')) {
            url.port = Some(mask.undo(port));
            rest = host;
        }
        url.host = (!rest.is_empty()).then(|| mask.undo(rest));
        url
    }

    /// Names of path variables such as `:id`, in order.
    pub fn path_variables(&self) -> impl Iterator<Item = &str> {
        let segments = self.path.iter().flatten();
        segments.filter_map(|s| path_variable(s))
    }

    /// Reads a string or Postman's object form.
    pub fn from_value(v: &Value) -> Self {
        let object = match v {
            Value::String(s) => return Self::parse(s),
            Value::Object(m) => m,
            _ => return Self::default(),
        };
        let has_parts = ["host", "path", "query", "protocol"]
            .iter()
            .any(|k| object.contains_key(*k));
        let text = |v: &Value| match v {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        };
        let mut url = if has_parts {
            let segment = |s: &Value| match s {
                Value::Object(o) => o.get("value").and_then(text).unwrap_or_default(),
                s => text(s).unwrap_or_default(),
            };
            Self {
                protocol: text(&v["protocol"]),
                user: text(&v["auth"]["user"]),
                password: text(&v["auth"]["password"]),
                host: match &v["host"] {
                    Value::Array(a) => Some(a.iter().map(segment).collect::<Vec<_>>().join(".")),
                    other => text(other),
                },
                port: text(&v["port"]),
                path: match &v["path"] {
                    Value::Array(a) => Some(a.iter().map(segment).collect()),
                    Value::String(s) if !s.is_empty() => Some(
                        s.strip_prefix('/')
                            .unwrap_or(s)
                            .split('/')
                            .map(str::to_owned)
                            .collect(),
                    ),
                    _ => None,
                },
                query: match &v["query"] {
                    Value::Array(a) => a.iter().map(Param::from_value).collect(),
                    Value::String(s) if !s.is_empty() => Param::parse_list(s),
                    Value::Object(m) => {
                        let param = |(k, v)| Param {
                            key: Some(String::clone(k)),
                            value: text(v),
                            disabled: false,
                        };
                        m.iter().map(param).collect()
                    }
                    _ => vec![],
                },
                hash: text(&v["hash"]),
                variables: vec![],
            }
        } else {
            Self::parse(v["raw"].as_str().unwrap_or_default())
        };
        for var in v["variable"].as_array().into_iter().flatten() {
            let key = text(&var["key"])
                .filter(|k| !k.is_empty())
                .or_else(|| text(&var["id"]));
            if let (Some(k), Some(value)) = (key, text(&var["value"])) {
                if var["disabled"] != true {
                    url.variables.push((k, value));
                }
            }
        }
        url
    }

    /// Postman's object form.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        let unresolved = Self {
            variables: vec![],
            ..self.clone()
        };
        m.insert("raw".into(), unresolved.to_string().into());
        if let Some(p) = &self.protocol {
            m.insert("protocol".into(), p.as_str().into());
        }
        if self.user.is_some() || self.password.is_some() {
            m.insert(
                "auth".into(),
                json!({"user": self.user, "password": self.password}),
            );
        }
        if let Some(h) = &self.host {
            let whole = h.contains("{{");
            let parts = if whole {
                vec![h.as_str()]
            } else {
                h.split('.').collect()
            };
            m.insert("host".into(), parts.into());
        }
        if let Some(p) = &self.port {
            m.insert("port".into(), p.as_str().into());
        }
        if let Some(p) = &self.path {
            m.insert("path".into(), p.as_slice().into());
        }
        if !self.query.is_empty() {
            let param = |p: &Param| {
                let mut v = json!({"key": p.key, "value": p.value});
                if p.disabled {
                    v["disabled"] = true.into();
                }
                v
            };
            m.insert("query".into(), self.query.iter().map(param).collect());
        }
        if let Some(h) = &self.hash {
            m.insert("hash".into(), h.as_str().into());
        }
        if !self.variables.is_empty() {
            let var = |(k, v): &(String, String)| json!({"key": k, "value": v});
            m.insert("variable".into(), self.variables.iter().map(var).collect());
        }
        Value::Object(m)
    }

    fn path_text(&self) -> String {
        let mut out = String::new();
        for segment in self.path.as_deref().unwrap_or(&[]) {
            out.push('/');
            let value = path_variable(segment).and_then(|name| {
                let found = self.variables.iter().rev().find(|(k, _)| k == name);
                found
                    .filter(|(_, v)| !v.is_empty())
                    .map(|(k, v)| (k.len() + 1, v))
            });
            match value {
                Some((skip, v)) => {
                    out.push_str(v);
                    out.push_str(&segment[skip..]);
                }
                None => out.push_str(segment),
            }
        }
        if out.is_empty() {
            out.push('/');
        }
        out
    }

    /// `None` when there are no enabled parameters.
    fn query_text(&self) -> Option<String> {
        let mut enabled = self.query.iter().filter(|p| !p.disabled).peekable();
        enabled.peek()?;
        let mut out = String::new();
        for (i, p) in enabled.enumerate() {
            if i > 0 {
                out.push('&');
            }
            p.write(&mut out);
        }
        Some(out)
    }

    /// Prepares the URL for sending. `raw` skips encoding (`disableUrlEncoding`).
    pub fn to_wire(&self, raw: bool) -> WireUrl {
        let enc = |s: &str, set: Set| if raw { s.to_owned() } else { encode(s, set) };
        let scheme = self.protocol.as_deref().unwrap_or("http").to_lowercase();
        let host = self.host.as_deref().unwrap_or_default().to_lowercase();
        let host = match host.is_ascii() {
            true => host,
            false => idna::domain_to_ascii(&host).unwrap_or(host),
        };
        let mut user_info = self.user.as_deref().map(|u| enc(u, Set::UserInfo));
        if let Some(p) = &self.password {
            let info = user_info.get_or_insert_default();
            info.push(':');
            info.push_str(&enc(p, Set::UserInfo));
        }
        let mut authority = host.clone();
        if let Some(p) = &self.port {
            authority.push(':');
            authority.push_str(p);
        }
        let mut path_and_query = enc(&self.path_text(), Set::Path);
        if let Some(q) = self.query_text() {
            path_and_query.push('?');
            path_and_query.push_str(&enc(&q, Set::Query));
        }
        let (mut socket, mut place) = (None, authority.clone());
        if host == "unix" && self.port.as_deref() == Some("") {
            let path_end = path_and_query.find('?').unwrap_or(path_and_query.len());
            let end = path_and_query[..path_end].find(':').unwrap_or(path_end);
            let name = &path_and_query[..end];
            let decoded = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
            socket = Some(decoded.into_owned());
            place = format!("unix:{name}:");
            path_and_query = path_and_query[end..].trim_start_matches(':').to_owned();
            if !path_and_query.starts_with('/') {
                path_and_query.insert(0, '/');
            }
            // As curl does. Some servers refuse a path here.
            authority = "localhost".into();
        }
        let mut href = format!("{scheme}://");
        if let Some(u) = &user_info {
            href.push_str(u);
            href.push('@');
        }
        href.push_str(&place);
        href.push_str(&path_and_query);
        if let Some(h) = &self.hash {
            href.push('#');
            href.push_str(&enc(h, Set::Fragment));
        }
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        WireUrl {
            scheme,
            user_info,
            host,
            authority,
            port: self.port.clone().filter(|_| socket.is_none()),
            path_and_query,
            href,
            socket,
        }
    }
}

impl fmt::Display for Url {
    /// The URL as typed, with path variables filled in and disabled parameters left out.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(p) = &self.protocol {
            write!(f, "{}://", p.trim_end_matches("://"))?;
        }
        if self.user.is_some() || self.password.is_some() {
            f.write_str(self.user.as_deref().unwrap_or_default())?;
            if let Some(p) = &self.password {
                write!(f, ":{p}")?;
            }
            f.write_str("@")?;
        }
        f.write_str(self.host.as_deref().unwrap_or_default())?;
        if let Some(p) = &self.port {
            write!(f, ":{p}")?;
        }
        if self.path.is_some() {
            f.write_str(&self.path_text())?;
        }
        if let Some(q) = self.query_text() {
            write!(f, "?{q}")?;
        }
        if let Some(h) = &self.hash {
            write!(f, "#{h}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Set {
    Query,
    Fragment,
    Path,
    UserInfo,
}

/// Percent-encodes with Postman's sets. `%` is never escaped.
pub fn encode(s: &str, set: Set) -> String {
    let must = |b: u8| {
        b <= 0x20
            || b >= 0x7f
            || matches!(b, b'"' | b'<' | b'>')
            || match set {
                Set::Query => matches!(b, b'#' | b'\''),
                Set::Fragment => b == b'`',
                Set::Path => matches!(b, b'`' | b'#' | b'?' | b'{' | b'}'),
                Set::UserInfo => b"`#?{}/:;=@[\\]^|".contains(&b),
            }
    };
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if must(b) {
            out.push_str(percent_encoding::percent_encode_byte(b));
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Resolves a `Location` value against the URL that returned it.
pub fn resolve_relative(base: &str, relative: &str) -> String {
    let url = Url::parse(base).to_wire(false);
    let without_hash = url.href.split('#').next().unwrap_or_default();
    let path_start = without_hash.len() - url.path_and_query.len();
    let origin = &without_hash[..path_start];
    let path = url.path_and_query.split('?').next().unwrap_or_default();
    let absolute = relative
        .find("://")
        .or_else(|| relative.find(":\\\\"))
        .is_some_and(|i| {
            i > 0
                && relative.len() > i + 3
                && relative[..i]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
        });
    match relative {
        "" => without_hash.to_owned(),
        r if r.starts_with("//") || r.starts_with("\\\\") => format!("{}:{r}", url.scheme),
        r if r.starts_with(['/', '\\']) => format!("{origin}{r}"),
        r if r.starts_with('#') => format!("{without_hash}{r}"),
        r if r.starts_with('?') => format!("{origin}{path}{r}"),
        r if absolute => r.to_owned(),
        r => format!(
            "{origin}{}{r}",
            &path[..path.rfind('/').map_or(0, |i| i + 1)]
        ),
    }
}
