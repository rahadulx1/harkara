use futures_util::{SinkExt, StreamExt};
use harkara_http::{Client, Request, Settings};
use harkara_protocols::{mqtt, socketio, websocket, Channel, Command, Data, Event};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::{self, Message};

async fn next(c: &mut Channel) -> Event {
    let wait = tokio::time::timeout(Duration::from_secs(5), c.events.recv());
    wait.await
        .expect("an event in time")
        .expect("an open channel")
}

fn text(name: Option<&str>, t: &str) -> Event {
    Event::Message {
        name: name.map(Into::into),
        data: Data::Text(t.into()),
    }
}

fn say(name: Option<&str>, t: &str) -> Command {
    Command::Message {
        name: name.map(Into::into),
        data: Data::Text(t.into()),
    }
}

/// Runs `answer` for each message and sends what it returns. Also returns the headers it got.
async fn ws_server(
    greeting: &'static [&'static str],
    answer: impl Fn(Message) -> Vec<Message> + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let seen = Arc::new(Mutex::new(vec![]));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            #[allow(clippy::result_large_err)]
            let note = |r: &tungstenite::handshake::server::Request,
                        mut a: tungstenite::handshake::server::Response| {
                let token = r
                    .headers()
                    .get("x-token")
                    .map(|v| v.to_str().unwrap().to_owned());
                log.lock()
                    .unwrap()
                    .push(format!("{} {}", r.uri(), token.unwrap_or_default()));
                if let Some(p) = r.headers().get("sec-websocket-protocol") {
                    a.headers_mut().insert("sec-websocket-protocol", p.clone());
                }
                Ok(a)
            };
            let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(s, note).await else {
                continue;
            };
            for g in greeting {
                ws.send(Message::text(*g)).await.unwrap();
            }
            while let Some(Ok(m)) = ws.next().await {
                for a in answer(m) {
                    let _ = ws.send(a).await;
                }
            }
        }
    });
    (address, seen)
}

#[tokio::test]
async fn websocket_messages_go_both_ways() {
    let echo = |m: Message| match m {
        Message::Text(_) | Message::Binary(_) => vec![m],
        _ => vec![],
    };
    let (address, seen) = ws_server(&["hello"], echo).await;
    let mut r = Request::new("GET", &format!("ws://{address}/chat?room=1"));
    r.headers = vec![
        ("X-Token".into(), "abc".into()),
        ("Sec-WebSocket-Protocol".into(), "v1".into()),
    ];
    let mut c = websocket::open(&Client::new(), r, &Settings::default())
        .await
        .unwrap();
    assert!(
        matches!(next(&mut c).await, Event::Opened(h) if h.iter().any(|(k, v)| k == "sec-websocket-protocol" && v == "v1"))
    );
    assert_eq!(next(&mut c).await, text(None, "hello"));
    c.commands.send(say(None, "héllo")).await.unwrap();
    assert_eq!(next(&mut c).await, text(None, "héllo"));
    let binary = Data::Binary(vec![0, 255]);
    c.commands
        .send(Command::Message {
            name: None,
            data: binary.clone(),
        })
        .await
        .unwrap();
    assert_eq!(
        next(&mut c).await,
        Event::Message {
            name: None,
            data: binary
        }
    );
    c.commands.send(Command::Close).await.unwrap();
    assert!(matches!(
        next(&mut c).await,
        Event::Closed { error: false, .. }
    ));
    assert_eq!(seen.lock().unwrap()[0], "/chat?room=1 abc");
}

#[tokio::test]
async fn a_refused_websocket_says_why() {
    let (host, _log) = echo_server::start().await;
    let r = Request::new("GET", &format!("ws://{host}/"));
    let e = websocket::open(&Client::new(), r, &Settings::default())
        .await
        .err()
        .unwrap();
    assert!(e.contains("200"), "{e}");
}

