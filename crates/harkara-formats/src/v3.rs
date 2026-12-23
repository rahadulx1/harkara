//! Postman's v3 format: a folder of YAML files, one for each request.
//!
//! The layout follows what `postman collection migrate` writes. Both directions work on Postman's
//! v2.1 JSON. Whatever v2.1 has no place for is kept under the key `_v3` of its item: the name of
//! the file, its position and fields that Harkara does not know.

use crate::{Report, Warning, V21_SCHEMA};
use harkara_model::url::Url;
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write as _,
    io,
    path::Path,
};

/// File contents by path, relative to the folder of the collection and with `/` between names.
pub type Files = BTreeMap<String, String>;

const DEFINITION: &str = ".resources/definition.yaml";
const REQUEST: &str = ".request.yaml";
const EXAMPLE: &str = ".example.yaml";
const STEP: f64 = 1000.0;
const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_DEPTH: usize = 40;

/// Settings of a request. The names are the same in both formats.
const SETTINGS: &[&str] = &[
    "protocolVersion",
    "strictSSL",
    "followRedirects",
    "maxRedirects",
    "followOriginalHttpMethod",
    "followAuthorizationHeader",
    "removeRefererHeaderOnRedirect",
    "insecureHTTPParser",
    "disableUrlEncoding",
    "disableCookies",
    "maxResponseSize",
    "maxHeaderSize",
    "tlsPreferServerCiphers",
    "tlsDisabledProtocols",
    "tlsCipherSelection",
    "disabledSystemHeaders",
];

#[derive(Debug, thiserror::Error)]
#[error("{path} cannot be read: {message}")]
pub struct FileError {
    pub path: String,
    pub message: String,
}

// ---- Folders on disk

/// The YAML files of a collection. Links are ignored, because they may lead anywhere.
pub fn read_folder(root: &Path) -> io::Result<Files> {
    fn walk(folder: &Path, prefix: &str, depth: usize, out: &mut Files) -> io::Result<()> {
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let path = format!("{prefix}{name}");
            if kind.is_dir() && depth < MAX_DEPTH && name != ".git" && name != "node_modules" {
                walk(&entry.path(), &format!("{path}/"), depth + 1, out)?;
            } else if kind.is_file() && is_part(&path) {
                if entry.metadata()?.len() > MAX_FILE {
                    return Err(io::Error::other(format!("{path} is too large")));
                }
                let bytes = std::fs::read(entry.path())?;
                let text = String::from_utf8(bytes)
                    .map_err(|_| io::Error::other(format!("{path} is not UTF-8 text")))?;
                out.insert(path, text);
            }
        }
        Ok(())
    }
    let mut out = Files::new();
    walk(root, "", 0, &mut out)?;
    Ok(out)
}

/// Whether a file belongs to a collection. Others may lie next to them.
fn is_part(path: &str) -> bool {
    path.ends_with(REQUEST) || path.ends_with(EXAMPLE) || path.ends_with(DEFINITION)
}

/// Whether a folder holds a collection itself, not only somewhere below.
pub fn is_collection(files: &Files) -> bool {
    let direct = |p: &String| p == DEFINITION || (p.ends_with(REQUEST) && !p.contains('/'));
    files.keys().any(direct)
}

/// Writes one file, or removes it together with folders that are empty afterwards.
pub fn write_file(root: &Path, path: &str, text: Option<&str>) -> io::Result<()> {
    let refused = || io::Error::other(format!("{path} is outside of the folder"));
    let parts: Vec<_> = path.split('/').collect();
    let harmless =
        |p: &&str| !matches!(*p, "" | "." | "..") && !p.contains(['\\', '\0']) && !p.ends_with(':');
    if !parts.iter().all(harmless) {
        return Err(refused());
    }
    let mut target = root.to_path_buf();
    for part in &parts {
        target.push(part);
        match std::fs::symlink_metadata(&target) {
            Ok(m) if m.is_symlink() => return Err(refused()),
            _ => {}
        }
    }
    let Some(text) = text else {
        match std::fs::remove_file(&target) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        for _ in 1..parts.len() {
            target.pop();
            // Fails when something is left inside, which is the wish.
            if std::fs::remove_dir(&target).is_err() {
                break;
            }
        }
        return Ok(());
    };
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Written next to it first, so that nobody ever sees half a file.
    let mut temporary = target.clone().into_os_string();
    temporary.push(".tmp");
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, &target)
}

// ---- Writing

/// What [`write`] makes of a collection.
#[derive(Debug, Default)]
pub struct Written {
    pub files: Files,
    pub report: Report,
    /// The file of each request and the folder of each folder, which ends with `/`. Every folder
    /// comes before its contents.
    pub paths: Vec<String>,
}

type Writer = Written;

