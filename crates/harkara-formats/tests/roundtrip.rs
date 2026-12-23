use harkara_formats::{export_v21, import_collection, ImportError, V21_SCHEMA};
use serde_json::{json, Value};

fn roundtrip(v: &Value) -> Value {
    let (c, _) = import_collection(&v.to_string()).unwrap();
    export_v21(&c)
}

#[test]
fn whole_corpus_round_trips() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/corpus");
    let mut n = 0;
    for f in std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()) {
        if !f.to_string_lossy().ends_with(".postman_collection.json") {
            continue;
        }
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        if !v["info"]["schema"].as_str().unwrap_or("").contains("v2.1") {
            continue;
        }
        // String comparison also proves key order is kept.
        assert_eq!(roundtrip(&v).to_string(), v.to_string(), "{}", f.display());
        n += 1;
    }
    assert!(n >= 2, "corpus is missing");
}

#[test]
fn unknown_fields_and_order_survive() {
    let v = json!({"zeta": 1, "info": {"name": "n", "schema": V21_SCHEMA, "_postman_id": "i", "new": [1]},
        "item": [{"later": null, "item": [], "name": "folder", "x": {}},
                 {"request": "http://h", "response": [{"originalRequest": {"url": "u"}}], "future": true,
                  "protocolProfileBehavior": {"disableBodyPruning": true}}],
        "auth": null, "omega": {"b": 1, "a": 2}});
    assert_eq!(roundtrip(&v).to_string(), v.to_string());
}

#[test]
fn v20_becomes_v21_with_array_auth() {
    let v = json!({"info": {"name": "n", "schema": "https://schema.getpostman.com/json/collection/v2.0.0/collection.json"},
        "auth": {"type": "bearer", "bearer": {"token": "t"}},
        "item": [{"name": "f", "auth": {"type": "basic", "basic": {"username": "u"}}, "item": [
            {"name": "r", "request": {"method": "GET", "url": "http://h/x?a=1",
              "auth": {"type": "noauth", "noauth": null}},
             "response": [{"name": "e", "originalRequest": {"url": "h", "auth": {"type": "basic", "basic": {"username": "z"}}}}]}]}]});
    let out = roundtrip(&v);
    assert_eq!(out["info"]["schema"], V21_SCHEMA);
    assert_eq!(
        out["auth"]["bearer"],
        json!([{"key": "token", "value": "t", "type": "string"}])
    );
    assert_eq!(out["item"][0]["auth"]["basic"][0]["key"], "username");
    let r = &out["item"][0]["item"][0];
    assert_eq!(
        r["request"]["url"],
        json!({"raw": "http://h/x?a=1", "protocol": "http", "host": ["h"],
        "path": ["x"], "query": [{"key": "a", "value": "1"}]})
    );
    assert_eq!(
        r["response"][0]["originalRequest"]["auth"]["basic"][0]["value"],
        "z"
    );
}

#[test]
fn wrapped_api_exports_are_unwrapped() {
    let v = json!({"collection": {"info": {"name": "n", "schema": V21_SCHEMA}, "item": []}});
    let (c, _) = import_collection(&v.to_string()).unwrap();
    assert_eq!(c.name(), "n");
}

#[test]
fn unusable_input_is_a_clear_error() {
    assert!(matches!(import_collection("{"), Err(ImportError::Json(_))));
    assert!(matches!(
        import_collection("{\"a\":1}"),
        Err(ImportError::NotACollection)
    ));
    assert!(matches!(
        import_collection("{\"id\":\"1\",\"requests\":[],\"order\":[]}"),
        Err(ImportError::V1)
    ));
}

#[test]
fn unsupported_items_are_reported_not_dropped() {
    let v = json!({"info": {"name": "n", "schema": V21_SCHEMA},
        "item": [{"name": "odd", "request": {"url": "h", "auth": {"type": "quantum", "quantum": []},
                  "body": {"mode": "telepathy"}}}]});
    let (c, report) = import_collection(&v.to_string()).unwrap();
    assert_eq!(report.warnings.len(), 2, "{report:?}");
    assert!(report.warnings.iter().all(|w| w.path == "n / odd"));
    assert_eq!(export_v21(&c), v);
}
