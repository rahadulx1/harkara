use harkara_desk::draft::{BodyKind, Draft, Row};
use serde_json::{json, Value};

const EDGE: &str = include_str!("../../../tests/corpus/edge-cases.postman_collection.json");
const AUTH: &str = include_str!("../../../tests/corpus/auth.postman_collection.json");

fn draft(url: &str) -> Draft {
    Draft::from_item(&json!({"name": "r", "request": {"method": "GET", "url": url}}))
}
fn shown(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|r| format!("{}{}={}", if r.enabled { "" } else { "#" }, r.key, r.value))
        .collect()
}

/// Opening and saving a request without editing it must not change the file.
#[test]
fn unedited_items_are_unchanged() {
    fn check(items: &Value) {
        for item in items.as_array().unwrap() {
            match item.get("item") {
                Some(below) => check(below),
                None => assert_eq!(&Draft::from_item(item).to_item(), item),
            }
        }
    }
    for text in [EDGE, AUTH] {
        check(&serde_json::from_str::<Value>(text).unwrap()["item"]);
    }
}

#[test]
fn edits_keep_unknown_fields() {
    let item = json!({"name": "r", "future": 1, "request": {"method": "GET", "x": 2, "url": {"raw": "http://h/a?b=1", "protocol": "http", "host": ["h"], "path": ["a"], "query": [{"key": "b", "value": "1", "description": "why"}]},
        "header": [{"key": "A", "value": "1", "type": "text"}, {"key": "Off", "value": "", "disabled": true}]}});
    let mut d = Draft::from_item(&item);
    d.method = "PUT".into();
    d.headers[0].value = "2".into();
    d.headers[1].enabled = true;
    d.params[0].value = "9".into();
    d.params_changed();
    let out = d.to_item();
    assert_eq!(
        (
            &out["future"],
            &out["request"]["x"],
            &out["request"]["method"]
        ),
        (&json!(1), &json!(2), &json!("PUT"))
    );
    assert_eq!(
        out["request"]["header"],
        json!([{"key": "A", "value": "2", "type": "text"}, {"key": "Off", "value": ""}])
    );
    assert_eq!(out["request"]["url"]["raw"], "http://h/a?b=9");
    assert_eq!(
        out["request"]["url"]["query"],
        json!([{"key": "b", "value": "9", "description": "why"}])
    );
}

#[test]
fn typing_a_url_updates_params_and_keeps_disabled_ones() {
    let mut d = Draft::from_item(
        &json!({"request": {"url": {"raw": "http://h?a=1&c=3", "query": [{"key": "a", "value": "1"}, {"key": "b", "value": "2", "disabled": true}, {"key": "c", "value": "3"}]}}}),
    );
    assert_eq!(shown(&d.params), ["a=1", "#b=2", "c=3"]);
    d.set_url("http://h?a=1x&c=3&d");
    assert_eq!(shown(&d.params), ["a=1x", "#b=2", "c=3", "d="]);
    d.set_url("http://h?");
    assert_eq!(shown(&d.params), ["#b=2"]);
    // Every step of typing has to parse.
    let full = "https://{{base url}}/a/:id?q={{x?y}}&z=%zz#f";
    for end in (0..=full.len()).filter(|i| full.is_char_boundary(*i)) {
        d.set_url(&full[..end]);
        assert_eq!(d.url, full[..end]);
    }
}

#[test]
fn editing_params_updates_the_url() {
    let mut d = draft("{{base}}/x?a=1&flag#top");
    d.params[0].value = "b c&d".into();
    d.params.push(Row::new("n", "{{v}}"));
    d.params_changed();
    assert_eq!(d.url, "{{base}}/x?a=b c%26d&flag&n={{v}}#top");
    d.params.iter_mut().for_each(|p| p.enabled = false);
    d.params_changed();
    assert_eq!(d.url, "{{base}}/x#top");
    let saved = Draft::from_item(&d.to_item());
    assert_eq!(shown(&saved.params), ["#a=b c&d", "#flag=", "#n={{v}}"]);
}

