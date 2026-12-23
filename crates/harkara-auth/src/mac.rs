//! Hawk and Akamai EdgeGrid.

use crate::crypto::{b64, hash, hmac, random_text, Hash};
use crate::{AuthError, Signable};
use harkara_model::{url::Url, Auth};
use serde_json::Value;

pub fn hawk(auth: &Auth, r: &mut Signable, now: u64) -> Result<(), AuthError> {
    let (id, key) = (auth.get("authId"), auth.get("authKey"));
    if id.is_empty() || key.is_empty() {
        return Ok(());
    }
    let kind = match auth.get("algorithm").as_str() {
        "sha256" | "" => Hash::Sha256,
        "sha1" => Hash::Sha1,
        other => {
            return Err(AuthError::Invalid(format!(
                "Hawk algorithm \"{other}\" is not supported"
            )))
        }
    };
    let or = |k: &str, default: String| {
        Some(auth.get(k))
            .filter(|v| !v.is_empty())
            .unwrap_or(default)
    };
    let (stamp, nonce) = (
        or("timestamp", now.to_string()),
        or("nonce", random_text(6)),
    );
    let (ext, app, dlg) = (
        auth.get("extraData"),
        auth.get("app"),
        auth.get("delegation"),
    );

    let body = r
        .body
        .filter(|b| !b.is_empty() && auth.flag("includePayloadHash"));
    let payload_hash = body.map(|body| {
        let content_type = r.header("content-type").unwrap_or_default();
        let content_type = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let start = format!("hawk.1.payload\n{content_type}\n");
        b64(hash(kind, &[start.as_bytes(), body, b"\n"].concat()))
    });
    let payload_hash = payload_hash.unwrap_or_default();

    let url = r.url.to_wire(r.raw_url);
    let port = url
        .port
        .as_deref()
        .unwrap_or(if url.scheme == "http" { "80" } else { "443" });
    let mut text = format!(
        "hawk.1.header\n{stamp}\n{nonce}\n{}\n{}\n{}\n{port}\n{payload_hash}\n{}\n",
        r.method.to_uppercase(),
        url.path_and_query,
        url.host,
        ext.replacen('\\', "\\\\", 1).replacen('\n', "\\n", 1),
    );
    if !app.is_empty() {
        text.push_str(&format!("{app}\n{dlg}\n"));
    }
    let mac = b64(hmac(kind, key.as_bytes(), text.as_bytes()));

    let mut out = format!(r#"Hawk id="{id}", ts="{stamp}", nonce="{nonce}""#);
    if !payload_hash.is_empty() {
        out.push_str(&format!(r#", hash="{payload_hash}""#));
    }
    if !ext.is_empty() {
        out.push_str(&format!(
            r#", ext="{}""#,
            ext.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    out.push_str(&format!(r#", mac="{mac}""#));
    if !app.is_empty() {
        out.push_str(&format!(r#", app="{app}""#));
        if !dlg.is_empty() {
            out.push_str(&format!(r#", dlg="{dlg}""#));
        }
    }
    r.set_header("Authorization", out);
    Ok(())
}

const EDGEGRID_BODY_LIMIT: usize = 128 * 1024;

pub fn edgegrid(auth: &Auth, r: &mut Signable, now: u64) -> Result<(), AuthError> {
    let (access, client, secret) = (
        auth.get("accessToken"),
        auth.get("clientToken"),
        auth.get("clientSecret"),
    );
    if access.is_empty() || client.is_empty() || secret.is_empty() {
        return Ok(());
    }
    let or = |k: &str, default: String| {
        Some(auth.get(k))
            .filter(|v| !v.is_empty())
            .unwrap_or(default)
    };
    let t = time::OffsetDateTime::from_unix_timestamp(now as i64)
        .map_err(|_| AuthError::Invalid("the system clock is out of range".into()))?;
    let (day, month) = (t.day(), t.month() as u8);
    let (h, m, s) = t.to_hms();
    let stamp = or(
        "timestamp",
        format!(
            "{:04}{month:02}{day:02}T{h:02}:{m:02}:{s:02}+0000",
            t.year()
        ),
    );
    let nonce = or("nonce", uuid::Uuid::new_v4().to_string());

    let names: Vec<String> = match auth.params.get("headersToSign") {
        Some(Value::String(s)) => s.split(',').map(str::to_owned).collect(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => vec![],
    };
    let line = |name: &String| {
        let name = name.trim().to_lowercase();
        let value = r.header(&name).filter(|v| !v.is_empty())?;
        Some(format!(
            "{name}:{}",
            value.split_whitespace().collect::<Vec<_>>().join(" ")
        ))
    };
    let headers = names.iter().filter_map(line).collect::<Vec<_>>().join("\t");
    let limit = auth
        .get("maxBodySize")
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .unwrap_or(EDGEGRID_BODY_LIMIT);
    let body = r.body.filter(|b| !b.is_empty() && r.method == "POST");
    let body_hash = body
        .map(|b| b64(hash(Hash::Sha256, &b[..b.len().min(limit)])))
        .unwrap_or_default();

    let url = r.url.to_wire(r.raw_url);
    let base = auth.get("baseURL");
    let host = if base.is_empty() {
        url.authority
    } else {
        Url::parse(&base).to_wire(false).authority
    };
    let start =
        format!("EG1-HMAC-SHA256 client_token={client};access_token={access};timestamp={stamp};nonce={nonce};");
    let text = [
        r.method,
        &url.scheme,
        &host,
        &url.path_and_query,
        &headers,
        &body_hash,
        &start,
    ]
    .join("\t");
    let key = b64(hmac(Hash::Sha256, secret.as_bytes(), stamp.as_bytes()));
    let signature = b64(hmac(Hash::Sha256, key.as_bytes(), text.as_bytes()));
    r.set_header("Authorization", format!("{start}signature={signature}"));
    Ok(())
}
