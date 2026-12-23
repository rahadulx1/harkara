//! HAR 1.2, as browsers export it.

use super::{array, raw_body, text, url, Draft};
use harkara_model::url::Url;
use serde_json::{json, Value};

/// Set by the client for each request.
const AUTOMATIC: [&str; 4] = ["host", "content-length", "connection", "accept-encoding"];

pub(super) fn read(v: &Value) -> Draft {
    let mut draft = Draft {
        name: "HAR import".into(),
        ..Default::default()
    };
    for entry in array(&v["log"]["entries"]) {
        let r = &entry["request"];
        let (method, address) = (text(&r["method"]), text(&r["url"]));
        let mut headers = vec![];
        for h in array(&r["headers"]) {
            let name = text(&h["name"]);
            if !name.starts_with(':') && !AUTOMATIC.contains(&name.to_lowercase().as_str()) {
                headers.push(json!({"key": name, "value": text(&h["value"])}));
            }
        }
        let mut request =
            json!({"method": method, "header": headers, "url": url(&address, vec![])});
        let post = &r["postData"];
        if post.is_object() {
            let mime = text(&post["mimeType"]);
            let rows = array(&post["params"]).map(|p| {
                let value = decode(&text(&p["value"]));
                json!({"key": decode(&text(&p["name"])), "value": value})
            });
            let rows: Vec<_> = rows.collect();
            request["body"] = if mime.contains("x-www-form-urlencoded") && !rows.is_empty() {
                json!({"mode": "urlencoded", "urlencoded": rows})
            } else if mime.contains("multipart/") && !rows.is_empty() {
                json!({"mode": "formdata", "formdata": rows})
            } else {
                raw_body(text(&post["text"]), &mime)
            };
        }
        let path = address.split(['?', '#']).next().unwrap_or_default();
        let path = Url::parse(path).path.unwrap_or_default().join("/");
        draft
            .items
            .push(json!({"name": format!("{method} /{path}"), "request": request}));
    }
    draft
}

/// Browsers write form fields the way they were sent.
fn decode(s: &str) -> String {
    let mut out = vec![];
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok());
        let hex = hex.and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 2;
            }
            (b'+', _) => out.push(b' '),
            (b, _) => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}
