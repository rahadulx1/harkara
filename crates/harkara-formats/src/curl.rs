//! cURL commands from bash, Windows cmd and Power.

use crate::code::authorize;
use harkara_model::{
    url::{encode, Set, Url},
    Auth, Body, BodyMode, FormPart, KeyValue, Request,
};
use std::iter::Peekable;
use std::str::Chars;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum CurlError {
    #[error("not a curl command")]
    NotCurl,
    #[error("a quote is not closed")]
    UnclosedQuote,
    #[error("option {0} needs a value")]
    MissingValue(String),
    #[error("the command has no URL")]
    NoUrl,
}

#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub request: Request,
    /// Options that were understood but have no effect on the request.
    pub ignored: Vec<String>,
}

/// Short options that take a value.
const SHORT_WITH_VALUE: &str = "XHdFuAbeomxTwcKErCYyzQPtDU";
const LONG_WITH_VALUE: &[&str] = &[
    "abstract-unix-socket",
    "alt-svc",
    "aws-sigv4",
    "cacert",
    "capath",
    "cert",
    "cert-type",
    "ciphers",
    "config",
    "connect-timeout",
    "connect-to",
    "continue-at",
    "cookie",
    "cookie-jar",
    "create-file-mode",
    "crlfile",
    "curves",
    "data",
    "data-ascii",
    "data-binary",
    "data-raw",
    "data-urlencode",
    "delegation",
    "dns-interface",
    "dns-ipv4-addr",
    "dns-ipv6-addr",
    "dns-servers",
    "doh-url",
    "dump-header",
    "ech",
    "egd-file",
    "engine",
    "etag-compare",
    "etag-save",
    "expect100-timeout",
    "form",
    "form-string",
    "ftp-account",
    "ftp-alternative-to-user",
    "ftp-method",
    "ftp-port",
    "ftp-ssl-ccc-mode",
    "happy-eyeballs-timeout-ms",
    "haproxy-clientip",
    "header",
    "hostpubmd5",
    "hostpubsha256",
    "hsts",
    "interface",
    "ip-tos",
    "ipfs-gateway",
    "json",
    "keepalive-cnt",
    "keepalive-time",
    "key",
    "key-type",
    "krb",
    "libcurl",
    "limit-rate",
    "local-port",
    "login-options",
    "mail-auth",
    "mail-from",
    "mail-rcpt",
    "max-filesize",
    "max-redirs",
    "max-time",
    "netrc-file",
    "noproxy",
    "oauth2-bearer",
    "output",
    "output-dir",
    "parallel-max",
    "pass",
    "pinnedpubkey",
    "postquote",
    "preproxy",
    "prequote",
    "proto",
    "proto-default",
    "proto-redir",
    "proxy",
    "proxy-cacert",
    "proxy-capath",
    "proxy-cert",
    "proxy-cert-type",
    "proxy-ciphers",
    "proxy-crlfile",
    "proxy-header",
    "proxy-key",
    "proxy-key-type",
    "proxy-pass",
    "proxy-pinnedpubkey",
    "proxy-service-name",
    "proxy-tls13-ciphers",
    "proxy-tlsauthtype",
    "proxy-tlspassword",
    "proxy-tlsuser",
    "proxy-user",
    "proxy1.0",
    "pubkey",
    "quote",
    "random-file",
    "range",
    "rate",
    "referer",
    "request",
    "request-target",
    "resolve",
    "retry",
    "retry-delay",
    "retry-max-time",
    "sasl-authzid",
    "service-name",
    "sigalgs",
    "socks4",
    "socks4a",
    "socks5",
    "socks5-gssapi-service",
    "socks5-hostname",
    "speed-limit",
    "speed-time",
    "ssl-sessions",
    "stderr",
    "telnet-option",
    "tftp-blksize",
    "time-cond",
    "tls-max",
    "tls13-ciphers",
    "tlsauthtype",
    "tlspassword",
    "tlsuser",
    "trace",
    "trace-ascii",
    "trace-config",
    "unix-socket",
    "upload-file",
    "upload-flags",
    "url",
    "url-query",
    "user",
    "user-agent",
    "variable",
    "vlan-priority",
    "write-out",
];

