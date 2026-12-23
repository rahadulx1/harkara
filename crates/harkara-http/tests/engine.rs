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

/// Answers each connection with `reply` and keeps what it received.
async fn canned(
    reply: String,
) -> (
    std::net::SocketAddr,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let log = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let l = log.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let (mut got, mut b) = (vec![], [0; 4096]);
            while let Ok(Ok(n)) =
                tokio::time::timeout(Duration::from_millis(100), s.read(&mut b)).await
            {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&b[..n]);
            }
            l.lock().unwrap().push(String::from_utf8(got).unwrap());
            let _ = s.write_all(reply.as_bytes()).await;
        }
    });
    (address, log)
}

const DONE: &str = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

#[tokio::test]
async fn redirects_to_another_host_carry_no_secrets() {
    let (b, second) = canned(DONE.into()).await;
    let (a, _) = canned(format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{}/o\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", b.port())).await;
    let mut r = get(&format!("http://bob:hunter2@{a}/x?a=b@c#frag"));
    r.headers.push(("Cookie".into(), "sid=1".into()));
    send(r).await.unwrap();
    let second = second.lock().unwrap()[0].to_lowercase();
    assert!(
        second.contains(&format!("referer: http://{a}/x?a=b@c\r\n")),
        "{second}"
    );
    assert!(
        !second.contains("sid=1") && !second.contains("hunter2"),
        "{second}"
    );
}

#[tokio::test]
async fn a_typed_chunked_header_gets_a_chunked_body() {
    let (a, log) = canned(DONE.into()).await;
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "hello").unwrap();
    for payload in [
        Payload::Bytes(b"hello".to_vec()),
        Payload::file(file.path()).unwrap(),
        Payload::Empty,
    ] {
        let mut r = get(&format!("http://{a}/x"));
        r.method = "POST".into();
        r.payload = payload;
        r.headers
            .push(("Transfer-Encoding".into(), "chunked".into()));
        send(r).await.unwrap();
    }
    let bodies: Vec<_> = log
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.split_once("\r\n\r\n").unwrap().1.to_owned())
        .collect();
    assert_eq!(
        bodies,
        [
            "5\r\nhello\r\n0\r\n\r\n",
            "5\r\nhello\r\n0\r\n\r\n",
            "0\r\n\r\n"
        ]
    );
}

#[tokio::test]
async fn a_server_may_stream_its_answer_while_it_reads() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let size = 20_000_000;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let (mut got, mut b) = (vec![], vec![0; 65536]);
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = s.read(&mut b).await.unwrap();
            got.extend_from_slice(&b[..n]);
        }
        let start = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        s.write_all(&got[start..]).await.unwrap();
        let mut left = size - (got.len() - start);
        while left > 0 {
            let n = s.read(&mut b).await.unwrap();
            s.write_all(&b[..n]).await.unwrap();
            left -= n;
        }
    });
    let mut r = get(&format!("http://{address}/"));
    r.method = "POST".into();
    r.payload = Payload::Bytes(vec![b'x'; size]);
    r.headers.push(("Content-Length".into(), size.to_string()));
    let r = tokio::time::timeout(Duration::from_secs(20), send(r))
        .await
        .expect("no hang")
        .unwrap();
    assert_eq!(r.body.len(), size);
}

#[tokio::test]
async fn private_connections_are_not_shared() {
    let (h, _) = start().await;
    let client = Client::new();
    let mut reused = vec![];
    for name in [Some("a"), Some("a"), None, Some("b")] {
        let s = Settings {
            private_connection: name.map(str::to_owned),
            ..Default::default()
        };
        reused.push(
            client
                .send(get(&format!("http://{h}/")), &s, None)
                .await
                .unwrap()
                .last()
                .reused,
        );
    }
    assert_eq!(reused, [false, true, false, false]);
}

#[tokio::test]
async fn an_address_cannot_add_headers() {
    let (h, log) = start().await;
    let mut r = get(&format!("http://{h}/"));
    r.url.path_and_query = "/x HTTP/1.1\r\nEvil: 1\r\nA: ".into();
    assert!(matches!(send(r).await, Err(Error::InvalidUrl(_))));
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn server_events_are_reported_while_the_response_is_open() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = listener.local_addr().unwrap();
    let (go_on, wait) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let _ = s.read(&mut [0; 4096]).await;
        let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nConnection: close\r\n\r\n";
        s.write_all(head).await.unwrap();
        s.write_all(b"\xef\xbb\xbf: comment\r\nid: 7\r\nevent: tick\r\ndata: on")
            .await
            .unwrap();
        s.write_all(b"e\r\ndata:two\r\n\r\n").await.unwrap();
        // The rest only comes once the first event was reported.
        wait.await.unwrap();
        s.write_all(b"data: last\r\rdata: unfinished")
            .await
            .unwrap();
    });
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    let settings = Settings {
        on_event: Some(harkara_http::EventSink::new(move |e| {
            let _ = sender.send(e);
        })),
        ..Default::default()
    };
    let client = Client::new();
    let request = client.send(get(&format!("http://{a}/")), &settings, None);
    let check = async {
        let first = events.recv().await.unwrap();
        assert_eq!(
            (first.id.as_str(), first.event.as_str(), first.data.as_str()),
            ("7", "tick", "one\ntwo")
        );
        go_on.send(()).unwrap();
        let second = events.recv().await.unwrap();
        assert_eq!(
            (
                second.id.as_str(),
                second.event.as_str(),
                second.data.as_str()
            ),
            ("7", "message", "last")
        );
    };
    let both = async { tokio::join!(request, check) };
    let (r, ()) = tokio::time::timeout(Duration::from_secs(5), both)
        .await
        .expect("events arrive early");
    assert!(r.unwrap().body.ends_with(b"unfinished"));
    assert!(events.try_recv().is_err());
}

