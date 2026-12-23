//! Reads any supported file and says what was in it.

mod har;
mod insomnia;
mod openapi;
mod wsdl;

use crate::{import_collection, Environment, ImportError, Report, Warning, V21_SCHEMA};
use harkara_model::{url::Url, Collection};
use serde_json::{json, Value};

/// Everything found in one file.
#[derive(Debug, Default)]
pub struct Import {
    pub collections: Vec<(Collection, Report)>,
    pub environments: Vec<Environment>,
}

/// Reads Postman files and data dumps, OpenAPI, Swagger, HAR, Insomnia and WSDL.
pub fn import(text: &str) -> Result<Import, ImportError> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.starts_with('<') {
        return wsdl::read(text)?.finish();
    }
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        // For something that starts like JSON, the JSON error says more.
        Err(e) if text.starts_with(['{', '[']) => return Err(e.into()),
        Err(_) => serde_saphyr::from_str(text).map_err(|_| ImportError::NotACollection)?,
    };
    if v["openapi"].is_string() || !v["swagger"].is_null() {
        return openapi::read(&v).finish();
    }
    if v["log"]["entries"].is_array() {
        return har::read(&v).finish();
    }
    let insomnia_5 = |t: &str| t.starts_with("collection.insomnia.rest");
    if v["_type"] == "export" || v["type"].as_str().is_some_and(insomnia_5) {
        return insomnia::read(&v).finish();
    }
    if v["collections"].is_array() {
        return dump(&v);
    }
    let mut found = Import::default();
    if v["values"].is_array() {
        found.environments.push(Environment::from_json(text)?);
    } else {
        found.collections.push(import_collection(text)?);
    }
    Ok(found)
}

/// A Postman data dump.
fn dump(v: &Value) -> Result<Import, ImportError> {
    let mut found = Import::default();
    let list = |key: &str| v[key].as_array().cloned().unwrap_or_default();
    for c in list("collections") {
        found.collections.push(import_collection(&c.to_string())?);
    }
    for e in list("environments") {
        found
            .environments
            .push(Environment::from_json(&e.to_string())?);
    }
    let globals = list("globals");
    if !globals.is_empty() {
        let globals = json!({"name": "Globals", "values": globals});
        found
            .environments
            .push(Environment::from_json(&globals.to_string())?);
    }
    Ok(found)
}

/// A collection being built from another format.
#[derive(Default)]
struct Draft {
    name: String,
    description: Value,
    items: Vec<Value>,
    variables: Vec<Value>,
    auth: Option<Value>,
    environments: Vec<Value>,
    warnings: Vec<Warning>,
}

impl Draft {
    fn warn(&mut self, path: &str, message: impl Into<String>) {
        let (path, message) = (path.to_owned(), message.into());
        self.warnings.push(Warning { path, message });
    }

    fn finish(self) -> Result<Import, ImportError> {
        let mut c = json!({"info": {"name": self.name, "schema": V21_SCHEMA}, "item": self.items});
        if self.description.is_string() {
            c["info"]["description"] = self.description;
        }
        if !self.variables.is_empty() {
            c["variable"] = self.variables.into();
        }
        if let Some(auth) = self.auth {
            c["auth"] = auth;
        }
        let (collection, mut report) = import_collection(&c.to_string())?;
        report.warnings.extend(self.warnings);
        let environments = self.environments.iter();
        let environments = environments.map(|e| Environment::from_json(&e.to_string()));
        Ok(Import {
            collections: vec![(collection, report)],
            environments: environments.collect::<Result<_, _>>()?,
        })
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn array(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn auth(kind: &str, fields: &[(&str, String)]) -> Value {
    let fields: Vec<_> = fields
        .iter()
        .map(|(k, v)| json!({"key": k, "value": v, "type": "string"}))
        .collect();
    json!({"type": kind, kind: fields})
}

/// Postman's URL object, with `query` in place of what the text holds when given.
fn url(raw: &str, query: Vec<Value>) -> Value {
    let mut v = Url::parse(raw).to_value();
    if !query.is_empty() {
        let mut all: Vec<Value> = array(&v["query"]).cloned().collect();
        all.extend(query);
        v["query"] = all.into();
        // Written again, so the text agrees with the list.
        v["raw"] = Url::from_value(&v).to_string().into();
    }
    v
}

fn raw_body(content: String, mime: &str) -> Value {
    let mut body = json!({"mode": "raw", "raw": content});
    let language = ["json", "xml", "html", "javascript"]
        .into_iter()
        .find(|l| mime.contains(l));
    if let Some(l) = language {
        body["options"] = json!({"raw": {"language": l}});
    }
    body
}