/// Turns v2.1 JSON into files. The report names everything that the format cannot hold.
pub fn write(collection: &Value) -> Written {
    let mut w = Writer::default();
    let info = &collection["info"];
    let name = text(&info["name"]);
    let mut head = Map::new();
    head.insert("$kind".into(), "collection".into());
    if let Some(id) = info["_postman_id"].as_str() {
        head.insert("id".into(), id.into());
    }
    head.insert("name".into(), name.clone().into());
    w.definition(collection, &info["description"], head, &name, "");
    w.items(&collection["item"], &name, "");
    w
}

impl Writer {
    fn warn(&mut self, path: &str, message: impl Into<String>) {
        self.report.warnings.push(Warning {
            path: path.into(),
            message: message.into(),
        });
    }

    fn definition(
        &mut self,
        node: &Value,
        description: &Value,
        mut out: Map<String, Value>,
        path: &str,
        prefix: &str,
    ) {
        let description = describe(description);
        if !description.is_empty() {
            out.insert("description".into(), description.into());
        }
        let variables = node["variable"].as_array().filter(|v| !v.is_empty());
        if prefix.is_empty() {
            if let Some(list) = variables {
                let list = list.iter().map(|v| self.variable(v, path)).collect();
                out.insert("variables".into(), Value::Array(list));
            }
        } else if variables.is_some() {
            self.warn(path, "variables of folders are left out");
        }
        let scripts = self.scripts(&node["event"], path, "http:");
        if !scripts.is_empty() {
            out.insert("scripts".into(), scripts.into());
        }
        if let Some(auth) = write_auth(&node["auth"]) {
            out.insert("auth".into(), auth);
        }
        if node["protocolProfileBehavior"]
            .as_object()
            .is_some_and(|m| !m.is_empty())
        {
            self.warn(path, "settings of collections and folders are left out");
        }
        keep_unknown(node, &mut out);
        self.files
            .insert(format!("{prefix}{DEFINITION}"), document(&out));
    }

    fn variable(&mut self, v: &Value, path: &str) -> Value {
        let key = text(&v["key"]);
        let mut out = Map::new();
        out.insert("key".into(), key.clone().into());
        if v["type"] == "secret" {
            if !text(&v["value"]).is_empty() {
                self.warn(path, format!("the value of the secret {key} is left out"));
            }
            out.insert("secret".into(), true.into());
            if !v["source"].is_null() {
                out.insert("source".into(), v["source"].clone());
            }
        } else {
            out.insert("value".into(), text(&v["value"]).into());
        }
        if v["disabled"] == true {
            out.insert("disabled".into(), true.into());
        }
        if !describe(&v["description"]).is_empty() {
            self.warn(
                path,
                format!("the description of the variable {key} is left out"),
            );
        }
        out.into()
    }

    fn scripts(&mut self, events: &Value, path: &str, prefix: &str) -> Vec<Value> {
        let mut out: Vec<Value> = vec![];
        for event in events.as_array().into_iter().flatten() {
            let script = &event["script"];
            let code = match script {
                Value::String(s) => s.clone(),
                _ => lines(&script["exec"]),
            };
            if code.is_empty() {
                continue;
            }
            if event["disabled"] == true {
                self.warn(path, "a disabled script is left out");
                continue;
            }
            let kind = match event["listen"].as_str() {
                Some("prerequest") => "beforeRequest",
                Some("test") => "afterResponse",
                _ => continue,
            };
            let kind = format!("{prefix}{kind}");
            if let Some(same) = out.iter_mut().find(|s| s["type"] == kind.as_str()) {
                same["code"] = format!("{}\n{code}", text(&same["code"])).into();
                self.warn(path, "several scripts of the same kind became one");
                continue;
            }
            let mut entry = json!({"type": kind, "code": code, "language": "text/javascript"});
            for extra in ["packages", "requests"] {
                // Entries without an ID are refused by Postman.
                let known = script[extra].as_object().into_iter().flatten();
                let known = known.filter(|(_, v)| v["id"].is_string());
                let known: Map<_, _> = known.map(|(k, v)| (k.clone(), v.clone())).collect();
                if !known.is_empty() {
                    entry[extra] = known.into();
                }
            }
            out.push(entry);
        }
        out
    }

    fn items(&mut self, items: &Value, parent: &str, prefix: &str) {
        let items = items.as_array().map(Vec::as_slice).unwrap_or_default();
        let orders = orders(items);
        let (mut requests, mut folders) = (HashSet::new(), HashSet::new());
        for (item, order) in items.iter().zip(orders) {
            let name = text(&item["name"]);
            let path = format!("{parent} / {name}");
            let is_folder = item["item"].is_array();
            let used = match is_folder {
                true => &mut folders,
                false => &mut requests,
            };
            let kept = &item["_v3"];
            let kept_stem = kept["file"].as_str().filter(|_| kept["name"] == name);
            let stem = unique(
                kept_stem.map_or_else(|| stem(&name, is_folder), Into::into),
                used,
            );
            let mut out = Map::new();
            let kind = if is_folder {
                "collection"
            } else {
                "http-request"
            };
            out.insert("$kind".into(), kind.into());
            if let Some(id) = item["id"].as_str() {
                out.insert("id".into(), id.into());
            }
            if name != stem {
                out.insert("name".into(), name.into());
            }
            if is_folder {
                self.report.folders += 1;
                out.insert("order".into(), order.clone());
                let inner = format!("{prefix}{stem}/");
                self.paths.push(inner.clone());
                self.definition(item, &item["description"], out, &path, &inner);
                self.items(&item["item"], &path, &inner);
            } else {
                self.report.requests += 1;
                self.paths.push(format!("{prefix}{stem}{REQUEST}"));
                self.request(item, out, order, &path, prefix, &stem);
            }
        }
    }