#[derive(Clone, Copy, PartialEq)]
enum Shell {
    Bash,
    Cmd,
    Power,
}

pub fn parse(command: &str) -> Result<Request, CurlError> {
    parse_with_notes(command).map(|p| p.request)
}

pub fn parse_with_notes(command: &str) -> Result<Parsed, CurlError> {
    let command = command.replace("\r\n", "\n");
    let shell = if command.contains("^\n") || command.contains("^\"") {
        Shell::Cmd
    } else if command.contains("`\n") {
        Shell::Power
    } else {
        Shell::Bash
    };
    let mut args = tokenize(&command, shell)?.into_iter();
    let program = args.next().unwrap_or_default().to_lowercase();
    if !matches!(
        program.rsplit(['/', '\\']).next(),
        Some("curl" | "curl.exe")
    ) {
        return Err(CurlError::NotCurl);
    }
    let mut b = Builder::default();
    let mut only_urls = false;
    while let Some(arg) = args.next() {
        if only_urls || !arg.starts_with('-') || arg == "-" {
            b.url.get_or_insert(arg);
        } else if arg == "--" {
            only_urls = true;
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) if LONG_WITH_VALUE.contains(&n) => (n, Some(v.to_owned())),
                _ => (long, None),
            };
            let value = match (LONG_WITH_VALUE.contains(&name), inline) {
                (true, Some(v)) => v,
                (true, None) => args
                    .next()
                    .ok_or_else(|| CurlError::MissingValue(arg.clone()))?,
                (false, _) => String::new(),
            };
            b.option(name, value);
        } else {
            let mut flags = arg[1..].chars();
            while let Some(flag) = flags.next() {
                let mut value = String::new();
                if SHORT_WITH_VALUE.contains(flag) {
                    value = std::mem::replace(&mut flags, "".chars()).collect();
                    if value.is_empty() {
                        value = args
                            .next()
                            .ok_or_else(|| CurlError::MissingValue(format!("-{flag}")))?;
                    }
                }
                b.option(long_name(flag), value);
            }
        }
    }
    b.finish()
}

fn long_name(flag: char) -> &'static str {
    match flag {
        'X' => "request",
        'H' => "header",
        'd' => "data",
        'F' => "form",
        'u' => "user",
        'A' => "user-agent",
        'b' => "cookie",
        'e' => "referer",
        'T' => "upload-file",
        'G' => "get",
        'I' => "head",
        'k' => "insecure",
        'x' => "proxy",
        'L' | 's' | 'S' | 'v' | 'i' | 'f' | 'g' | 'N' | 'o' | 'O' => "display",
        _ => "other",
    }
}

#[derive(Default)]
struct Builder {
    method: Option<String>,
    url: Option<String>,
    headers: Vec<KeyValue>,
    data: Vec<String>,
    file: Option<String>,
    form: Vec<FormPart>,
    auth: Option<Auth>,
    get: bool,
    head: bool,
    json: bool,
    ignored: Vec<String>,
}