#[tokio::test]
async fn socketio_events_acks_and_pings() {
    let answer = |m: Message| {
        let t = match &m {
            Message::Text(t) => t.as_str(),
            _ => return vec![],
        };
        let reply = |s: &str| vec![Message::text(s)];
        match t {
            "40/admin,{\"token\":\"t\"}" => reply("40/admin,{\"sid\":\"s1\"}"),
            "42/admin,[\"chat\",{\"a\":1},\"b\"]" => reply("42/admin,[\"reply\",\"hi\",2]"),
            "42/admin,[\"plain\",\"not json\"]" => reply("2"),
            "3" => reply("42/admin,7[\"wants ack\"]"),
            "43/admin,7[]" => reply("41/admin,"),
            other => panic!("unexpected {other}"),
        }
    };
    let (address, seen) = ws_server(
        &["0{\"sid\":\"x\",\"upgrades\":[],\"pingInterval\":25000,\"pingTimeout\":20000}"],
        answer,
    )
    .await;
    let r = Request::new("GET", &format!("http://{address}/admin?x=1"));
    let auth = Some(serde_json::json!({"token": "t"}));
    let mut c = socketio::open(&Client::new(), r, &Settings::default(), auth)
        .await
        .unwrap();
    assert!(matches!(next(&mut c).await, Event::Opened(_)));
    c.commands
        .send(say(Some("chat"), "[{\"a\":1},\"b\"]"))
        .await
        .unwrap();
    assert_eq!(next(&mut c).await, text(Some("reply"), "[\"hi\",2]"));
    // Text that is not a JSON list is one argument.
    c.commands
        .send(say(Some("plain"), "not json"))
        .await
        .unwrap();
    assert_eq!(next(&mut c).await, text(Some("wants ack"), "[]"));
    assert!(matches!(next(&mut c).await, Event::Closed { .. }));
    assert_eq!(
        seen.lock().unwrap()[0],
        "/socket.io/?x=1&EIO=4&transport=websocket "
    );
}

#[tokio::test]
async fn mqtt_connects_subscribes_and_publishes() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut expect = async |bytes: &[u8]| {
            let mut got = vec![0; bytes.len()];
            s.read_exact(&mut got).await.unwrap();
            assert_eq!(got, bytes);
            // The answer to each packet, in the order of the packets below.
            match bytes[0] {
                0x10 => s.write_all(&[0x20, 2, 0, 0]).await.unwrap(),
                0x82 => s.write_all(&[0x90, 3, 0, 1, 1]).await.unwrap(),
                // QoS 1, topic "a/b", packet 5.
                0x32 => s
                    .write_all(b"\x40\x02\x00\x02\x32\x08\x00\x03a/b\x00\x05!")
                    .await
                    .unwrap(),
                _ => {}
            }
        };
        // Protocol MQTT 4, flags user+password+clean, keep alive 60, client id "me", u, p.
        expect(b"\x10\x14\x00\x04MQTT\x04\xc2\x00\x3c\x00\x02me\x00\x01u\x00\x01p").await;
        expect(b"\x82\x08\x00\x01\x00\x03a/#\x01").await;
        expect(b"\x32\x09\x00\x03a/b\x00\x02hi").await;
        expect(&[0x40, 2, 0, 5]).await;
        expect(&[0xe0, 0]).await;
    });
    let options = mqtt::Options {
        client_id: "me".into(),
        login: Some(("u".into(), "p".into())),
        ..Default::default()
    };
    let mut c = mqtt::open(
        &Client::new(),
        &format!("mqtt://{address}"),
        &Settings::default(),
        options,
    )
    .await
    .unwrap();
    assert!(matches!(next(&mut c).await, Event::Opened(_)));
    c.commands
        .send(Command::Subscribe("a/#".into()))
        .await
        .unwrap();
    c.commands.send(say(Some("a/b"), "hi")).await.unwrap();
    assert_eq!(next(&mut c).await, text(Some("a/b"), "!"));
    c.commands.send(Command::Close).await.unwrap();
    assert!(matches!(
        next(&mut c).await,
        Event::Closed { error: false, .. }
    ));
    server.await.unwrap();
}