    fn request(
        &mut self,
        item: &Value,
        mut out: Map<String, Value>,
        order: Value,
        path: &str,
        prefix: &str,
        stem: &str,
    ) {
        let request = &item["request"];
        let mut description = describe(&request["description"]);
        if description.is_empty() {
            description = describe(&item["description"]);
        }
        if !description.is_empty() {
            out.insert("description".into(), description.into());
        }
        self.message(request, &mut out, path);
        if let Some(auth) = write_auth(&request["auth"]) {
            out.insert("auth".into(), auth);
        }
        let settings = self.settings(&item["protocolProfileBehavior"], path);
        if !settings.is_empty() {
            out.insert("settings".into(), settings.into());
        }
        let scripts = self.scripts(&item["event"], path, "");
        if !scripts.is_empty() {
            out.insert("scripts".into(), scripts.into());
        }
        let examples = item["response"].as_array().filter(|r| !r.is_empty());
        if let Some(examples) = examples {
            let folder = format!(".resources/{stem}.resources/examples");
            out.insert("examples".into(), format!("./{folder}").into());
            let mut used = HashSet::new();
            for (example, order) in examples.iter().zip(orders(examples)) {
                let name = text(&example["name"]);
                let kept = &example["_v3"];
                let kept_stem = kept["file"].as_str().filter(|_| kept["name"] == name);
                let file = kept_stem.map_or_else(|| self::stem(&name, false), Into::into);
                let file = unique(file, &mut used);
                let text = self.example(example, &name, &file, order, path);
                let file = format!("{prefix}{folder}/{file}{EXAMPLE}");
                self.files.insert(file, text);
            }
        }
        out.insert("order".into(), order);
        keep_unknown(item, &mut out);
        self.files
            .insert(format!("{prefix}{stem}{REQUEST}"), document(&out));
    }

    /// Address, method, headers and body, which requests and examples have in common.
    fn message(&mut self, request: &Value, out: &mut Map<String, Value>, path: &str) {
        let source = match request {
            Value::String(_) => request,
            _ => &request["url"],
        };
        let mut url = Url::from_value(source);
        url.variables.clear();
        let raw = source["raw"].as_str().or(source.as_str());
        let any_disabled = url.query.iter().any(|p| p.disabled);
        url.query.retain(|p| !p.disabled);
        let address = match raw {
            Some(raw) if !any_disabled => raw.to_owned(),
            _ => url.to_string(),
        };
        out.insert("url".into(), address.into());
        out.insert(
            "method".into(),
            request["method"].as_str().unwrap_or("GET").into(),
        );
        let headers = match &request["header"] {
            Value::String(s) => s.lines().filter_map(header_line).collect(),
            list => pairs(list),
        };
        let query = match source["query"].is_array() {
            true => pairs(&source["query"]),
            false => pairs(&Url::from_value(source).to_value()["query"]),
        };
        let variables = pairs(&source["variable"]);
        for (key, list) in [
            ("headers", headers),
            ("queryParams", query),
            ("pathVariables", variables),
        ] {
            if !list.is_empty() {
                out.insert(key.into(), list.into());
            }
        }
        let body = &request["body"];
        if body["disabled"] == true {
            self.warn(path, "a disabled body is left out");
        } else if let Some(body) = write_body(body) {
            out.insert("body".into(), body);
        }
    }

    fn settings(&mut self, behavior: &Value, path: &str) -> Map<String, Value> {
        let mut out = Map::new();
        for (key, value) in behavior.as_object().into_iter().flatten() {
            if !SETTINGS.contains(&key.as_str()) {
                self.warn(path, format!("the setting {key} is left out"));
            } else if let Some(headers) = value.as_object() {
                let off = headers.iter().filter(|(_, on)| **on == true);
                let off: Vec<_> = off.map(|(name, _)| name.clone()).collect();
                if !off.is_empty() {
                    out.insert(key.clone(), off.into());
                }
            } else if !value.is_null() {
                out.insert(key.clone(), value.clone());
            }
        }
        out
    }

