use harkara_formats::curl::{parse, to_curl};
use harkara_model::{BodyMode, Request};

fn headers(r: &Request) -> Vec<(&str, &str)> {
    r.headers
        .iter()
        .map(|h| (h.key.as_str(), h.value.as_str()))
        .collect()
}
fn raw(r: &Request) -> &str {
    match &r.body.as_ref().unwrap().mode {
        BodyMode::Raw(s) => s,
        o => panic!("{o:?}"),
    }
}

#[test]
fn plain_get() {
    let r = parse("curl https://h/x?a=1").unwrap();
    assert_eq!(
        (r.method.as_str(), r.url.to_string().as_str()),
        ("GET", "https://h/x?a=1")
    );
}

#[test]
fn bash_quoting_and_continuations() {
    let r = parse("curl --location --request PUT 'http://h/a b' \\\n  -H 'X-A: it'\\''s' \\\n  --header=\"B: \\\"q\\\"\" --data-raw $'l1\\nl2\\u0041'").unwrap();
    assert_eq!(r.method, "PUT");
    assert_eq!(headers(&r)[..2], [("X-A", "it's"), ("B", "\"q\"")]);
    assert_eq!(raw(&r), "l1\nl2A");
}

#[test]
fn data_implies_post_and_form_content_type() {
    let r = parse("curl h -d a=1 -d b=2").unwrap();
    assert_eq!(r.method, "POST");
    assert_eq!(raw(&r), "a=1&b=2");
    assert_eq!(
        headers(&r),
        [("Content-Type", "application/x-www-form-urlencoded")]
    );
}

#[test]
fn get_flag_moves_data_to_the_query() {
    let r = parse("curl -G h/x -d a=1 --data-urlencode 'q=a b&c'").unwrap();
    assert_eq!(
        (r.method.as_str(), r.url.to_string().as_str()),
        ("GET", "h/x?a=1&q=a%20b%26c")
    );
}

#[test]
fn json_flag() {
    let r = parse("curl --json '{\"a\":1}' h").unwrap();
    assert_eq!(r.method, "POST");
    assert_eq!(
        headers(&r),
        [
            ("Content-Type", "application/json"),
            ("Accept", "application/json")
        ]
    );
}

#[test]
fn multipart_user_head_and_joined_short_flags() {
    let r =
        parse("curl -sSXPOST -uuser:pa:ss -F 'a=1' -F 'f=@/tmp/x.png;type=image/png' h").unwrap();
    assert_eq!(r.method, "POST");
    let a = r.auth.as_ref().unwrap();
    assert_eq!(
        (a.get("username"), a.get("password")),
        ("user".into(), "pa:ss".into())
    );
    let BodyMode::FormData(p) = &r.body.as_ref().unwrap().mode else {
        panic!()
    };
    assert_eq!((p[0].key.as_str(), p[0].value.as_str()), ("a", "1"));
    assert_eq!(
        (p[1].src[0].as_str(), p[1].content_type.as_deref()),
        ("/tmp/x.png", Some("image/png"))
    );
    assert_eq!(parse("curl -I h").unwrap().method, "HEAD");
}

#[test]
fn cookies_agent_and_ignored_options() {
    let r = parse("curl --compressed --max-time 5 -o out -b 'a=1' -A ua -e ref h").unwrap();
    assert_eq!(
        headers(&r),
        [("Cookie", "a=1"), ("User-Agent", "ua"), ("Referer", "ref")]
    );
}

#[test]
fn windows_cmd_quoting() {
    let r = parse(
        "curl -X POST \"http://h/x\" ^\r\n  -H \"A: 1\" ^\r\n  -d \"{\\\"a\\\":\\\"b^&c\\\"}\"",
    )
    .unwrap();
    assert_eq!(headers(&r)[0], ("A", "1"));
    assert_eq!(raw(&r), "{\"a\":\"b&c\"}");
}

#[test]
fn powershell_continuations() {
    let r = parse("curl.exe -X POST 'http://h/x' `\n  -H 'A: it''s' `\n  -d 'x'").unwrap();
    assert_eq!(headers(&r)[0], ("A", "it's"));
}

#[test]
fn rejects_non_curl_and_unbalanced_quotes() {
    assert!(parse("wget h").is_err());
    assert!(parse("curl 'h").is_err());
    assert!(parse("curl -X POST").is_err());
}

#[test]
fn generated_command_parses_back_to_the_same_request() {
    let src = "curl -X PATCH 'http://h/x?a=1' -H 'A: it'\\''s $HOME' --data-raw '{\"k\":\"v\"}\n'";
    let r = parse(src).unwrap();
    assert_eq!(parse(&to_curl(&r)).unwrap(), r);
}

#[test]
fn option_values_are_not_taken_for_the_url() {
    for command in [
        "curl --proto '=https' --tlsv1.2 -sSf https://h/x",
        "curl --doh-url https://dns/ --proxy-header 'A: b' --url-query a=1 --expect100-timeout 5 https://h/x",
    ] {
        let r = harkara_formats::curl::parse(command).unwrap();
        assert!(r.url.to_string().starts_with("https://h/x"), "{command}: {}", r.url);
    }
}

#[test]
fn auth_is_written_or_mentioned() {
    let to = |auth: serde_json::Value| {
        let r = serde_json::json!({"url": "https://h/x", "method": "GET", "auth": auth});
        harkara_formats::curl::to_curl(&harkara_model::Request::from_value(&r))
    };
    let key = |place: &str| serde_json::json!({"type": "apikey", "apikey": [{"key": "key", "value": "K"}, {"key": "value", "value": "v"}, {"key": "in", "value": place}]});
    assert!(to(key("header")).contains("--header 'K: v'"));
    assert!(to(key("query")).contains("https://h/x?K=v"));
    assert!(to(
        serde_json::json!({"type": "oauth2", "oauth2": [{"key": "accessToken", "value": "T"}]})
    )
    .contains("'Authorization: Bearer T'"));
    assert!(to(serde_json::json!({"type": "awsv4", "awsv4": []}))
        .ends_with("\n# This code does not include the awsv4 auth of the request."));
}
