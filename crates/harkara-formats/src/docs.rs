//! Documentation of a collection as one Markdown or HTML file. Credentials are left out.

use harkara_model::{url::Url, Collection};
use serde_json::Value;
use std::fmt::Write;

fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// Descriptions are text or an object with `content`.
fn description(v: &Value) -> String {
    let v = &v["description"];
    text(if v.is_object() { &v["content"] } else { v })
}

struct Table {
    title: &'static str,
    rows: Vec<[String; 3]>,
}

struct Request {
    method: String,
    url: String,
    description: String,
    auth: Option<String>,
    tables: Vec<Table>,
    body: Option<String>,
    /// Title and body.
    examples: Vec<(String, String)>,
}

/// Whether a value with this name is probably a credential.
fn is_secret(name: &str) -> bool {
    let name = name.to_lowercase().replace(['-', '_', ' '], "");
    let parts = [
        "authorization",
        "cookie",
        "token",
        "secret",
        "password",
        "passwd",
        "apikey",
        "accesskey",
        "signature",
        "credential",
        "sessionid",
    ];
    name == "key" || name == "auth" || parts.iter().any(|p| name.contains(p))
}

/// Replaces credentials that were typed as headers or parameters. Variables only show their name.
fn hide_secrets(list: &mut Value) {
    for p in list.as_array_mut().into_iter().flatten() {
        let is_variable = p["value"].as_str().is_some_and(|v| v.contains("{{"));
        if is_secret(&text(&p["key"])) && !is_variable && p["value"] != "" {
            p["value"] = "(hidden)".into();
        }
    }
}

fn request(item: &Value) -> Request {
    let r = &item["request"];
    // A request may be written as just its URL.
    let url = if r.is_string() { r } else { &r["url"] };
    let mut url = match url {
        Value::String(_) => Url::from_value(url).to_value(),
        url => url.clone(),
    };
    if let Some(parts) = url.as_object_mut() {
        parts.remove("auth");
        parts.remove("raw");
    }
    hide_secrets(&mut url["query"]);
    let mut headers = r["header"].clone();
    hide_secrets(&mut headers);
    let mut form = match r["body"]["mode"].as_str() {
        Some(mode @ ("formdata" | "urlencoded")) => r["body"][mode].clone(),
        _ => Value::Null,
    };
    hide_secrets(&mut form);
    let table = |title, list: &Value| {
        let rows = list
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["disabled"] != true);
        let row = |p: &Value| {
            let value = if p["type"] == "file" {
                "(file)".into()
            } else {
                text(&p["value"])
            };
            [text(&p["key"]), value, description(p)]
        };
        Table {
            title,
            rows: rows.map(row).collect(),
        }
    };
    let body = &r["body"];
    let mode = body["mode"].as_str().unwrap_or_default();
    let mut tables = vec![
        table("Path variables", &url["variable"]),
        table("Query parameters", &url["query"]),
        table("Headers", &headers),
        table("Form fields", &form),
    ];
    tables.retain(|t| !t.rows.is_empty());
    let content = match mode {
        "raw" => text(&body["raw"]),
        "graphql" => text(&body["graphql"]["query"]),
        _ => String::new(),
    };
    let example = |e: &Value| {
        let code = text(&e["code"]);
        (
            format!("{code} {}", text(&e["name"])).trim().to_owned(),
            text(&e["body"]),
        )
    };
    Request {
        method: r["method"].as_str().unwrap_or("GET").into(),
        url: {
            // Without values, so the text shows `:id` and not one example of it.
            let mut open = url.clone();
            if let Some(o) = open.as_object_mut() {
                o.remove("variable");
            }
            Url::from_value(&open).to_string()
        },
        description: description(if r.is_object() { r } else { item }),
        auth: r["auth"]["type"]
            .as_str()
            .filter(|t| *t != "noauth")
            .map(str::to_owned),
        tables,
        body: Some(content).filter(|c| !c.is_empty()),
        examples: item["response"]
            .as_array()
            .into_iter()
            .flatten()
            .map(example)
            .collect(),
    }
}

/// Keeps text of the collection from starting HTML in the Markdown.
fn inline(s: &str) -> String {
    s.replace('<', "&lt;").replace(['\n', '\r'], " ")
}

fn fence(out: &mut String, content: &str) {
    let mut longest = 0;
    let mut current = 0;
    for c in content.chars() {
        current = if c == '`' { current + 1 } else { 0 };
        longest = longest.max(current);
    }
    let fence = "`".repeat((longest + 1).max(3));
    let _ = write!(out, "{fence}\n{}\n{fence}\n\n", content.trim_end());
}

pub fn markdown(collection: &Collection) -> String {
    let c = collection.to_value();
    let mut out = format!("# {}\n\n", inline(collection.name()));
    paragraph(&mut out, &description(&c["info"]));
    items_markdown(&c["item"], 2, &mut out);
    out
}

