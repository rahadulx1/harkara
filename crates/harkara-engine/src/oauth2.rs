//! Getting and refreshing OAuth 2.0 tokens.

use crate::{build, Session, Settings};
use base64::{
    prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD},
    Engine,
};
use harkara_http::Client;
use harkara_model::{Auth, Request};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Seconds since 1970.
    pub expires_at: Option<u64>,
}

impl Token {
    fn from_fields(v: &Value) -> Option<Self> {
        let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        // Some servers send the lifetime as text.
        let life = v["expires_in"]
            .as_u64()
            .or_else(|| v["expires_in"].as_str()?.parse().ok());
        Some(Self {
            access_token: text("access_token")?,
            refresh_token: text("refresh_token"),
            expires_at: life.map(|s| now().saturating_add(s)),
        })
    }

    pub fn is_expired(&self) -> bool {
        // A little early, so a token does not run out on its way to the server.
        self.expires_at.is_some_and(|at| at <= now() + 10)
    }
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

/// Tokens by their owner and the settings that produced them. They are kept out of collections.
#[derive(Default)]
pub struct Tokens(Mutex<HashMap<String, Token>>);

impl Tokens {
    fn key(owner: &str, auth: &Auth) -> String {
        let fields = [
            "grant_type",
            "authUrl",
            "accessTokenUrl",
            "refreshTokenUrl",
            "clientId",
            "scope",
            "username",
        ];
        json!([owner, fields.map(|f| auth.get(f))]).to_string()
    }

    fn all(&self) -> std::sync::MutexGuard<'_, HashMap<String, Token>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `auth` must have its variables resolved, here and in the other methods.
    pub fn get(&self, owner: &str, auth: &Auth) -> Option<Token> {
        self.all().get(&Self::key(owner, auth)).cloned()
    }

    pub fn set(&self, owner: &str, auth: &Auth, token: Token) {
        self.all().insert(Self::key(owner, auth), token);
    }

    pub fn remove(&self, owner: &str, auth: &Auth) {
        self.all().remove(&Self::key(owner, auth));
    }

    pub fn to_json(&self) -> Value {
        let all = self.all();
        let entry = |(k, t): (&String, &Token)| {
            (
                k.clone(),
                json!({"access": t.access_token, "refresh": t.refresh_token, "expires": t.expires_at}),
            )
        };
        Value::Object(all.iter().map(entry).collect())
    }

    pub fn from_json(v: &Value) -> Self {
        let entry = |(k, t): (&String, &Value)| {
            let token = Token {
                access_token: t["access"].as_str()?.to_owned(),
                refresh_token: t["refresh"].as_str().map(str::to_owned),
                expires_at: t["expires"].as_u64(),
            };
            Some((k.clone(), token))
        };
        let all = v.as_object().into_iter().flatten().filter_map(entry);
        Self(Mutex::new(all.collect()))
    }
}

/// Fills in the stored token when the request has none, refreshing it first if it ran out.
pub(crate) async fn apply(session: &Session, auth: &mut Auth) -> Result<(), String> {
    let (tokens, owner) = (&session.tokens, &session.token_owner);
    if auth.kind != "oauth2" || !auth.get("accessToken").is_empty() {
        return Ok(());
    }
    let Some(mut token) = tokens.get(owner, auth) else {
        return Ok(());
    };
    if let (true, Some(old)) = (token.is_expired(), token.refresh_token.clone()) {
        token = refresh(&session.client, &session.settings, auth, &old)
            .await
            .map_err(|e| format!("could not refresh the access token: {e}"))?;
        token.refresh_token.get_or_insert(old);
        tokens.set(owner, auth, token.clone());
    }
    auth.params
        .insert("accessToken".into(), json!(token.access_token));
    Ok(())
}

/// The PKCE challenge of a verifier, with SHA-256.
pub fn challenge(verifier: &str) -> String {
    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, verifier.as_bytes());
    BASE64_URL_SAFE_NO_PAD.encode(hash)
}

fn random() -> Result<String, String> {
    let mut bytes = [0; 32];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| "no random numbers available")?;
    Ok(BASE64_URL_SAFE_NO_PAD.encode(bytes))
}

