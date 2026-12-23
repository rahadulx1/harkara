use crate::{url::Url, Fields};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub method: String,
    pub url: Url,
    pub headers: Vec<KeyValue>,
    pub body: Option<Body>,
    pub auth: Option<Auth>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Body {
    pub mode: BodyMode,
    /// `options.raw.language`
    pub language: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BodyMode {
    Raw(String),
    UrlEncoded(Vec<KeyValue>),
    FormData(Vec<FormPart>),
    File {
        src: Option<String>,
        content: Option<String>,
    },
    GraphQl(Fields),
    /// A mode this version does not know.
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FormPart {
    pub key: String,
    pub value: String,
    pub is_file: bool,
    pub src: Vec<String>,
    pub content_type: Option<String>,
    pub file_name: Option<String>,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Auth {
    pub kind: String,
    pub params: Fields,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub id: Option<String>,
    pub source: String,
    /// The event as stored, for the sandbox.
    pub event: Value,
}

fn string(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

/// Text of any scalar; missing and null become empty.
fn loose(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn is_disabled(v: &Value) -> bool {
    v["disabled"].as_bool() == Some(true)
}

impl KeyValue {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            disabled: false,
        }
    }

    fn from_value(v: &Value) -> Option<Self> {
        v.is_object().then(|| Self {
            key: loose(&v["key"]),
            value: loose(&v["value"]),
            disabled: is_disabled(v),
        })
    }

    /// Accepts an array of entries, an object, or `Name: value` lines.
    pub fn list(v: &Value) -> Vec<Self> {
        match v {
            Value::Array(a) => a
                .iter()
                .flat_map(|e| match e {
                    Value::String(_) => Self::list(e),
                    _ => Self::from_value(e).into_iter().collect(),
                })
                .collect(),
            Value::Object(m) => m.iter().map(|(k, v)| Self::new(k, loose(v))).collect(),
            Value::String(s) => s
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| {
                    let (k, v) = l.split_once(':').unwrap_or((l, ""));
                    Self::new(k.trim(), v.trim())
                })
                .collect(),
            _ => vec![],
        }
    }

    fn to_value(&self) -> Value {
        let mut v = json!({"key": self.key, "value": self.value});
        if self.disabled {
            v["disabled"] = true.into();
        }
        v
    }
}

impl FormPart {
    fn from_value(v: &Value) -> Option<Self> {
        let src = match &v["src"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) => a.iter().filter_map(string).collect(),
            _ => vec![],
        };
        v.is_object().then(|| Self {
            key: loose(&v["key"]),
            value: loose(&v["value"]),
            is_file: v["type"] == "file",
            src,
            content_type: string(&v["contentType"]).filter(|s| !s.is_empty()),
            file_name: string(&v["fileName"]),
            disabled: is_disabled(v),
        })
    }

    fn to_value(&self) -> Value {
        let mut v = json!({"key": self.key});
        if self.is_file {
            v["type"] = "file".into();
            v["src"] = match self.src.as_slice() {
                [one] => one.as_str().into(),
                many => many.into(),
            };
        } else {
            v["value"] = self.value.as_str().into();
            v["type"] = "text".into();
        }
        if let Some(c) = &self.content_type {
            v["contentType"] = c.as_str().into();
        }
        if let Some(n) = &self.file_name {
            v["fileName"] = n.as_str().into();
        }
        if self.disabled {
            v["disabled"] = true.into();
        }
        v
    }
}

impl Body {
    pub fn raw(text: impl Into<String>) -> Self {
        Self {
            mode: BodyMode::Raw(text.into()),
            language: None,
        }
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        if is_disabled(v) {
            return None;
        }
        let mode = v["mode"].as_str()?;
        let content = &v[mode];
        let mode = match mode {
            "raw" => BodyMode::Raw(loose(content)),
            "urlencoded" => match content {
                Value::String(s) => BodyMode::UrlEncoded(
                    s.split('&')
                        .filter(|p| !p.is_empty())
                        .map(|p| p.split_once('=').unwrap_or((p, "")))
                        .map(|(k, v)| KeyValue::new(k, v))
                        .collect(),
                ),
                _ => BodyMode::UrlEncoded(KeyValue::list(content)),
            },
            "formdata" => BodyMode::FormData(
                content
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(FormPart::from_value)
                    .collect(),
            ),
            "file" => BodyMode::File {
                src: string(content).or_else(|| string(&content["src"])),
                content: string(&content["content"]),
            },
            "graphql" => BodyMode::GraphQl(content.as_object().cloned().unwrap_or_default()),
            other => BodyMode::Other(other.to_owned()),
        };
        Some(Self {
            mode,
            language: string(&v["options"]["raw"]["language"]),
        })
    }

    pub fn to_value(&self) -> Value {
        let mut v = match &self.mode {
            BodyMode::Raw(s) => json!({"mode": "raw", "raw": s}),
            BodyMode::UrlEncoded(p) => {
                json!({"mode": "urlencoded", "urlencoded": p.iter().map(KeyValue::to_value).collect::<Vec<_>>()})
            }
            BodyMode::FormData(p) => {
                json!({"mode": "formdata", "formdata": p.iter().map(FormPart::to_value).collect::<Vec<_>>()})
            }
            BodyMode::File { src, content } => {
                let mut f = json!({"src": src});
                if let Some(c) = content {
                    f["content"] = c.as_str().into();
                }
                json!({"mode": "file", "file": f})
            }
            BodyMode::GraphQl(m) => json!({"mode": "graphql", "graphql": m}),
            BodyMode::Other(m) => json!({"mode": m}),
        };
        if let Some(l) = &self.language {
            v["options"] = json!({"raw": {"language": l}});
        }
        v
    }
}

impl Auth {
    pub fn new(kind: &str, params: &[(&str, &str)]) -> Self {
        let params = params
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        Self {
            kind: kind.into(),
            params,
        }
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        let kind = v["type"].as_str()?;
        let params = match &v[kind] {
            Value::Object(m) => m.clone(),
            Value::Array(a) => a
                .iter()
                .filter_map(|p| Some((p["key"].as_str()?.to_owned(), p["value"].clone())))
                .collect(),
            _ => Map::new(),
        };
        Some(Self {
            kind: kind.to_owned(),
            params,
        })
    }

    pub fn to_value(&self) -> Value {
        json!({"type": self.kind, self.kind.as_str(): Self::entries(&self.params)})
    }

    /// The v2.1 array form.
    pub fn entries(params: &Fields) -> Value {
        let kind = |v: &Value| match v {
            Value::String(_) => "string",
            Value::Bool(_) => "boolean",
            _ => "any",
        };
        params
            .iter()
            .map(|(k, v)| json!({"key": k, "value": v, "type": kind(v)}))
            .collect()
    }

    /// Text of a parameter; empty when missing.
    pub fn get(&self, key: &str) -> String {
        self.params.get(key).map(loose).unwrap_or_default()
    }

    pub fn flag(&self, key: &str) -> bool {
        self.get(key) == "true"
    }
}

impl Script {
    pub(crate) fn from_event(e: &Value, listen: &str) -> Option<Self> {
        if e["listen"] != listen || is_disabled(e) {
            return None;
        }
        let source = match &e["script"] {
            Value::String(s) => s.clone(),
            script => match &script["exec"] {
                Value::String(s) => s.clone(),
                Value::Array(a) => a.iter().map(loose).collect::<Vec<_>>().join("\n"),
                _ => return None,
            },
        };
        (!source.trim().is_empty()).then(|| Self {
            id: string(&e["script"]["id"]),
            source,
            event: e.clone(),
        })
    }
}

impl Request {
    pub fn from_value(v: &Value) -> Self {
        let url = if v.is_string() { v } else { &v["url"] };
        let method = v["method"]
            .as_str()
            .filter(|m| !m.is_empty())
            .unwrap_or("GET");
        Self {
            method: method.to_uppercase(),
            url: Url::from_value(url),
            headers: KeyValue::list(&v["header"]),
            body: Body::from_value(&v["body"]),
            auth: Auth::from_value(&v["auth"]),
        }
    }

    pub fn to_value(&self) -> Value {
        let mut v = json!({
            "method": self.method,
            "header": self.headers.iter().map(KeyValue::to_value).collect::<Vec<_>>(),
        });
        if let Some(a) = &self.auth {
            v["auth"] = a.to_value();
        }
        if let Some(b) = &self.body {
            v["body"] = b.to_value();
        }
        v["url"] = self.url.to_value();
        v
    }

    /// The last enabled header with this name, which is the one Postman uses.
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut found = self.headers.iter().rev();
        found
            .find(|h| !h.disabled && h.key.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
}

/// The JSON Postman sends for a GraphQL body. String variables are inserted unparsed, so invalid
/// JSON reaches the server as typed.
pub fn graphql_body(fields: &Fields) -> String {
    let mut parts = vec![];
    let variables = &fields.get("variables").cloned().unwrap_or_default();
    for key in ["query", "operationName"] {
        match fields.get(key) {
            Some(v) if v.is_string() || !variables.is_string() => {
                parts.push(format!("\"{key}\":{v}"))
            }
            _ => {}
        }
    }
    match variables {
        Value::String(s) if s.is_empty() => {}
        Value::String(s) => parts.push(format!("\"variables\":{s}")),
        Value::Null if !fields.contains_key("variables") => {}
        v => parts.push(format!("\"variables\":{v}")),
    }
    format!("{{{}}}", parts.join(","))
}