fn paragraph(out: &mut String, s: &str) {
    if !s.trim().is_empty() {
        let _ = write!(out, "{}\n\n", s.trim().replace('<', "&lt;"));
    }
}

fn items_markdown(items: &Value, level: usize, out: &mut String) {
    for item in items.as_array().into_iter().flatten() {
        let _ = write!(
            out,
            "{} {}\n\n",
            "#".repeat(level.min(6)),
            inline(&text(&item["name"]))
        );
        if item["item"].is_array() {
            paragraph(out, &description(item));
            items_markdown(&item["item"], level + 1, out);
            continue;
        }
        let r = request(item);
        fence(out, &format!("{} {}", r.method, r.url));
        paragraph(out, &r.description);
        if let Some(auth) = &r.auth {
            let _ = write!(out, "Auth: {}\n\n", inline(auth));
        }
        for t in &r.tables {
            let _ = write!(
                out,
                "**{}**\n\n| Name | Value | Description |\n|---|---|---|\n",
                t.title
            );
            for row in &t.rows {
                let cells = row.iter().map(|c| inline(c).replace('|', "\\|"));
                let _ = writeln!(out, "| {} |", cells.collect::<Vec<_>>().join(" | "));
            }
            out.push('\n');
        }
        if let Some(body) = &r.body {
            out.push_str("**Body**\n\n");
            fence(out, body);
        }
        for (name, body) in &r.examples {
            let _ = write!(out, "**Example: {}**\n\n", inline(name));
            fence(out, body);
        }
    }
}

fn escape(s: &str) -> String {
    let s = s.replace('&', "&amp;").replace('<', "&lt;");
    s.replace('>', "&gt;").replace('"', "&quot;")
}

const CSS: &str = ":root{color-scheme:light dark}body{font:16px/1.5 system-ui;margin:0;display:flex}nav{width:280px;height:100vh;overflow:auto;position:sticky;top:0;padding:1rem;box-sizing:border-box;border-right:1px solid #8884}nav a{display:block;color:inherit;text-decoration:none;padding:.15rem 0}main{flex:1;min-width:0;max-width:900px;padding:1rem 2rem}pre{background:#8882;padding:.75rem;border-radius:6px;overflow:auto}table{border-collapse:collapse;width:100%}td,th{border:1px solid #8884;padding:.3rem .6rem;text-align:left;overflow-wrap:anywhere}.d{white-space:pre-wrap}b.m{font:600 .8em ui-monospace,monospace}@media(max-width:700px){nav{display:none}}";

pub fn html(collection: &Collection) -> String {
    let c = collection.to_value();
    let title = escape(collection.name());
    let (mut nav, mut main) = (String::new(), String::new());
    items_html(&c["item"], 2, &mut 0, &mut nav, &mut main);
    let about = escape(&description(&c["info"]));
    format!("<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>{title}</title><style>{CSS}</style></head><body>\n<nav>{nav}</nav>\n<main><h1>{title}</h1>\n<p class=\"d\">{about}</p>\n{main}</main></body></html>\n")
}

fn items_html(items: &Value, level: usize, count: &mut usize, nav: &mut String, out: &mut String) {
    let h = level.min(6);
    for item in items.as_array().into_iter().flatten() {
        let name = escape(&text(&item["name"]));
        if item["item"].is_array() {
            let _ = write!(nav, "<p><strong>{name}</strong></p>");
            let _ = write!(
                out,
                "<h{h}>{name}</h{h}>\n<p class=\"d\">{}</p>\n",
                escape(&description(item))
            );
            items_html(&item["item"], level + 1, count, nav, out);
            continue;
        }
        *count += 1;
        let r = request(item);
        let method = escape(&r.method);
        let _ = write!(
            nav,
            "<a href=\"#r{count}\"><b class=\"m\">{method}</b> {name}</a>"
        );
        let _ = write!(out, "<section id=\"r{count}\"><h{h}>{name}</h{h}>\n<pre>{method} {}</pre>\n<p class=\"d\">{}</p>\n", escape(&r.url), escape(&r.description));
        if let Some(auth) = &r.auth {
            let _ = writeln!(out, "<p>Auth: {}</p>", escape(auth));
        }
        for t in &r.tables {
            let _ = write!(
                out,
                "<h4>{}</h4><table><tr><th>Name</th><th>Value</th><th>Description</th></tr>",
                t.title
            );
            for [k, v, d] in &t.rows {
                let _ = write!(
                    out,
                    "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
                    escape(k),
                    escape(v),
                    escape(d)
                );
            }
            out.push_str("</table>\n");
        }
        if let Some(body) = &r.body {
            let _ = writeln!(out, "<h4>Body</h4><pre>{}</pre>", escape(body));
        }
        for (name, body) in &r.examples {
            let _ = writeln!(
                out,
                "<h4>Example: {}</h4><pre>{}</pre>",
                escape(name),
                escape(body)
            );
        }
        out.push_str("</section>\n");
    }
}
