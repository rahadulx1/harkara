use harkara_model::{BodyMode, Collection, Node};
use serde_json::json;

fn first(item: serde_json::Value) -> harkara_model::RequestItem {
    let c = Collection::from_value(json!({"info": {"name": "c"}, "item": [item]})).unwrap();
    match c.items.into_iter().next().unwrap() {
        Node::Request(r) => r,
        Node::Folder(_) => panic!("expected a request"),
    }
}

#[test]
fn string_request_is_a_get() {
    let r = first(json!({"request": "http://h/x"})).request();
    assert_eq!(
        (r.method.as_str(), r.url.to_string().as_str()),
        ("GET", "http://h/x")
    );
}

#[test]
fn string_headers_are_split_into_lines() {
    let r = first(json!({"request": {"url": "h", "header": "A: 1\r\nB: x:y\n"}})).request();
    let h: Vec<_> = r
        .headers
        .iter()
        .map(|h| (h.key.as_str(), h.value.as_str()))
        .collect();
    assert_eq!(h, [("A", "1"), ("B", "x:y")]);
}

#[test]
fn auth_reads_both_array_and_object_forms() {
    for auth in [
        json!({"type": "basic", "basic": [{"key": "username", "value": "u"}, {"key": "password", "value": "p"}]}),
        json!({"type": "basic", "basic": {"username": "u", "password": "p"}}),
    ] {
        let a = first(json!({"request": {"url": "h", "auth": auth}}))
            .request()
            .auth
            .unwrap();
        assert_eq!(
            (a.kind.as_str(), a.get("username"), a.get("password")),
            ("basic", "u".into(), "p".into())
        );
    }
}

#[test]
fn scripts_accept_lines_or_one_string() {
    for exec in [json!(["a()", "b()"]), json!("a()\nb()")] {
        let item = first(json!({"request": "h", "event": [
            {"listen": "test", "script": {"exec": exec}},
            {"listen": "test", "disabled": true, "script": {"exec": "no()"}},
            {"listen": "prerequest", "script": {"exec": "pre()"}}]}));
        let s = item.scripts("test");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].source, "a()\nb()");
    }
}

#[test]
fn form_file_src_accepts_string_array_and_null() {
    let r = first(
        json!({"request": {"url": "h", "body": {"mode": "formdata", "formdata": [
        {"key": "a", "type": "file", "src": "/x"},
        {"key": "b", "type": "file", "src": ["/y", "/z"]},
        {"key": "c", "type": "file", "src": null},
        {"key": "d", "value": "t", "type": "text"}]}}}),
    )
    .request();
    let BodyMode::FormData(parts) = r.body.unwrap().mode else {
        panic!()
    };
    let src: Vec<_> = parts.iter().map(|p| p.src.clone()).collect();
    assert_eq!(
        src,
        [
            vec!["/x".to_string()],
            vec!["/y".into(), "/z".into()],
            vec![],
            vec![]
        ]
    );
    assert_eq!(
        parts.iter().map(|p| p.is_file).collect::<Vec<_>>(),
        [true, true, true, false]
    );
}

#[test]
fn missing_and_null_fields_do_not_fail() {
    let item = first(json!({"name": null, "response": null, "event": null,
        "request": {"method": null, "url": null, "header": null, "body": null, "auth": null}}));
    assert_eq!(item.name(), "");
    assert_eq!(item.request().method, "GET");
    assert!(item.scripts("test").is_empty());
}
