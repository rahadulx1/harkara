use crate::AuthError;
use aws_lc_rs::{digest, hmac};
use base64::{
    alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
    prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD},
    Engine,
};
use rand::RngExt;
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq)]
pub enum Hash {
    Md5,
    Sha1,
    Sha256,
    Sha384,
    Sha512,
    Sha512_256,
}

pub fn hash(kind: Hash, data: &[u8]) -> Vec<u8> {
    let algorithm = match kind {
        Hash::Md5 => return md5(&[data]).to_vec(),
        Hash::Sha1 => &digest::SHA1_FOR_LEGACY_USE_ONLY,
        Hash::Sha256 => &digest::SHA256,
        Hash::Sha384 => &digest::SHA384,
        Hash::Sha512 => &digest::SHA512,
        Hash::Sha512_256 => &digest::SHA512_256,
    };
    digest::digest(algorithm, data).as_ref().to_vec()
}

pub fn md5(parts: &[&[u8]]) -> [u8; 16] {
    use md5::Digest;
    let mut h = md5::Md5::new();
    parts.iter().for_each(|p| h.update(p));
    h.finalize().into()
}

/// HMAC with a SHA hash.
pub fn hmac(kind: Hash, key: &[u8], data: &[u8]) -> Vec<u8> {
    let algorithm = match kind {
        Hash::Sha256 => hmac::HMAC_SHA256,
        Hash::Sha384 => hmac::HMAC_SHA384,
        Hash::Sha512 => hmac::HMAC_SHA512,
        _ => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
    };
    hmac::sign(&hmac::Key::new(algorithm, key), data)
        .as_ref()
        .to_vec()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

pub fn b64(bytes: impl AsRef<[u8]>) -> String {
    BASE64_STANDARD.encode(bytes)
}

pub fn b64url(bytes: impl AsRef<[u8]>) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

/// Decodes as Node does: both alphabets, optional padding, other characters skipped.
pub fn b64_lenient(s: &str) -> Vec<u8> {
    let config = GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true);
    let keep = |c: char| match c {
        '-' => Some('+'),
        '_' => Some('/'),
        c if c.is_ascii_alphanumeric() || c == '+' || c == '/' => Some(c),
        _ => None,
    };
    let s: String = s
        .split('=')
        .next()
        .unwrap_or_default()
        .chars()
        .filter_map(keep)
        .collect();
    GeneralPurpose::new(&alphabet::STANDARD, config)
        .decode(s)
        .unwrap_or_default()
}

/// Escapes everything outside `A-Z a-z 0-9 - _ . ~`.
pub fn escape(s: &str) -> String {
    s.bytes()
        .fold(String::with_capacity(s.len()), |mut out, b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                out.push(b as char);
            } else {
                let _ = write!(out, "%{b:02X}");
            }
            out
        })
}

/// Decodes `%xx`; invalid escapes stay as they are.
pub fn unescape(s: &str) -> String {
    let (bytes, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < bytes.len() {
        let digit = |at: usize| bytes.get(at).and_then(|b| (*b as char).to_digit(16));
        match (bytes[i], digit(i + 1), digit(i + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                i += 3;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decodes a query string. A key without `=` has no value.
pub fn parse_query(q: &str) -> Vec<(String, Option<String>)> {
    let text = |s: &str| unescape(&s.replace('+', " "));
    let pair = |p: &str| match p.split_once('=') {
        Some((k, v)) => (text(k), Some(text(v))),
        None => (text(p), None),
    };
    q.split('&').filter(|p| !p.is_empty()).map(pair).collect()
}

pub fn random_text(length: usize) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::rng();
    (0..length)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect()
}

/// The DER bytes and label of a PEM block. Line breaks are optional.
pub fn pem(text: &str) -> Result<(String, Vec<u8>), AuthError> {
    let bad = || AuthError::Invalid("the private key is not valid PEM".into());
    let (_, rest) = text.split_once("-----BEGIN ").ok_or_else(bad)?;
    let (label, rest) = rest.split_once("-----").ok_or_else(bad)?;
    let (body, _) = rest.split_once("-----END").ok_or_else(bad)?;
    let body: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    Ok((
        label.to_owned(),
        BASE64_STANDARD.decode(body).map_err(|_| bad())?,
    ))
}
