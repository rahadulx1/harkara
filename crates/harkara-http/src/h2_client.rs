use crate::{
    body::{Body, Decoder},
    connect::{each_chunk, Stream},
    find, Error, EventSink, Exchange, Request,
};
use bytes::Bytes;
use h2::client::SendRequest;
use std::{future::poll_fn, time::Instant};
use tokio::sync::Mutex;

/// Headers that HTTP/2 forbids or replaces with pseudo headers.
const CONNECTION_HEADERS: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "upgrade",
    "http2-settings",
];

pub(crate) async fn handshake(stream: Stream) -> Result<SendRequest<Bytes>, Error> {
    let mut builder = h2::client::Builder::new();
    builder
        .initial_window_size(4 << 20)
        .initial_connection_window_size(16 << 20)
        .enable_push(false);
    let (sender, connection) = builder.handshake(stream).await?;
    tokio::spawn(connection);
    Ok(sender)
}

/// The head of a request, as HTTP/2 and HTTP/3 want it.
pub(crate) fn head(
    request: &Request,
    exchange: &Exchange,
    version: http::Version,
) -> Result<http::Request<()>, Error> {
    let url = &request.url;
    let authority = find(&exchange.request_headers, "host").unwrap_or(&url.authority);
    let invalid = |e: http::Error| Error::InvalidUrl(format!("{}: {e}", url.href));
    let uri = http::Uri::builder()
        .scheme(url.scheme.as_str())
        .authority(authority)
        .path_and_query(url.path_and_query.as_str())
        .build()
        .map_err(invalid)?;
    let mut head = http::Request::builder()
        .method(request.method.as_str())
        .uri(uri)
        .version(version);
    for (k, v) in &exchange.request_headers {
        let name = k.to_ascii_lowercase();
        if !CONNECTION_HEADERS.contains(&name.as_str()) {
            head = head.header(name, v.as_bytes());
        }
    }
    head.body(()).map_err(invalid)
}

pub(crate) fn read_head<B>(exchange: &mut Exchange, response: &http::Response<B>) {
    exchange.status = response.status().as_u16();
    exchange.reason = response
        .status()
        .canonical_reason()
        .unwrap_or_default()
        .into();
    let text = |v: &http::HeaderValue| String::from_utf8_lossy(v.as_bytes()).into_owned();
    exchange.response_headers = response
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), text(v)))
        .collect();
}

pub(crate) async fn run(
    sender: SendRequest<Bytes>,
    request: &Request,
    exchange: &mut Exchange,
    events: Option<&EventSink>,
) -> Result<Body, Error> {
    let start = Instant::now();
    let head = head(request, exchange, http::Version::HTTP_2)?;
    let empty = request.payload.is_empty();
    let mut sender = sender.ready().await?;
    let (response, upload) = sender.send_request(head, empty)?;
    let upload = async {
        if empty {
            return Ok(());
        }
        let upload = Mutex::new(upload);
        each_chunk(&request.payload, |chunk| send_chunk(&upload, chunk)).await?;
        upload.lock().await.send_data(Bytes::new(), true)?;
        Ok::<_, Error>(())
    };
    let receive = async {
        let response = response.await?;
        exchange.timing.wait = start.elapsed();
        read_head(exchange, &response);

        let start = Instant::now();
        let mut decoder = Decoder::new(exchange, events)?;
        let mut body = response.into_body();
        let mut size = 0;
        while let Some(chunk) = body.data().await {
            let chunk = chunk?;
            body.flow_control().release_capacity(chunk.len())?;
            size += chunk.len() as u64;
            decoder.push(&chunk)?;
        }
        exchange.encoded_size = size;
        let body = decoder.finish(size > 0)?;
        exchange.timing.download = start.elapsed();
        Ok::<_, Error>(body)
    };
    let (mut upload, mut receive) = (std::pin::pin!(upload), std::pin::pin!(receive));
    let mut uploading = true;
    loop {
        tokio::select! {
            // The server may answer and reset the upload; its response still counts.
            _ = &mut upload, if uploading => uploading = false,
            r = &mut receive => return r,
        }
    }
}

/// Sends a chunk as the peer's flow-control window allows.
async fn send_chunk(upload: &Mutex<h2::SendStream<Bytes>>, mut chunk: Bytes) -> Result<(), Error> {
    let mut upload = upload.lock().await;
    while !chunk.is_empty() {
        upload.reserve_capacity(chunk.len());
        let ready = poll_fn(|cx| upload.poll_capacity(cx))
            .await
            .ok_or(Error::Incomplete)??;
        let n = ready.min(chunk.len());
        upload.send_data(chunk.split_to(n), false)?;
    }
    Ok(())
}