    fn example(
        &mut self,
        example: &Value,
        name: &str,
        stem: &str,
        order: Value,
        path: &str,
    ) -> String {
        let mut out = Map::new();
        out.insert("$kind".into(), "http-example".into());
        if name != stem {
            out.insert("name".into(), name.into());
        }
        let mut request = Map::new();
        self.message(&example["originalRequest"], &mut request, path);
        out.insert("request".into(), request.into());
        let headers = match &example["header"] {
            Value::String(s) => s.lines().filter_map(header_line).collect(),
            list => pairs(list),
        };
        let mut response = Map::new();
        response.insert(
            "statusCode".into(),
            example["code"].as_u64().unwrap_or(200).into(),
        );
        response.insert("statusText".into(), text(&example["status"]).into());
        if !headers.is_empty() {
            response.insert("headers".into(), headers.into());
        }
        let language = example["_postman_previewlanguage"].as_str();
        let known = ["json", "xml", "html", "javascript"];
        let language = language.filter(|l| known.contains(l)).unwrap_or("text");
        response.insert(
            "body".into(),
            json!({"type": language, "content": text(&example["body"])}),
        );
        out.insert("response".into(), response.into());
        out.insert("order".into(), order);
        keep_unknown(example, &mut out);
        document(&out)
    }
}

/// Positions that change as few files as possible: known ones stay while they still rise.
fn orders(items: &[Value]) -> Vec<Value> {
    let known = |i: usize| items.get(i).and_then(|v| v["_v3"]["order"].as_f64());
    let mut previous = 0.0;
    let mut out = vec![];
    for i in 0..items.len() {
        let own = known(i).filter(|o| *o > previous);
        previous = own.unwrap_or_else(|| match known(i + 1) {
            Some(next) if i + 1 < items.len() && next - previous >= 2.0 => {
                ((previous + next) / 2.0).floor()
            }
            _ => previous + STEP,
        });
        out.push(match previous.fract() == 0.0 && previous < 1e15 {
            true => json!(previous as i64),
            false => json!(previous),
        });
    }
    out
}

/// A file name without its ending that every system accepts.
fn stem(name: &str, is_folder: bool) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else if out.len() < 120 {
            out.push(c);
        }
    }
    let mut out = out.trim_end_matches(['.', ' ']).to_owned();
    // Folders with a dot in front are hidden, and `.resources` has a meaning of its own.
    if is_folder && out.starts_with('.') {
        out.insert(0, '-');
    }
    let device = out.split('.').next().unwrap_or_default().to_uppercase();
    let numbered = |p: &str| device.strip_prefix(p).is_some_and(|n| n.len() == 1);
    if matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || numbered("COM")
        || numbered("LPT")
    {
        out.insert(0, '-');
    }
    match out.is_empty() {
        true if is_folder => "folder".into(),
        true => "http-request".into(),
        false => out,
    }
}

fn unique(stem: String, used: &mut HashSet<String>) -> String {
    let mut candidate = stem.clone();
    let mut n = 0;
    while !used.insert(candidate.to_lowercase()) {
        n += 1;
        candidate = format!("{stem}-{n}");
    }
    candidate
}

fn keep_unknown(node: &Value, out: &mut Map<String, Value>) {
    for (key, value) in node["_v3"]["fields"].as_object().into_iter().flatten() {
        out.entry(key.clone()).or_insert_with(|| value.clone());
    }
}

fn header_line(line: &str) -> Option<Value> {
    let (key, value) = line.split_once(':')?;
    Some(json!({"key": key.trim(), "value": value.trim()}))
}

/// A list of keys and values with only the fields that both formats know.
fn pairs(list: &Value) -> Vec<Value> {
    let entry = |v: &Value| {
        let key = match text(&v["key"]) {
            k if k.is_empty() => text(&v["id"]),
            k => k,
        };
        let mut out = Map::new();
        out.insert("key".into(), key.into());
        let value = match &v["value"] {
            Value::Null => Value::Null,
            other => text(other).into(),
        };
        out.insert("value".into(), value);
        annotate(v, &mut out);
        Value::Object(out)
    };
    let list = list.as_array().into_iter().flatten();
    list.filter(|v| v.is_object()).map(entry).collect()
}

fn annotate(from: &Value, to: &mut Map<String, Value>) {
    if from["disabled"] == true {
        to.insert("disabled".into(), true.into());
    }
    let description = describe(&from["description"]);
    if !description.is_empty() {
        to.insert("description".into(), description.into());
    }
}

fn write_body(body: &Value) -> Option<Value> {
    let mode = body["mode"].as_str()?;
    let (kind, content) = match mode {
        "raw" => {
            let language = body["options"]["raw"]["language"].as_str();
            let known = ["json", "xml", "html", "javascript"];
            let kind = language.filter(|l| known.contains(l)).unwrap_or("text");
            (kind, text(&body["raw"]).into())
        }
        "urlencoded" => ("urlencoded", pairs(&body["urlencoded"]).into()),
        "formdata" => {
            let part = |v: &Value| {
                let mut out = Map::new();
                let is_file = v["type"] == "file";
                out.insert("type".into(), if is_file { "file" } else { "text" }.into());
                out.insert("key".into(), text(&v["key"]).into());
                match is_file {
                    true => out.insert("src".into(), v["src"].clone()),
                    false => out.insert("value".into(), text(&v["value"]).into()),
                };
                if let Some(kind) = v["contentType"].as_str().filter(|c| !c.is_empty()) {
                    out.insert("contentType".into(), kind.into());
                }
                annotate(v, &mut out);
                Value::Object(out)
            };
            let parts = body["formdata"].as_array().into_iter().flatten();
            ("formdata", parts.map(part).collect::<Vec<_>>().into())
        }
        "file" => ("file", json!({"src": body["file"]["src"]})),
        "graphql" => {
            let mut content = body["graphql"].clone();
            if let Some(m) = content.as_object_mut() {
                m.retain(|_, v| !v.is_null());
                if m.get("variables").is_some_and(|v| !v.is_string()) {
                    let variables = m["variables"].to_string();
                    m.insert("variables".into(), variables.into());
                }
            }
            ("graphql", content)
        }
        _ => return None,
    };
    Some(json!({"type": kind, "content": content}))
}

