use harkara_http::{Client, Settings};
use harkara_protocols::{grpc, grpc::Schema, Channel, Command, Data, Event};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::net::TcpListener;

const PROTO: &str = r#"syntax = "proto3";
package shop;
import "common/item.proto";
service Shop {
  rpc Get (Query) returns (common.Item);
  rpc List (Query) returns (stream common.Item);
  rpc Add (stream common.Item) returns (Query);
  rpc Chat (stream common.Item) returns (stream common.Item);
}
message Query { int64 id = 1; repeated string tags = 2; common.Item like = 3; map<string, bool> flags = 4; }
"#;
const ITEM: &str = r#"syntax = "proto3";
package common;
enum Size { SMALL = 0; LARGE = 1; }
message Item { string name = 1; double price = 2; Size size = 3; bytes image = 4; Item parent = 5; }
"#;

fn protos() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("common")).unwrap();
    std::fs::write(dir.path().join("shop.proto"), PROTO).unwrap();
    std::fs::write(dir.path().join("common/item.proto"), ITEM).unwrap();
    dir
}

fn schema() -> Schema {
    let dir = protos();
    Schema::from_files(&[dir.path().join("shop.proto")], &[]).unwrap()
}

/// Sends every message back, unless the item asks for an error.
async fn echo() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut c = h2::server::handshake(s).await.unwrap();
                while let Some(Ok((r, mut answer))) = c.accept().await {
                    tokio::spawn(async move {
                        assert_eq!(r.headers()["content-type"], "application/grpc");
                        assert_eq!(r.headers()["te"], "trailers");
                        let head =
                            http::Response::builder().header("content-type", "application/grpc");
                        if r.headers().get("x-fail").is_some() {
                            let head = head
                                .header("grpc-status", "5")
                                .header("grpc-message", "no%20caf%C3%A9");
                            answer.send_response(head.body(()).unwrap(), true).unwrap();
                            return;
                        }
                        let path = r.uri().path().to_owned();
                        let mut out = answer.send_response(head.body(()).unwrap(), false).unwrap();
                        let mut body = r.into_body();
                        while let Some(Ok(b)) = body.data().await {
                            let _ = body.flow_control().release_capacity(b.len());
                            // One byte at a time, so messages arrive in pieces.
                            for part in b.chunks(1).filter(|_| path != "/shop.Shop/Add") {
                                out.send_data(part.to_vec().into(), false).unwrap();
                            }
                        }
                        if path == "/shop.Shop/Add" {
                            out.send_data(b"\0\0\0\0\x02\x08\x07"[..].into(), false)
                                .unwrap();
                        }
                        let mut trailers = http::HeaderMap::new();
                        trailers.insert("grpc-status", "0".parse().unwrap());
                        out.send_trailers(trailers).unwrap();
                    });
                }
            });
        }
    });
    format!("grpc://{address}")
}

async fn next(c: &mut Channel) -> Event {
    let wait = tokio::time::timeout(Duration::from_secs(5), c.events.recv());
    wait.await
        .expect("an event in time")
        .expect("an open channel")
}

async fn message(c: &mut Channel) -> Value {
    loop {
        match next(c).await {
            Event::Opened(_) => {}
            Event::Message {
                data: Data::Text(t),
                ..
            } => return serde_json::from_str(&t).unwrap(),
            other => panic!("{other:?}"),
        }
    }
}

async fn say(c: &Channel, v: Value) {
    let data = Data::Text(v.to_string());
    c.commands
        .send(Command::Message { name: None, data })
        .await
        .unwrap();
}

async fn call(url: &str, method: &str, headers: &[(&str, &str)]) -> Channel {
    let headers = headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    grpc::open(
        &Client::new(),
        url,
        &Settings::default(),
        headers,
        &schema(),
        method,
    )
    .await
    .unwrap()
}

#[test]
fn a_schema_lists_methods_and_shows_examples() {
    let s = schema();
    let list: Vec<_> = s
        .methods()
        .into_iter()
        .map(|m| (m.name, m.client_streaming, m.server_streaming))
        .collect();
    let expect = [
        ("Get", false, false),
        ("List", false, true),
        ("Add", true, false),
        ("Chat", true, true),
    ];
    assert_eq!(
        list,
        expect.map(|(n, c, s)| (format!("shop.Shop/{n}"), c, s))
    );
    let item = json!({"name": "", "price": 0.0, "size": "SMALL", "image": "", "parent": null});
    let query = json!({"id": "0", "tags": [""], "like": item, "flags": {"": false}});
    let example: Value = serde_json::from_str(&s.example("shop.Shop/Get").unwrap()).unwrap();
    assert_eq!(example, query);
    let e = Schema::from_files(&["/nowhere/x.proto".into()], &[])
        .err()
        .unwrap();
    assert!(e.contains("x.proto"), "{e}");
}

