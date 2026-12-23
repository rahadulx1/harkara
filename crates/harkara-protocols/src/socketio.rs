//! Socket.IO 3 and 4 over a WebSocket. Binary attachments are reported, but not decoded.

use crate::{channel, start, text, websocket, Channel, Command, Data, Event, Inner, LOST};
use futures_util::{SinkExt, StreamExt};
use harkara_http::{Client, Headers, Request, Settings};
use serde_json::Value;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

/// The path of the address is the namespace, as in the official client.
pub async fn open(
    client: &Client,
    mut request: Request,
    settings: &Settings,
    auth: Option<Value>,
) -> Result<Channel, String> {
    let target = request.url.path_and_query.clone();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let namespace = if path.is_empty() { "/" } else { path }.to_owned();
    let query = match query {
        "" => String::new(),
        q => format!("{q}&"),
    };
    request.url.path_and_query = format!("/socket.io/?{query}EIO=4&transport=websocket");
    let (mut socket, headers) = websocket::connect(client, request, settings).await?;
    let limit = settings.timeout.unwrap_or(Duration::from_secs(20));
    let hello = async {
        // `0` opens the lower layer, `40` joins the namespace.
        let open = loop {
            match socket.next().await {
                Some(Ok(Message::Text(t))) => break t.to_string(),
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(text(e)),
                None => return Err(LOST.to_owned()),
            }
        };
        let open: Value = match open.strip_prefix('0') {
            Some(o) => serde_json::from_str(o).map_err(text)?,
            None => return Err("this is not a Socket.IO 3 or 4 server".into()),
        };
        let auth = auth.map(|a| a.to_string()).unwrap_or_default();
        let join = format!("40{}{auth}", prefix(&namespace));
        socket.send(Message::text(join)).await.map_err(text)?;
        let ms = |k: &str, default| Duration::from_millis(open[k].as_u64().unwrap_or(default));
        Ok(ms("pingInterval", 25_000) + ms("pingTimeout", 20_000))
    };
    let silence = tokio::time::timeout(limit, hello).await;
    let silence = silence.map_err(|_| "the server did not answer in time")??;
    let (outer, inner) = channel();
    start(inner, move |inner| {
        run(socket, headers, namespace, silence, inner)
    });
    Ok(outer)
}

/// The main namespace is not written.
fn prefix(namespace: &str) -> String {
    match namespace {
        "/" => String::new(),
        n => format!("{n},"),
    }
}

/// Splits `/namespace,12[...]` into namespace, id and the rest.
fn parts(mut s: &str) -> (&str, &str, &str) {
    let mut namespace = "/";
    if s.starts_with('/') {
        (namespace, s) = s.split_once(',').unwrap_or((s, ""));
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    (namespace, &s[..digits], &s[digits..])
}

async fn run(
    mut socket: websocket::Socket,
    mut headers: Headers,
    namespace: String,
    silence: Duration,
    mut inner: Inner,
) -> Result<String, String> {
    let ns = prefix(&namespace);
    let mut heard = tokio::time::Instant::now();
    let mut joined = false;
    loop {
        tokio::select! {
            command = inner.commands.recv(), if joined => match command {
                Some(Command::Message { name, data }) => {
                    let Data::Text(data) = data else {
                        inner.tell(Event::Notice("Binary Socket.IO messages are not supported".into())).await;
                        continue;
                    };
                    let mut list = vec![Value::from(name.unwrap_or_else(|| "message".into()))];
                    match serde_json::from_str(&data) {
                        Ok(Value::Array(arguments)) => list.extend(arguments),
                        Ok(one) => list.push(one),
                        Err(_) if data.is_empty() => {}
                        Err(_) => list.push(data.into()),
                    }
                    let packet = format!("42{ns}{}", Value::Array(list));
                    socket.send(Message::text(packet)).await.map_err(text)?;
                }
                Some(Command::Close) | None => {
                    let _ = socket.send(Message::text(format!("41{ns}"))).await;
                    return Ok(websocket::close(socket).await);
                }
                Some(_) => inner.tell(Event::Notice("Socket.IO has no topics".into())).await,
            },
            message = socket.next() => {
                heard = tokio::time::Instant::now();
                let packet = match message {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Binary(b))) => {
                        inner.message(Some("(attachment)".into()), Data::Binary(b.into())).await;
                        continue;
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let reason = websocket::closed_by(frame);
                        websocket::close(socket).await;
                        return Ok(reason);
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(text(e)),
                    None => return Err(LOST.into()),
                };
                if packet.as_str() == "2" {
                    socket.send(Message::text("3")).await.map_err(text)?;
                    continue;
                }
                let Some(kind) = packet.get(..2) else { continue };
                let mut rest = &packet[2..];
                if matches!(kind, "45" | "46") {
                    // The number of attachments that follow.
                    rest = rest.split_once('-').map_or(rest, |(_, r)| r);
                }
                let (from, id, body) = parts(rest);
                if from != namespace {
                    continue;
                }
                match kind {
                    "40" => {
                        joined = true;
                        inner.tell(Event::Opened(std::mem::take(&mut headers))).await;
                    }
                    "41" => {
                        websocket::close(socket).await;
                        return Ok("The server closed the namespace".into());
                    }
                    "42" | "45" => {
                        let list: Vec<Value> = serde_json::from_str(body).map_err(text)?;
                        let mut list = list.into_iter();
                        let name = match list.next() {
                            Some(Value::String(s)) => s,
                            other => other.unwrap_or_default().to_string(),
                        };
                        let arguments = Value::Array(list.collect()).to_string();
                        inner.message(Some(name), Data::Text(arguments)).await;
                        if !id.is_empty() {
                            let ack = format!("43{ns}{id}[]");
                            socket.send(Message::text(ack)).await.map_err(text)?;
                        }
                    }
                    "44" => {
                        let error: Value = serde_json::from_str(body).unwrap_or_default();
                        let message = error["message"].as_str().unwrap_or(body);
                        return Err(format!("the server refused the connection: {message}"));
                    }
                    _ => {}
                }
            }
            _ = tokio::time::sleep_until(heard + silence) => {
                return Err("the server stopped answering".into());
            }
        }
    }
}