fn write_auth(auth: &Value) -> Option<Value> {
    let kind = auth["type"].as_str()?;
    if kind == "noauth" {
        return Some(json!({"type": kind}));
    }
    let mut credentials = Map::new();
    match &auth[kind] {
        Value::Array(list) => {
            for c in list {
                credentials.insert(text(&c["key"]), c["value"].clone());
            }
        }
        Value::Object(m) => credentials = m.clone(),
        _ => {}
    }
    Some(json!({"type": kind, "credentials": credentials}))
}

// ---- Reading

/// Turns files into v2.1 JSON. One file that is not valid YAML fails the whole collection, so that
/// nobody mistakes it for a request that was removed.
pub fn read(folder_name: &str, files: &Files) -> Result<(Value, Report), FileError> {
    let mut parsed = BTreeMap::new();
    for (path, text) in files {
        if !is_part(path) {
            continue;
        }
        let failed = |message: String| FileError {
            path: path.clone(),
            message,
        };
        let value: Value = crate::yaml(text).map_err(|e| failed(e.to_string()))?;
        if !value.is_object() {
            return Err(failed("it holds no fields".into()));
        }
        parsed.insert(path.as_str(), value);
    }
    let mut r = Reader {
        files: parsed,
        report: Report::default(),
    };
    let none = json!({});
    let head = r.files.get(DEFINITION).cloned().unwrap_or(none);
    let name = match &head["name"] {
        Value::Null => folder_name.to_owned(),
        name => text(name),
    };
    let mut info = Map::new();
    if let Some(id) = head["id"].as_str() {
        info.insert("_postman_id".into(), id.into());
    }
    info.insert("name".into(), name.into());
    if !head["description"].is_null() {
        info.insert("description".into(), text(&head["description"]).into());
    }
    info.insert("schema".into(), V21_SCHEMA.into());
    let mut out = Map::new();
    out.insert("info".into(), info.into());
    out.insert("item".into(), r.items("").into());
    r.shared(&head, &mut out, DEFINITION);
    let variables = entries(&head["variables"]);
    if !variables.is_empty() {
        let variable = |v: Value| {
            let mut out = json!({"key": v["key"], "value": text(&v["value"])});
            if v["secret"] == true {
                out["type"] = "secret".into();
                if !v["source"].is_null() {
                    out["source"] = v["source"].clone();
                }
            }
            if v["disabled"] == true {
                out["disabled"] = true.into();
            }
            out
        };
        let variables: Vec<_> = variables.into_iter().map(variable).collect();
        out.insert("variable".into(), variables.into());
    }
    let known = ["$kind", "id", "name", "description", "variables"];
    let kept = keep(&head, &known, None, "", "");
    if let Some(fields) = kept.get("fields") {
        out.insert("_v3".into(), json!({"fields": fields}));
    }
    Ok((out.into(), r.report))
}

/// Reads a file of `postman/environments` as Postman's JSON. Secrets never have a value there.
pub fn read_environment(file_name: &str, text: &str) -> Result<Value, FileError> {
    let failed = |message: String| FileError {
        path: file_name.into(),
        message,
    };
    let v = crate::yaml(text).map_err(|e| failed(e.to_string()))?;
    let Some(values) = v["values"].as_array() else {
        return Err(failed("it is not an environment".into()));
    };
    let value = |v: &Value| {
        let secret = v["secret"] == true;
        let mut out = json!({
            "key": self::text(&v["key"]),
            "value": if secret { String::new() } else { self::text(&v["value"]) },
            "enabled": v["disabled"] != true,
            "type": if secret { "secret" } else { "default" },
        });
        if !v["description"].is_null() {
            out["description"] = v["description"].clone();
        }
        out
    };
    let values: Vec<_> = values.iter().map(value).collect();
    Ok(json!({"name": name(&v, file_name), "values": values}))
}

struct Reader<'a> {
    files: BTreeMap<&'a str, Value>,
    report: Report,
}