#[test]
fn path_variables_follow_the_url() {
    let mut d = Draft::from_item(
        &json!({"request": {"url": {"raw": "http://h/:id", "host": ["h"], "path": [":id"], "protocol": "http", "variable": [{"key": "id", "value": "7"}]}}}),
    );
    assert_eq!(
        (d.url.as_str(), shown(&d.path_variables)),
        ("http://h/:id", vec!["id=7".into()])
    );
    d.set_url("http://h/:id/:other");
    assert_eq!(shown(&d.path_variables), ["id=7", "other="]);
    let out = d.to_item();
    assert_eq!(
        out["request"]["url"]["variable"],
        json!([{"key": "id", "value": "7"}, {"key": "other", "value": ""}])
    );
}

#[test]
fn every_body_kind_survives_saving() {
    let mut d = draft("http://h");
    d.set_body(BodyKind::Raw);
    d.raw = "{}".into();
    d.language = "json".into();
    assert_eq!(
        d.to_item()["request"]["body"],
        json!({"mode": "raw", "raw": "{}", "options": {"raw": {"language": "json"}}})
    );
    d.set_body(BodyKind::Form);
    let mut file = Row::new("f", "/tmp/x");
    file.file = true;
    d.form = vec![Row::new("a", "1"), file];
    assert_eq!(
        d.to_item()["request"]["body"]["formdata"],
        json!([{"key": "a", "value": "1", "type": "text"}, {"key": "f", "type": "file", "src": "/tmp/x"}])
    );
    d.set_body(BodyKind::GraphQl);
    d.query = "{ a }".into();
    let again = Draft::from_item(&d.to_item());
    assert_eq!(
        (again.body, again.query.as_str(), again.raw.as_str()),
        (BodyKind::GraphQl, "{ a }", "{}")
    );
    d.set_body(BodyKind::None);
    assert_eq!(Draft::from_item(&d.to_item()).body, BodyKind::None);
}

#[test]
fn auth_and_scripts_can_be_edited() {
    let mut d = draft("http://h");
    assert_eq!(d.auth_kind(), "inherit");
    d.set_auth("bearer");
    d.set_auth_field("token", "t");
    d.before = "a\nb".into();
    let out = d.to_item();
    assert_eq!(
        out["request"]["auth"],
        json!({"type": "bearer", "bearer": [{"key": "token", "value": "t", "type": "string"}]})
    );
    assert_eq!(
        out["event"],
        json!([{"listen": "prerequest", "script": {"type": "text/javascript", "exec": ["a", "b"]}}])
    );
    d.set_auth("inherit");
    d.before.clear();
    let out = d.to_item();
    assert!(out["request"].get("auth").is_none());
    assert_eq!(Draft::from_item(&out).before, "");
}

#[test]
fn a_pasted_curl_command_fills_the_request() {
    let mut d = draft("");
    assert!(!d.paste("https://h/x"));
    assert!(d.paste("curl -X PUT 'https://h/x?a=1' -H 'X-A: 1' -d '{\"b\":2}'"));
    assert_eq!(
        (d.method.as_str(), d.url.as_str(), d.raw.as_str()),
        ("PUT", "https://h/x?a=1", "{\"b\":2}")
    );
    assert_eq!(
        (shown(&d.params), d.headers[0].key.as_str(), d.name.as_str()),
        (vec!["a=1".into()], "X-A", "r")
    );
}

#[test]
fn a_restored_draft_still_knows_what_was_saved() {
    let saved = json!({"name": "r", "request": {"method": "GET", "url": "http://h"}});
    let mut d = Draft::from_item(&saved);
    d.set_url("http://other");
    let again = Draft::restore(d.original(), &d.to_item());
    assert!(again.is_changed());
    assert_eq!(
        (again.url.as_str(), again.original()),
        ("http://other", &saved)
    );
    assert!(!Draft::restore(&saved, &saved).is_changed());
}

#[test]
fn renaming_elsewhere_keeps_other_edits_unsaved() {
    let mut d = draft("http://h");
    d.rename_saved("new");
    assert!(!d.is_changed());
    d.set_url("http://x");
    d.rename_saved("newer");
    assert!(d.is_changed());
    assert_eq!(
        (d.to_item()["name"].as_str(), d.original()["name"].as_str()),
        (Some("newer"), Some("newer"))
    );
}

#[test]
fn a_new_draft_is_unchanged_until_something_is_typed() {
    let mut d = Draft::from_item(&Value::Null);
    assert!(!d.is_changed());
    d.set_url("h");
    assert!(d.is_changed());
}
