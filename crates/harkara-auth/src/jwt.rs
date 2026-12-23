//! JWT Bearer and Atlassian ASAP.

use crate::crypto::{b64_lenient, b64url, hmac, pem, unescape, Hash};
use crate::{AuthError, Signable};
use aws_lc_rs::{rand::SystemRandom, signature as sig};
use harkara_model::{Auth, Fields};
use serde_json::{json, Value};

fn invalid(message: &str) -> AuthError {
    AuthError::Invalid(message.into())
}

pub fn sign(auth: &Auth, r: &mut Signable) -> Result<(), AuthError> {
    let algorithm = auth.get("algorithm");
    let key = match algorithm.as_str() {
        "HS256" | "HS384" | "HS512" => {
            let secret = auth.get("secret");
            if secret.is_empty() {
                return Err(invalid("the JWT secret is empty"));
            }
            match auth.flag("isSecretBase64Encoded") {
                true => b64_lenient(&secret),
                false => secret.into_bytes(),
            }
        }
        _ => auth.get("privateKey").into_bytes(),
    };
    let mut header = object(auth, "header")?;
    header.insert("alg".into(), json!(algorithm));
    let token = encode(&header, &object(auth, "payload")?, &algorithm, &key)?;
    if auth.get("addTokenTo") == "queryParam" {
        let name = Some(auth.get("queryParamKey")).filter(|k| !k.is_empty());
        r.set_query(name.as_deref().unwrap_or("token"), token);
    } else {
        let prefix = auth
            .params
            .get("headerPrefix")
            .and_then(Value::as_str)
            .unwrap_or("Bearer");
        let gap = if prefix.is_empty() { "" } else { " " };
        r.set_header("Authorization", format!("{prefix}{gap}{token}"));
    }
    Ok(())
}

/// A parameter that holds an object, either as JSON text or directly.
fn object(auth: &Auth, name: &str) -> Result<Fields, AuthError> {
    let value = match auth.params.get(name) {
        None | Some(Value::Null) => return Ok(Fields::new()),
        Some(Value::String(s)) if s.trim().is_empty() => return Ok(Fields::new()),
        Some(Value::String(s)) => serde_json::from_str(s)
            .map_err(|e| AuthError::Invalid(format!("the JWT {name} is not valid JSON: {e}")))?,
        Some(v) => v.clone(),
    };
    match value {
        Value::Object(o) => Ok(o),
        _ => Err(AuthError::Invalid(format!(
            "the JWT {name} must be a JSON object"
        ))),
    }
}

fn encode(
    header: &Fields,
    payload: &Fields,
    algorithm: &str,
    key: &[u8],
) -> Result<String, AuthError> {
    let part = |o: &Fields| b64url(json!(o).to_string());
    let message = format!("{}.{}", part(header), part(payload));
    let signature = signature(algorithm, key, message.as_bytes())?;
    Ok(format!("{message}.{}", b64url(signature)))
}

fn signature(algorithm: &str, key: &[u8], message: &[u8]) -> Result<Vec<u8>, AuthError> {
    let rsa: &dyn sig::RsaEncoding = match algorithm {
        "HS256" => return Ok(hmac(Hash::Sha256, key, message)),
        "HS384" => return Ok(hmac(Hash::Sha384, key, message)),
        "HS512" => return Ok(hmac(Hash::Sha512, key, message)),
        "ES256" => return ecdsa(&sig::ECDSA_P256_SHA256_FIXED_SIGNING, key, message),
        "ES384" => return ecdsa(&sig::ECDSA_P384_SHA384_FIXED_SIGNING, key, message),
        "ES512" => return ecdsa(&sig::ECDSA_P521_SHA512_FIXED_SIGNING, key, message),
        "RS256" => &sig::RSA_PKCS1_SHA256,
        "RS384" => &sig::RSA_PKCS1_SHA384,
        "RS512" => &sig::RSA_PKCS1_SHA512,
        "PS256" => &sig::RSA_PSS_SHA256,
        "PS384" => &sig::RSA_PSS_SHA384,
        "PS512" => &sig::RSA_PSS_SHA512,
        other => {
            return Err(AuthError::Invalid(format!(
                "JWT algorithm \"{other}\" is not supported"
            )))
        }
    };
    rsa_sign(rsa, key, message)
}

