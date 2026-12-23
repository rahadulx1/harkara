//! Request signing. One function per auth type, with the parameter names Postman stores.

use base64::{prelude::BASE64_STANDARD, Engine};
use harkara_model::{
    url::{Param, Url},
    Auth, KeyValue,
};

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
}

impl Signable<'_> {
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
    match auth.kind.as_str() {
        "noauth" => {}
        "basic" => {
            let pair = format!("{}:{}", auth.get("username"), auth.get("password"));
            r.set_header(
                "Authorization",
                format!("Basic {}", BASE64_STANDARD.encode(pair)),
            );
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
        other => return Err(AuthError::Unsupported(other.into())),
    }
    Ok(())
}
