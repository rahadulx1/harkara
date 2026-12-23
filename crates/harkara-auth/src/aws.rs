//! AWS Signature Version 4.

use crate::crypto::{escape, hash, hex, hmac, parse_query, unescape, Hash};
use crate::{AuthError, Signable};
use harkara_model::{url::Param, Auth, KeyValue};

const DATE: &str = "X-Amz-Date";
const TOKEN: &str = "X-Amz-Security-Token";
const BODY_HASH: &str = "X-Amz-Content-Sha256";
const UNSIGNED_HEADERS: &[&str] = &[
    "authorization",
    "connection",
    "x-amzn-trace-id",
    "user-agent",
    "expect",
    "presigned-expires",
    "range",
];

pub fn sign(auth: &Auth, r: &mut Signable, now: u64) -> Result<(), AuthError> {
    let or = |k: &str, default: &str| {
        Some(auth.get(k))
            .filter(|v| !v.is_empty())
            .unwrap_or(default.into())
    };
    let (service, region, token) = (
        or("service", "execute-api"),
        or("region", "us-east-1"),
        auth.get("sessionToken"),
    );
    let in_query = auth.flag("addAuthDataToQuery");
    let s3 = service == "s3";
    for name in ["Authorization", DATE, TOKEN, BODY_HASH] {
        r.remove_header(name);
    }
    let own = [
        TOKEN,
        DATE,
        "X-Amz-Algorithm",
        "X-Amz-Credential",
        "X-Amz-SignedHeaders",
        "X-Amz-Signature",
    ];
    r.url
        .query
        .retain(|p| !p.key.as_deref().is_some_and(|k| own.contains(&k)));

    let t = time::OffsetDateTime::from_unix_timestamp(now as i64)
        .map_err(|_| AuthError::Invalid("the system clock is out of range".into()))?;
    let day = format!("{:04}{:02}{:02}", t.year(), t.month() as u8, t.day());
    let stamp = format!("{day}T{:02}{:02}{:02}Z", t.hour(), t.minute(), t.second());
    let scope = format!("{day}/{region}/{service}/aws4_request");
    let credential = format!("{}/{scope}", auth.get("accessKey"));

    let mut push = |name: &str, value: &str| r.headers.push(KeyValue::new(name, value));
    let body = r.body.filter(|b| !b.is_empty() && !in_query);
    let mut body_hash = hex(&hash(Hash::Sha256, body.unwrap_or_default()));
    if body.is_some() {
        push(BODY_HASH, &body_hash);
    }
    let has_host = r.headers.iter().any(|h| h.key.eq_ignore_ascii_case("host"));
    let mut push = |name: &str, value: &str| r.headers.push(KeyValue::new(name, value));
    if !has_host {
        push("Host", &r.url.to_wire(r.raw_url).authority);
    }
    if !in_query {
        if !token.is_empty() {
            push(TOKEN, &token);
        }
        if s3 && body.is_none() {
            push(BODY_HASH, &body_hash);
        }
        push(DATE, &stamp);
    }
    let (names, canonical_headers) = headers(&r.headers);

    if in_query {
        let mut add = |k: &str, v: &str| r.url.query.push(Param::new(k, escape(v)));
        if !token.is_empty() {
            add(TOKEN, &token);
        }
        if s3 {
            body_hash = "UNSIGNED-PAYLOAD".into();
        }
        let expires = |p: &Param| p.key.as_deref() == Some("X-Amz-Expires");
        if s3 && !r.url.query.iter().any(expires) {
            r.url.query.push(Param::new("X-Amz-Expires", "86400"));
        }
        let mut add = |k: &str, v: &str| r.url.query.push(Param::new(k, escape(v)));
        add(DATE, &stamp);
        add("X-Amz-Algorithm", "AWS4-HMAC-SHA256");
        add("X-Amz-Credential", &credential);
        add("X-Amz-SignedHeaders", &names);
    }

    let target = r.url.to_wire(r.raw_url).path_and_query;
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let canonical = [
        r.method,
        &canonical_path(path, s3),
        &canonical_query(query, s3),
        &format!("{canonical_headers}\n"),
        &names,
        &body_hash,
    ]
    .join("\n");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex(&hash(Hash::Sha256, canonical.as_bytes()))
    );
    let start = format!("AWS4{}", auth.get("secretKey")).into_bytes();
    let key = [day.as_str(), &region, &service, "aws4_request"]
        .iter()
        .fold(start, |key, part| hmac(Hash::Sha256, &key, part.as_bytes()));
    let signature = hex(&hmac(Hash::Sha256, &key, to_sign.as_bytes()));
    if in_query {
        r.url.query.push(Param::new("X-Amz-Signature", signature));
    } else {
        let value = format!("AWS4-HMAC-SHA256 Credential={credential}, SignedHeaders={names}, Signature={signature}");
        r.headers.push(KeyValue::new("Authorization", value));
    }
    Ok(())
}

/// Signed header names and the canonical header block.
fn headers(list: &[KeyValue]) -> (String, String) {
    let mut merged: Vec<(String, String)> = vec![];
    for h in list {
        let name = h.key.to_ascii_lowercase();
        let value = h.value.split_whitespace().collect::<Vec<_>>().join(" ");
        match merged.iter_mut().find(|(n, _)| *n == name) {
            Some((_, v)) => *v = format!("{v},{value}"),
            None if UNSIGNED_HEADERS.contains(&name.as_str()) => {}
            None => merged.push((name, value)),
        }
    }
    merged.sort();
    let names: Vec<_> = merged.iter().map(|h| h.0.as_str()).collect();
    let lines: Vec<_> = merged.iter().map(|(n, v)| format!("{n}:{v}")).collect();
    (names.join(";"), lines.join("\n"))
}

/// S3 signs the path as it is. Other services normalize it and escape it a second time.
fn canonical_path(path: &str, s3: bool) -> String {
    let mut parts: Vec<String> = vec![];
    for (i, piece) in path.split('/').enumerate() {
        match piece {
            _ if s3 => parts.push(escape(&unescape(&piece.replace('+', " "))).replace("%2F", "/")),
            "" if i > 0 && i + 1 < path.split('/').count() => {}
            ".." => {
                parts.pop();
            }
            "." => {}
            _ => parts.push(escape(piece)),
        }
    }
    let joined = parts.join("/");
    if joined.starts_with('/') {
        joined
    } else {
        format!("/{joined}")
    }
}

fn canonical_query(query: &str, first_only: bool) -> String {
    let mut pairs: Vec<(String, String)> = vec![];
    for (k, v) in parse_query(query) {
        let k = escape(&k);
        if k.is_empty() || (first_only && pairs.iter().any(|p| p.0 == k)) {
            continue;
        }
        pairs.push((k, escape(&v.unwrap_or_default())));
    }
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}
