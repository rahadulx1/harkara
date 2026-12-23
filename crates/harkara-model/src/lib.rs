//! Core collection types. No I/O.
//!
//! Collections are kept as the JSON they were read from, so fields this version does not know
//! survive an import and export. [`Request`] and friends are normalized, read-only views that
//! accept every variation Postman has produced.

mod request;
pub mod url;

pub use request::{graphql_body, Auth, Body, BodyMode, FormPart, KeyValue, Request, Script};
use serde_json::{Map, Value};

pub type Fields = Map<String, Value>;

#[derive(Debug, Clone, PartialEq)]
pub struct Collection {
    /// Every field except the children. `item` is a null placeholder so key order is kept.
    pub fields: Fields,
    pub items: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Folder(Folder),
    Request(RequestItem),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Folder {
    pub fields: Fields,
    pub items: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RequestItem {
    pub fields: Fields,
}

fn take_items(fields: &mut Fields) -> Option<Vec<Node>> {
    let slot = fields.get_mut("item")?;
    if !slot.is_array() {
        return None;
    }
    let Value::Array(items) = slot.take() else {
        unreachable!()
    };
    Some(items.into_iter().map(Node::from_value).collect())
}

fn put_items(fields: &Fields, items: &[Node]) -> Value {
    let mut out = fields.clone();
    out.insert("item".into(), items.iter().map(Node::to_value).collect());
    Value::Object(out)
}

fn text(fields: &Fields, key: &str) -> String {
    fields
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn scripts(fields: &Fields, listen: &str) -> Vec<Script> {
    let events = fields.get("event").and_then(Value::as_array);
    events
        .into_iter()
        .flatten()
        .filter_map(|e| Script::from_event(e, listen))
        .collect()
}

impl Collection {
    pub fn new(name: &str) -> Self {
        let info = serde_json::json!({"name": name});
        Self {
            fields: Map::from_iter([("info".into(), info), ("item".into(), Value::Null)]),
            items: vec![],
        }
    }

    /// Returns `None` when the value has no `item` array.
    pub fn from_value(value: Value) -> Option<Self> {
        let Value::Object(mut fields) = value else {
            return None;
        };
        let items = take_items(&mut fields)?;
        Some(Self { fields, items })
    }

    pub fn to_value(&self) -> Value {
        put_items(&self.fields, &self.items)
    }

    pub fn name(&self) -> &str {
        self.fields
            .get("info")
            .and_then(|i| i["name"].as_str())
            .unwrap_or_default()
    }

    pub fn auth(&self) -> Option<Auth> {
        self.fields.get("auth").and_then(Auth::from_value)
    }

    pub fn variables(&self) -> &Value {
        self.fields.get("variable").unwrap_or(&Value::Null)
    }

    pub fn scripts(&self, listen: &str) -> Vec<Script> {
        scripts(&self.fields, listen)
    }
}

impl Node {
    pub fn from_value(value: Value) -> Self {
        let mut fields = match value {
            Value::Object(f) => f,
            other => Map::from_iter([("request".into(), other)]),
        };
        match take_items(&mut fields) {
            Some(items) => Node::Folder(Folder { fields, items }),
            None => Node::Request(RequestItem { fields }),
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Node::Folder(f) => put_items(&f.fields, &f.items),
            Node::Request(r) => Value::Object(r.fields.clone()),
        }
    }

    pub fn fields(&self) -> &Fields {
        match self {
            Node::Folder(f) => &f.fields,
            Node::Request(r) => &r.fields,
        }
    }

    pub fn name(&self) -> String {
        text(self.fields(), "name")
    }
}

impl Folder {
    pub fn name(&self) -> String {
        text(&self.fields, "name")
    }

    pub fn auth(&self) -> Option<Auth> {
        self.fields.get("auth").and_then(Auth::from_value)
    }

    pub fn scripts(&self, listen: &str) -> Vec<Script> {
        scripts(&self.fields, listen)
    }
}

impl RequestItem {
    pub fn new(name: &str, request: &Request) -> Self {
        let name = Value::String(name.into());
        Self {
            fields: Map::from_iter([
                ("name".into(), name),
                ("request".into(), request.to_value()),
            ]),
        }
    }

    pub fn id(&self) -> String {
        let id = text(&self.fields, "id");
        if id.is_empty() {
            text(&self.fields, "_postman_id")
        } else {
            id
        }
    }

    pub fn name(&self) -> String {
        text(&self.fields, "name")
    }

    pub fn scripts(&self, listen: &str) -> Vec<Script> {
        scripts(&self.fields, listen)
    }

    pub fn request(&self) -> Request {
        Request::from_value(self.fields.get("request").unwrap_or(&Value::Null))
    }

    /// `protocolProfileBehavior`, or null.
    pub fn behavior(&self) -> &Value {
        self.fields
            .get("protocolProfileBehavior")
            .unwrap_or(&Value::Null)
    }
}
