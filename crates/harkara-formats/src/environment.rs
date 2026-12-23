use crate::ImportError;
use harkara_vars::Scope;
use serde_json::{Map, Value};

/// Whether a list of variables has this key, but only switched off.
pub fn is_disabled(values: &Value, key: &str) -> bool {
    let mut found = values.as_array().into_iter().flatten();
    let mut same = found.by_ref().filter(|v| v["key"] == key).peekable();
    same.peek().is_some() && same.all(|v| v["enabled"] == false || v["disabled"] == true)
}

/// An environment or globals file.
///
/// Local values stay on this machine: they override shared values here and are never exported.
#[derive(Debug, Clone, PartialEq)]
pub struct Environment {
    shared: Value,
    local: Map<String, Value>,
}

impl Environment {
    pub fn from_json(text: &str) -> Result<Self, ImportError> {
        let shared: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
        if !shared["values"].is_array() {
            return Err(ImportError::NotACollection);
        }
        Ok(Self {
            shared,
            local: Map::new(),
        })
    }

    pub fn name(&self) -> &str {
        self.shared["name"].as_str().unwrap_or_default()
    }

    /// A null value hides the shared one.
    pub fn set_local(&mut self, key: &str, value: Value) {
        self.local.insert(key.to_owned(), value);
    }

    /// Enabled variables with local values applied.
    pub fn scope(&self) -> Scope {
        let mut scope = Scope::from_values(&self.shared["values"]);
        for (k, v) in &self.local {
            if is_disabled(&self.shared["values"], k) {
                continue;
            }
            match v {
                Value::Null => scope.unset(k),
                v => scope.set(k, v.clone()),
            }
        }
        scope
    }

    /// Variables marked secret, so an export can warn about them.
    pub fn secret_keys(&self) -> Vec<&str> {
        let values = self.shared["values"].as_array().into_iter().flatten();
        values
            .filter(|v| v["type"] == "secret")
            .filter_map(|v| v["key"].as_str())
            .collect()
    }

    /// Postman's JSON, with shared values only.
    pub fn to_value(&self) -> Value {
        self.shared.clone()
    }
}
