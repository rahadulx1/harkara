use crate::crypto::{b64, escape, hash, hmac, parse_query, pem, random_text, Hash};
use crate::{jwt::rsa_sign, AuthError, Signable};
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RSA_PKCS1_SHA512};
use harkara_model::{url::Param, Auth, KeyValue};

const NAMES: &[&str] = &[
    "oauth_consumer_key",
    "oauth_token",
    "oauth_signature_method",
    "oauth_timestamp",
    "oauth_nonce",
    "oauth_version",
    "oauth_signature",
    "oauth_callback",
    "oauth_verifier",
    "oauth_body_hash",
];

pub fn sign(auth: &Auth, r: &mut Signable, now: u64) -> Result<(), AuthError> {
    let or = |k: &str, default: String| {
        Some(auth.get(k))
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(default)
    };
    let method = or("signatureMethod", "HMAC-SHA1".into());
    let secret = if method.starts_with("RSA") {
        "privateKey"
    } else {
        "consumerSecret"
    };
    if auth.get("consumerKey").is_empty() || auth.get(secret).is_empty() {
        return Ok(());
    }
    r.remove_header("Authorization");
    r.url
        .query
        .retain(|p| !p.key.as_deref().is_some_and(|k| NAMES.contains(&k)));
    if let Some(form) = &mut r.form {
        form.retain(|p| !NAMES.contains(&p.key.as_str()));
    }

    let mut params = vec![
        ("oauth_consumer_key", auth.get("consumerKey")),
        ("oauth_token", auth.get("token")),
        ("oauth_signature_method", method.clone()),
        ("oauth_timestamp", or("timestamp", now.to_string())),
        ("oauth_nonce", or("nonce", random_text(11))),
        ("oauth_version", auth.get("version")),
    ];
    if let (true, None, Some(body)) = (auth.flag("includeBodyHash"), &r.form, r.body) {
        let kind = match method.rsplit('-').next() {
            Some("SHA1") => Some(Hash::Sha1),
            Some("SHA256") => Some(Hash::Sha256),
            Some("SHA512") => Some(Hash::Sha512),
            _ => None,
        };
        params.extend(kind.map(|k| ("oauth_body_hash", b64(hash(k, body)))));
    }
    for (name, key) in [
        ("oauth_callback", "callback"),
        ("oauth_verifier", "verifier"),
    ] {
        params.extend(Some((name, auth.get(key))).filter(|(_, v)| !v.is_empty()));
    }
    if !auth.flag("addEmptyParamsToSign") {
        params.retain(|(_, v)| !v.trim().is_empty());
    }
    let signature = signature(auth, &method, &base_string(r, &params))?;
    params.push(("oauth_signature", signature));

    if !r.raw_url {
        // Send the query exactly as it was signed.
        let query = r.url.to_wire(false).path_and_query;
        if let Some((_, q)) = query.split_once('?') {
            let encoded = |(k, v): (String, Option<String>)| Param {
                key: Some(escape(&k)),
                value: v.map(|v| escape(&v)),
                disabled: false,
            };
            r.url.query = parse_query(q).into_iter().map(encoded).collect();
        }
    }
    if auth.flag("addParamsToHeader") {
        let plain = auth.flag("disableHeaderEncoding");
        let enc = |s: &str| if plain { s.to_owned() } else { escape(s) };
        let realm = Some(auth.get("realm")).filter(|v| !v.trim().is_empty());
        let realm = realm.map(|v| format!("realm=\"{}\"", enc(&v)));
        let fields = params.iter().filter(|(_, v)| !v.is_empty());
        let fields = fields.map(|(k, v)| format!("{k}=\"{}\"", enc(v.trim())));
        let list: Vec<_> = realm.into_iter().chain(fields).collect();
        r.set_header("Authorization", format!("OAuth {}", list.join(",")));
        return Ok(());
    }
    match &mut r.form {
        Some(form) if matches!(r.method, "PUT" | "POST") => {
            form.extend(params.into_iter().map(|(k, v)| KeyValue::new(k, v)));
        }
        _ => {
            let raw = r.raw_url;
            let enc = |v: String| if raw { v } else { escape(&v) };
            r.url
                .query
                .extend(params.into_iter().map(|(k, v)| Param::new(k, enc(v))));
        }
    }
    Ok(())
}

