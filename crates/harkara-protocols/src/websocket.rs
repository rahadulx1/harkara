use crate::{channel, start, text, Channel, Command, Data, Event, Inner, CLOSED, LOST};
use futures_util::{SinkExt, StreamExt};
use harkara_http::{Client, Headers, Request, Settings, Stream};
use std::time::Duration;
use tokio_tungstenite::{
    client_async_with_config,
    tungstenite::{
        self,
        handshake::client::generate_key,
        protocol::{CloseFrame, WebSocketConfig},
        Message,
    },
    WebSocketStream,
};

const LARGEST: usize = 256 << 20;
/// How long the server may take to agree to the end of a connection.
const GOODBYE: Duration = Duration::from_secs(3);

pub(crate) type Socket = WebSocketStream<Stream>;

/// Connects to a `ws`, `wss`, `http` or `https` address.
pub(crate) async fn connect(
    client: &Client,
    mut request: Request,
    settings: &Settings,
) -> Result<(Socket, Headers), String> {
    let url = &mut request.url;
    url.scheme = match url.scheme.as_str() {
        "ws" | "http" => "http".into(),
        "wss" | "https" => "https".into(),
        other => return Err(format!("{other}:// is not a WebSocket address")),
    };
    let secure = url.scheme == "https";
    let work = async {
        let stream = client.open(url, settings).await.map_err(text)?;
        let scheme = if secure { "wss" } else { "ws" };
        let mut b = http::Request::get(format!(
            "{scheme}://{}{}",
            url.authority, url.path_and_query
        ));
        let has = |name: &str| {
            request
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(name))
        };
        let own = [
            ("Host", url.authority.clone()),
            ("Connection", "Upgrade".into()),
            ("Upgrade", "websocket".into()),
            ("Sec-WebSocket-Version", "13".into()),
            ("Sec-WebSocket-Key", generate_key()),
        ];
        for (k, v) in own.iter().filter(|(k, _)| !has(k)) {
            b = b.header(*k, v);
        }
        for (k, v) in &request.headers {
            b = b.header(k, v.as_bytes());
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(LARGEST))
            .max_frame_size(Some(LARGEST));
        let opening = client_async_with_config(b.body(()).map_err(text)?, stream, Some(config));
        opening.await.map_err(|e| match e {
            tungstenite::Error::Http(r) => {
                let body = r.body().as_deref().unwrap_or_default();
                let body = String::from_utf8_lossy(&body[..body.len().min(500)]).into_owned();
                format!(
                    "the server answered {} instead of opening a WebSocket. {body}",
                    r.status()
                )
            }
            e => text(e),
        })
    };
    let limit = settings.timeout.unwrap_or(Duration::from_secs(60));
    let opened = tokio::time::timeout(limit, work).await;
    let (socket, response) = opened.map_err(|_| "the server did not answer in time")??;
    let value = |v: &http::HeaderValue| String::from_utf8_lossy(v.as_bytes()).into_owned();
    let headers = response.headers().iter();
    let headers = headers.map(|(k, v)| (k.to_string(), value(v))).collect();
    Ok((socket, headers))
}

/// Tells the server that the connection ends, and waits for it a moment.
pub(crate) async fn close(mut socket: Socket) -> String {
    let goodbye = async {
        let _ = socket.close(None).await;
        while let Some(Ok(_)) = socket.next().await {}
    };
    let _ = tokio::time::timeout(GOODBYE, goodbye).await;
    CLOSED.into()
}

pub(crate) fn closed_by(frame: Option<CloseFrame>) -> String {
    match frame {
        Some(f) if f.reason.is_empty() => format!("The server closed the connection: {}", f.code),
        Some(f) => format!("The server closed the connection: {} {}", f.code, f.reason),
        None => "The server closed the connection".into(),
    }
}

/// Opens a WebSocket. The headers of the request may name subprotocols and logins.
pub async fn open(
    client: &Client,
    request: Request,
    settings: &Settings,
) -> Result<Channel, String> {
    let (socket, headers) = connect(client, request, settings).await?;
    let (outer, inner) = channel();
    start(inner, |inner| run(socket, headers, inner));
    Ok(outer)
}

async fn run(mut socket: Socket, headers: Headers, mut inner: Inner) -> Result<String, String> {
    inner.tell(Event::Opened(headers)).await;
    loop {
        tokio::select! {
            command = inner.commands.recv() => match command {
                Some(Command::Message { data, .. }) => {
                    let message = match data {
                        Data::Text(t) => Message::text(t),
                        Data::Binary(b) => Message::binary(b),
                    };
                    socket.send(message).await.map_err(text)?;
                }
                Some(Command::Close) | None => return Ok(close(socket).await),
                Some(_) => inner.tell(Event::Notice("WebSocket has no topics".into())).await,
            },
            message = socket.next() => match message {
                Some(Ok(Message::Text(t))) => inner.message(None, Data::Text(t.to_string())).await,
                Some(Ok(Message::Binary(b))) => inner.message(None, Data::Binary(b.into())).await,
                Some(Ok(Message::Close(frame))) => {
                    let reason = closed_by(frame);
                    close(socket).await;
                    return Ok(reason);
                }
                // The library answers pings by itself.
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(text(e)),
                None => return Err(LOST.into()),
            },
        }
    }
}