impl Builder {
    fn option(&mut self, name: &str, value: String) {
        match name {
            "request" => self.method = Some(value),
            "url" => self.url = Some(value),
            "header" => {
                // `Name;` sends an empty header and `Name:` removes a default one.
                if let Some((k, v)) = value.split_once(':') {
                    self.headers.push(KeyValue::new(k.trim(), v.trim()));
                } else if let Some(k) = value.strip_suffix(';') {
                    self.headers.push(KeyValue::new(k.trim(), ""));
                }
            }
            "user-agent" => self.headers.push(KeyValue::new("User-Agent", value)),
            "referer" => self.headers.push(KeyValue::new("Referer", value)),
            "cookie" if value.contains('=') => self.headers.push(KeyValue::new("Cookie", value)),
            "user" => {
                let (user, password) = value.split_once(':').unwrap_or((&value, ""));
                self.auth = Some(Auth::new(
                    "basic",
                    &[("username", user), ("password", password)],
                ));
            }
            "oauth2-bearer" => self.auth = Some(Auth::new("bearer", &[("token", &value)])),
            "data-raw" => self.data.push(value),
            "data" | "data-ascii" | "data-binary" => match value.strip_prefix('@') {
                Some(path) => self.file = Some(path.to_owned()),
                None => self.data.push(value),
            },
            "json" => {
                self.json = true;
                match value.strip_prefix('@') {
                    Some(path) => self.file = Some(path.to_owned()),
                    None => self.data.push(value),
                }
            }
            "data-urlencode" => {
                let (key, text) = value.split_once('=').unwrap_or(("", &value));
                let text = encode_component(text);
                self.data.push(if key.is_empty() {
                    text
                } else {
                    format!("{key}={text}")
                });
            }
            "form" | "form-string" => self.form.push(form_part(&value, name == "form")),
            "upload-file" => {
                self.file = Some(value);
                self.method.get_or_insert("PUT".into());
            }
            "get" => self.get = true,
            "head" => self.head = true,
            "display" | "location" | "silent" | "show-error" | "verbose" | "include"
            | "compressed" | "output" | "fail" | "progress-bar" | "no-buffer" | "globoff" => {}
            other => self.ignored.push(other.to_owned()),
        }
    }

    fn finish(mut self) -> Result<Parsed, CurlError> {
        let mut url = self.url.take().ok_or(CurlError::NoUrl)?;
        let data = self.data.join("&");
        let has_data = !self.data.is_empty();
        let mut body = None;
        let mut content_type = None;
        if self.get {
            if has_data {
                url.push(if url.contains('?') { '&' } else { '?' });
                url.push_str(&data);
            }
        } else if !self.form.is_empty() {
            body = Some(Body {
                mode: BodyMode::FormData(self.form),
                language: None,
            });
        } else if let Some(src) = self.file {
            body = Some(Body {
                mode: BodyMode::File {
                    src: Some(src),
                    content: None,
                },
                language: None,
            });
        } else if has_data {
            body = Some(Body::raw(data));
            content_type = Some("application/x-www-form-urlencoded");
        }
        if self.json {
            content_type = Some("application/json");
        }
        let missing = |headers: &[KeyValue], name: &str| {
            !headers.iter().any(|h| h.key.eq_ignore_ascii_case(name))
        };
        if let Some(c) = content_type.filter(|_| missing(&self.headers, "content-type")) {
            self.headers.push(KeyValue::new("Content-Type", c));
        }
        if self.json && missing(&self.headers, "accept") {
            self.headers
                .push(KeyValue::new("Accept", "application/json"));
        }
        let default = match (self.head, body.is_some()) {
            (true, _) => "HEAD",
            (_, true) => "POST",
            _ => "GET",
        };
        let method = self.method.unwrap_or_else(|| default.into());
        let request = Request {
            method,
            url: Url::parse(&url),
            headers: self.headers,
            body,
            auth: self.auth,
        };
        Ok(Parsed {
            request,
            ignored: self.ignored,
        })
    }
}

pub fn encode_component(s: &str) -> String {
    // `+` would be read as a space by form decoders.
    let escape = |c: char| match c {
        '&' | '=' | '+' | '?' | '/' | ':' | ';' | ',' | '@' | '$' => format!("%{:02X}", c as u32),
        c => encode(c.encode_utf8(&mut [0; 4]), Set::Query),
    };
    s.replace('%', "%25").chars().map(escape).collect()
}

fn form_part(spec: &str, special: bool) -> FormPart {
    let (key, value) = spec.split_once('=').unwrap_or((spec, ""));
    let mut part = FormPart {
        key: key.into(),
        ..Default::default()
    };
    if !special {
        part.value = value.into();
        return part;
    }
    let mut value = value;
    for (marker, slot) in [
        (";filename=", &mut part.file_name),
        (";type=", &mut part.content_type),
    ] {
        if let Some((before, after)) = value.split_once(marker) {
            let (found, tail) = after.split_once(';').unwrap_or((after, ""));
            *slot = Some(found.trim_matches('"').into());
            if tail.is_empty() {
                value = before;
            }
        }
    }
    match value.strip_prefix('@') {
        Some(path) => {
            part.is_file = true;
            part.src = vec![path.trim_matches('"').into()];
        }
        None => part.value = value.into(),
    }
    part
}

