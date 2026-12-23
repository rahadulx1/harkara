use echo_server::{start, Log};
use harkara_http::{
    Client, ClientCert, CookieJar, Error, HttpVersion, Payload, Proxy, Request, Settings,
};
use serde_json::Value;
use std::time::Duration;

fn get(url: &str) -> Request {
    Request::new("GET", url)
}
fn json(r: &harkara_http::Response) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}
fn last(log: &Log) -> echo_server::Received {
    log.lock().unwrap().last().unwrap().clone()
}
async fn send(r: Request) -> Result<harkara_http::Response, Error> {
    Client::new().send(r, &Settings::default(), None).await
}

#[tokio::test]
async fn header_case_order_and_duplicates_are_exact() {
    let (h, log) = start().await;
    let mut r = get(&format!("http://{h}/a%20b/../c?x=%zz"));
    r.headers = [
        ("x-lower", "1"),
        ("X-UPPER", "2"),
        ("hOsT", "custom"),
        ("X-Dup", "a"),
        ("x-dup", "b"),
    ]
    .map(|(k, v)| (k.into(), v.into()))
    .to_vec();
    let sent = r.headers.clone();
    send(r).await.unwrap();
    let got = last(&log);
    assert_eq!(got.headers, sent);
    assert_eq!(got.path, "/a%20b/../c?x=%zz");
}

#[tokio::test]
async fn response_headers_keep_case_and_duplicates() {
    let (h, _) = start().await;
    let r = send(get(&format!("http://{h}/raw-headers"))).await.unwrap();
    let headers: Vec<_> = r
        .last()
        .response_headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert_eq!(
        headers[..3],
        [("X-CaSe", "1"), ("x-dup", "a"), ("X-Dup", "b")]
    );
}

#[tokio::test]
async fn every_content_encoding_is_decoded() {
    let (h, _) = start().await;
    for route in [
        "gzip",
        "deflate",
        "deflate-raw",
        "br",
        "zstd",
        "chunked",
        "until-close",
        "early-hints",
    ] {
        let r = send(get(&format!("http://{h}/{route}")))
            .await
            .unwrap_or_else(|e| panic!("{route}: {e}"));
        assert_eq!(json(&r)["path"], format!("/{route}"), "{route}");
    }
    assert!(matches!(
        send(get(&format!("http://{h}/bad-gzip"))).await,
        Err(Error::Decode(_))
    ));
}

#[tokio::test]
async fn broken_responses_are_clear_errors() {
    let (h, _) = start().await;
    let Err(Error::Malformed { raw, .. }) = send(get(&format!("http://{h}/malformed"))).await
    else {
        panic!()
    };
    assert!(raw.starts_with(b"SPAM"));
    assert!(matches!(
        send(get(&format!("http://{h}/truncated"))).await,
        Err(Error::Incomplete)
    ));
    assert!(matches!(
        send(get("http://127.0.0.1:1/")).await,
        Err(Error::Connect { .. })
    ));
    assert!(matches!(
        send(get("http://nope.invalid/")).await,
        Err(Error::Dns { .. })
    ));
    assert!(matches!(send(get("")).await, Err(Error::InvalidUrl(_))));
    assert!(matches!(
        send(get("ftp://h/")).await,
        Err(Error::InvalidUrl(_))
    ));
    let mut r = get(&format!("http://{h}/"));
    r.headers.push(("X".into(), "a\r\nInjected: 1".into()));
    assert!(matches!(send(r).await, Err(Error::InvalidHeader(_))));
}

#[tokio::test]
async fn connections_are_reused_and_timed() {
    let (h, log) = start().await;
    let c = Client::new();
    let s = Settings::default();
    let a = c
        .send(get(&format!("http://{h}/delay/30")), &s, None)
        .await
        .unwrap();
    let b = c
        .send(get(&format!("http://{h}/get")), &s, None)
        .await
        .unwrap();
    assert!(a.last().timing.connect.is_some() && !a.last().reused);
    assert!(a.last().timing.wait >= Duration::from_millis(29));
    assert!(a.last().timing.total >= a.last().timing.wait);
    assert!(b.last().timing.connect.is_none() && b.last().reused);
    let log = log.lock().unwrap();
    assert_eq!(log[0].connection, log[1].connection);
}