impl Reader<'_> {
    fn warn(&mut self, path: &str, message: impl Into<String>) {
        self.report.warnings.push(Warning {
            path: path.into(),
            message: message.into(),
        });
    }

    /// Everything directly inside a folder, in order.
    fn items(&mut self, prefix: &str) -> Vec<Value> {
        let mut folders = vec![];
        let mut requests = vec![];
        for path in self.files.keys() {
            let Some(rest) = path.strip_prefix(prefix) else {
                continue;
            };
            match rest.split_once('/') {
                Some((".resources", _)) => {}
                Some((folder, _)) if folders.last().is_none_or(|f| f != folder) => {
                    folders.push(folder.to_owned());
                }
                None if rest.ends_with(REQUEST) => requests.push(path.to_string()),
                _ => {}
            }
        }
        folders.sort();
        folders.dedup();
        let mut found = vec![];
        for path in requests {
            let stem = path[prefix.len()..path.len() - REQUEST.len()].to_owned();
            let v = self.files.get(path.as_str()).cloned().unwrap_or_default();
            let order = v["order"].as_f64();
            if let Some(item) = self.request(&v, &path, prefix, &stem) {
                found.push((order, stem, item));
            }
        }
        for stem in folders {
            let inner = format!("{prefix}{stem}/");
            let path = format!("{inner}{DEFINITION}");
            let v = self.files.get(path.as_str()).cloned();
            let v = v.unwrap_or_else(|| json!({}));
            let name = name(&v, &stem);
            let mut out = Map::new();
            if let Some(id) = v["id"].as_str() {
                out.insert("id".into(), id.into());
            }
            out.insert("name".into(), name.clone().into());
            if !v["description"].is_null() {
                out.insert("description".into(), text(&v["description"]).into());
            }
            self.report.folders += 1;
            let items = self.items(&inner);
            out.insert("item".into(), items.into());
            self.shared(&v, &mut out, &path);
            let known = ["$kind", "id", "name", "description", "order", "variables"];
            let file = (self::stem(&name, true) != stem).then_some(stem.as_str());
            out.insert("_v3".into(), keep(&v, &known, file, &name, "").into());
            found.push((v["order"].as_f64(), stem, out.into()));
        }
        found.sort_by(|a, b| {
            let key = |o: Option<f64>| o.unwrap_or(f64::INFINITY);
            key(a.0).total_cmp(&key(b.0)).then_with(|| a.1.cmp(&b.1))
        });
        found.into_iter().map(|(_, _, item)| item).collect()
    }

    /// Scripts and auth, which collections and folders have in common.
    fn shared(&mut self, v: &Value, out: &mut Map<String, Value>, path: &str) {
        if let Some(auth) = self.auth(&v["auth"], path) {
            out.insert("auth".into(), auth);
        }
        let events = self.events(&v["scripts"], path);
        if !events.is_empty() {
            out.insert("event".into(), events.into());
        }
    }

    fn auth(&mut self, auth: &Value, path: &str) -> Option<Value> {
        let auth = match auth {
            Value::Array(list) => {
                if list.len() > 1 {
                    self.warn(path, "only the first of several auth settings is used");
                }
                list.first()?
            }
            one => one,
        };
        let kind = auth["type"].as_str().filter(|k| *k != "inherit")?;
        if kind == "noauth" {
            return Some(json!({"type": kind}));
        }
        let entry = |v: Value| {
            let kind = match &v["value"] {
                Value::String(_) => "string",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                _ => "any",
            };
            json!({"key": v["key"], "value": v["value"], "type": kind})
        };
        let list = entries(&auth["credentials"]).into_iter().map(entry);
        Some(json!({"type": kind, kind: list.collect::<Vec<_>>()}))
    }

    fn events(&mut self, scripts: &Value, path: &str) -> Vec<Value> {
        let mut out: Vec<Value> = vec![];
        for s in scripts.as_array().into_iter().flatten() {
            let kind = s["type"].as_str().unwrap_or_default();
            let listen = match kind.trim_start_matches("http:") {
                "beforeRequest" | "beforeQuery" => "prerequest",
                "afterResponse" => "test",
                _ => {
                    self.warn(path, format!("the script {kind} is not used"));
                    continue;
                }
            };
            if out.iter().any(|e| e["listen"] == listen) {
                self.warn(path, format!("only one script {kind} is allowed; all run"));
            }
            let code = text(&s["code"]);
            let exec: Vec<_> = code.split('\n').collect();
            let mut script = json!({"type": "text/javascript", "exec": exec});
            for extra in ["packages", "requests"] {
                if !s[extra].is_null() {
                    script[extra] = s[extra].clone();
                }
            }
            out.push(json!({"listen": listen, "script": script}));
        }
        out
    }

    fn request(&mut self, v: &Value, path: &str, prefix: &str, stem: &str) -> Option<Value> {
        let kind = v["$kind"].as_str().unwrap_or("http-request");
        if !matches!(kind, "http-request" | "graphql-request") {
            self.warn(path, format!("{kind} is left as it is and not shown"));
            return None;
        }
        self.report.requests += 1;
        let name = name(v, stem);
        let mut out = Map::new();
        if let Some(id) = v["id"].as_str() {
            out.insert("id".into(), id.into());
        }
        out.insert("name".into(), name.clone().into());
        let events = self.events(&v["scripts"], path);
        if !events.is_empty() {
            out.insert("event".into(), events.into());
        }
        if let Some(settings) = v["settings"].as_object() {
            let mut settings = settings.clone();
            if let Some(Value::Array(off)) = settings.get("disabledSystemHeaders") {
                let off: Map<_, _> = off.iter().map(|h| (text(h), true.into())).collect();
                settings.insert("disabledSystemHeaders".into(), off.into());
            }
            out.insert("protocolProfileBehavior".into(), settings.into());
        }
        let mut request = read_message(v);
        if kind == "graphql-request" {
            request["method"] = "POST".into();
            let mut content = json!({"query": text(&v["query"])});
            if !v["variables"].is_null() {
                content["variables"] = v["variables"].clone();
            }
            request["body"] = json!({"mode": "graphql", "graphql": content});
        }
        if let Some(auth) = self.auth(&v["auth"], path) {
            request["auth"] = auth;
        }
        if !v["description"].is_null() {
            request["description"] = text(&v["description"]).into();
        }
        out.insert("request".into(), request);
        out.insert(
            "response".into(),
            self.examples(&format!("{prefix}.resources/{stem}.resources/examples/"))
                .into(),
        );
        let mut known = vec![
            "$kind",
            "id",
            "name",
            "description",
            "order",
            "url",
            "method",
            "headers",
            "queryParams",
            "pathVariables",
            "body",
            "auth",
            "settings",
            "scripts",
            "examples",
        ];
        if kind == "graphql-request" {
            known.extend(["query", "variables"]);
        }
        let file = (self::stem(&name, false) != stem).then_some(stem);
        out.insert("_v3".into(), keep(v, &known, file, &name, "").into());
        Some(out.into())
    }

    fn examples(&mut self, folder: &str) -> Vec<Value> {
        let mut found = vec![];
        for (path, v) in &self.files {
            let Some(stem) = path
                .strip_prefix(folder)
                .and_then(|p| p.strip_suffix(EXAMPLE))
                .filter(|s| !s.contains('/'))
            else {
                continue;
            };
            let name = name(v, stem);
            let response = &v["response"];
            let body = &response["body"];
            let mut out = json!({
                "name": name,
                "originalRequest": read_message(&v["request"]),
                "status": text(&response["statusText"]),
                "code": response["statusCode"],
                "_postman_previewlanguage": body["type"],
                "header": read_pairs(&response["headers"]),
                "cookie": [],
                "body": text(&body["content"]),
            });
            let known = ["$kind", "name", "request", "response", "order"];
            let file = (self::stem(&name, false) != stem).then_some(stem);
            out["_v3"] = keep(v, &known, file, &name, "").into();
            found.push((v["order"].as_f64().unwrap_or(f64::INFINITY), stem, out));
        }
        found.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        found.into_iter().map(|(_, _, v)| v).collect()
    }
}

