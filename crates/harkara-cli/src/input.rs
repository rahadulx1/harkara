//! Reading collections, environments and data files.

use harkara_formats::{import_collection, Environment};
use harkara_model::Collection;
use harkara_vars::Scope;
use serde_json::{json, Map, Value};
use std::path::Path;

pub fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("could not read {}: {e}", path.display()))
}

pub fn collection(path: &Path) -> Result<Collection, String> {
    let (collection, report) = import_collection(&read(path)?)
        .map_err(|e| format!("could not load {}: {e}", path.display()))?;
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
    let text = read(path)?;
    let text = text.trim_start_matches('\u{feff}');
    match serde_json::from_str(text) {
        Ok(Value::Array(rows)) => return Ok(rows),
        Ok(Value::Object(_)) => return Err(format!("{} must hold a JSON array", path.display())),
        _ => {}
    }
    let mut rows = csv(text).into_iter();
    let header = rows.next().unwrap_or_default();
    let object = |row: Vec<Value>| {
        let name = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
        Value::Object(header.iter().map(name).zip(row).collect::<Map<_, _>>())
    };
    Ok(rows.map(object).collect())
}

/// Parses CSV. Bare numbers become numbers and quoted ones stay text, as in Newman.
fn csv(text: &str) -> Vec<Vec<Value>> {
    let mut rows = vec![];
    let mut row = vec![];
    let (mut field, mut quoted, mut inside) = (String::new(), false, false);
    let mut chars = text.chars().peekable();
    loop {
        let c = chars.next();
        match c {
            Some('"') if inside && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            Some('"') if inside => inside = false,
            Some(c) if inside => field.push(c),
            Some('"') if field.trim().is_empty() && !quoted => {
                field.clear();
                (quoted, inside) = (true, true);
            }
            Some(',' | '\n') | None => {
                let text = std::mem::take(&mut field);
                if c == Some(',') || !row.is_empty() || quoted || !text.trim().is_empty() {
                    row.push(if quoted {
                        json!(text)
                    } else {
                        number_or_text(text.trim())
                    });
                }
                quoted = false;
                if c != Some(',') && !row.is_empty() {
                    rows.push(std::mem::take(&mut row));
                }
                if c.is_none() {
                    return rows;
                }
            }
            Some(c) if quoted && c.is_whitespace() => {}
            Some(c) => field.push(c),
        }
    }
}

fn number_or_text(s: &str) -> Value {
    if !s
        .bytes()
        .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b))
    {
        return json!(s);
    }
    match (s.parse::<i64>(), s.parse::<f64>()) {
        (Ok(n), _) => json!(n),
        (_, Ok(n)) if n.is_finite() => json!(n),
        _ => json!(s),
    }
}
