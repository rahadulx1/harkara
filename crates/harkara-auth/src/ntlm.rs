//! NTLM messages, as `httpntlm` writes them. NTLMv2 is used whenever the server allows it.

use crate::crypto::{b64, md5};
use crate::AuthError;
use base64::{prelude::BASE64_STANDARD, Engine};
use des::cipher::{BlockEncrypt, KeyInit};
use md4::Digest;

const SIGNATURE: &[u8] = b"NTLMSSP\0";
/// Windows XP, which every server accepts.
const VERSION: [u8; 8] = [5, 1, 0x28, 0x0a, 0, 0, 0, 15];
const UNICODE: u32 = 0x1;
const OEM: u32 = 0x2;
const REQUEST_TARGET: u32 = 0x4;
const NTLM: u32 = 0x200;
const DOMAIN_SUPPLIED: u32 = 0x1000;
const WORKSTATION_SUPPLIED: u32 = 0x2000;
const ALWAYS_SIGN: u32 = 0x8000;
const EXTENDED_SECURITY: u32 = 0x8_0000;
const TARGET_INFO: u32 = 0x80_0000;
const WITH_VERSION: u32 = 0x200_0000;
const KEY_128: u32 = 0x2000_0000;
const KEY_56: u32 = 0x8000_0000;
const COMMON: u32 =
    REQUEST_TARGET | NTLM | ALWAYS_SIGN | EXTENDED_SECURITY | WITH_VERSION | KEY_128 | KEY_56;

#[derive(Debug, Clone, Default)]
pub struct User {
    pub domain: String,
    pub workstation: String,
    pub name: String,
    pub password: String,
}

impl User {
    /// Splits `DOMAIN\user` and `user@domain` when no domain is given.
    pub fn new(domain: String, workstation: String, name: String, password: String) -> Self {
        let mut user = Self {
            domain,
            workstation,
            name,
            password,
        };
        if user.domain.is_empty() {
            let (down, at) = (user.name.split('\\').count(), user.name.split('@').count());
            let split = match (down, at) {
                (2, 1) => user.name.split_once('\\'),
                (1, 2) => user.name.split_once('@').map(|(n, d)| (d, n)),
                _ => None,
            };
            if let Some((d, n)) = split.filter(|(d, n)| !d.is_empty() && !n.is_empty()) {
                (user.domain, user.name) = (d.to_owned(), n.to_owned());
            }
        }
        user
    }
}

/// Offsets into the variable part of a message.
fn field(out: &mut Vec<u8>, length: usize, offset: usize) {
    out.extend((length as u16).to_le_bytes());
    out.extend((length as u16).to_le_bytes());
    out.extend((offset as u32).to_le_bytes());
}

/// The first message.
pub fn negotiate(domain: &str, workstation: &str) -> String {
    let (domain, workstation) = (domain.to_uppercase(), workstation.to_uppercase());
    let mut flags = COMMON | UNICODE | OEM | WORKSTATION_SUPPLIED;
    if !domain.is_empty() {
        flags |= DOMAIN_SUPPLIED;
    }
    let mut m = SIGNATURE.to_vec();
    m.extend(1u32.to_le_bytes());
    m.extend(flags.to_le_bytes());
    field(&mut m, domain.len(), 40 + workstation.len());
    field(&mut m, workstation.len(), 40);
    m.extend(VERSION);
    m.extend(workstation.as_bytes());
    m.extend(domain.as_bytes());
    format!("NTLM {}", b64(m))
}

