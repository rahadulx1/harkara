//! Iteration data for the collection runner.

use serde_json::{json, Map, Value};

/// Reads rows from a JSON array or from CSV with a header row.
pub fn parse_data(text: &str) -> Result<Vec<Value>, String> {
    let text = text.trim_start_matches('\u{feff}');
    match serde_json::from_str(text) {
        Ok(Value::Array(rows)) => return Ok(rows),
        Ok(Value::Object(_)) => return Err("the data must be a JSON array".into()),
        _ => {}
    }
    let mut rows = csv(text).into_iter();
    let header = rows.next().unwrap_or_default();
    let object = |row: Vec<Value>| {
        let name = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
        Value::Object(header.iter().map(name).zip(row).collect::<Map<_, _>>())
    };
    Ok(rows.map(object).collect())
}

/// Parses CSV. Bare numbers become numbers and quoted ones stay text, as in Newman.
fn csv(text: &str) -> Vec<Vec<Value>> {
    let mut rows = vec![];
    let mut row = vec![];
    let (mut field, mut quoted, mut inside) = (String::new(), false, false);
    let mut chars = text.chars().peekable();
    loop {
        let c = chars.next();
        match c {
            Some('"') if inside && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            Some('"') if inside => inside = false,
            Some(c) if inside => field.push(c),
            Some('"') if field.trim().is_empty() && !quoted => {
                field.clear();
                (quoted, inside) = (true, true);
            }
            Some(',' | '\n') | None => {
                let text = std::mem::take(&mut field);
                if c == Some(',') || !row.is_empty() || quoted || !text.trim().is_empty() {
                    row.push(if quoted {
                        json!(text)
                    } else {
                        number_or_text(text.trim())
                    });
                }
                quoted = false;
                if c != Some(',') && !row.is_empty() {
                    rows.push(std::mem::take(&mut row));
                }
                if c.is_none() {
                    return rows;
                }
            }
            Some(c) if quoted && c.is_whitespace() => {}
            Some(c) => field.push(c),
        }
    }
}

fn number_or_text(s: &str) -> Value {
    if !s
        .bytes()
        .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b))
    {
        return json!(s);
    }
    match (s.parse::<i64>(), s.parse::<f64>()) {
        (Ok(n), _) => json!(n),
        (_, Ok(n)) if n.is_finite() => json!(n),
        _ => json!(s),
    }
}
