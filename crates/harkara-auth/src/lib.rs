//! Request signing. One function per auth type, with the parameter names Postman stores.

mod aws;
mod crypto;
mod digest;
mod jwt;
mod mac;
pub mod ntlm;
mod oauth1;

use harkara_model::{
    url::{Param, Url},
    Auth, KeyValue,
};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum AuthError {
    #[error("auth type \"{0}\" is not supported")]
    Unsupported(String),
    #[error("{0}")]
    Invalid(String),
}

/// The parts of a request that a signature may read or change.
#[derive(Debug, Clone, PartialEq)]
pub struct Signable<'a> {
    pub method: &'a str,
    pub url: Url,
    pub headers: Vec<KeyValue>,
    /// `None` when the body is a stream whose bytes are not known.
    pub body: Option<&'a [u8]>,
    /// Fields of a URL-encoded body. OAuth 1.0 may add to them.
    pub form: Option<Vec<KeyValue>>,
    /// Send the URL without encoding it.
    pub raw_url: bool,
}

impl Signable<'_> {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let found = self
            .headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case(name));
        found.map(|h| h.value.as_str())
    }

    pub(crate) fn remove_header(&mut self, name: &str) {
        self.headers.retain(|h| !h.key.eq_ignore_ascii_case(name));
    }

    pub(crate) fn set_header(&mut self, name: &str, value: impl Into<String>) {
        self.remove_header(name);
        self.headers.push(KeyValue::new(name, value));
    }

    pub(crate) fn set_query(&mut self, name: &str, value: impl Into<String>) {
        self.url.query.retain(|p| p.key.as_deref() != Some(name));
        self.url.query.push(Param::new(name, value));
    }
}

/// Signs a request in place. Missing credentials leave it unchanged, as in Postman.
pub fn sign(auth: &Auth, r: &mut Signable) -> Result<(), AuthError> {
    sign_at(auth, r, now().as_secs())
}

fn now() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// Signs with `now` as the time, in seconds since 1970.
pub fn sign_at(auth: &Auth, r: &mut Signable, now: u64) -> Result<(), AuthError> {
    match auth.kind.as_str() {
        "noauth" => {}
        "basic" => {
            let pair = format!("{}:{}", auth.get("username"), auth.get("password"));
            r.set_header("Authorization", format!("Basic {}", crypto::b64(pair)));
        }
        "bearer" => {
            let token = auth.get("token");
            if !token.is_empty() {
                r.set_header("Authorization", format!("Bearer {token}"));
            }
        }
        "apikey" => {
            let (key, value) = (auth.get("key"), auth.get("value"));
            if key.is_empty() && value.is_empty() {
            } else if auth.get("in") == "query" {
                r.set_query(&key, value);
            } else {
                r.set_header(&key, value);
            }
        }
        "oauth2" => {
            let token = auth.get("accessToken");
            if token.is_empty() || auth.get("tokenType").eq_ignore_ascii_case("mac") {
                return Ok(());
            }
            r.remove_header("Authorization");
            r.url
                .query
                .retain(|p| p.key.as_deref() != Some("access_token"));
            if auth.get("addTokenTo") == "queryParams" {
                r.set_query("access_token", token);
            } else {
                let prefix = auth
                    .params
                    .get("headerPrefix")
                    .and_then(|p| p.as_str())
                    .unwrap_or("Bearer")
                    .trim();
                let gap = if prefix.is_empty() { "" } else { " " };
                r.set_header("Authorization", format!("{prefix}{gap}{token}"));
            }
        }
        "digest" => digest::sign(auth, r)?,
        "oauth1" => oauth1::sign(auth, r, now)?,
        "hawk" => mac::hawk(auth, r, now)?,
        "edgegrid" => mac::edgegrid(auth, r, now)?,
        "awsv4" | "aws4" => aws::sign(auth, r, now)?,
        "jwt" => jwt::sign(auth, r)?,
        "asap" => jwt::asap(auth, r, now)?,
        "ntlm" => {
            r.remove_header("Authorization");
            let message = auth.get(NTLM_MESSAGE);
            if !message.is_empty() {
                r.set_header("Authorization", message);
            }
        }
        other => return Err(AuthError::Unsupported(other.into())),
    }
    Ok(())
}

/// Where the next NTLM message waits between requests. Never saved.
const NTLM_MESSAGE: &str = "_message";

/// Reads a response to a Digest or NTLM request. `true` means: sign and send again.
pub fn respond(
    auth: &mut Auth,
    status: u16,
    headers: &[(String, String)],
) -> Result<bool, AuthError> {
    if !matches!(status, 401 | 403) || auth.flag("disableRetryRequest") {
        return Ok(false);
    }
    let offers = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("www-authenticate"));
    let offer = |scheme: &str| {
        let starts = |v: &str| {
            v.get(..scheme.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
        };
        offers.clone().map(|(_, v)| v.trim()).find(|v| starts(v))
    };
    match auth.kind.as_str() {
        "digest" => Ok(offer("digest ").is_some_and(|c| digest::respond(auth, c))),
        "ntlm" => {
            let user = ntlm::User::new(
                auth.get("domain"),
                auth.get("workstation"),
                auth.get("username"),
                auth.get("password"),
            );
            let message = match auth.get(NTLM_MESSAGE).as_str() {
                "" if offer("ntlm").is_some() || offer("negotiate").is_some() => {
                    ntlm::negotiate(&user.domain, &user.workstation)
                }
                first if first == ntlm::negotiate(&user.domain, &user.workstation) => {
                    let challenge = offer("ntlm ").ok_or_else(|| {
                        AuthError::Invalid("the server did not send an NTLM challenge".into())
                    })?;
                    ntlm::authenticate(challenge, &user, rand::random(), now().as_millis() as u64)?
                }
                _ => return Ok(false),
            };
            auth.params.insert(NTLM_MESSAGE.into(), json!(message));
            Ok(true)
        }
        _ => Ok(false),
    }
}