/// The answer to the server's challenge header.
pub fn authenticate(
    header: &str,
    user: &User,
    client: [u8; 8],
    now_ms: u64,
) -> Result<String, AuthError> {
    let bad = || AuthError::Invalid("the server sent an invalid NTLM challenge".into());
    let encoded = header.trim().strip_prefix("NTLM ").ok_or_else(bad)?;
    let m = BASE64_STANDARD.decode(encoded.trim()).map_err(|_| bad())?;
    if m.len() < 32 || !m.starts_with(SIGNATURE) || m[8..12] != 2u32.to_le_bytes() {
        return Err(bad());
    }
    let u32_at = |i: usize| {
        m.get(i..i + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let flags = u32_at(20).ok_or_else(bad)?;
    let mut challenge = [0; 8];
    challenge.copy_from_slice(&m[24..32]);
    let info = if flags & TARGET_INFO != 0 {
        let length = m
            .get(40..42)
            .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
            .ok_or_else(bad)?;
        let start = u32_at(44).ok_or_else(bad)? as usize;
        Some(m.get(start..start.saturating_add(length)).ok_or_else(bad)?)
    } else {
        None
    };

    let domain = user.domain.to_uppercase();
    let nt_hash = md4::Md4::digest(utf16(&user.password));
    let (lm, nt) = match (flags & EXTENDED_SECURITY != 0, info) {
        (true, Some(info)) => {
            let key = hmac_md5(&nt_hash, &[&utf16(&(user.name.to_uppercase() + &domain))]);
            let lm = [&hmac_md5(&key, &[&challenge, &client])[..], &client].concat();
            // 100 ns steps since 1601.
            let time = (now_ms + 11_644_473_600_000) * 10_000;
            let blob = [
                &[1, 1, 0, 0, 0, 0, 0, 0][..],
                &time.to_le_bytes(),
                &client,
                &[0; 4],
                info,
                &[0; 4],
            ]
            .concat();
            let proof = hmac_md5(&key, &[&challenge, &blob]);
            (lm, [&proof[..], &blob].concat())
        }
        (true, None) => {
            let mut session = [0; 8];
            session.copy_from_slice(&md5(&[&challenge, &client])[..8]);
            (
                [&client[..], &[0; 16]].concat(),
                des_response(&nt_hash, session),
            )
        }
        (false, _) => (
            des_response(&lm_hash(&user.password), challenge),
            des_response(&nt_hash, challenge),
        ),
    };

    let unicode = flags & UNICODE != 0;
    let text = |s: &str| match unicode {
        true => utf16(s),
        false => s.chars().map(|c| c as u32 as u8).collect(),
    };
    let (domain, name, station) = (
        text(&domain),
        text(&user.name),
        text(&user.workstation.to_uppercase()),
    );
    let start = 72;
    let after_names = start + domain.len() + name.len() + station.len();
    let mut out = SIGNATURE.to_vec();
    out.extend(3u32.to_le_bytes());
    field(&mut out, lm.len(), after_names);
    field(&mut out, nt.len(), after_names + lm.len());
    field(&mut out, domain.len(), start);
    field(&mut out, name.len(), start + domain.len());
    field(&mut out, station.len(), start + domain.len() + name.len());
    field(&mut out, 0, after_names + lm.len() + nt.len());
    let flags = COMMON | TARGET_INFO | if unicode { UNICODE } else { 0 };
    out.extend(flags.to_le_bytes());
    out.extend(VERSION);
    for part in [domain, name, station, lm, nt] {
        out.extend(part);
    }
    Ok(format!("NTLM {}", b64(out)))
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> [u8; 16] {
    let mut block = [0; 64];
    block[..key.len()].copy_from_slice(key);
    let (inner, outer) = (block.map(|b| b ^ 0x36), block.map(|b| b ^ 0x5c));
    let mut all: Vec<&[u8]> = vec![&inner];
    all.extend(parts);
    md5(&[&outer, &md5(&all)])
}

/// Spreads 7 key bytes over the 8 bytes DES expects.
fn des(key: &[u8], mut data: [u8; 8]) -> [u8; 8] {
    let bits = key.iter().take(7).fold(0u64, |n, b| n << 8 | u64::from(*b));
    let mut wide = [0u8; 8];
    for (i, b) in wide.iter_mut().enumerate() {
        *b = ((bits >> (49 - 7 * i)) as u8 & 0x7f) << 1;
    }
    des::Des::new(&wide.into()).encrypt_block((&mut data).into());
    data
}

fn des_response(hash: &[u8], challenge: [u8; 8]) -> Vec<u8> {
    let mut key = [0; 21];
    key[..16].copy_from_slice(hash);
    key.chunks(7).flat_map(|k| des(k, challenge)).collect()
}

fn lm_hash(password: &str) -> Vec<u8> {
    let mut key = [0; 14];
    for (k, c) in key.iter_mut().zip(password.to_uppercase().chars()) {
        *k = c as u32 as u8;
    }
    key.chunks(7).flat_map(|k| des(k, *b"KGS!@#$%")).collect()
}
