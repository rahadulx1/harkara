use crate::crypto::{hash, hex, random_text, Hash};
use crate::{AuthError, Signable};
use harkara_model::Auth;
use serde_json::json;

pub fn sign(auth: &Auth, r: &mut Signable) -> Result<(), AuthError> {
    let get = |k: &str| auth.get(k);
    let (user, realm, nonce) = (get("username"), get("realm"), get("nonce"));
    if user.is_empty() || realm.is_empty() || nonce.is_empty() {
        return Ok(());
    }
    let algorithm = Some(get("algorithm"))
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| "MD5".into());
    let kind = match algorithm.trim_end_matches("-sess") {
        "MD5" => Hash::Md5,
        "SHA-256" => Hash::Sha256,
        "SHA-512-256" => Hash::Sha512_256,
        _ => {
            return Err(AuthError::Invalid(format!(
                "Digest algorithm \"{algorithm}\" is not supported"
            )))
        }
    };
    let h = |s: String| hex(&hash(kind, s.as_bytes()));
    let (client_nonce, count, qop) = (get("clientNonce"), get("nonceCount"), get("qop"));
    let uri = r.url.to_wire(r.raw_url).path_and_query;

    let mut a1 = format!("{user}:{realm}:{}", get("password"));
    let session = algorithm.ends_with("-sess");
    if session {
        a1 = format!("{}:{nonce}:{client_nonce}", h(a1));
    }
    let mut a2 = format!("{}:{uri}", r.method);
    if qop == "auth-int" {
        let body = r
            .body
            .ok_or_else(|| AuthError::Invalid("auth-int cannot sign this body type".into()))?;
        a2 = format!("{a2}:{}", hex(&hash(kind, body)));
    }
    let with_qop = matches!(qop.as_str(), "auth" | "auth-int");
    let middle = if with_qop {
        format!(":{count}:{client_nonce}:{qop}")
    } else {
        String::new()
    };
    let response = h(format!("{}:{nonce}{middle}:{}", h(a1), h(a2)));

    let mut out = format!(
        r#"Digest username="{user}", realm="{realm}", nonce="{nonce}", uri="{uri}", algorithm="{algorithm}""#
    );
    if with_qop {
        out.push_str(&format!(", qop={qop}"));
    }
    if with_qop || algorithm == "MD5-sess" {
        if !count.is_empty() {
            out.push_str(&format!(", nc={count}"));
        }
        out.push_str(&format!(r#", cnonce="{client_nonce}""#));
    }
    out.push_str(&format!(r#", response="{response}""#));
    if !get("opaque").is_empty() {
        out.push_str(&format!(r#", opaque="{}""#, get("opaque")));
    }
    r.set_header("Authorization", out);
    Ok(())
}

/// Takes the parameters of a challenge. Returns whether to send the request again.
pub fn respond(auth: &mut Auth, challenge: &str) -> bool {
    // Values the user typed in are kept, and a second challenge means the credentials are wrong.
    if !auth.get("nonce").is_empty() {
        return false;
    }
    let (nonce, realm) = (field(challenge, "nonce"), field(challenge, "realm"));
    let (Some(nonce), Some(realm)) = (nonce, realm) else {
        return false;
    };
    let mut set = |k: &str, v: String| {
        auth.params.insert(k.into(), json!(v));
    };
    set("nonce", nonce);
    set("realm", realm);
    if let Some(opaque) = field(challenge, "opaque") {
        set("opaque", opaque);
    }
    if let Some(algorithm) = field(challenge, "algorithm") {
        set("algorithm", algorithm);
    }
    if let Some(offered) = field(challenge, "qop") {
        let has = |q: &str| offered.split(',').any(|o| o.trim() == q);
        set(
            "qop",
            if has("auth") || !has("auth-int") {
                "auth"
            } else {
                "auth-int"
            }
            .into(),
        );
    }
    set("clientNonce", random_text(8));
    set("nonceCount", "00000001".into());
    true
}

/// A quoted or bare parameter of a `WWW-Authenticate` header.
fn field(header: &str, name: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(name).map(|i| i + from) {
        from = at + name.len();
        let starts = lower[..at]
            .chars()
            .next_back()
            .is_none_or(|c| c == ' ' || c == ',');
        if let (true, Some(value)) = (starts, header[from..].trim_start().strip_prefix('=')) {
            let value = value.trim_start();
            return Some(match value.strip_prefix('"') {
                Some(v) => v.split('"').next().unwrap_or_default().to_owned(),
                None => value
                    .split([',', ' '])
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
            });
        }
    }
    None
}
