//! OpenAPI 3.x and Swagger 2.0.

use super::{array, auth, raw_body, text, url, Draft};
use serde_json::{json, Map, Value};

const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];
/// Limits samples of schemas that refer to each other many times.
const SAMPLE_VALUES: usize = 2000;

struct Spec<'a> {
    root: &'a Value,
    missing: Vec<String>,
}

impl<'a> Spec<'a> {
    /// Follows `$ref` inside the file.
    fn follow(&mut self, mut v: &'a Value) -> &'a Value {
        for _ in 0..32 {
            let Some(target) = v["$ref"].as_str() else {
                return v;
            };
            let found = target.strip_prefix('#').and_then(|p| self.root.pointer(p));
            match found {
                Some(next) => v = next,
                None => {
                    if !self.missing.iter().any(|m| m == target) {
                        self.missing.push(target.into());
                    }
                    return &Value::Null;
                }
            }
        }
        &Value::Null
    }

    fn sample(&mut self, schema: &'a Value) -> Value {
        self.sample_in(schema, &mut vec![], &mut 0)
    }

    /// `open` holds the schemas around this one, so a type inside itself ends.
    fn sample_in(
        &mut self,
        schema: &'a Value,
        open: &mut Vec<*const Value>,
        made: &mut usize,
    ) -> Value {
        let s = self.follow(schema);
        *made += 1;
        if *made > SAMPLE_VALUES || open.len() > 64 {
            return Value::Null;
        }
        let given = [
            &s["example"],
            &s["examples"][0],
            &s["default"],
            &s["const"],
            &s["enum"][0],
        ];
        if let Some(v) = given.into_iter().find(|v| !v.is_null()) {
            return v.clone();
        }
        if open.iter().any(|o| std::ptr::eq(*o, s)) {
            return json!({});
        }
        open.push(s);
        let v = self.build(s, open, made);
        open.pop();
        v
    }

    fn build(&mut self, s: &'a Value, open: &mut Vec<*const Value>, made: &mut usize) -> Value {
        let mut fields = Map::new();
        for part in array(&s["allOf"]) {
            if let Value::Object(more) = self.sample_in(part, open, made) {
                fields.extend(more);
            }
        }
        for choice in ["oneOf", "anyOf"] {
            if let Some(first) = s[choice].get(0) {
                match self.sample_in(first, open, made) {
                    Value::Object(more) => fields.extend(more),
                    other => return other,
                }
            }
        }
        for (name, property) in s["properties"].as_object().into_iter().flatten() {
            if *made > SAMPLE_VALUES {
                break;
            }
            fields.insert(name.clone(), self.sample_in(property, open, made));
        }
        if !fields.is_empty() {
            return fields.into();
        }
        // Since 3.1 a type may be a list.
        let kind = s["type"].as_str().or_else(|| s["type"][0].as_str());
        match kind {
            Some("array") => json!([self.sample_in(&s["items"], open, made)]),
            Some("integer" | "number") => json!(0),
            Some("boolean") => json!(true),
            Some("string") => match s["format"].as_str() {
                Some("date-time") => "2024-01-01T00:00:00Z",
                Some("date") => "2024-01-01",
                Some("uuid") => "00000000-0000-0000-0000-000000000000",
                Some("email") => "user@example.com",
                Some("uri") => "https://example.com",
                Some("binary") => "",
                _ => "string",
            }
            .into(),
            Some("null") => Value::Null,
            _ => json!({}),
        }
    }

    /// An example of a parameter or media type, whichever way it is given.
    fn example(&mut self, v: &'a Value) -> Value {
        if !v["example"].is_null() {
            return v["example"].clone();
        }
        if let Some(first) = v["examples"].as_object().and_then(|e| e.values().next()) {
            let first = self.follow(first);
            if !first["value"].is_null() {
                return first["value"].clone();
            }
        }
        // Swagger 2 puts the type on the parameter itself.
        let schema = if v["schema"].is_null() {
            v
        } else {
            &v["schema"]
        };
        self.sample(schema)
    }

    fn auth(&mut self, requirement: &'a Value) -> Option<Value> {
        let choices = requirement.as_array()?;
        let Some(name) = choices.first().and_then(|c| c.as_object()?.keys().next()) else {
            return Some(json!({"type": "noauth"}));
        };
        let root = self.root;
        let new = &root["components"]["securitySchemes"][name.as_str()];
        let old = &root["securityDefinitions"][name.as_str()];
        let s = self.follow(if new.is_null() { old } else { new });
        let variable = |v: &str| format!("{{{{{v}}}}}");
        let scheme = text(&s["scheme"]).to_lowercase();
        Some(match (s["type"].as_str()?, scheme.as_str()) {
            ("basic", _) | ("http", "basic") => auth(
                "basic",
                &[
                    ("username", variable("username")),
                    ("password", variable("password")),
                ],
            ),
            ("http", "digest") => auth(
                "digest",
                &[
                    ("username", variable("username")),
                    ("password", variable("password")),
                ],
            ),
            ("http", "bearer") => auth("bearer", &[("token", variable("bearerToken"))]),
            ("apiKey", _) => auth(
                "apikey",
                &[
                    ("key", text(&s["name"])),
                    ("value", variable("apiKey")),
                    ("in", text(&s["in"])),
                ],
            ),
            ("oauth2", _) => {
                let (kind, flow) = match s["flows"].as_object().and_then(|f| f.iter().next()) {
                    Some((k, f)) => (k.as_str(), f),
                    None => (s["flow"].as_str().unwrap_or_default(), s),
                };
                let grant = match kind {
                    "clientCredentials" | "application" => "client_credentials",
                    "password" => "password_credentials",
                    "implicit" => "implicit",
                    _ => "authorization_code",
                };
                let scopes = array(&choices[0][name.as_str()]).map(text);
                auth(
                    "oauth2",
                    &[
                        ("grant_type", grant.into()),
                        ("authUrl", text(&flow["authorizationUrl"])),
                        ("accessTokenUrl", text(&flow["tokenUrl"])),
                        ("scope", scopes.collect::<Vec<_>>().join(" ")),
                    ],
                )
            }
            _ => return None,
        })
    }

    fn body(&mut self, media: &'a Value, mime: &str) -> Value {
        let form = |key: &str, rows: Vec<Value>| json!({"mode": key, key: rows});
        if mime.contains("x-www-form-urlencoded") || mime.contains("multipart/") {
            let multipart = mime.contains("multipart/");
            let sample = self.example(media);
            let schema = self.follow(&media["schema"]);
            let mut rows = vec![];
            for (key, value) in sample.as_object().into_iter().flatten() {
                let property = self.follow(&schema["properties"][key.as_str()]);
                rows.push(match multipart {
                    true if property["format"] == "binary" => {
                        json!({"key": key, "type": "file", "src": null})
                    }
                    true => json!({"key": key, "value": text(value), "type": "text"}),
                    false => json!({"key": key, "value": text(value)}),
                });
            }
            return form(if multipart { "formdata" } else { "urlencoded" }, rows);
        }
        raw_body(pretty(&self.example(media)), mime)
    }
}

fn pretty(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => serde_json::to_string_pretty(v).unwrap_or_default(),
    }
}

