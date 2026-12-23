//! Variable scopes and `{{variable}}` substitution with Postman's rules.

mod dynamic;

use serde_json::{Map, Value};

/// Matches Postman's limit on nested replacement passes.
const MAX_PASSES: usize = 19;

/// Ordered from highest to lowest priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    Local,
    Data,
    Environment,
    Collection,
    Global,
}

impl ScopeKind {
    pub const ALL: [Self; 5] = [
        Self::Local,
        Self::Data,
        Self::Environment,
        Self::Collection,
        Self::Global,
    ];
}

/// Enabled variables of one scope, in order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Scope(Map<String, Value>);

impl Scope {
    /// Reads Postman's `[{key, value, enabled | disabled}]` list.
    pub fn from_values(values: &Value) -> Self {
        let mut scope = Self::default();
        for v in values.as_array().into_iter().flatten() {
            let key = v["key"].as_str().or_else(|| v["id"].as_str());
            let off = v["disabled"] == true || v["enabled"] == false;
            if let (Some(key), false) = (key, off) {
                scope.0.insert(key.to_owned(), v["value"].clone());
            }
        }
        scope
    }

    pub fn from_object(object: Map<String, Value>) -> Self {
        Self(object)
    }

    /// The `[{key, value}]` list the script sandbox expects.
    pub fn to_values(&self) -> Value {
        self.0
            .iter()
            .map(|(k, v)| serde_json::json!({"type": "any", "key": k, "value": v}))
            .collect()
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }

    pub fn set(&mut self, key: &str, value: Value) {
        self.0.insert(key.to_owned(), value);
    }

    pub fn unset(&mut self, key: &str) {
        self.0.shift_remove(key);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.0.iter()
    }

    pub fn as_object(&self) -> &Map<String, Value> {
        &self.0
    }
}

/// How much longer one pass may make a text.
const MAX_GROWTH: usize = 64 << 20;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Variables {
    scopes: [Scope; 5],
    /// Secrets for `{{vault:name}}`. `None` when the request may not use the vault.
    pub vault: Option<Map<String, Value>>,
}

/// JavaScript's string conversion, which is what Postman substitutes.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(a) => a
            .iter()
            .map(|v| {
                if v.is_null() {
                    String::new()
                } else {
                    js_string(v)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        other => other.to_string(),
    }
}

impl Variables {
    pub fn scope(&self, kind: ScopeKind) -> &Scope {
        &self.scopes[kind as usize]
    }

    pub fn scope_mut(&mut self, kind: ScopeKind) -> &mut Scope {
        &mut self.scopes[kind as usize]
    }

    /// Finds a variable and the scope that supplies it.
    pub fn lookup(&self, key: &str) -> Option<(&Value, ScopeKind)> {
        ScopeKind::ALL
            .into_iter()
            .find_map(|k| Some((self.scope(k).get(key)?, k)))
    }

    /// Replaces every `{{name}}`. Unknown names stay as typed.
    pub fn resolve(&self, input: &str) -> String {
        let mut text = input.to_owned();
        for _ in 0..MAX_PASSES {
            match self.pass(&text) {
                Some(next) => text = next,
                None => break,
            }
        }
        text
    }

    /// One pass over the innermost variables, or `None` when there are no `{{...}}` tokens.
    fn pass(&self, text: &str) -> Option<String> {
        let limit = text.len() + MAX_GROWTH;
        let mut out = String::with_capacity(text.len());
        let (mut rest, mut replaced) = (text, false);
        while let Some(start) = rest.find("{{") {
            let body = &rest[start + 2..];
            let end = body.find(['{', '}']).unwrap_or(body.len());
            if !body[end..].starts_with("}}") {
                out.push_str(&rest[..start + 1]);
                rest = &rest[start + 1..];
                continue;
            }
            let name = &body[..end];
            out.push_str(&rest[..start]);
            let secret = name.strip_prefix("vault:");
            let secret = secret.and_then(|n| self.vault.as_ref()?.get(n));
            let value = secret
                .or_else(|| self.lookup(name).map(|(v, _)| v))
                .map(js_string)
                .or_else(|| dynamic::generate(name));
            match value {
                // Variables that contain themselves would fill the memory.
                Some(v) if out.len() + v.len() > limit => return None,
                Some(v) => {
                    out.push_str(&v);
                    replaced = true;
                }
                None => out.push_str(&rest[start..start + end + 4]),
            }
            rest = &body[end + 2..];
        }
        out.push_str(rest);
        replaced.then_some(out)
    }

    /// Resolves every string inside a JSON value. Object keys are left alone.
    pub fn resolve_value(&self, value: &Value) -> Value {
        match value {
            Value::String(s) if s.contains("{{") => Value::String(self.resolve(s)),
            Value::Array(a) => a.iter().map(|v| self.resolve_value(v)).collect(),
            Value::Object(m) => Value::Object(
                m.iter()
                    .map(|(k, v)| (k.clone(), self.resolve_value(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}
