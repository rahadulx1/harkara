//! Insomnia exports: version 4 is a flat list, version 5 a tree.

use super::{array, auth, raw_body, text, url, Draft};
use serde_json::{json, Value};

pub(super) fn read(v: &Value) -> Draft {
    let mut draft = Draft::default();
    if v["resources"].is_array() {
        let all: Vec<&Value> = array(&v["resources"]).collect();
        let workspace = all.iter().find(|r| r["_type"] == "workspace");
        let (name, root) = workspace.map_or(("Insomnia".into(), &Value::Null), |w| {
            (text(&w["name"]), &w["_id"])
        });
        draft.items = flat(&all, root, &name, &mut draft, 0);
        draft.name = name;
        for e in all.iter().filter(|r| r["_type"] == "environment") {
            let base = &e["parentId"] == root;
            environment(e, base, &mut draft);
        }
    } else {
        draft.name = v["name"].as_str().unwrap_or("Insomnia").into();
        let name = draft.name.clone();
        draft.items = tree(&v["collection"], &name, &mut draft);
        environment(&v["environments"], true, &mut draft);
        for e in array(&v["environments"]["subEnvironments"]) {
            environment(e, false, &mut draft);
        }
    }
    draft
}

fn flat(all: &[&Value], parent: &Value, path: &str, draft: &mut Draft, depth: usize) -> Vec<Value> {
    let mut items = vec![];
    // A damaged file could name a folder as its own parent.
    if depth > 64 {
        return items;
    }
    for r in all.iter().filter(|r| &r["parentId"] == parent) {
        let path = format!("{path} / {}", text(&r["name"]));
        if r["_type"] == "request_group" {
            let children = flat(all, &r["_id"], &path, draft, depth + 1);
            items.push(json!({"name": r["name"], "item": children}));
        } else if r["_type"] == "request" {
            items.push(request(r, &path, draft));
        } else if text(&r["_type"]).ends_with("_request") {
            draft.warn(&path, "only HTTP requests can be imported");
        }
    }
    items
}

fn tree(list: &Value, path: &str, draft: &mut Draft) -> Vec<Value> {
    let mut items = vec![];
    for r in array(list) {
        let path = format!("{path} / {}", text(&r["name"]));
        if r["children"].is_array() {
            let children = tree(&r["children"], &path, draft);
            items.push(json!({"name": r["name"], "item": children}));
        } else if r["method"].is_string() {
            items.push(request(r, &path, draft));
        } else {
            draft.warn(&path, "only HTTP requests can be imported");
        }
    }
    items
}

/// The base environment becomes collection variables, the others environments.
fn environment(e: &Value, base: bool, draft: &mut Draft) {
    let mut values = vec![];
    flatten("", &e["data"], &mut values);
    if base {
        draft.variables.extend(values);
    } else {
        draft
            .environments
            .push(json!({"name": e["name"], "values": values}));
    }
}

fn flatten(prefix: &str, v: &Value, out: &mut Vec<Value>) {
    for (key, value) in v.as_object().into_iter().flatten() {
        let key = format!("{prefix}{key}");
        if value.is_object() {
            flatten(&format!("{key}."), value, out);
        } else {
            out.push(json!({"key": key, "value": templates(&text(value)).0}));
        }
    }
}

/// Rewrites `{{ _.name }}` and returns the template tags that have no equivalent.
fn templates(s: &str) -> (String, Vec<String>) {
    let (mut out, mut tags, mut rest) = (String::new(), vec![], s);
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = |close: &str| rest.find(close).map(|e| e + 2);
        if let (true, Some(end)) = (rest.starts_with("{{"), end("}}")) {
            let name = rest[2..end - 2].trim();
            out.push_str(&format!(
                "{{{{{}}}}}",
                name.strip_prefix("_.").unwrap_or(name)
            ));
            rest = &rest[end..];
        } else if let (true, Some(end)) = (rest.starts_with("{%"), end("%}")) {
            tags.push(rest[..end].to_owned());
            out.push_str(&rest[..end]);
            rest = &rest[end..];
        } else {
            out.push('{');
            rest = &rest[1..];
        }
    }
    (out + rest, tags)
}