/// JSON if it is offered, otherwise the first type.
fn choose(content: &Value) -> Option<(&String, &Value)> {
    let all = content.as_object()?;
    all.iter()
        .find(|(k, _)| k.contains("json"))
        .or_else(|| all.iter().next())
}

pub(super) fn read(root: &Value) -> Draft {
    let mut spec = Spec {
        root,
        missing: vec![],
    };
    let mut draft = Draft {
        name: root["info"]["title"].as_str().unwrap_or("API").into(),
        description: root["info"]["description"].clone(),
        ..Default::default()
    };
    let base = base_url(root);
    if !base.contains("://") {
        draft.warn(
            &draft.name.clone(),
            "the file names no server, so set the variable baseUrl",
        );
    }
    draft
        .variables
        .push(json!({"key": "baseUrl", "value": base}));
    draft.auth = spec.auth(&root["security"]);
    for (path, entry) in root["paths"].as_object().into_iter().flatten() {
        let entry = spec.follow(entry);
        for method in METHODS {
            if entry[method].is_object() {
                let item = operation(&mut spec, path, entry, method);
                let tag = entry[method]["tags"][0].as_str().map(str::to_owned);
                let tagged = tag.is_some();
                let folder =
                    tag.or_else(|| path.split('/').find(|p| !p.is_empty()).map(str::to_owned));
                // A single operation without a tag needs no folder of its own.
                let alone = !tagged && siblings(root, path) < 2;
                match folder.filter(|_| !alone) {
                    Some(f) => place(&mut draft.items, &f, item),
                    None => draft.items.push(item),
                }
            }
        }
    }
    for target in std::mem::take(&mut spec.missing) {
        let name = draft.name.clone();
        draft.warn(
            &name,
            format!("{target} is not in this file and was left out"),
        );
    }
    draft
}

/// Untagged operations whose path starts like this one.
fn siblings(root: &Value, path: &str) -> usize {
    let first = |p: &str| p.split('/').find(|p| !p.is_empty()).map(str::to_owned);
    let paths = root["paths"].as_object().into_iter().flatten();
    paths
        .filter(|(p, _)| first(p) == first(path))
        .flat_map(|(_, entry)| METHODS.map(|m| &entry[m]))
        .filter(|o| o.is_object() && o["tags"][0].is_null())
        .count()
}

fn place(items: &mut Vec<Value>, folder: &str, item: Value) {
    let found = items
        .iter_mut()
        .find(|i| i["name"] == folder && i["item"].is_array());
    match found.and_then(|f| f["item"].as_array_mut()) {
        Some(list) => list.push(item),
        None => items.push(json!({"name": folder, "item": [item]})),
    }
}