#[tokio::test]
async fn a_connection_the_server_closed_is_not_reused() {
    let (h, _) = start().await;
    let c = Client::new();
    for _ in 0..3 {
        c.send(
            get(&format!("http://{h}/until-close")),
            &Settings::default(),
            None,
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn redirects_follow_postman_rules() {
    let (h, log) = start().await;
    let post = |path: &str| {
        let mut r = Request::new("POST", &format!("http://{h}{path}"));
        r.headers = [
            ("Content-Type", "text/plain"),
            ("Authorization", "t"),
            ("Content-Length", "1"),
        ]
        .map(|(k, v)| (k.into(), v.into()))
        .to_vec();
        r.payload = Payload::Bytes(b"x".to_vec());
        r
    };
    let r = send(post("/redirect/302?to=/get?a=1")).await.unwrap();
    assert_eq!(r.exchanges.len(), 2);
    let got = last(&log);
    assert_eq!(
        (got.method.as_str(), got.path.as_str(), got.body.len()),
        ("GET", "/get?a=1", 0)
    );
    assert_eq!(got.header("content-type"), None);
    assert_eq!(got.header("authorization"), Some("t"));
    assert_eq!(
        got.header("referer"),
        Some(format!("http://{h}/redirect/302?to=/get?a=1").as_str())
    );

    send(post("/redirect/307?to=/post")).await.unwrap();
    assert_eq!(
        (last(&log).method.as_str(), last(&log).body),
        ("POST", b"x".to_vec())
    );

    // A different host loses the Authorization header.
    let port = h.rsplit(':').next().unwrap();
    send(post(&format!(
        "/redirect/307?to=http://localhost:{port}/post"
    )))
    .await
    .unwrap();
    assert_eq!(last(&log).header("authorization"), None);

    let off = Settings {
        follow_redirects: false,
        ..Default::default()
    };
    let r = Client::new()
        .send(post("/redirect/302"), &off, None)
        .await
        .unwrap();
    assert_eq!(r.last().status, 302);
}

#[tokio::test]
async fn redirect_loops_stop() {
    let (h, log) = start().await;
    let r = send(get(&format!("http://{h}/redirect/302?to=/redirect/302"))).await;
    assert!(r.is_ok(), "one hop then /get");
    log.lock().unwrap().clear();
    let mut path = "/get".to_string();
    for _ in 0..11 {
        path = format!("/redirect/302?to={path}");
    }
    assert!(matches!(
        send(get(&format!("http://{h}{path}"))).await,
        Err(Error::TooManyRedirects(10))
    ));
}

#[tokio::test]
async fn cookies_are_stored_and_sent_on_redirects() {
    let (h, log) = start().await;
    let jar = CookieJar::default();
    let c = Client::new();
    let s = Settings::default();
    c.send(
        get(&format!("http://{h}/cookies/set?a=1&b=2")),
        &s,
        Some(&jar),
    )
    .await
    .unwrap();
    c.send(get(&format!("http://{h}/get")), &s, Some(&jar))
        .await
        .unwrap();
    let cookie = last(&log).header("cookie").unwrap().to_owned();
    assert!(cookie.contains("a=1") && cookie.contains("b=2"), "{cookie}");
    let copy = CookieJar::from_json(&jar.to_json()).unwrap();
    assert_eq!(copy.for_url(&format!("http://{h}/")).len(), 2);
    assert!(jar.for_url("http://other/").is_empty());
}

#[tokio::test]
async fn multipart_mixes_text_and_files() {
    let (h, log) = start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pic.png");
    std::fs::write(&file, b"\x89PNG").unwrap();
    let mut form = harkara_http::Multipart::with_boundary("BB");
    form.text("t", "v", None);
    form.text("j", "{}", Some("application/json"));
    form.file("f", &file, None, None).unwrap();
    let mut r = Request::new("POST", &format!("http://{h}/post"));
    r.payload = form.finish();
    r.headers
        .push(("Content-Length".into(), r.payload.len().to_string()));
    send(r).await.unwrap();
    assert_eq!(
        last(&log).body,
        b"--BB\r\nContent-Disposition: form-data; name=\"t\"\r\n\r\nv\r\n--BB\r\nContent-Disposition: form-data; name=\"j\"\r\nContent-Type: application/json\r\n\r\n{}\r\n--BB\r\nContent-Disposition: form-data; name=\"f\"; filename=\"pic.png\"\r\nContent-Type: image/png\r\n\r\n\x89PNG\r\n--BB--\r\n"
    );
}

#[tokio::test]
async fn large_bodies_spill_to_disk() {
    let (h, _) = start().await;
    let small = send(get(&format!("http://{h}/bytes/1000"))).await.unwrap();
    let large = send(get(&format!("http://{h}/bytes/9000000")))
        .await
        .unwrap();
    assert!(!small.body.is_on_disk() && large.body.is_on_disk());
    assert_eq!(large.body.len(), 9_000_000);
    assert!(large.body.iter().all(|b| *b == b'x'));
}

#[tokio::test]
async fn timeouts_and_head() {
    let (h, _) = start().await;
    let s = Settings {
        timeout: Some(Duration::from_millis(50)),
        ..Default::default()
    };
    let r = Client::new()
        .send(get(&format!("http://{h}/delay/2000")), &s, None)
        .await;
    assert!(matches!(r, Err(Error::Timeout(_))));
    let r = send(Request::new("HEAD", &format!("http://{h}/get")))
        .await
        .unwrap();
    assert_eq!((r.last().status, r.body.len()), (200, 0));
}

#[tokio::test]
async fn http_proxy_gets_the_absolute_url() {
    let (h, log) = start().await;
    let s = Settings {
        proxy: Some(Proxy {
            address: h,
            credentials: Some(("u".into(), "p".into())),
            bypass: vec!["skip.me".into()],
        }),
        ..Default::default()
    };
    Client::new()
        .send(get("http://example.test/x?y=1"), &s, None)
        .await
        .unwrap();
    let got = last(&log);
    assert_eq!(got.path, "http://example.test/x?y=1");
    assert_eq!(got.header("proxy-authorization"), Some("Basic dTpw"));
    assert!(matches!(
        Client::new()
            .send(get("http://skip.me.invalid/"), &s, None)
            .await
            .map(|r| r.last().status),
        Ok(200)
    ));
}

async fn tls_server(
    alpn: &[&[u8]],
    require_client: Option<rustls::RootCertStore>,
) -> (String, String, Log) {
    use std::sync::Arc;
    let key = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let b = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap();
    let b = match require_client {
        Some(roots) => b.with_client_cert_verifier(
            rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .unwrap(),
        ),
        None => b.with_no_client_auth(),
    };
    let der = rustls::pki_types::PrivateKeyDer::try_from(key.signing_key.serialize_der()).unwrap();
    let mut config = b
        .with_single_cert(vec![key.cert.der().clone()], der)
        .unwrap();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Log::default();
    let l = log.clone();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            let (acceptor, log) = (acceptor.clone(), l.clone());
            tokio::spawn(async move {
                let Ok(s) = acceptor.accept(s).await else {
                    return;
                };
                if s.get_ref().1.alpn_protocol() == Some(b"h2") {
                    let mut c = h2::server::handshake(s).await.unwrap();
                    while let Some(Ok((req, mut reply))) = c.accept().await {
                        tokio::spawn(async move {
                            let (head, mut body) = req.into_parts();
                            let mut n = 0;
                            while let Some(Ok(d)) = body.data().await {
                                n += d.len();
                                let _ = body.flow_control().release_capacity(d.len());
                            }
                            let text = format!("{} {} {n}", head.method, head.uri);
                            let r = http::Response::builder()
                                .header("x-h2", "1")
                                .body(())
                                .unwrap();
                            reply
                                .send_response(r, false)
                                .unwrap()
                                .send_data(text.into(), true)
                                .unwrap();
                        });
                    }
                } else {
                    echo_server::handle(s, log, 0).await;
                }
            });
        }
    });
    (format!("https://localhost:{port}"), key.cert.pem(), log)
}