/// What v2.1 has no place for, see the top of this file.
fn keep(
    v: &Value,
    known: &[&str],
    file: Option<&str>,
    name: &str,
    prefix: &str,
) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(file) = file {
        out.insert("file".into(), format!("{prefix}{file}").into());
        out.insert("name".into(), name.into());
    }
    if v["order"].is_number() && known.contains(&"order") {
        out.insert("order".into(), v["order"].clone());
    }
    let shared = ["auth", "scripts"];
    let unknown = v.as_object().into_iter().flatten();
    let unknown =
        unknown.filter(|(k, _)| !known.contains(&k.as_str()) && !shared.contains(&k.as_str()));
    let unknown: Map<_, _> = unknown.map(|(k, v)| (k.clone(), v.clone())).collect();
    if !unknown.is_empty() {
        out.insert("fields".into(), unknown.into());
    }
    out
}

fn name(v: &Value, stem: &str) -> String {
    match &v["name"] {
        Value::Null => stem.to_owned(),
        name => text(name),
    }
}

/// A list of `{key, value}`, or an object of keys and values, as a list.
fn entries(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(list) => list.iter().filter(|v| v.is_object()).cloned().collect(),
        Value::Object(m) => {
            let entry = |(k, v): (&String, &Value)| json!({"key": k, "value": v});
            m.iter().map(entry).collect()
        }
        _ => vec![],
    }
}

fn read_pairs(v: &Value) -> Vec<Value> {
    pairs(&entries(v).into())
}

