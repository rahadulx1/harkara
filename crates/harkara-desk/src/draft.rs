//! An editable request. Saving only touches what changed, so nothing in a file gets lost.

use harkara_formats::curl;
use harkara_model::{url::Url, Auth, Body, BodyMode, KeyValue};
use serde_json::{json, Map, Value};

/// A line of a key-value table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row {
    pub enabled: bool,
    pub key: String,
    /// Or the path, for a file.
    pub value: String,
    pub description: String,
    pub file: bool,
    /// The entry this row was read from.
    source: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BodyKind {
    #[default]
    None,
    Form,
    UrlEncoded,
    Raw,
    Binary,
    GraphQl,
    /// A kind this version cannot edit. It is kept as it is.
    Unknown,
}

impl BodyKind {
    pub const EDITABLE: [(Self, &'static str); 6] = [
        (Self::None, "none"),
        (Self::Form, "form-data"),
        (Self::UrlEncoded, "x-www-form-urlencoded"),
        (Self::Raw, "raw"),
        (Self::Binary, "binary"),
        (Self::GraphQl, "GraphQL"),
    ];

    fn mode(self) -> Option<&'static str> {
        match self {
            Self::Form => Some("formdata"),
            Self::UrlEncoded => Some("urlencoded"),
            Self::Raw => Some("raw"),
            Self::Binary => Some("file"),
            Self::GraphQl => Some("graphql"),
            Self::None | Self::Unknown => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Draft {
    pub name: String,
    pub method: String,
    /// As shown in the URL field, without disabled parameters. Change it with [`Draft::set_url`].
    pub url: String,
    /// Call [`Draft::params_changed`] after editing.
    pub params: Vec<Row>,
    pub path_variables: Vec<Row>,
    pub headers: Vec<Row>,
    pub body: BodyKind,
    pub raw: String,
    /// `json`, `xml`, `html`, `javascript`, `text`, or empty.
    pub language: String,
    pub form: Vec<Row>,
    pub url_encoded: Vec<Row>,
    /// Path of a binary body.
    pub file: String,
    pub query: String,
    pub query_variables: String,
    /// Postman's auth object, or null to inherit.
    auth: Value,
    /// The pre-request script.
    pub before: String,
    /// The post-response script.
    pub after: String,
    /// `protocolProfileBehavior`: request settings such as `followRedirects`.
    pub behavior: Map<String, Value>,
    /// Path variables that left the URL, in case it was only being edited.
    removed_variables: Vec<Row>,
    original: Value,
}

/// Text of a scalar; null is empty.
fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn description(v: &Value) -> String {
    match &v["description"] {
        Value::Object(o) => o.get("content").map(text).unwrap_or_default(),
        other => text(other),
    }
}

fn put(entry: &mut Value, key: &str, new: &str) {
    if text(&entry[key]) != new || entry.get(key).is_none() {
        entry[key] = new.into();
    }
}

fn remove(object: &mut Value, key: &str) {
    if let Some(m) = object.as_object_mut() {
        m.shift_remove(key);
    }
}

impl Row {
    pub fn new(key: &str, value: &str) -> Self {
        Self {
            enabled: true,
            key: key.into(),
            value: value.into(),
            ..Self::default()
        }
    }

    /// An unused table line.
    pub fn is_blank(&self) -> bool {
        self.source.is_null()
            && self.key.is_empty()
            && self.value.is_empty()
            && self.description.is_empty()
    }

    fn read(v: &Value) -> Self {
        let file = v["type"] == "file";
        let value = match &v["src"] {
            Value::Array(a) if file => a.iter().map(text).collect::<Vec<_>>().join("; "),
            src if file => text(src),
            _ => text(&v["value"]),
        };
        Self {
            enabled: v["disabled"] != true,
            key: text(&v["key"]),
            value,
            description: description(v),
            file,
            source: v.clone(),
        }
    }

    fn list(v: &Value) -> Vec<Self> {
        match v {
            Value::Array(a) if a.iter().all(Value::is_object) => a.iter().map(Self::read).collect(),
            Value::Null => vec![],
            other => KeyValue::list(other)
                .into_iter()
                .map(|h| Self {
                    enabled: !h.disabled,
                    ..Self::new(&h.key, &h.value)
                })
                .collect(),
        }
    }

    fn write(&self, is_form: bool) -> Value {
        let mut v = match &self.source {
            Value::Object(_) => self.source.clone(),
            _ => json!({}),
        };
        put(&mut v, "key", &self.key);
        if self.file {
            if Self::read(&v).value != self.value || !v["type"].is_string() {
                v["type"] = "file".into();
                v["src"] = self.value.as_str().into();
                remove(&mut v, "value");
            }
        } else {
            put(&mut v, "value", &self.value);
            if is_form && v["type"] != "text" {
                v["type"] = "text".into();
                remove(&mut v, "src");
            }
        }
        if description(&v) != self.description {
            v["description"] = self.description.as_str().into();
        }
        if self.enabled {
            remove(&mut v, "disabled");
        } else {
            v["disabled"] = true.into();
        }
        v
    }

    fn write_all(rows: &[Self], is_form: bool) -> Value {
        let used = rows.iter().filter(|r| !r.is_blank());
        used.map(|r| r.write(is_form)).collect()
    }

    fn same_text(&self, other: &Self) -> bool {
        self.key == other.key && self.value == other.value
    }
}

/// `key:value` lines, with `//` before disabled ones.
pub fn bulk_text(rows: &[Row]) -> String {
    let used = rows.iter().filter(|r| !r.is_blank());
    let line = |r: &Row| {
        let off = if r.enabled { "" } else { "//" };
        format!("{off}{}:{}", r.key, r.value)
    };
    used.map(line).collect::<Vec<_>>().join("\n")
}

pub fn parse_bulk(text: &str) -> Vec<Row> {
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    lines
        .map(|line| {
            let (enabled, line) = match line.strip_prefix("//") {
                Some(l) => (false, l),
                None => (true, line),
            };
            let (key, value) = line.split_once(':').unwrap_or((line, ""));
            Row {
                enabled,
                ..Row::new(key.trim(), value.trim())
            }
        })
        .collect()
}

/// Query parameters of a URL as rows. `?a` keeps its missing value in the source.
fn query_rows(url: &Url) -> Vec<Row> {
    let empty = |p: &harkara_model::url::Param| {
        p.key.as_deref().unwrap_or_default().is_empty() && p.value.is_none()
    };
    if url.query.iter().all(empty) {
        return vec![];
    }
    let read = |p: &harkara_model::url::Param| {
        let mut v = json!({"key": p.key, "value": p.value});
        if p.disabled {
            v["disabled"] = true.into();
        }
        Row::read(&v)
    };
    url.query.iter().map(read).collect()
}

/// Puts parsed parameters into the table: disabled rows stay, descriptions follow their row.
fn merge(old: &[Row], new: Vec<Row>) -> Vec<Row> {
    let enabled: Vec<&Row> = old.iter().filter(|r| r.enabled).collect();
    let same = |(a, b): &(&&Row, &Row)| a.same_text(b);
    let start = enabled.iter().zip(&new).take_while(same).count();
    let most = enabled.len().min(new.len()) - start;
    let end = enabled.iter().rev().zip(new.iter().rev()).take(most);
    let end = end.take_while(same).count();
    let (old_end, new_end) = (enabled.len() - end, new.len() - end);

    let mut out = vec![];
    let mut position = 0;
    let extra = |out: &mut Vec<Row>| {
        let first = start + (old_end - start).min(new_end - start);
        out.extend_from_slice(&new[first..new_end]);
    };
    for row in old {
        if !row.enabled {
            out.push(row.clone());
            continue;
        }
        if position == old_end {
            extra(&mut out);
        }
        let found = if position < old_end {
            new[..new_end].get(position)
        } else {
            new.get(position - old_end + new_end)
        };
        if let Some(found) = found {
            let mut row = row.clone();
            if !row.same_text(found) {
                row.key = found.key.clone();
                row.value = found.value.clone();
                if row.source.is_object() {
                    row.source["key"] = found.source["key"].clone();
                    row.source["value"] = found.source["value"].clone();
                } else {
                    row.source = found.source.clone();
                }
            }
            out.push(row);
        }
        position += 1;
    }
    if position == old_end {
        extra(&mut out);
    }
    out
}

fn event_index(item: &Value, listen: &str) -> Option<usize> {
    let events = item["event"].as_array()?;
    events
        .iter()
        .position(|e| e["listen"] == listen && e["disabled"] != true)
}

fn script(item: &Value, listen: &str) -> String {
    let Some(index) = event_index(item, listen) else {
        return String::new();
    };
    let script = &item["event"][index]["script"];
    match if script.is_string() {
        script
    } else {
        &script["exec"]
    } {
        Value::Array(a) => a.iter().map(text).collect::<Vec<_>>().join("\n"),
        other => text(other),
    }
}

fn set_script(item: &mut Value, listen: &str, source: &str) {
    let index = event_index(item, listen);
    if source.is_empty() {
        if let (Some(i), Some(events)) = (index, item["event"].as_array_mut()) {
            events.remove(i);
        }
        return;
    }
    if !item["event"].is_array() {
        item["event"] = json!([]);
    }
    let exec: Vec<&str> = source.split('\n').collect();
    match index {
        Some(i) if item["event"][i]["script"].is_object() => {
            item["event"][i]["script"]["exec"] = exec.into();
        }
        Some(i) => item["event"][i]["script"] = json!({"type": "text/javascript", "exec": exec}),
        None => {
            let event =
                json!({"listen": listen, "script": {"type": "text/javascript", "exec": exec}});
            if let Some(events) = item["event"].as_array_mut() {
                events.push(event);
            }
        }
    }
}

const BEHAVIOR: &str = "protocolProfileBehavior";

impl Draft {
    /// Reads a request item of a collection.
    pub fn from_item(item: &Value) -> Self {
        let request = &item["request"];
        let url_value = if request.is_string() {
            request
        } else {
            &request["url"]
        };
        let mut url = Url::from_value(url_value);
        url.variables.clear();
        let from_table = url_value["query"].as_array();
        let from_table = from_table.filter(|q| q.iter().all(Value::is_object));
        let params = match from_table {
            Some(q) => q.iter().map(Row::read).collect(),
            None => query_rows(&url),
        };
        let method = request["method"].as_str().filter(|m| !m.is_empty());
        let body = &request["body"];
        let kind = match Body::from_value(body).map(|b| b.mode) {
            None => BodyKind::None,
            Some(BodyMode::Raw(_)) => BodyKind::Raw,
            Some(BodyMode::UrlEncoded(_)) => BodyKind::UrlEncoded,
            Some(BodyMode::FormData(_)) => BodyKind::Form,
            Some(BodyMode::File { .. }) => BodyKind::Binary,
            Some(BodyMode::GraphQl(_)) => BodyKind::GraphQl,
            Some(BodyMode::Other(_)) => BodyKind::Unknown,
        };
        let file = &body["file"];
        let mut draft = Self {
            name: text(&item["name"]),
            method: method.unwrap_or("GET").into(),
            url: url.to_string(),
            params,
            path_variables: Row::list(&url_value["variable"]),
            headers: Row::list(&request["header"]),
            body: kind,
            raw: text(&body["raw"]),
            language: text(&body["options"]["raw"]["language"]),
            form: Row::list(&body["formdata"]),
            url_encoded: Row::list(&body["urlencoded"]),
            file: text(if file.is_string() { file } else { &file["src"] }),
            query: text(&body["graphql"]["query"]),
            query_variables: text(&body["graphql"]["variables"]),
            auth: request["auth"].clone(),
            before: script(item, "prerequest"),
            after: script(item, "test"),
            behavior: item[BEHAVIOR].as_object().cloned().unwrap_or_default(),
            removed_variables: vec![],
            original: item.clone(),
        };
        draft.sync_path_variables(&url);
        draft
    }

    /// A draft with unsaved edits, from what was saved and the edited item.
    pub fn restore(original: &Value, edited: &Value) -> Self {
        let mut draft = Self::from_item(edited);
        draft.original = original.clone();
        draft
    }

    /// The item as it was last saved.
    pub fn original(&self) -> &Value {
        &self.original
    }

    /// Takes over a name that was saved elsewhere.
    pub fn rename_saved(&mut self, name: &str) {
        self.name = name.into();
        if self.original.is_object() {
            self.original["name"] = name.into();
        }
    }

    /// The item with the edits applied.
    pub fn to_item(&self) -> Value {
        let base = Self::from_item(&self.original);
        let mut item = match &self.original {
            Value::Object(_) => self.original.clone(),
            _ => json!({}),
        };
        if self.name != base.name {
            item["name"] = self.name.as_str().into();
        }
        let url = self.url != base.url
            || self.params != base.params
            || self.path_variables != base.path_variables;
        let body = self.body_fields() != base.body_fields();
        let headers = self.headers != base.headers;
        let auth = self.auth != base.auth;
        if self.method != base.method || url || headers || body || auth {
            let request = &mut item["request"];
            if !request.is_object() {
                *request = json!({"method": self.method, "header": [], "url": request.take()});
            }
            if self.method != base.method {
                request["method"] = self.method.as_str().into();
            }
            if url {
                self.write_url(&mut request["url"]);
            }
            if headers {
                request["header"] = Row::write_all(&self.headers, false);
            }
            if body {
                self.write_body(request);
            }
            if auth && self.auth.is_null() {
                remove(request, "auth");
            } else if auth {
                let kind = self.auth_kind();
                let mut out = json!({"type": kind});
                if let Some(fields) = self.auth.get(&kind) {
                    out[&kind] = fields.clone();
                }
                request["auth"] = out;
            }
        }
        if self.before != base.before {
            set_script(&mut item, "prerequest", &self.before);
        }
        if self.after != base.after {
            set_script(&mut item, "test", &self.after);
        }
        if self.behavior != base.behavior {
            item[BEHAVIOR] = Value::Object(self.behavior.clone());
            if self.behavior.is_empty() {
                remove(&mut item, BEHAVIOR);
            }
        }
        item
    }

    /// Makes the current state the saved one.
    pub fn mark_saved(&mut self) {
        self.original = self.to_item();
    }

    pub fn is_changed(&self) -> bool {
        let item = self.to_item();
        // A new draft has no original, and an empty item means nothing was typed.
        item != self.original && !(self.original.is_null() && item == json!({}))
    }

    fn write_url(&self, url: &mut Value) {
        let parsed = Url::parse(&self.url).to_value();
        let mut out = url.take();
        if !out.is_object() {
            out = json!({});
        }
        for key in [
            "protocol", "auth", "host", "port", "path", "query", "hash", "variable",
        ] {
            remove(&mut out, key);
        }
        for (k, v) in parsed.as_object().into_iter().flatten() {
            out[k] = v.clone();
        }
        out["raw"] = self.url.as_str().into();
        for (key, rows) in [("query", &self.params), ("variable", &self.path_variables)] {
            out[key] = Row::write_all(rows, false);
            if out[key].as_array().is_some_and(Vec::is_empty) {
                remove(&mut out, key);
            }
        }
        *url = out;
    }

    #[allow(clippy::type_complexity)]
    fn body_fields(&self) -> (BodyKind, [&str; 5], &[Row], &[Row]) {
        let texts = [
            &self.raw,
            &self.language,
            &self.file,
            &self.query,
            &self.query_variables,
        ];
        (
            self.body,
            texts.map(String::as_str),
            &self.form,
            &self.url_encoded,
        )
    }

    fn write_body(&self, request: &mut Value) {
        let old = request["body"].take();
        let mut body = if old.is_object() { old } else { json!({}) };
        let active = |kind| self.body == kind;
        if active(BodyKind::Raw) || !self.raw.is_empty() {
            put(&mut body, "raw", &self.raw);
        }
        if text(&body["options"]["raw"]["language"]) != self.language {
            body["options"]["raw"]["language"] = self.language.as_str().into();
        } else if body["options"].is_null() {
            remove(&mut body, "options");
        }
        for (kind, rows) in [
            (BodyKind::Form, &self.form),
            (BodyKind::UrlEncoded, &self.url_encoded),
        ] {
            let mode = kind.mode().unwrap_or_default();
            if active(kind) || !rows.is_empty() {
                body[mode] = Row::write_all(rows, kind == BodyKind::Form);
            }
        }
        if active(BodyKind::Binary) || !self.file.is_empty() {
            if !body["file"].is_object() {
                body["file"] = json!({});
            }
            put(&mut body["file"], "src", &self.file);
        }
        if active(BodyKind::GraphQl) || !self.query.is_empty() || !self.query_variables.is_empty() {
            if !body["graphql"].is_object() {
                body["graphql"] = json!({});
            }
            put(&mut body["graphql"], "query", &self.query);
            put(&mut body["graphql"], "variables", &self.query_variables);
        }
        match self.body.mode() {
            Some(mode) => {
                body["mode"] = mode.into();
                remove(&mut body, "disabled");
            }
            None if self.body == BodyKind::Unknown => {}
            // Keep the content, so choosing "none" is not a way to lose it.
            None => {
                body["disabled"] = true.into();
                if !body["mode"].is_string() {
                    body["mode"] = "raw".into();
                }
            }
        }
        request["body"] = body;
    }

    /// Takes over the text of the URL field and updates the tables.
    pub fn set_url(&mut self, url: &str) {
        self.url = url.into();
        let parsed = Url::parse(url);
        self.params = merge(&self.params, query_rows(&parsed));
        self.sync_path_variables(&parsed);
    }

    /// Updates the URL after the parameter table was edited.
    pub fn params_changed(&mut self) {
        let mut url = Url::parse(&self.url);
        let rows = self.params.iter().filter(|r| r.enabled && !r.is_blank());
        url.query = rows
            .map(|r| {
                let mut p = harkara_model::url::Param::new(&*r.key, &*r.value);
                if r.value.is_empty() && r.source.is_object() && r.source["value"].is_null() {
                    p.value = None;
                }
                p
            })
            .collect();
        self.url = url.to_string();
    }

    fn sync_path_variables(&mut self, url: &Url) {
        let mut known = std::mem::take(&mut self.path_variables);
        known.append(&mut self.removed_variables);
        for name in url.path_variables() {
            if self.path_variables.iter().any(|r| r.key == name) {
                continue;
            }
            let row = match known.iter().position(|r| r.key == name) {
                Some(i) => known.remove(i),
                None => Row::new(name, ""),
            };
            self.path_variables.push(row);
        }
        known.retain(|r| !r.value.is_empty());
        self.removed_variables = known;
    }

    pub fn set_body(&mut self, kind: BodyKind) {
        self.body = kind;
    }

    /// `inherit`, `noauth`, or a Postman auth type.
    pub fn auth_kind(&self) -> String {
        self.auth["type"].as_str().unwrap_or("inherit").into()
    }

    /// Fields of other types stay until the request is saved.
    pub fn set_auth(&mut self, kind: &str) {
        if kind == "inherit" {
            self.auth = Value::Null;
            return;
        }
        if !self.auth.is_object() {
            self.auth = json!({});
        }
        self.auth["type"] = kind.into();
    }

    pub fn auth_field(&self, key: &str) -> String {
        Auth::from_value(&self.auth)
            .map(|a| a.get(key))
            .unwrap_or_default()
    }

    pub fn set_auth_field(&mut self, key: &str, value: &str) {
        let kind = self.auth_kind();
        if kind == "inherit" || self.auth_field(key) == value {
            return;
        }
        let fields = &mut self.auth[&kind];
        if let Some(object) = fields.as_object_mut() {
            object.insert(key.into(), value.into());
            return;
        }
        if !fields.is_array() {
            *fields = json!([]);
        }
        let entries = fields.as_array_mut().into_iter().flatten();
        for entry in entries {
            if entry["key"] == key {
                entry["value"] = value.into();
                return;
            }
        }
        if let Some(entries) = fields.as_array_mut() {
            entries.push(json!({"key": key, "value": value, "type": "string"}));
        }
    }

    /// Replaces the request if `text` is a cURL command. Name and scripts stay.
    pub fn paste(&mut self, text: &str) -> bool {
        let command = text.trim_start();
        if !command.starts_with("curl") || !command[4..].starts_with(char::is_whitespace) {
            return false;
        }
        let Ok(request) = curl::parse(command) else {
            return false;
        };
        let new = Self::from_item(&json!({"request": request.to_value()}));
        *self = Self {
            name: std::mem::take(&mut self.name),
            before: std::mem::take(&mut self.before),
            after: std::mem::take(&mut self.after),
            behavior: std::mem::take(&mut self.behavior),
            original: self.original.take(),
            ..new
        };
        true
    }
}