#[tokio::test]
async fn tls_is_verified_unless_disabled_or_trusted() {
    let (url, ca, _) = tls_server(&[], None).await;
    assert!(matches!(send(get(&url)).await, Err(Error::Tls { .. })));
    let insecure = Settings {
        verify_tls: false,
        ..Default::default()
    };
    let r = Client::new()
        .send(get(&url), &insecure, None)
        .await
        .unwrap();
    assert!(r.last().timing.tls.is_some());
    assert_eq!(r.last().tls.as_deref(), Some("TLSv1.3"));
    let trusted = Settings {
        extra_ca_pem: Some(ca),
        ..Default::default()
    };
    Client::new().send(get(&url), &trusted, None).await.unwrap();
}

#[tokio::test]
async fn http2_is_used_when_asked_for() {
    let (url, _, _) = tls_server(&[b"h2", b"http/1.1"], None).await;
    let mut s = Settings {
        verify_tls: false,
        version: HttpVersion::Auto,
        ..Default::default()
    };
    let c = Client::new();
    let mut r = Request::new("POST", &format!("{url}/x?y=1"));
    r.headers = vec![
        ("Host".into(), "h".into()),
        ("Connection".into(), "keep-alive".into()),
    ];
    r.payload = Payload::Bytes(vec![1; 200_000]);
    let got = c.send(r, &s, None).await.unwrap();
    assert_eq!(got.last().version, "HTTP/2");
    assert!(
        String::from_utf8_lossy(&got.body).ends_with("/x?y=1 200000"),
        "{:?}",
        got.body
    );
    assert!(c.send(get(&url), &s, None).await.unwrap().last().reused);
    s.version = HttpVersion::Http1;
    assert_eq!(
        c.send(get(&url), &s, None).await.unwrap().last().version,
        "HTTP/1.1"
    );
}

