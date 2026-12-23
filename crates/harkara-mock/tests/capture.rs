use harkara_http::{Client, Payload, Proxy, Request, Settings};
use harkara_mock::capture::{collection, serve, Authority, Captured};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

type Seen = Arc<Mutex<Vec<Captured>>>;

async fn proxy(authority: Authority) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let seen = Seen::default();
    let log = seen.clone();
    let upstream = Settings {
        verify_tls: false,
        ..Default::default()
    };
    let log = Arc::new(move |c| log.lock().unwrap().push(c));
    tokio::spawn(serve(listener, Arc::new(authority), upstream, log));
    (address, seen)
}

/// An HTTPS server with its own certificate.
async fn secure_server() -> (String, echo_server::Log) {
    let dir = tempfile::tempdir().unwrap();
    let config = Authority::open(dir.path())
        .unwrap()
        .server_config("localhost")
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(config);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = echo_server::Log::default();
    let l = log.clone();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            if let Ok(s) = acceptor.accept(s).await {
                tokio::spawn(echo_server::handle(s, l.clone(), 0));
            }
        }
    });
    (format!("https://localhost:{port}"), log)
}

fn through(address: &str, ca: Option<String>) -> Settings {
    Settings {
        proxy: Some(Proxy {
            address: address.into(),
            credentials: None,
            bypass: vec![],
        }),
        extra_ca_pem: ca,
        ..Default::default()
    }
}

fn post(url: &str, body: &str) -> Request {
    let mut r = Request::new("POST", url);
    r.headers = vec![
        ("Content-Type".into(), "application/json".into()),
        ("Content-Length".into(), body.len().to_string()),
    ];
    r.payload = Payload::Bytes(body.into());
    r
}

#[tokio::test]
async fn plain_and_secure_requests_are_captured() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Authority::open(dir.path()).unwrap();
    let ca = authority.certificate_pem().to_owned();
    let (address, seen) = proxy(authority).await;
    let (plain, plain_log) = echo_server::start().await;
    let (secure, secure_log) = secure_server().await;
    // The client verifies the certificate that the proxy made for `localhost`.
    let settings = through(&address, Some(ca));
    for base in [format!("http://{plain}"), secure.clone()] {
        let r = post(&format!("{base}/orders?x=1"), "{\"a\": 1}");
        let r = Client::new().send(r, &settings, None).await.unwrap();
        assert_eq!(r.last().status, 200);
    }
    for log in [plain_log, secure_log] {
        let log = log.lock().unwrap();
        assert_eq!(
            (log[0].path.as_str(), log[0].body.as_slice()),
            ("/orders?x=1", &b"{\"a\": 1}"[..])
        );
        assert_eq!(log[0].header("proxy-connection"), None);
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen[1].url, format!("{secure}/orders?x=1"));
    let c = collection("Captured", &seen);
    let item = &c["item"][1];
    assert_eq!(item["name"], "POST /orders");
    assert_eq!(item["request"]["method"], "POST");
    assert_eq!(item["request"]["body"]["raw"], "{\"a\": 1}");
    let headers = item["request"]["header"].as_array().unwrap();
    assert_eq!(headers.len(), 1, "{headers:?}");
    assert_eq!(headers[0]["value"], json!("application/json"));
}

#[tokio::test]
async fn failures_are_reported_and_the_certificate_can_be_downloaded() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Authority::open(dir.path()).unwrap();
    let ca = authority.certificate_pem().to_owned();
    let (address, seen) = proxy(authority).await;
    let get = |url: String| Request::new("GET", &url);
    let settings = through(&address, None);
    // Nothing listens on port 1.
    let r = Client::new()
        .send(get("http://127.0.0.1:1/".into()), &settings, None)
        .await
        .unwrap();
    assert_eq!(r.last().status, 502);
    assert_eq!(seen.lock().unwrap()[0].status, None);
    let own = get(format!("http://{address}/ca.pem"));
    let r = Client::new()
        .send(own, &Settings::default(), None)
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&r.body), ca);
}

#[test]
fn the_authority_is_kept_and_its_key_is_private() {
    let dir = tempfile::tempdir().unwrap();
    let first = Authority::open(dir.path())
        .unwrap()
        .certificate_pem()
        .to_owned();
    assert_eq!(
        Authority::open(dir.path()).unwrap().certificate_pem(),
        first
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("ca-key.pem"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
