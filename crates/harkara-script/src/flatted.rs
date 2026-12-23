//! The `flatted` JSON format used on the sandbox bridge.
//!
//! A document is an array of values. Strings and containers live in their own slot and are
//! referred to by index, which allows cycles. Console output adds `_N` references to values JSON
//! cannot express; their text is in the last slot.

use serde_json::{Map, Value};

pub fn parse(text: &str) -> serde_json::Result<Value> {
    let slots: Vec<Value> = serde_json::from_str(text)?;
    let mut open = vec![false; slots.len()];
    Ok(match slots.first() {
        Some(root @ Value::String(s)) if s.starts_with('_') && slots.len() > 1 => {
            resolve(root, &slots, &mut open)
        }
        Some(Value::String(s)) => Value::String(s.clone()),
        Some(_) => expand(0, &slots, &mut open),
        None => Value::Null,
    })
}

fn resolve(v: &Value, slots: &[Value], open: &mut Vec<bool>) -> Value {
    let Value::String(reference) = v else {
        return v.clone();
    };
    if let Some(n) = reference.strip_prefix('_') {
        let special = n
            .parse::<usize>()
            .ok()
            .and_then(|n| slots.last()?.get(n)?.as_str());
        return match special.map(|s| (s.chars().next(), s)) {
            Some((Some('u'), _)) => Value::Null,
            Some((Some(kind), s)) => Value::String(s[kind.len_utf8()..].to_owned()),
            _ => Value::Null,
        };
    }
    match reference.parse::<usize>() {
        Ok(i) => expand(i, slots, open),
        Err(_) => Value::Null,
    }
}

/// A slot that is already being expanded is a cycle and becomes null.
fn expand(i: usize, slots: &[Value], open: &mut Vec<bool>) -> Value {
    if i >= slots.len() || open[i] {
        return Value::Null;
    }
    open[i] = true;
    let out = match &slots[i] {
        Value::Array(a) => a.iter().map(|v| resolve(v, slots, open)).collect(),
        Value::Object(m) => m
            .iter()
            .map(|(k, v)| (k.clone(), resolve(v, slots, open)))
            .collect::<Map<_, _>>()
            .into(),
        other => other.clone(),
    };
    open[i] = false;
    out
}

pub fn stringify(value: &Value) -> String {
    let mut slots = vec![];
    place(value, &mut slots);
    Value::Array(slots).to_string()
}

fn place(value: &Value, slots: &mut Vec<Value>) -> usize {
    let index = slots.len();
    slots.push(Value::Null);
    let mut refer = |v: &Value| match v {
        Value::String(_) | Value::Array(_) | Value::Object(_) => {
            Value::String(place(v, slots).to_string())
        }
        other => other.clone(),
    };
    let packed = match value {
        Value::Array(a) => a.iter().map(&mut refer).collect(),
        Value::Object(m) => m
            .iter()
            .map(|(k, v)| (k.clone(), refer(v)))
            .collect::<Map<_, _>>()
            .into(),
        other => other.clone(),
    };
    slots[index] = packed;
    index
}
