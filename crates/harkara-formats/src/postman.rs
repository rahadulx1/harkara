use crate::{ImportError, Report, Warning};
use harkara_model::{url::Url, Auth, BodyMode, Collection, Node};
use serde_json::Value;

pub const V21_SCHEMA: &str = "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";

const AUTH_TYPES: &[&str] = &[
    "noauth", "apikey", "bearer", "basic", "digest", "jwt", "oauth1", "oauth2", "hawk", "awsv4",
    "ntlm", "edgegrid", "asap",
];

/// Reads a v2.0 or v2.1 collection. v2.0 is upgraded to v2.1.
pub fn import_collection(text: &str) -> Result<(Collection, Report), ImportError> {
    let mut value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    if value["collection"].is_object() {
        value = value["collection"].take();
    }
    if value["requests"].is_array() && value.get("item").is_none() {
        return Err(ImportError::V1);
    }
    if !value["info"].is_object() {
        return Err(ImportError::NotACollection);
    }
    if value["info"]["schema"]
        .as_str()
        .is_some_and(|s| s.contains("/v2.0"))
    {
        upgrade(&mut value);
        value["info"]["schema"] = V21_SCHEMA.into();
    }
    let collection = Collection::from_value(value).ok_or(ImportError::NotACollection)?;
    let mut report = Report::default();
    check_auth(collection.auth(), collection.name(), &mut report);
    check(&collection.items, collection.name(), &mut report);
    Ok((collection, report))
}

pub fn export_v21(collection: &Collection) -> Value {
    let mut value = collection.to_value();
    if value["info"]["schema"].is_null() {
        value["info"]["schema"] = V21_SCHEMA.into();
    }
    value
}

/// Rewrites v2.0 auth objects and string URLs into their v2.1 forms.
fn upgrade(value: &mut Value) {
    upgrade_auth(&mut value["auth"]);
    if value["auth"].is_null() {
        value.as_object_mut().map(|m| m.shift_remove("auth"));
    }
    for item in value["item"].as_array_mut().into_iter().flatten() {
        if item["item"].is_array() {
            upgrade(item);
            continue;
        }
        if let Some(request) = item.get_mut("request") {
            upgrade_request(request);
        }
        let responses = item.get_mut("response").and_then(Value::as_array_mut);
        for request in responses
            .into_iter()
            .flatten()
            .filter_map(|r| r.get_mut("originalRequest"))
        {
            upgrade_request(request);
        }
    }
}

fn upgrade_request(request: &mut Value) {
    if let Some(auth) = request.get_mut("auth") {
        upgrade_auth(auth);
    }
    if let Some(url) = request.get_mut("url").filter(|u| u.is_string()) {
        *url = Url::from_value(url).to_value();
    }
}

fn upgrade_auth(auth: &mut Value) {
    let Some(auth) = auth.as_object_mut() else {
        return;
    };
    for (key, params) in auth.iter_mut().filter(|(k, _)| *k != "type") {
        if let Some(object) = params.as_object() {
            *params = Auth::entries(object);
        } else if key == "noauth" {
            *params = Value::Array(vec![]);
        }
    }
}

fn check(items: &[Node], parent: &str, report: &mut Report) {
    for node in items {
        let path = format!("{parent} / {}", node.name());
        match node {
            Node::Folder(f) => {
                report.folders += 1;
                check_auth(f.auth(), &path, report);
                check(&f.items, &path, report);
            }
            Node::Request(r) => {
                report.requests += 1;
                let request = r.request();
                check_auth(request.auth, &path, report);
                if let Some(BodyMode::Other(mode)) = request.body.map(|b| b.mode) {
                    let message = format!("body type \"{mode}\" is kept but cannot be sent");
                    report.warnings.push(Warning { path, message });
                }
            }
        }
    }
}

fn check_auth(auth: Option<Auth>, path: &str, report: &mut Report) {
    if let Some(a) = auth.filter(|a| !AUTH_TYPES.contains(&a.kind.as_str())) {
        let message = format!("auth type \"{}\" is kept but cannot be used", a.kind);
        report.warnings.push(Warning {
            path: path.to_owned(),
            message,
        });
    }
}