fn base_url(root: &Value) -> String {
    let server = &root["servers"][0];
    let mut base = text(&server["url"]);
    for (name, v) in server["variables"].as_object().into_iter().flatten() {
        base = base.replace(&format!("{{{name}}}"), &text(&v["default"]));
    }
    if let Some(host) = root["host"].as_str() {
        let scheme = array(&root["schemes"]).filter_map(Value::as_str);
        let scheme = scheme.max_by_key(|s| *s == "https").unwrap_or("https");
        base = format!("{scheme}://{host}{}", text(&root["basePath"]));
    }
    base.trim_end_matches('/').to_owned()
}

fn operation<'a>(spec: &mut Spec<'a>, path: &str, entry: &'a Value, method: &str) -> Value {
    let op = &entry[method];
    // An operation's parameter replaces one of the path with the same name and place.
    let mut parameters: Vec<&Value> = vec![];
    for p in array(&entry["parameters"]).chain(array(&op["parameters"])) {
        let p = spec.follow(p);
        parameters.retain(|q| (&q["name"], &q["in"]) != (&p["name"], &p["in"]));
        parameters.push(p);
    }
    let (mut query, mut variables, mut headers, mut cookies) = (vec![], vec![], vec![], vec![]);
    let (mut form, mut body) = (vec![], None);
    let consumes = [&op["consumes"], &spec.root["consumes"]];
    let consumes = consumes
        .iter()
        .find_map(|c| c[0].as_str())
        .unwrap_or("application/json");
    for p in parameters {
        let name = text(&p["name"]);
        let place = p["in"].as_str().unwrap_or_default();
        if place == "body" {
            body = Some(raw_body(pretty(&spec.example(p)), consumes));
            continue;
        }
        if place == "formData" && p["type"] == "file" {
            form.push(json!({"key": name, "type": "file", "src": null}));
            continue;
        }
        let mut row = json!({"key": name, "value": text(&spec.example(p))});
        if let Some(d) = p["description"].as_str() {
            row["description"] = d.into();
        }
        if p["required"] != true && matches!(place, "query" | "header") {
            row["disabled"] = true.into();
        }
        match place {
            "path" => variables.push(row),
            "query" => query.push(row),
            "header" => headers.push(row),
            "cookie" => cookies.push(format!("{name}={}", text(&row["value"]))),
            "formData" => form.push(row),
            _ => {}
        }
    }
    if !cookies.is_empty() {
        headers.push(json!({"key": "Cookie", "value": cookies.join("; "), "disabled": true}));
    }
    if !form.is_empty() {
        let mode = if consumes.contains("multipart") {
            "formdata"
        } else {
            "urlencoded"
        };
        body = Some(json!({"mode": mode, mode: form}));
    }
    let request_body = spec.follow(&op["requestBody"]);
    if let Some((mime, media)) = choose(&request_body["content"]) {
        body = Some(spec.body(media, mime));
        // The form types get their header from the body itself.
        if body.as_ref().is_some_and(|b| b["mode"] == "raw") {
            headers.push(json!({"key": "Content-Type", "value": mime}));
        }
    }
    let colon = path
        .split('/')
        .map(
            |p| match p.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
                Some(name) => format!(":{name}"),
                None => p.to_owned(),
            },
        )
        .collect::<Vec<_>>()
        .join("/");
    let mut address = url(&format!("{{{{baseUrl}}}}{colon}"), query);
    if !variables.is_empty() {
        address["variable"] = variables.into();
    }
    let mut request = json!({"method": method.to_uppercase(), "header": headers, "url": address});
    if let Some(body) = body {
        request["body"] = body;
    }
    if let Some(d) = op["description"].as_str() {
        request["description"] = d.into();
    }
    if let Some(auth) = spec.auth(&op["security"]) {
        request["auth"] = auth;
    }
    let mut responses = vec![];
    for (code, r) in op["responses"].as_object().into_iter().flatten() {
        let r = spec.follow(r);
        // Swagger 2 has the schema on the response.
        let (mime, sample) = match choose(&r["content"]) {
            Some((mime, media)) => (mime.as_str(), Some(spec.example(media))),
            None if !r["schema"].is_null() => ("application/json", Some(spec.sample(&r["schema"]))),
            None => ("", None),
        };
        let name = r["description"]
            .as_str()
            .filter(|d| !d.is_empty())
            .unwrap_or(code);
        let header = match &sample {
            Some(_) => json!([{"key": "Content-Type", "value": mime}]),
            None => json!([]),
        };
        responses.push(json!({
            "name": name, "originalRequest": request, "code": code.parse::<u16>().unwrap_or(200),
            "header": header, "body": sample.map(|s| pretty(&s)).unwrap_or_default(),
        }));
    }
    let fallback = format!("{} {path}", method.to_uppercase());
    let names = [&op["summary"], &op["operationId"]];
    let name = names
        .iter()
        .find_map(|n| n.as_str().filter(|n| !n.is_empty()));
    json!({"name": name.unwrap_or(&fallback), "request": request, "response": responses})
}
