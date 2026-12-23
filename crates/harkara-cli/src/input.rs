//! Reading collections, environments and data files.

use harkara_formats::{import, parse_data, Environment};
use harkara_model::Collection;
use harkara_vars::Scope;
use serde_json::{json, Value};
use std::path::Path;

pub fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("could not read {}: {e}", path.display()))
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