fn tokenize(command: &str, shell: Shell) -> Result<Vec<String>, CurlError> {
    let text = match shell {
        Shell::Bash => command.to_owned(),
        Shell::Power => command.replace("`\n", " "),
        Shell::Cmd => strip_carets(command),
    };
    let mut chars = text.chars().peekable();
    let (mut args, mut word, mut open) = (vec![], String::new(), false);
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if open {
                    args.push(std::mem::take(&mut word));
                    open = false;
                }
                continue;
            }
            '\'' if shell != Shell::Cmd => single_quoted(&mut chars, shell, &mut word)?,
            '"' => double_quoted(&mut chars, shell, &mut word)?,
            '$' if shell == Shell::Bash && chars.peek() == Some(&'\'') => {
                chars.next();
                ansi_quoted(&mut chars, &mut word)?;
            }
            '\\' if shell == Shell::Bash => match chars.next() {
                Some('\n') => continue,
                Some(c) => word.push(c),
                None => {}
            },
            c => word.push(c),
        }
        open = true;
    }
    if open {
        args.push(word);
    }
    Ok(args)
}

/// Removes cmd's `^` escapes and line continuations.
fn strip_carets(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '^' => match chars.next() {
                Some('\n') | None => out.push(' '),
                Some(c) => out.push(c),
            },
            c => out.push(c),
        }
    }
    out
}

fn single_quoted(
    chars: &mut Peekable<Chars>,
    shell: Shell,
    out: &mut String,
) -> Result<(), CurlError> {
    loop {
        match chars.next().ok_or(CurlError::UnclosedQuote)? {
            '\'' if shell == Shell::Power && chars.peek() == Some(&'\'') => {
                chars.next();
                out.push('\'');
            }
            '\'' => return Ok(()),
            c => out.push(c),
        }
    }
}

fn double_quoted(
    chars: &mut Peekable<Chars>,
    shell: Shell,
    out: &mut String,
) -> Result<(), CurlError> {
    let escape = if shell == Shell::Power { '`' } else { '\\' };
    loop {
        match chars.next().ok_or(CurlError::UnclosedQuote)? {
            '"' if shell != Shell::Bash && chars.peek() == Some(&'"') => {
                chars.next();
                out.push('"');
            }
            '"' => return Ok(()),
            c if c == escape => match chars.next().ok_or(CurlError::UnclosedQuote)? {
                '\n' if shell == Shell::Bash => {}
                c @ ('"' | '\\' | '$' | '`') => out.push(c),
                c => out.extend([escape, c]),
            },
            c => out.push(c),
        }
    }
}

