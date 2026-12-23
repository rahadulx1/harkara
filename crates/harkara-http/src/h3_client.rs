use crate::{
    body::{Body, Decoder},
    connect::each_chunk,
    h2_client::{head, read_head},
    Error, EventSink, Exchange, Request,
};
use bytes::{Buf, Bytes};
use quinn::crypto::rustls::QuicClientConfig;
use std::{
    future::poll_fn,
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

/// Servers without HTTP/3 simply do not answer.
const CONNECT_LIMIT: Duration = Duration::from_secs(10);

pub(crate) type Sender = h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>;

fn broken(e: impl std::fmt::Display) -> Error {
    Error::Http3(e.to_string())
}

pub(crate) fn quic_config(tls: &rustls::ClientConfig) -> Result<quinn::ClientConfig, Error> {
    let crypto = QuicClientConfig::try_from(tls.clone()).map_err(broken)?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    // A slow answer must not look like a lost connection.
    transport.keep_alive_interval(Some(Duration::from_secs(5)));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

/// Opens a connection to one address. A failed TLS handshake is told apart by its kind.
pub(crate) async fn connect(
    address: SocketAddr,
    host: &str,
    config: quinn::ClientConfig,
) -> io::Result<quinn::Connection> {
    let local: SocketAddr = match address {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let endpoint = quinn::Endpoint::client(local)?;
    let connecting = endpoint.connect_with(config, address, host);
    let connecting = connecting.map_err(io::Error::other)?;
    let connected = tokio::time::timeout(CONNECT_LIMIT, connecting).await;
    let silent = |_| io::Error::new(io::ErrorKind::TimedOut, "no answer over HTTP/3");
    connected.map_err(silent)?.map_err(|e| {
        let is_tls = matches!(&e, quinn::ConnectionError::TransportError(t) if (0x100..0x200).contains(&u64::from(t.code)));
        let kind = if is_tls {
            io::ErrorKind::InvalidData
        } else {
            io::ErrorKind::ConnectionRefused
        };
        io::Error::new(kind, e)
    })
}

pub(crate) async fn handshake(connection: quinn::Connection) -> Result<Sender, Error> {
    let connection = h3_quinn::Connection::new(connection);
    let (mut driver, sender) = h3::client::new(connection).await.map_err(broken)?;
    tokio::spawn(async move { poll_fn(|cx| driver.poll_close(cx)).await });
    Ok(sender)
}

pub(crate) async fn run(
    mut sender: Sender,
    request: &Request,
    exchange: &mut Exchange,
    events: Option<&EventSink>,
) -> Result<Body, Error> {
    let start = Instant::now();
    let head = head(request, exchange, http::Version::HTTP_3)?;
    let stream = sender.send_request(head).await.map_err(broken)?;
    let (upload, mut download) = stream.split();
    let upload = Mutex::new(upload);
    let upload = async {
        each_chunk(&request.payload, |chunk| async {
            upload.lock().await.send_data(chunk).await.map_err(broken)
        })
        .await?;
        upload.lock().await.finish().await.map_err(broken)
    };
    let receive = async {
        let response = download.recv_response().await.map_err(broken)?;
        exchange.timing.wait = start.elapsed();
        read_head(exchange, &response);

        let start = Instant::now();
        let mut decoder = Decoder::new(exchange, events)?;
        let mut size = 0;
        while let Some(mut chunk) = download.recv_data().await.map_err(broken)? {
            while chunk.has_remaining() {
                let part = chunk.chunk();
                let length = part.len();
                size += length as u64;
                decoder.push(part)?;
                chunk.advance(length);
            }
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
            // The server may answer without reading everything; its response still counts.
            _ = &mut upload, if uploading => uploading = false,
            r = &mut receive => return r,
        }
    }
}
