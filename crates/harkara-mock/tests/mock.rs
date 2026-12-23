use harkara_http::{Client, Payload, Request, Settings};
use harkara_mock::{serve, Mock};
use harkara_model::Collection;
use harkara_vars::Variables;
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn example(name: &str, code: u16, url: &str, method: &str, body: &str) -> Value {
    json!({"name": name, "id": format!("id-{name}"), "code": code, "body": body, "header": [{"key": "Content-Type", "value": "application/json"}, {"key": "Content-Length", "value": "999"}],
        "originalRequest": {"method": method, "url": url, "header": [{"key": "X-Tenant", "value": name}], "body": {"mode": "raw", "raw": format!("{{\"n\": \"{name}\"}}")}}})
}

async fn start() -> String {
    let c = json!({"info": {"name": "c"}, "variable": [{"key": "who", "value": "Ann"}], "item": [{"name": "f", "item": [
        {"name": "one", "request": {"url": "{{base}}/users/:id"}, "response": [
            example("missing", 404, "{{base}}/users/:id", "GET", "{\"e\": 1}"), example("found", 200, "{{base}}/users/:id", "GET", "{\"name\": \"{{who}}\", \"n\": {{$randomInt}}}"),
            example("me", 200, "{{base}}/users/me", "GET", "me")]},
        {"name": "two", "request": {"url": "{{base}}/list"}, "response": [
            example("page1", 200, "{{base}}/list?page=1", "GET", "p1"), example("page2", 200, "{{base}}/list?page=2", "GET", "p2")]},
        {"name": "three", "request": {"url": "{{base}}/users", "method": "POST"}, "response": [
            example("a", 201, "{{base}}/users", "POST", "made a"), example("b", 201, "{{base}}/users", "POST", "made b")]}]}]});
    let mock = Mock::new(
        &Collection::from_value(c).unwrap(),
        Variables::default(),
        Duration::from_millis(20),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve(listener, Arc::new(mock), Arc::new(|_| {})));
    format!("http://{address}")
}

async fn ask(
    base: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut r = Request::new(method, &format!("{base}{path}"));
    r.headers = headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    if !body.is_empty() {
        r.headers
            .push(("Content-Length".into(), body.len().to_string()));
        r.payload = Payload::Bytes(body.into());
    }
    let answer = Client::new()
        .send(r, &Settings::default(), None)
        .await
        .unwrap();
    (
        answer.last().status,
        String::from_utf8_lossy(&answer.body).into_owned(),
    )
}

#[tokio::test]
async fn the_closest_example_answers() {
    let h = start().await;
    let clock = Instant::now();
    let (code, body) = ask(&h, "GET", "/users/7", &[], "").await;
    assert!(clock.elapsed() >= Duration::from_millis(20));
    // A success is preferred, and variables in the example are filled in.
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((code, &body["name"]), (200, &json!("Ann")));
    assert!(body["n"].is_u64());
    assert_eq!(ask(&h, "GET", "/users/me/", &[], "").await.1, "me");
    assert_eq!(
        ask(&h, "GET", "/list?page=2&other=1", &[], "").await.1,
        "p2"
    );
    assert_eq!(ask(&h, "HEAD", "/list", &[], "").await.0, 200);
}

#[tokio::test]
async fn mock_headers_choose_an_example() {
    let h = start().await;
    let get = |k: &'static str, v: &'static str| {
        let h = h.clone();
        async move { ask(&h, "GET", "/users/7", &[(k, v)], "").await }
    };
    assert_eq!(get("x-mock-response-code", "404").await.0, 404);
    assert_eq!(get("X-Mock-Response-Name", "missing").await.0, 404);
    assert_eq!(get("x-mock-response-id", "id-missing").await.0, 404);
    let (code, body) = get("x-mock-response-name", "nobody").await;
    assert!(
        code == 404 && body.contains("mockRequestNotFoundError"),
        "{body}"
    );
    let post = |k: &'static str, v: &'static str, tenant: &'static str, body: &'static str| {
        let h = h.clone();
        async move {
            ask(&h, "POST", "/users", &[(k, v), ("X-Tenant", tenant)], body)
                .await
                .1
        }
    };
    assert_eq!(
        post("x-mock-match-request-body", "true", "", "{ \"n\":\"b\" }").await,
        "made b"
    );
    assert_eq!(
        post("x-mock-match-request-headers", "x-tenant", "b", "x").await,
        "made b"
    );
}

#[tokio::test]
async fn unknown_requests_and_browsers_are_answered() {
    let h = start().await;
    assert_eq!(ask(&h, "GET", "/nothing/here", &[], "").await.0, 404);
    assert_eq!(ask(&h, "DELETE", "/users/7", &[], "").await.0, 404);
    let mut r = Request::new("OPTIONS", &format!("{h}/users/7"));
    r.headers = vec![
        ("Origin".into(), "http://app.test".into()),
        ("Access-Control-Request-Method".into(), "GET".into()),
    ];
    let answer = Client::new()
        .send(r, &Settings::default(), None)
        .await
        .unwrap();
    assert_eq!(
        (
            answer.last().status,
            answer.last().header("access-control-allow-origin")
        ),
        (204, Some("*"))
    );
}