/// Answers with the request it got, or redirects `/away` to another socket.
#[cfg(unix)]
fn unix_server(path: &std::path::Path) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::UnixListener::bind(path).unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buffer = [0; 4096];
            let n = stream.read(&mut buffer).await.unwrap_or(0);
            let text = String::from_utf8_lossy(&buffer[..n]).into_owned();
            let head = match text.split(' ').nth(1) {
                Some("/near") => "302 Found\r\nLocation: /here",
                _ => "200 OK",
            };
            let answer = format!(
                "HTTP/1.1 {head}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{text}",
                text.len()
            );
            let _ = stream.write_all(answer.as_bytes()).await;
        }
    });
}

#[cfg(unix)]
#[tokio::test]
async fn unix_sockets_are_reached_only_when_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a b.sock");
    unix_server(&path);
    let path = path.display().to_string();
    let url = |p: &str| format!("http://unix:{path}:{p}");
    let body = |r: harkara_http::Response| String::from_utf8(r.body.to_vec()).unwrap();

    let got = body(send(get(&url("/v1/info?a=1"))).await.unwrap());
    assert!(got.starts_with("GET /v1/info?a=1 HTTP/1.1\r\n"), "{got}");
    assert!(got.contains("\r\nHost: localhost\r\n"), "{got}");
    // A redirect stays on the same socket.
    let got = body(send(get(&url("/near"))).await.unwrap());
    assert!(got.starts_with("GET /here "), "{got}");

    let only = |list: &[&str]| Settings {
        unix_sockets: Some(list.iter().map(|s| s.to_string()).collect()),
        ..Default::default()
    };
    let client = Client::new();
    assert!(client
        .send(get(&url("/x")), &only(&[&path]), None)
        .await
        .is_ok());
    let refused = client.send(get(&url("/x")), &only(&["/other"]), None).await;
    assert!(matches!(refused, Err(Error::Socket(s)) if s == path));
}

#[cfg(unix)]
#[tokio::test]
async fn a_server_cannot_redirect_to_a_unix_socket() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.sock");
    unix_server(&path);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let location = format!("http://unix:{}:/x", path.display());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0; 4096]).await;
        let answer =
            format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n");
        let _ = stream.write_all(answer.as_bytes()).await;
        let _ = stream.read(&mut [0; 1]).await;
    });
    let refused = send(get(&format!("http://{address}/"))).await;
    assert!(matches!(refused, Err(Error::Socket(_))), "{refused:?}");
}

/// Answers with method, path and size of the body, over QUIC.
async fn h3_server() -> (String, String) {
    use std::sync::Arc;
    let key = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let der = rustls::pki_types::PrivateKeyDer::try_from(key.signing_key.serialize_der()).unwrap();
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![key.cert.der().clone()], der)
        .unwrap();
    config.alpn_protocols = vec![b"h3".to_vec()];
    let config = quinn::crypto::rustls::QuicServerConfig::try_from(config).unwrap();
    let config = quinn::ServerConfig::with_crypto(Arc::new(config));
    let endpoint = quinn::Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let port = endpoint.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            tokio::spawn(async move {
                let Ok(connection) = incoming.await else {
                    return;
                };
                let connection = h3_quinn::Connection::new(connection);
                let mut server: h3::server::Connection<_, bytes::Bytes> =
                    h3::server::Connection::new(connection).await.unwrap();
                while let Ok(Some(resolver)) = server.accept().await {
                    let (head, mut stream) = resolver.resolve_request().await.unwrap();
                    let mut n = 0;
                    while let Ok(Some(data)) = stream.recv_data().await {
                        n += bytes::Buf::remaining(&data);
                    }
                    let host = head.headers().get("host").is_some();
                    let text = format!("{} {} {n} {host}", head.method(), head.uri());
                    let answer = http::Response::builder().header("x-h3", "1");
                    let answer = answer.body(()).unwrap();
                    stream.send_response(answer).await.unwrap();
                    stream.send_data(text.into()).await.unwrap();
                    stream.finish().await.unwrap();
                }
            });
        }
    });
    (format!("https://localhost:{port}"), key.cert.pem())
}

#[tokio::test]
async fn http3_is_used_when_asked_for() {
    let (url, ca) = h3_server().await;
    let mut s = Settings {
        version: HttpVersion::Http3,
        extra_ca_pem: Some(ca),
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
    let last = got.last();
    assert_eq!((last.version, last.status), ("HTTP/3", 200));
    assert_eq!(last.tls.as_deref(), Some("TLSv1.3"));
    assert!(last.timing.tls.is_some() && last.remote.is_some());
    let text = String::from_utf8_lossy(&got.body).into_owned();
    assert!(text.ends_with("/x?y=1 200000 false"), "{text}");
    assert!(c.send(get(&url), &s, None).await.unwrap().last().reused);

    // An unknown certificate, plain HTTP and a proxy are refused.
    s.extra_ca_pem = None;
    let e = c.send(get(&url), &s, None).await.unwrap_err();
    assert!(matches!(e, Error::Tls { .. }), "{e}");
    let e = c.send(get("http://localhost:1/"), &s, None).await;
    assert!(e.unwrap_err().to_string().contains("https"));
    s.proxy = Some(harkara_http::Proxy {
        address: "127.0.0.1:1".into(),
        credentials: None,
        bypass: vec![],
    });
    let e = c.send(get(&url), &s, None).await.unwrap_err();
    assert!(e.to_string().contains("proxy"), "{e}");
}