fn read_message(v: &Value) -> Value {
    let address = text(&v["url"]);
    let mut url = Url::parse(&address).to_value();
    url["raw"] = address.into();
    if !v["queryParams"].is_null() {
        let query = read_pairs(&v["queryParams"]);
        if query.is_empty() {
            url.as_object_mut().map(|m| m.shift_remove("query"));
        } else {
            url["query"] = query.into();
        }
    }
    let variables = read_pairs(&v["pathVariables"]);
    if !variables.is_empty() {
        url["variable"] = variables.into();
    }
    let method = v["method"].as_str().unwrap_or("GET");
    let mut out = json!({"method": method, "header": read_pairs(&v["headers"]), "url": url});
    let (kind, content) = (v["body"]["type"].as_str(), &v["body"]["content"]);
    let body = match kind {
        None | Some("none") => return out,
        Some("urlencoded") => json!({"mode": "urlencoded", "urlencoded": read_pairs(content)}),
        Some("formdata") => json!({"mode": "formdata", "formdata": content}),
        Some("file") => json!({"mode": "file", "file": content}),
        Some("graphql") => json!({"mode": "graphql", "graphql": content}),
        Some(language) => json!({"mode": "raw", "raw": text(content),
            "options": {"raw": {"language": language}}}),
    };
    out["body"] = body;
    out
}

// ---- Text and YAML

fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn lines(v: &Value) -> String {
    match v {
        Value::Array(list) => list.iter().map(text).collect::<Vec<_>>().join("\n"),
        other => text(other),
    }
}

/// A description is a string or an object with `content`.
fn describe(v: &Value) -> String {
    match v {
        Value::Object(_) => text(&v["content"]),
        other => text(other),
    }
}

fn document(fields: &Map<String, Value>) -> String {
    let mut out = String::new();
    write_fields(fields, 0, &mut out);
    out
}

fn write_fields(fields: &Map<String, Value>, indent: usize, out: &mut String) {
    for (i, (key, value)) in fields.iter().enumerate() {
        if i > 0 || out.ends_with('\n') || out.is_empty() {
            let _ = write!(out, "{:indent$}", "");
        }
        out.push_str(&scalar(key));
        out.push(':');
        write_value(value, indent, out);
    }
}

/// Everything after `key:` or `-`, including the end of the line.
fn write_value(value: &Value, indent: usize, out: &mut String) {
    match value {
        Value::Object(m) if !m.is_empty() => {
            out.push('\n');
            write_fields(m, indent + 2, out);
        }
        Value::Array(list) if !list.is_empty() => {
            out.push('\n');
            for v in list {
                let _ = write!(out, "{:1$}-", "", indent + 2);
                match v {
                    Value::Object(m) if !m.is_empty() => {
                        out.push(' ');
                        write_fields(m, indent + 4, out);
                    }
                    v => write_value(v, indent + 2, out),
                }
            }
        }
        Value::String(s) => match block(s, indent + 2) {
            Some(block) => out.push_str(&block),
            None => {
                let _ = writeln!(out, " {}", scalar(s));
            }
        },
        // Numbers, booleans, null and empty lists look the same in JSON.
        other => {
            let _ = writeln!(out, " {other}");
        }
    }
}

/// Text with several lines, in a form that is easy to read and to compare. Unusual text is left
/// to [`scalar`], which can hold anything.
fn block(s: &str, indent: usize) -> Option<String> {
    let body = s.trim_end_matches('\n');
    let odd = |c: char| {
        (c.is_control() && c != '\n') || matches!(c, '\u{feff}' | '\u{2028}' | '\u{2029}')
    };
    if !s.contains('\n') || body.trim().is_empty() || s.contains(odd) {
        return None;
    }
    // The first line decides how far the others are moved.
    if body.starts_with([' ', '\n']) {
        return None;
    }
    let end = match s.len() - body.len() {
        0 => "-",
        1 => "",
        _ => "+",
    };
    let mut out = format!(" |{end}\n");
    let text = s.strip_suffix('\n').unwrap_or(s);
    for line in text.split('\n') {
        match line {
            "" => out.push('\n'),
            line => {
                let _ = writeln!(out, "{:indent$}{line}", "");
            }
        }
    }
    Some(out)
}

/// One line of text, in quotes unless it surely stays text without them.
fn scalar(s: &str) -> String {
    let first = |c: char| c.is_alphabetic() || matches!(c, '/' | '_' | '$' | '.');
    let fine = |c: char| c.is_alphanumeric() || " _-./:?=&()+,;$~^<>|\\'#*!".contains(c);
    let word = s.to_lowercase();
    let special = [
        "true", "false", "null", "yes", "no", "on", "off", "y", "n", ".inf", ".nan", "...",
    ];
    let plain = s.starts_with(first)
        && s.chars().all(fine)
        && !s.ends_with([' ', ':'])
        && !s.contains(": ")
        && !s.contains(" #")
        && !special.contains(&word.as_str())
        // `.5` is a number.
        && !(s.starts_with('.') && s[1..].starts_with(|c: char| c.is_ascii_digit()));
    match plain {
        true => s.to_owned(),
        // JSON strings are also YAML, once the few characters that only YAML treats specially
        // are escaped.
        false => {
            let mut out = String::new();
            for c in Value::from(s).to_string().chars() {
                match c {
                    '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}' | '\u{feff}' => {
                        let _ = write!(out, "\\u{:04x}", c as u32);
                    }
                    c => out.push(c),
                }
            }
            out
        }
    }
}