/// Bash's `$'...'` form.
fn ansi_quoted(chars: &mut Peekable<Chars>, out: &mut String) -> Result<(), CurlError> {
    let hex = |chars: &mut Peekable<Chars>, max: usize| {
        let mut n = 0;
        for _ in 0..max {
            let Some(d) = chars.peek().and_then(|c| c.to_digit(16)) else {
                break;
            };
            n = n * 16 + d;
            chars.next();
        }
        n
    };
    loop {
        let c = match chars.next().ok_or(CurlError::UnclosedQuote)? {
            '\'' => return Ok(()),
            '\\' => match chars.next().ok_or(CurlError::UnclosedQuote)? {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                'a' => '\u{7}',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'v' => '\u{b}',
                'x' => char::from_u32(hex(chars, 2)).unwrap_or('\u{fffd}'),
                'U' => char::from_u32(hex(chars, 8)).unwrap_or('\u{fffd}'),
                'u' => {
                    let mut unit = hex(chars, 4);
                    // Chrome writes characters outside the BMP as a surrogate pair.
                    if (0xd800..0xdc00).contains(&unit) && chars.peek() == Some(&'\\') {
                        chars.next();
                        chars.next();
                        let low = hex(chars, 4);
                        unit = 0x10000 + ((unit - 0xd800) << 10) + low.saturating_sub(0xdc00);
                    }
                    char::from_u32(unit).unwrap_or('\u{fffd}')
                }
                c => c,
            },
            c => c,
        };
        out.push(c);
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Writes a bash command that sends the same request.
pub fn to_curl(r: &Request) -> String {
    // cURL has its own options for these two.
    let native = |a: &&Auth| matches!(a.kind.as_str(), "basic" | "bearer");
    let (mut r, mut extra, mut note) = (r.clone(), vec![], None);
    if let Some(auth) = r.auth.clone().as_ref().filter(|a| !native(a)) {
        note = authorize(auth, &mut r.url, &mut extra);
    }
    let r = &r;
    let mut out = format!(
        "curl --request {} {}",
        quote(&r.method),
        quote(&r.url.to_wire(false).href)
    );
    if r.url.protocol.is_none() {
        out = format!(
            "curl --request {} {}",
            quote(&r.method),
            quote(&r.url.to_string())
        );
    }
    let mut add = |option: &str, value: String| {
        out.push_str(" \\\n  ");
        out.push_str(option);
        out.push(' ');
        out.push_str(&quote(&value));
    };
    for h in r.headers.iter().filter(|h| !h.disabled) {
        let empty = h.value.is_empty();
        add(
            "--header",
            if empty {
                format!("{};", h.key)
            } else {
                format!("{}: {}", h.key, h.value)
            },
        );
    }
    if let Some(a) = &r.auth {
        match a.kind.as_str() {
            "basic" => add(
                "--user",
                format!("{}:{}", a.get("username"), a.get("password")),
            ),
            "bearer" => add("--oauth2-bearer", a.get("token")),
            _ => {}
        }
    }
    for (name, value) in extra {
        add("--header", format!("{name}: {value}"));
    }
    let end = note.map(|n| format!("\n# {n}")).unwrap_or_default();
    let Some(body) = &r.body else {
        return out + &end;
    };
    let mut content_type = |kind: &str| {
        if r.header("content-type").is_none() {
            add("--header", format!("Content-Type: {kind}"));
        }
    };
    match &body.mode {
        BodyMode::Raw(text) => {
            content_type(match body.language.as_deref() {
                Some("json") => "application/json",
                Some("xml") => "application/xml",
                Some("html") => "text/html",
                Some("javascript") => "application/javascript",
                _ => "text/plain",
            });
            add("--data-raw", text.clone());
        }
        BodyMode::UrlEncoded(pairs) => {
            for p in pairs.iter().filter(|p| !p.disabled) {
                add(
                    "--data-raw",
                    format!(
                        "{}={}",
                        encode_component(&p.key),
                        encode_component(&p.value)
                    ),
                );
            }
        }
        BodyMode::FormData(parts) => {
            for p in parts.iter().filter(|p| !p.disabled) {
                let mut suffix = String::new();
                if let Some(t) = &p.content_type {
                    suffix.push_str(&format!(";type={t}"));
                }
                if let Some(n) = &p.file_name {
                    suffix.push_str(&format!(";filename=\"{n}\""));
                }
                if p.is_file {
                    for src in &p.src {
                        add("--form", format!("{}=@\"{src}\"{suffix}", p.key));
                    }
                } else if suffix.is_empty() {
                    add("--form-string", format!("{}={}", p.key, p.value));
                } else {
                    add("--form", format!("{}={}{suffix}", p.key, p.value));
                }
            }
        }
        BodyMode::File { src: Some(src), .. } => add("--data-binary", format!("@{src}")),
        BodyMode::GraphQl(fields) => {
            content_type("application/json");
            add("--data-raw", harkara_model::graphql_body(fields));
        }
        BodyMode::File { .. } | BodyMode::Other(_) => {}
    }
    out + &end
}