fn request(r: &Value, path: &str, draft: &mut Draft) -> Value {
    let mut tags = vec![];
    let mut convert = |v: &Value| {
        let (s, found) = templates(&text(v));
        tags.extend(found);
        s
    };
    let mut rows = |list: &Value| -> Vec<Value> {
        let mut out = vec![];
        for row in array(list).filter(|r| r["name"] != "") {
            let mut new = json!({"key": convert(&row["name"]), "value": convert(&row["value"])});
            if row["type"] == "file" {
                new = json!({"key": new["key"], "type": "file", "src": convert(&row["fileName"])});
            }
            if row["disabled"] == true {
                new["disabled"] = true.into();
            }
            out.push(new);
        }
        out
    };
    let query = rows(&r["parameters"]);
    let headers = rows(&r["headers"]);
    let b = &r["body"];
    let form = rows(&b["params"]);
    let mime = text(&b["mimeType"]);
    let mut request = json!({"method": convert(&r["method"]), "header": headers, "url": url(&convert(&r["url"]), query)});
    let content = convert(&b["text"]);
    let body = match mime.as_str() {
        "application/x-www-form-urlencoded" => {
            Some(json!({"mode": "urlencoded", "urlencoded": form}))
        }
        "multipart/form-data" => Some(json!({"mode": "formdata", "formdata": form})),
        "application/graphql" => {
            let g: Value = serde_json::from_str(&content).unwrap_or(json!({"query": content}));
            let variables = match &g["variables"] {
                Value::Null => String::new(),
                v => text(v),
            };
            Some(
                json!({"mode": "graphql", "graphql": {"query": g["query"], "variables": variables}}),
            )
        }
        _ if !b["fileName"].is_null() => {
            Some(json!({"mode": "file", "file": {"src": convert(&b["fileName"])}}))
        }
        _ if !content.is_empty() => Some(raw_body(content, &mime)),
        _ => None,
    };
    if let Some(body) = body {
        request["body"] = body;
    }
    let a = &r["authentication"];
    let mut get = |k: &str| convert(&a[k]);
    let kind = a["type"]
        .as_str()
        .filter(|_| a["disabled"] != true)
        .unwrap_or_default();
    let converted = match kind {
        "" => None,
        "none" => Some(json!({"type": "noauth"})),
        "bearer" => Some(auth("bearer", &[("token", get("token"))])),
        "basic" | "digest" => Some(auth(
            kind,
            &[("username", get("username")), ("password", get("password"))],
        )),
        "ntlm" => Some(auth(
            "ntlm",
            &[("username", get("username")), ("password", get("password"))],
        )),
        "apikey" => {
            let place = if a["addTo"] == "queryParams" {
                "query"
            } else {
                "header"
            };
            Some(auth(
                "apikey",
                &[
                    ("key", get("key")),
                    ("value", get("value")),
                    ("in", place.into()),
                ],
            ))
        }
        "iam" => Some(auth(
            "awsv4",
            &[
                ("accessKey", get("accessKeyId")),
                ("secretKey", get("secretAccessKey")),
                ("sessionToken", get("sessionToken")),
                ("region", get("region")),
                ("service", get("service")),
            ],
        )),
        "oauth2" => {
            let grant = match (a["grantType"].as_str(), a["usePkce"] == true) {
                (Some("client_credentials"), _) => "client_credentials",
                (Some("password"), _) => "password_credentials",
                (Some("implicit"), _) => "implicit",
                (_, true) => "authorization_code_with_pkce",
                _ => "authorization_code",
            };
            Some(auth(
                "oauth2",
                &[
                    ("grant_type", grant.into()),
                    ("authUrl", get("authorizationUrl")),
                    ("accessTokenUrl", get("accessTokenUrl")),
                    ("clientId", get("clientId")),
                    ("clientSecret", get("clientSecret")),
                    ("scope", get("scope")),
                    ("username", get("username")),
                    ("password", get("password")),
                    ("redirect_uri", get("redirectUrl")),
                ],
            ))
        }
        _ => {
            draft.warn(path, format!("auth type \"{kind}\" was left out"));
            None
        }
    };
    if let Some(auth) = converted {
        request["auth"] = auth;
    }
    for tag in tags {
        draft.warn(
            path,
            format!("the template tag {tag} has no equivalent and stays as text"),
        );
    }
    if array(&r["scripts"]).next().is_some()
        || r["scripts"].is_object()
        || r["preRequestScript"].is_string()
    {
        draft.warn(path, "scripts were left out");
    }
    json!({"name": r["name"], "request": request})
}