#[tokio::test]
async fn all_four_kinds_of_calls() {
    let url = echo().await;
    let ok = |e: Event| {
        assert!(
            matches!(&e, Event::Closed { error: false, reason } if reason == "OK"),
            "{e:?}"
        )
    };
    // One message ends the input by itself. The schema gives the item the id 1 as a name.
    let mut c = call(&url, "shop.Shop/List", &[]).await;
    say(&c, json!({"like": {"name": "x"}})).await;
    // The echo of a Query read as an Item: field 3 does not fit an enum and is left out or fails.
    assert!(!matches!(
        next(&mut c).await,
        Event::Closed { error: false, .. }
    ));
    let mut c = call(&url, "shop.Shop/Add", &[]).await;
    say(&c, json!({"name": "a"})).await;
    say(&c, json!({"name": "b"})).await;
    c.commands.send(Command::Close).await.unwrap();
    assert_eq!(message(&mut c).await["id"], "7");
    ok(next(&mut c).await);
    let mut c = call(&url, "shop.Shop/Chat", &[]).await;
    for name in ["one", "two"] {
        say(&c, json!({"name": name, "size": "LARGE"})).await;
        let m = message(&mut c).await;
        assert_eq!(
            (m["name"].as_str(), m["size"].as_str()),
            (Some(name), Some("LARGE"))
        );
    }
    c.commands.send(Command::Close).await.unwrap();
    ok(next(&mut c).await);
}

#[tokio::test]
async fn errors_have_a_name_and_wrong_messages_are_not_sent() {
    let url = echo().await;
    let mut c = call(&url, "shop.Shop/Get", &[("x-fail", "1")]).await;
    say(&c, json!({})).await;
    let e = loop {
        if let Event::Closed {
            reason,
            error: true,
        } = next(&mut c).await
        {
            break reason;
        }
    };
    assert_eq!(e, "NOT_FOUND: no café");
    let mut c = call(&url, "shop.Shop/Chat", &[]).await;
    say(&c, json!({"nam": 1})).await;
    let notice = loop {
        if let Event::Notice(n) = next(&mut c).await {
            break n;
        }
    };
    assert!(notice.contains("nam"), "{notice}");
    say(&c, json!({"name": "still open"})).await;
    assert_eq!(message(&mut c).await["name"], "still open");
}

#[tokio::test]
async fn the_schema_can_come_from_the_server() {
    let dir = protos();
    let set = protox::Compiler::new([dir.path()])
        .unwrap()
        .include_imports(true)
        .open_file("shop.proto")
        .unwrap()
        .encode_file_descriptor_set();
    let builder = || {
        tonic_reflection::server::Builder::configure().register_encoded_file_descriptor_set(&set)
    };
    let ports = [
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
    ];
    let addresses = ports.each_ref().map(|p| p.local_addr().unwrap());
    let [new, old] = ports.map(tonic::transport::server::TcpIncoming::from);
    let server = tonic::transport::Server::builder().add_service(builder().build_v1().unwrap());
    tokio::spawn(server.serve_with_incoming(new));
    // Many servers only know the older version.
    let server =
        tonic::transport::Server::builder().add_service(builder().build_v1alpha().unwrap());
    tokio::spawn(server.serve_with_incoming(old));
    for a in addresses {
        let s = Schema::from_server(
            &Client::new(),
            &format!("grpc://{a}"),
            &Settings::default(),
            vec![],
        )
        .await
        .unwrap();
        assert!(s.methods().iter().any(|m| m.name == "shop.Shop/Chat"));
        assert!(s.example("shop.Shop/Get").unwrap().contains("SMALL"));
    }
    let e = Schema::from_server(
        &Client::new(),
        &echo().await,
        &Settings::default(),
        vec![("x-fail".into(), "1".into())],
    )
    .await;
    assert!(e.err().unwrap().contains("NOT_FOUND"));
}

#[tokio::test]
async fn a_server_that_forgets_imports_is_understood() {
    use prost::Message;
    let dir = protos();
    let mut c = protox::Compiler::new([dir.path()]).unwrap();
    let mut set = c
        .include_imports(true)
        .open_file("shop.proto")
        .unwrap()
        .file_descriptor_set();
    for f in &mut set.file {
        f.dependency.clear();
    }
    let service = tonic_reflection::server::Builder::configure()
        .register_encoded_file_descriptor_set(&set.encode_to_vec())
        .build_v1()
        .unwrap();
    let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = port.local_addr().unwrap();
    let port = tonic::transport::server::TcpIncoming::from(port);
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming(port),
    );
    let s = Schema::from_server(
        &Client::new(),
        &format!("grpc://{a}"),
        &Settings::default(),
        vec![],
    )
    .await
    .unwrap();
    assert!(s.example("shop.Shop/Get").unwrap().contains("SMALL"));
}
