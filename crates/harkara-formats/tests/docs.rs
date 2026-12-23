use harkara_formats::docs::{html, markdown};
use harkara_model::Collection;
use serde_json::json;

fn collection() -> Collection {
    Collection::from_value(json!({"info": {"name": "Shop <API>", "description": {"content": "All **orders**", "type": "text/markdown"}}, "item": [{"name": "Orders", "description": "About orders", "item": [
        {"name": "Get | one", "request": {"method": "GET", "url": {"raw": "{{h}}/o/:id?x=1", "host": ["{{h}}"], "path": ["o", ":id"], "query": [{"key": "x", "value": "a|b", "description": "line\nbreak"}], "variable": [{"key": "id", "value": "7"}]},
            "description": "<script>alert(1)</script>", "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "s3cret"}]}, "header": [{"key": "A", "value": "1"}]},
         "response": [{"name": "OK", "code": 200, "body": "{\"a\": \"```\"}"}]}]}]})).unwrap()
}

#[test]
fn markdown_lists_requests_and_examples() {
    let t = markdown(&collection());
    assert!(t.starts_with("# Shop &lt;API>\n\nAll **orders**\n"), "{t}");
    for part in [
        "## Orders\n\nAbout orders\n",
        "### Get | one\n",
        "GET {{h}}/o/:id?x=a|b",
        "| x | a\\|b | line break |",
        "| id | 7 |",
        "| A | 1 |",
        "Auth: bearer",
        "200 OK",
    ] {
        assert!(t.contains(part), "{part}\n{t}");
    }
    // The fence is longer than any in the text, so the example cannot end it.
    assert!(t.contains("````\n{\"a\": \"```\"}\n````"));
    assert!(!t.contains("s3cret"));
}

#[test]
fn html_is_complete_and_safe() {
    let t = html(&collection());
    assert!(t.starts_with("<!doctype html>") && t.contains("<title>Shop &lt;API&gt;</title>"));
    assert!(t.contains("&lt;script&gt;alert(1)") && !t.contains("<script"));
    assert!(t.contains("href=\"#r1\"") && t.contains("id=\"r1\"") && !t.contains("s3cret"));
}

#[test]
fn typed_credentials_are_left_out() {
    let header = |k: &str, v: &str| json!({"key": k, "value": v});
    let headers = json!([
        header("Authorization", "Bearer s3cret"),
        header("cookie", "sid=s3cret"),
        header("X-Api-Key", "s3cret"),
        header("X-Token", "{{token}}"),
        header("Accept", "text/plain")
    ]);
    let c = Collection::from_value(json!({"info": {"name": "C"}, "item": [
        {"name": "a", "request": {"method": "POST", "url": "http://bob:s3cret@h/x?api_key=s3cret&page=2", "header": headers,
            "body": {"mode": "urlencoded", "urlencoded": [header("client_secret", "s3cret"), header("password", "s3cret"), header("keyword", "tea")]}}},
        {"name": "b", "request": "http://h/?access_token=s3cret"}]})).unwrap();
    for text in [markdown(&c), html(&c)] {
        assert!(!text.contains("s3cret"), "{text}");
        for part in ["{{token}}", "text/plain", "page=2", "tea", "Authorization"] {
            assert!(text.contains(part), "{part}\n{text}");
        }
    }
}
