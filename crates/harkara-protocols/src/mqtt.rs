//! MQTT 3.1.1 over TCP or TLS. Messages are sent with QoS 0 or 1 and received with any.

use crate::{channel, start, text, Channel, Command, Data, Event, Inner, CLOSED, LOST};
use bytes::{Buf, BytesMut};
use harkara_http::{Client, Request, Settings, Stream};
use std::{collections::HashMap, collections::HashSet, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{interval_at, Instant};

const LARGEST: usize = 64 << 20;

#[derive(Debug, Clone)]
pub struct Options {
    pub client_id: String,
    pub login: Option<(String, String)>,
    /// Ask for a confirmation of each message, in both directions.
    pub confirm: bool,
    pub retain: bool,
    pub keep_alive: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            // Empty lets the server choose one.
            client_id: String::new(),
            login: None,
            confirm: true,
            retain: false,
            keep_alive: Duration::from_secs(60),
        }
    }
}

fn put(out: &mut Vec<u8>, s: &str) -> Result<(), String> {
    let len = u16::try_from(s.len()).map_err(|_| "a name or password is too long")?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn packet(kind: u8, body: &[u8]) -> Result<Vec<u8>, String> {
    if body.len() >= 1 << 28 {
        return Err("the message is too large for MQTT".into());
    }
    let (mut out, mut left) = (vec![kind], body.len());
    loop {
        let more = left >= 128;
        out.push((left % 128) as u8 | if more { 128 } else { 0 });
        left /= 128;
        if !more {
            break;
        }
    }
    out.extend_from_slice(body);
    Ok(out)
}

/// Takes one whole packet from the front.
fn take(buffer: &mut BytesMut) -> Result<Option<(u8, BytesMut)>, String> {
    let mut len = 0usize;
    for i in 0..4 {
        let Some(b) = buffer.get(1 + i) else {
            return Ok(None);
        };
        len |= usize::from(b & 127) << (7 * i);
        if b & 128 == 0 {
            if len > LARGEST {
                return Err("the server sent a message that is too large".into());
            }
            if buffer.len() < 2 + i + len {
                return Ok(None);
            }
            let kind = buffer[0];
            buffer.advance(2 + i);
            return Ok(Some((kind, buffer.split_to(len))));
        }
    }
    Err("the server does not speak MQTT".into())
}

async fn receive(stream: &mut Stream, buffer: &mut BytesMut) -> Result<(u8, BytesMut), String> {
    loop {
        if let Some(p) = take(buffer)? {
            return Ok(p);
        }
        // Nothing is lost when this is cancelled: the buffer keeps what has arrived.
        if stream.read_buf(buffer).await.map_err(text)? == 0 {
            return Err(LOST.into());
        }
    }
}

fn number(body: &mut BytesMut) -> Result<u16, String> {
    body.try_get_u16()
        .map_err(|_| "the server sent an incomplete packet".into())
}

/// Connects to an `mqtt` or `mqtts` address.
pub async fn open(
    client: &Client,
    address: &str,
    settings: &Settings,
    options: Options,
) -> Result<Channel, String> {
    let (scheme, rest) = address.split_once("://").unwrap_or(("mqtt", address));
    let (scheme, port) = match scheme {
        "mqtt" | "tcp" => ("http", "1883"),
        "mqtts" | "ssl" => ("https", "8883"),
        other => return Err(format!("{other}:// is not an MQTT address")),
    };
    let mut url = Request::new("", &format!("{scheme}://{rest}")).url;
    url.port.get_or_insert_with(|| port.into());
    if !url.authority.ends_with(&format!(":{port}")) && !url.authority.contains(':') {
        url.authority = format!("{}:{port}", url.authority);
    }
    let mut body = b"\0\x04MQTT\x04".to_vec();
    // Clean session, password, user.
    body.push(0x02 | if options.login.is_some() { 0xc0 } else { 0 });
    let seconds = u16::try_from(options.keep_alive.as_secs()).unwrap_or(u16::MAX);
    body.extend_from_slice(&seconds.to_be_bytes());
    put(&mut body, &options.client_id)?;
    if let Some((user, password)) = &options.login {
        put(&mut body, user)?;
        put(&mut body, password)?;
    }
    let hello = packet(0x10, &body)?;
    let mut buffer = BytesMut::new();
    let work = async {
        let mut stream = client.open(&url, settings).await.map_err(text)?;
        stream.write_all(&hello).await.map_err(text)?;
        stream.flush().await.map_err(text)?;
        let (kind, answer) = receive(&mut stream, &mut buffer).await?;
        match (kind, answer.get(1)) {
            (0x20, Some(0)) => Ok(stream),
            (0x20, Some(code)) => Err(match code {
                1 => "the server does not support MQTT 3.1.1".into(),
                2 => "the server refused the client id".into(),
                3 => "the server is not available".into(),
                4 => "the user name or password is wrong".into(),
                5 => "the server does not allow this client".into(),
                n => format!("the server refused the connection with code {n}"),
            }),
            _ => Err("the server does not speak MQTT".to_owned()),
        }
    };
    let limit = settings.timeout.unwrap_or(Duration::from_secs(60));
    let opened = tokio::time::timeout(limit, work).await;
    let stream = opened.map_err(|_| "the server did not answer in time")??;
    let (outer, inner) = channel();
    start(inner, move |inner| run(stream, buffer, options, inner));
    Ok(outer)
}

async fn run(
    mut stream: Stream,
    mut buffer: BytesMut,
    options: Options,
    mut inner: Inner,
) -> Result<String, String> {
    inner.tell(Event::Opened(vec![])).await;
    let mut last_id = 0u16;
    let mut next_id = || {
        last_id = last_id.checked_add(1).unwrap_or(1);
        last_id.to_be_bytes()
    };
    let mut subscriptions = HashMap::new();
    // Messages of QoS 2 that were reported but may be sent again.
    let mut reported = HashSet::new();
    let period = options.keep_alive.max(Duration::from_secs(1)) / 2;
    let mut ping = interval_at(Instant::now() + period, period);
    let mut unanswered = 0;
    loop {
        let out = tokio::select! {
            command = inner.commands.recv() => match command {
                Some(Command::Message { name, data }) => {
                    let topic = name.unwrap_or_default();
                    if topic.is_empty() || topic.contains(['+', '#', '\0']) {
                        inner.tell(Event::Notice("A message needs a topic without + and #".into())).await;
                        continue;
                    }
                    let mut body = vec![];
                    put(&mut body, &topic)?;
                    let mut kind = 0x30 | u8::from(options.retain);
                    if options.confirm {
                        kind |= 0x02;
                        body.extend_from_slice(&next_id());
                    }
                    body.extend_from_slice(data.as_bytes());
                    packet(kind, &body)?
                }
                Some(Command::Subscribe(topic)) => {
                    let id = next_id();
                    let mut body = id.to_vec();
                    put(&mut body, &topic)?;
                    body.push(u8::from(options.confirm));
                    subscriptions.insert(u16::from_be_bytes(id), topic);
                    packet(0x82, &body)?
                }
                Some(Command::Unsubscribe(topic)) => {
                    let mut body = next_id().to_vec();
                    put(&mut body, &topic)?;
                    packet(0xa2, &body)?
                }
                Some(Command::Close) | None => {
                    let _ = stream.write_all(&[0xe0, 0]).await;
                    let _ = stream.shutdown().await;
                    return Ok(CLOSED.into());
                }
            },
            received = receive(&mut stream, &mut buffer) => {
                let (kind, mut body) = received?;
                unanswered = 0;
                match kind >> 4 {
                    3 => {
                        let len = usize::from(number(&mut body)?);
                        if body.len() < len {
                            return Err("the server sent an incomplete packet".into());
                        }
                        let topic = String::from_utf8_lossy(&body.split_to(len)).into_owned();
                        let qos = kind >> 1 & 3;
                        let id = if qos > 0 { number(&mut body)? } else { 0 };
                        if qos < 2 || reported.insert(id) {
                            inner.message(Some(topic), Data::new(body.to_vec())).await;
                        }
                        let [a, b] = id.to_be_bytes();
                        match qos {
                            0 => continue,
                            1 => vec![0x40, 2, a, b],
                            _ => vec![0x50, 2, a, b],
                        }
                    }
                    6 => {
                        let id = number(&mut body)?;
                        reported.remove(&id);
                        let [a, b] = id.to_be_bytes();
                        vec![0x70, 2, a, b]
                    }
                    9 => {
                        let topic = subscriptions.remove(&number(&mut body)?);
                        if body.first() == Some(&0x80) {
                            let topic = topic.unwrap_or_default();
                            let notice = format!("The server refused the subscription to {topic}");
                            inner.tell(Event::Notice(notice)).await;
                        }
                        continue;
                    }
                    _ => continue,
                }
            },
            _ = ping.tick() => {
                if unanswered == 3 {
                    return Err("the server stopped answering".into());
                }
                unanswered += 1;
                vec![0xc0, 0]
            }
        };
        stream.write_all(&out).await.map_err(text)?;
        stream.flush().await.map_err(text)?;
    }
}
