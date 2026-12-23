//! Reading collections, environments and data files.

use harkara_formats::{import, parse_data, Environment};
use harkara_http::ClientCert;
use harkara_model::Collection;
use harkara_vars::Scope;
use serde_json::{json, Value};
use std::path::Path;

pub fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("could not read {}: {e}", path.display()))
}

/// Reads `[{matches: ["https://host/*"], cert: {src}, key: {src}, pfx: {src}, passphrase}]`.
pub fn certificates(path: &Path) -> Result<Vec<ClientCert>, String> {
    let bad = |e: String| format!("could not load {}: {e}", path.display());
    let list: Value = serde_json::from_str(&read(path)?).map_err(|e| bad(e.to_string()))?;
    let list = list
        .as_array()
        .ok_or_else(|| bad("it is not a list".into()))?;
    let mut found = vec![];
    for entry in list {
        let file = |k: &str| entry[k]["src"].as_str().map(Path::new);
        let cert = file("pfx").or(file("cert"));
        let cert = cert.ok_or_else(|| bad("an entry has no cert.src or pfx.src".into()))?;
        let passphrase = entry["passphrase"].as_str().unwrap_or_default();
        for pattern in entry["matches"].as_array().into_iter().flatten() {
            let pattern = pattern.as_str().unwrap_or_default();
            let host = pattern.split_once("://").map_or(pattern, |(_, rest)| rest);
            let host = host.split('/').next().unwrap_or_default();
            found.push(ClientCert::from_files(host, cert, file("key"), passphrase));
        }
    }
    Ok(found)
}

pub fn collection(path: &Path) -> Result<Collection, String> {
    let mut found =
        import(&read(path)?).map_err(|e| format!("could not load {}: {e}", path.display()))?;
    if found.collections.len() != 1 {
        let n = found.collections.len();
        return Err(format!(
            "{} holds {n} collections; one is needed",
            path.display()
        ));
    }
    let (collection, report) = found.collections.remove(0);
    for w in report.warnings {
        eprintln!("warning: {}: {}", w.path, w.message);
    }
    Ok(collection)
}

/// Loads a variables file and applies `key=value` overrides.
pub fn scope(path: Option<&Path>, overrides: &[(String, String)]) -> Result<Scope, String> {
    let mut scope = match path {
        Some(p) => Environment::from_json(&read(p)?)
            .map_err(|e| format!("could not load {}: {e}", p.display()))?
            .scope(),
        None => Scope::default(),
    };
    for (k, v) in overrides {
        scope.set(k, json!(v));
    }
    Ok(scope)
}

pub fn pair(s: &str) -> Result<(String, String), String> {
    let (k, v) = s.split_once('=').ok_or("expected key=value")?;
    Ok((k.to_owned(), v.to_owned()))
}

/// Iteration data from a JSON array or a CSV file with a header row.
pub fn data(path: &Path) -> Result<Vec<Value>, String> {
    parse_data(&read(path)?).map_err(|e| format!("{}: {e}", path.display()))
}

/// Splits "Name: value".
pub fn header(text: &str) -> Result<(&str, &str), String> {
    let (k, v) = text
        .split_once(':')
        .ok_or_else(|| format!("\"{text}\" is not a header; use \"Name: value\""))?;
    Ok((k.trim(), v.trim()))
}