type Fields = Vec<(&'static str, String)>;

/// Gets a new token. `open` must show a URL in the user's browser. Dropping the future stops waiting.
pub async fn get_token(
    client: &Client,
    s: &Settings,
    auth: &Auth,
    open: &(dyn Fn(&str) + Send + Sync),
) -> Result<Token, String> {
    let grant = auth.get("grant_type");
    let mut fields: Fields = vec![];
    match grant.as_str() {
        "client_credentials" => fields.push(("grant_type", grant)),
        "password_credentials" => {
            fields.push(("grant_type", "password".into()));
            fields.push(("username", auth.get("username")));
            fields.push(("password", auth.get("password")));
        }
        // Postman's default.
        "" | "authorization_code" | "authorization_code_with_pkce" => {
            let pkce = grant == "authorization_code_with_pkce";
            let mut login: Fields = vec![("response_type", "code".into())];
            let mut verifier = auth.get("code_verifier");
            if pkce {
                if verifier.is_empty() {
                    verifier = random()?;
                }
                let plain = auth.get("challengeAlgorithm") == "plain";
                let sent = if plain {
                    verifier.clone()
                } else {
                    challenge(&verifier)
                };
                login.push(("code_challenge", sent));
                login.push((
                    "code_challenge_method",
                    if plain { "plain" } else { "S256" }.into(),
                ));
            }
            let (redirect, answer) = ask_browser(auth, login, open).await?;
            let code = answer["code"]
                .as_str()
                .ok_or("the login page returned no code")?;
            fields.push(("grant_type", "authorization_code".into()));
            fields.push(("code", code.into()));
            fields.push(("redirect_uri", redirect));
            if pkce {
                fields.push(("code_verifier", verifier));
            }
            return request_token(client, s, auth, &auth.get("accessTokenUrl"), fields).await;
        }
        "implicit" => {
            let login = vec![("response_type", "token".into())];
            let (_, answer) = ask_browser(auth, login, open).await?;
            return Token::from_fields(&answer).ok_or("the login page returned no token".into());
        }
        other => return Err(format!("the grant type \"{other}\" is not supported")),
    }
    let scope = auth.get("scope");
    if !scope.is_empty() {
        fields.push(("scope", scope));
    }
    request_token(client, s, auth, &auth.get("accessTokenUrl"), fields).await
}

pub async fn refresh(
    client: &Client,
    s: &Settings,
    auth: &Auth,
    refresh_token: &str,
) -> Result<Token, String> {
    let url = Some(auth.get("refreshTokenUrl")).filter(|u| !u.is_empty());
    let url = url.unwrap_or_else(|| auth.get("accessTokenUrl"));
    let fields = vec![
        ("grant_type", "refresh_token".into()),
        ("refresh_token", refresh_token.to_owned()),
    ];
    request_token(client, s, auth, &url, fields).await
}

async fn request_token(
    client: &Client,
    s: &Settings,
    auth: &Auth,
    url: &str,
    mut fields: Fields,
) -> Result<Token, String> {
    if url.is_empty() {
        return Err("the access token URL is empty".into());
    }
    let (id, secret) = (auth.get("clientId"), auth.get("clientSecret"));
    let mut headers = vec![
        json!({"key": "Accept", "value": "application/json, application/x-www-form-urlencoded"}),
    ];
    // A public client has no secret, so it can only name itself in the body.
    if auth.get("client_authentication") == "body" || secret.is_empty() {
        fields.push(("client_id", id));
        if !secret.is_empty() {
            fields.push(("client_secret", secret));
        }
    } else {
        let pair = BASE64_STANDARD.encode(format!("{id}:{secret}"));
        headers.push(json!({"key": "Authorization", "value": format!("Basic {pair}")}));
    }
    headers.push(json!({"key": "Content-Type", "value": "application/x-www-form-urlencoded"}));
    let body = encode(&fields);
    let request = json!({"method": "POST", "url": url, "header": headers, "body": {"mode": "raw", "raw": body}});
    let (request, http) =
        build(Request::from_value(&request), None, &Value::Null, s).map_err(|e| e.to_string())?;
    let response = client
        .send(request, &http, None)
        .await
        .map_err(|e| e.to_string())?;
    let status = response.last().status;
    let answer = serde_json::from_slice(&response.body).unwrap_or_else(|_| decode(&response.body));
    let described = explain(&answer);
    Token::from_fields(&answer)
        .filter(|_| (200..300).contains(&status))
        .ok_or_else(|| {
            described.unwrap_or_else(|| format!("the server answered {status} without a token"))
        })
}

fn explain(answer: &Value) -> Option<String> {
    let error = answer["error"].as_str()?;
    Some(match answer["error_description"].as_str() {
        Some(d) => format!("{error}: {d}"),
        None => error.to_owned(),
    })
}

fn encode(fields: &[(&'static str, String)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
}

fn decode(text: &[u8]) -> Value {
    let pairs = form_urlencoded::parse(text).into_owned();
    Value::Object(pairs.map(|(k, v)| (k, json!(v))).collect())
}

/// Sends the user to the login page and waits for the redirect to this computer.
async fn ask_browser(
    auth: &Auth,
    mut login: Fields,
    open: &(dyn Fn(&str) + Send + Sync),
) -> Result<(String, Value), String> {
    let page = auth.get("authUrl");
    // A collection is untrusted, and other schemes could start programs.
    let web = |u: &str| {
        let u = u.to_ascii_lowercase();
        u.starts_with("https://") || u.starts_with("http://")
    };
    if !web(&page) {
        return Err("the auth URL must start with http:// or https://".into());
    }
    let mut redirect = auth.get("redirect_uri");
    let (port, path) = if redirect.is_empty() {
        (0, "/callback".to_owned())
    } else {
        local(&redirect).ok_or_else(|| {
            format!("Harkara cannot receive {redirect}. Register a callback such as http://localhost:7777/callback with the service and enter it here, or leave the field empty")
        })?
    };
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("could not listen for the callback on port {port}: {e}"))?;
    if redirect.is_empty() {
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        redirect = format!("http://127.0.0.1:{port}{path}");
    }
    let mut state = auth.get("state");
    if state.is_empty() {
        state = random()?;
    }
    login.push(("client_id", auth.get("clientId")));
    login.push(("redirect_uri", redirect.clone()));
    login.push(("scope", auth.get("scope")));
    login.push(("state", state.clone()));
    login.retain(|(_, v)| !v.is_empty());
    let gap = if page.contains('?') { '&' } else { '?' };
    open(&format!("{page}{gap}{}", encode(&login)));
    loop {
        let (stream, _) = listener.accept().await.map_err(|e| e.to_string())?;
        // Browsers open spare connections that never send anything.
        let answer = tokio::time::timeout(Duration::from_secs(5), callback(stream, &path, &state));
        if let Ok(Some(answer)) = answer.await {
            return match explain(&answer) {
                Some(e) => Err(e),
                None => Ok((redirect, answer)),
            };
        }
    }
}

/// Port and path of a callback address on this computer.
fn local(url: &str) -> Option<(u16, String)> {
    let rest = url.strip_prefix("http://")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (name, port) = host.split_once(':').unwrap_or((host, "80"));
    let path = path.split(['?', '#']).next().unwrap_or_default();
    ["localhost", "127.0.0.1"]
        .contains(&name)
        .then_some((port.parse().ok()?, format!("/{path}")))
}

const PAGE: &str = "<!doctype html><meta charset=utf-8><title>Harkara</title><body style='font:16px system-ui;padding:3em'><p id=m>";
const DONE: &str = "You can close this page and return to Harkara.";
/// Passes on what follows # in the address, which browsers do not send.
const RELAY: &str = "<script>let m=document.getElementById('m');if(location.hash){fetch(location.pathname,{method:'POST',body:location.hash.slice(1)}).then(r=>m.textContent=r.ok?'You can close this page and return to Harkara.':'The login could not be completed.');history.replaceState(null,'',location.pathname)}else m.textContent='The login page returned nothing.'</script>";

/// Answers one browser request. Returns the fields when it is the redirect that was expected.
async fn callback(stream: TcpStream, path: &str, state: &str) -> Option<Value> {
    let mut stream = BufReader::new(stream);
    let mut length = 0;
    let mut first = String::new();
    // Limits what a stray program can make this read.
    let mut head = (&mut stream).take(64 * 1024);
    head.read_line(&mut first).await.ok()?;
    loop {
        let mut line = String::new();
        if head.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        if line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                length = v.trim().parse::<usize>().ok()?.min(64 * 1024);
            }
        }
    }
    let mut parts = first.split(' ');
    let (method, target) = (parts.next()?, parts.next()?);
    let (at, query) = target.split_once('?').unwrap_or((target, ""));
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await.ok()?;
    let fields = decode(if method == "POST" {
        &body
    } else {
        query.as_bytes()
    });
    let empty = fields.as_object().is_none_or(|f| f.is_empty());
    let expected = at == path && fields["state"] == state;
    let (status, text) = match (at == path, expected, empty) {
        (false, ..) => ("404 Not Found", String::new()),
        (_, true, _) => ("200 OK", format!("{PAGE}{DONE}")),
        (_, _, true) if method == "GET" => ("200 OK", format!("{PAGE}</p>{RELAY}")),
        _ => (
            "400 Bad Request",
            format!("{PAGE}This is not the login that Harkara is waiting for."),
        ),
    };
    let answer = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(answer.as_bytes()).await.ok()?;
    let _ = stream.shutdown().await;
    expected.then_some(fields)
}