#[test]
fn client_certificates_are_read_from_files() {
    let file = |n: &str| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(n)
    };
    let load = |cert: &str, key: Option<&str>, pass: &str| {
        ClientCert::from_files("h", &file(cert), key.map(file).as_deref(), pass).identity
    };
    use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
    let der = |(cert, key): (String, String)| {
        (
            CertificateDer::from_pem_slice(cert.as_bytes()).unwrap(),
            PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
        )
    };
    let pem = der(load("client.pem", Some("client-key.pem"), "").unwrap());
    assert_eq!(der(load("client.pfx", None, "secret").unwrap()), pem);
    assert!(load("client.pfx", None, "wrong").is_err());
    assert!(load("missing.pem", Some("client-key.pem"), "")
        .unwrap_err()
        .contains("missing.pem"));
}

#[tokio::test]
async fn client_certificates_are_sent() {
    let id = rcgen::generate_simple_self_signed(vec!["client".into()]).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(id.cert.der().clone()).unwrap();
    let (url, _, _) = tls_server(&[], Some(roots)).await;
    let mut s = Settings {
        verify_tls: false,
        ..Default::default()
    };
    assert!(Client::new().send(get(&url), &s, None).await.is_err());
    let identity = (id.cert.pem(), id.signing_key.serialize_pem());
    let port = url.rsplit_once(':').unwrap().1;
    // Another host or port must not see who the user is.
    for host in ["example.com", "localhost", "localhost:1", "*.localhost"] {
        s.client_certs = vec![ClientCert {
            host: host.into(),
            identity: Ok(identity.clone()),
        }];
        assert!(
            Client::new().send(get(&url), &s, None).await.is_err(),
            "{host}"
        );
    }
    let host = format!("localhost:{port}");
    s.client_certs = vec![ClientCert {
        host: host.clone(),
        identity: Err("no such file".into()),
    }];
    let error = Client::new().send(get(&url), &s, None).await.unwrap_err();
    assert!(error.to_string().contains("no such file"), "{error}");
    s.client_certs = vec![ClientCert {
        host,
        identity: Ok(identity),
    }];
    assert_eq!(
        Client::new()
            .send(get(&url), &s, None)
            .await
            .unwrap()
            .last()
            .status,
        200
    );
}
