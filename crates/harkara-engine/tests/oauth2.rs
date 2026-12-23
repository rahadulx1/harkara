use echo_server::start;
use harkara_engine::{oauth2, run, RunOptions, Session, Settings};
use harkara_http::Client;
use harkara_model::{Auth, Collection};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn auth(host: &str, grant: &str, more: &[(&str, &str)]) -> Auth {
    let (token, login) = (
        format!("http://{host}/oauth/token"),
        format!("http://{host}/login?x=1"),
    );
    let mut all = vec![
        ("grant_type", grant),
        ("accessTokenUrl", &token),
        ("authUrl", &login),
        ("clientId", "id"),
        ("clientSecret", "s&t"),
        ("scope", "a b"),
    ];
    all.extend_from_slice(more);
    Auth::new("oauth2", &all)
}

fn form(body: &[u8]) -> Vec<(String, String)> {
    form_urlencoded::parse(body).into_owned().collect()
}
fn has(body: &[u8], key: &str, value: &str) -> bool {
    form(body).contains(&(key.into(), value.into()))
}
fn query(url: &str, key: &str) -> Option<String> {
    let q = url.split_once('?')?.1;
    form(q.as_bytes())
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

async fn http(redirect: &str, request: impl FnOnce(&str) -> String) -> String {
    let rest = redirect.strip_prefix("http://").unwrap();
    let (host, path) = rest.split_once('/').unwrap();
    let mut s = tokio::net::TcpStream::connect(host).await.unwrap();
    s.write_all(request(&format!("/{path}")).as_bytes())
        .await
        .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

fn no_browser(_: &str) {
    panic!("no browser is needed")
}

#[tokio::test]
async fn client_credentials_and_password_grants() {
    let (h, log) = start().await;
    let (client, settings) = (Client::new(), Settings::default());
    let a = auth(
        &h,
        "client_credentials",
        &[("client_authentication", "header")],
    );
    let t = oauth2::get_token(&client, &settings, &a, &no_browser)
        .await
        .unwrap();
    assert_eq!(
        (t.access_token.as_str(), t.refresh_token.as_deref()),
        ("at-client_credentials", Some("rt"))
    );
    assert!(t.expires_at.unwrap() > 1_700_000_000);

    let a = auth(
        &h,
        "password_credentials",
        &[
            ("client_authentication", "body"),
            ("username", "u"),
            ("password", "p+1"),
        ],
    );
    let t = oauth2::get_token(&client, &settings, &a, &no_browser)
        .await
        .unwrap();
    assert_eq!(t.access_token, "at-password");

    let log = log.lock().unwrap();
    assert_eq!(log[0].header("authorization"), Some("Basic aWQ6cyZ0"));
    assert!(
        has(&log[0].body, "scope", "a b")
            && !form(&log[0].body).iter().any(|(k, _)| k == "client_secret")
    );
    assert_eq!(log[1].header("authorization"), None);
    assert!(has(&log[1].body, "client_secret", "s&t") && has(&log[1].body, "password", "p+1"));
}

#[tokio::test]
async fn authorization_code_with_pkce_goes_through_the_browser() {
    let (h, log) = start().await;
    let a = auth(&h, "authorization_code_with_pkce", &[]);
    let opened = Arc::new(Mutex::new(String::new()));
    let seen = opened.clone();
    let open = move |url: &str| {
        *seen.lock().unwrap() = url.to_owned();
        let url = url.to_owned();
        tokio::spawn(async move {
            let (redirect, state) = (
                query(&url, "redirect_uri").unwrap(),
                query(&url, "state").unwrap(),
            );
            // Another page guessing the address must not end or replace the login.
            let bad = http(&redirect, |p| {
                format!("GET {p}?code=evil&state=wrong HTTP/1.1\r\nHost: x\r\n\r\n")
            })
            .await;
            assert!(bad.starts_with("HTTP/1.1 400"));
            let good = http(&redirect, |p| {
                format!("GET {p}?code=c%2F1&state={state} HTTP/1.1\r\nHost: x\r\n\r\n")
            })
            .await;
            assert!(good.starts_with("HTTP/1.1 200"));
        });
    };
    let t = oauth2::get_token(&Client::new(), &Settings::default(), &a, &open)
        .await
        .unwrap();
    assert_eq!(t.access_token, "at-authorization_code");
    let url = opened.lock().unwrap().clone();
    assert!(url.starts_with(&format!("http://{h}/login?x=1&")));
    assert_eq!(query(&url, "response_type").as_deref(), Some("code"));
    assert_eq!(
        query(&url, "code_challenge_method").as_deref(),
        Some("S256")
    );
    let log = log.lock().unwrap();
    let body = &log[0].body;
    let verifier = form(body)
        .into_iter()
        .find(|(k, _)| k == "code_verifier")
        .unwrap()
        .1;
    assert_eq!(
        query(&url, "code_challenge").unwrap(),
        oauth2::challenge(&verifier)
    );
    assert!(
        has(body, "code", "c/1")
            && has(body, "redirect_uri", &query(&url, "redirect_uri").unwrap())
    );
}

#[test]
fn the_challenge_matches_rfc_7636() {
    let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    assert_eq!(
        oauth2::challenge(v),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[tokio::test]
async fn the_implicit_grant_reads_the_token_from_the_page() {
    let (h, _) = start().await;
    let open = |url: &str| {
        let url = url.to_owned();
        tokio::spawn(async move {
            let (redirect, state) = (
                query(&url, "redirect_uri").unwrap(),
                query(&url, "state").unwrap(),
            );
            // The browser keeps the part after # to itself, so the page has to send it.
            let page = http(&redirect, |p| {
                format!("GET {p} HTTP/1.1\r\nHost: x\r\n\r\n")
            })
            .await;
            assert!(page.contains("location.hash"));
            let body = format!("access_token=imp&token_type=bearer&expires_in=60&state={state}");
            http(&redirect, |p| {
                format!(
                    "POST {p} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
            })
            .await;
        });
    };
    let t = oauth2::get_token(
        &Client::new(),
        &Settings::default(),
        &auth(&h, "implicit", &[]),
        &open,
    )
    .await
    .unwrap();
    assert_eq!(t.access_token, "imp");
}

#[tokio::test]
async fn problems_are_explained() {
    let (h, _) = start().await;
    let get = |a: Auth| async move {
        oauth2::get_token(&Client::new(), &Settings::default(), &a, &no_browser)
            .await
            .unwrap_err()
    };
    let e = get(auth(&h, "client_credentials", &[("scope", "refuse")])).await;
    assert!(
        e.contains("invalid_scope") && e.contains("not allowed"),
        "{e}"
    );
    let e = get(auth(
        &h,
        "authorization_code",
        &[("redirect_uri", "https://oauth.pstmn.io/v1/callback")],
    ))
    .await;
    assert!(e.contains("localhost"), "{e}");
    let e = get(auth(
        &h,
        "authorization_code",
        &[("authUrl", "file:///etc/passwd")],
    ))
    .await;
    assert!(e.contains("http"), "{e}");
    let e = get(auth(&h, "device", &[])).await;
    assert!(e.contains("device"), "{e}");
}

#[tokio::test]
async fn sending_uses_the_stored_token_and_refreshes_it() {
    let (h, log) = start().await;
    let a = auth(&h, "client_credentials", &[]);
    let mut session = Session::default();
    let mut token = oauth2::get_token(&session.client, &session.settings, &a, &no_browser)
        .await
        .unwrap();
    session.tokens.set("", &a, token.clone());
    let fields: Vec<_> = a
        .params
        .iter()
        .map(|(k, v)| json!({"key": k, "value": v}))
        .collect();
    let c = json!({"info": {"name": "c"}, "item": [{"name": "r", "request": {"url": format!("http://{h}/api"), "auth": {"type": "oauth2", "oauth2": fields}}}]});
    let c = Collection::from_value(c).unwrap();
    run(&mut session, &c, &RunOptions::default(), &mut |_| {}).await;
    token.expires_at = Some(1);
    session.tokens.set("", &a, token);
    run(&mut session, &c, &RunOptions::default(), &mut |_| {}).await;
    let log = log.lock().unwrap();
    let seen: Vec<_> = log
        .iter()
        .map(|r| (r.path.as_str(), r.header("authorization").unwrap_or("")))
        .collect();
    assert_eq!(seen[1], ("/api", "Bearer at-client_credentials"));
    assert!(
        has(&log[2].body, "grant_type", "refresh_token")
            && has(&log[2].body, "refresh_token", "rt")
    );
    assert_eq!(seen[3], ("/api", "Bearer at-refresh_token"));
    // The new token has no refresh token of its own, so the old one stays.
    assert_eq!(
        session.tokens.get("", &a).unwrap().refresh_token.as_deref(),
        Some("rt")
    );
}

#[tokio::test]
async fn a_token_is_only_used_by_its_owner() {
    let (h, log) = start().await;
    let a = auth(&h, "client_credentials", &[]);
    let mut session = Session::default();
    let token = oauth2::get_token(&session.client, &session.settings, &a, &no_browser)
        .await
        .unwrap();
    session.tokens.set("mine", &a, token);
    let fields: Vec<_> = a
        .params
        .iter()
        .map(|(k, v)| json!({"key": k, "value": v}))
        .collect();
    let c = json!({"info": {"name": "c"}, "item": [{"name": "r", "request": {"url": format!("http://{h}/api"), "auth": {"type": "oauth2", "oauth2": fields}}}]});
    let c = Collection::from_value(c).unwrap();
    for owner in ["other", "mine"] {
        session.token_owner = owner.into();
        run(&mut session, &c, &RunOptions::default(), &mut |_| {}).await;
    }
    let log = log.lock().unwrap();
    assert!(!log[1].header("authorization").unwrap_or("").contains("at-"));
    assert_eq!(
        log[2].header("authorization"),
        Some("Bearer at-client_credentials")
    );
}