pub fn rsa_sign(
    encoding: &dyn sig::RsaEncoding,
    key: &[u8],
    message: &[u8],
) -> Result<Vec<u8>, AuthError> {
    let (label, der) = pem(&String::from_utf8_lossy(key))?;
    let pair = match label.as_str() {
        "RSA PRIVATE KEY" => sig::RsaKeyPair::from_der(&der),
        _ => sig::RsaKeyPair::from_pkcs8(&der),
    };
    let pair = pair.map_err(|_| invalid("the private key is not a usable RSA key"))?;
    let mut out = vec![0; pair.public_modulus_len()];
    pair.sign(encoding, &SystemRandom::new(), message, &mut out)
        .map_err(|_| invalid("could not sign with the RSA key"))?;
    Ok(out)
}

fn ecdsa(
    algorithm: &'static sig::EcdsaSigningAlgorithm,
    key: &[u8],
    message: &[u8],
) -> Result<Vec<u8>, AuthError> {
    let (label, der) = pem(&String::from_utf8_lossy(key))?;
    let pair = match label.as_str() {
        "EC PRIVATE KEY" => sig::EcdsaKeyPair::from_private_key_der(algorithm, &der),
        _ => sig::EcdsaKeyPair::from_pkcs8(algorithm, &der),
    };
    let pair = pair.map_err(|_| invalid("the private key does not fit the chosen EC algorithm"))?;
    let signed = pair.sign(&SystemRandom::new(), message);
    Ok(signed
        .map_err(|_| invalid("could not sign with the EC key"))?
        .as_ref()
        .to_vec())
}

pub fn asap(auth: &Auth, r: &mut Signable, now: u64) -> Result<(), AuthError> {
    let mut claims = object(auth, "claims")?;
    // Claims win over the separate fields.
    let pick = |claims: &Fields, name: &str| match claims.get(name) {
        Some(Value::Null) | None => Some(auth.get(name))
            .filter(|v| !v.is_empty())
            .map(|v| json!(v)),
        Some(v) => Some(v.clone()),
    };
    let missing = |name: &str| AuthError::Invalid(format!("ASAP needs a value for \"{name}\""));
    let issuer = pick(&claims, "iss").ok_or_else(|| missing("iss"))?;
    let audience = pick(&claims, "aud").ok_or_else(|| missing("aud"))?;
    let key_id = pick(&claims, "kid").ok_or_else(|| missing("kid"))?;
    let subject = pick(&claims, "sub").unwrap_or_else(|| issuer.clone());
    let issued = claims.get("iat").cloned().unwrap_or(json!(now));
    let lifetime = auth
        .get("exp")
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .unwrap_or(3600);
    let expires = claims
        .get("exp")
        .cloned()
        .unwrap_or(json!(now.saturating_add(lifetime)));
    let id = claims
        .get("jti")
        .cloned()
        .unwrap_or_else(|| json!(uuid::Uuid::new_v4().to_string()));
    for (name, value) in [
        ("iat", issued),
        ("iss", issuer),
        ("sub", subject),
        ("jti", id),
        ("aud", audience),
        ("exp", expires),
    ] {
        claims.insert(name.into(), value);
    }
    let algorithm = Some(auth.get("alg"))
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| "RS256".into());
    if algorithm.starts_with("HS") {
        return Err(invalid("ASAP needs a public key algorithm such as RS256"));
    }
    let key = asap_key(&auth.get("privateKey"), key_id.as_str().unwrap_or_default())?;
    let mut header = Fields::new();
    header.insert("alg".into(), json!(algorithm));
    header.insert("kid".into(), key_id);
    let token = encode(&header, &claims, &algorithm, key.as_bytes())?;
    r.set_header("Authorization", format!("Bearer {token}"));
    Ok(())
}

/// ASAP keys may be PEM or `data:application/pkcs8;kid=...;base64,...`.
fn asap_key(key: &str, key_id: &str) -> Result<String, AuthError> {
    let key = key.trim().trim_matches('"');
    if !key.starts_with("data:") {
        return Ok(key.to_owned());
    }
    let key = unescape(key);
    let parts = key
        .strip_prefix("data:application/pkcs8;kid=")
        .and_then(|k| k.split_once(";base64,"));
    let (id, body) = parts.ok_or_else(|| invalid("the private key data URI is malformed"))?;
    if id != key_id {
        return Err(invalid(
            "the key id does not match the one in the private key data URI",
        ));
    }
    Ok(format!(
        "-----BEGIN PRIVATE KEY-----{body}-----END PRIVATE KEY-----"
    ))
}