fn base_string(r: &Signable, params: &[(&str, String)]) -> String {
    let url = r.url.to_wire(r.raw_url);
    let authority = match url.port.as_deref() {
        Some("80" | "443") => url.authority.rsplit_once(':').map_or("", |a| a.0),
        _ => &url.authority,
    };
    let (path, query) = url
        .path_and_query
        .split_once('?')
        .unwrap_or((&url.path_and_query, ""));
    let query = parse_query(query)
        .into_iter()
        .map(|(k, v)| (k, v.unwrap_or_default()));
    let own = params.iter().map(|(k, v)| (k.to_string(), v.clone()));
    let form = r
        .form
        .iter()
        .flatten()
        .map(|p| (p.key.clone(), p.value.clone()));
    let mut all: Vec<_> = query
        .chain(own)
        .chain(form)
        .map(|(k, v)| (escape(&k), escape(&v)))
        .collect();
    all.sort();
    let all: Vec<_> = all.into_iter().map(|(k, v)| format!("{k}={v}")).collect();
    let address = format!("{}://{authority}{path}", url.scheme);
    format!(
        "{}&{}&{}",
        escape(&r.method.to_uppercase()),
        escape(&address),
        escape(&all.join("&"))
    )
}

fn signature(auth: &Auth, method: &str, base: &str) -> Result<String, AuthError> {
    let secret = format!(
        "{}&{}",
        escape(&auth.get("consumerSecret")),
        escape(&auth.get("tokenSecret"))
    );
    let private = auth.get("privateKey");
    let (secret, private, base) = (secret.as_bytes(), private.as_bytes(), base.as_bytes());
    Ok(b64(match method {
        "PLAINTEXT" => return Ok(String::from_utf8_lossy(secret).into_owned()),
        "HMAC-SHA1" => hmac(Hash::Sha1, secret, base),
        "HMAC-SHA256" => hmac(Hash::Sha256, secret, base),
        "HMAC-SHA512" => hmac(Hash::Sha512, secret, base),
        "RSA-SHA1" => rsa_sha1(private, base)?,
        "RSA-SHA256" => rsa_sign(&RSA_PKCS1_SHA256, private, base)?,
        "RSA-SHA512" => rsa_sign(&RSA_PKCS1_SHA512, private, base)?,
        _ => {
            return Err(AuthError::Invalid(format!(
                "OAuth 1.0 signature method \"{method}\" is not supported"
            )))
        }
    }))
}

/// AWS-LC refuses to create SHA-1 signatures, but some OAuth 1.0 servers accept nothing else.
fn rsa_sha1(key: &[u8], message: &[u8]) -> Result<Vec<u8>, AuthError> {
    use rsa::{pkcs1::DecodeRsaPrivateKey, pkcs8::DecodePrivateKey, Pkcs1v15Sign, RsaPrivateKey};
    const SHA1_PREFIX: &[u8] = b"\x30\x21\x30\x09\x06\x05\x2b\x0e\x03\x02\x1a\x05\x00\x04\x14";
    let (label, der) = pem(&String::from_utf8_lossy(key))?;
    let key = match label.as_str() {
        "RSA PRIVATE KEY" => RsaPrivateKey::from_pkcs1_der(&der).ok(),
        _ => RsaPrivateKey::from_pkcs8_der(&der).ok(),
    };
    let key =
        key.ok_or_else(|| AuthError::Invalid("the private key is not a usable RSA key".into()))?;
    let digest = [SHA1_PREFIX, &hash(Hash::Sha1, message)].concat();
    key.sign_with_rng(
        &mut rsa::rand_core::OsRng,
        Pkcs1v15Sign::new_unprefixed(),
        &digest,
    )
    .map_err(|e| AuthError::Invalid(format!("could not sign with the RSA key: {e}")))
}
