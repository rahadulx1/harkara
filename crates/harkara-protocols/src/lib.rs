//! Protocols that keep a connection open. All of them look the same to their user: a
//! [`Channel`] that takes commands and reports events.

pub mod grpc;
pub mod mqtt;
pub mod socketio;
pub mod websocket;

use harkara_http::Headers;
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq)]
pub enum Data {
    Text(String),
    Binary(Vec<u8>),
}

impl Data {
    fn new(bytes: Vec<u8>) -> Self {
        String::from_utf8(bytes).map_or_else(|e| Self::Binary(e.into_bytes()), Self::Text)
    }

    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Text(t) => t.as_bytes(),
            Self::Binary(b) => b,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// The name is the event in Socket.IO and the topic in MQTT. Others have none.
    Message { name: Option<String>, data: Data },
    /// MQTT only.
    Subscribe(String),
    /// MQTT only.
    Unsubscribe(String),
    /// Ends the connection. In gRPC it only ends the input; the answer may go on.
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// With the headers of the answer, if the protocol has any.
    Opened(Headers),
    Message {
        name: Option<String>,
        data: Data,
    },
    /// Something the user should know, for example a refused subscription.
    Notice(String),
    /// Always the last event.
    Closed {
        reason: String,
        error: bool,
    },
}

/// Dropping it closes the connection.
pub struct Channel {
    pub commands: mpsc::Sender<Command>,
    pub events: mpsc::Receiver<Event>,
}

/// Room for messages that the user has not read yet. A full queue makes the server wait.
const QUEUE: usize = 256;

struct Inner {
    commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
}

impl Inner {
    async fn tell(&self, event: Event) {
        let _ = self.events.send(event).await;
    }

    async fn message(&self, name: Option<String>, data: Data) {
        self.tell(Event::Message { name, data }).await;
    }
}

fn channel() -> (Channel, Inner) {
    let (commands, received) = mpsc::channel(QUEUE);
    let (sender, events) = mpsc::channel(QUEUE);
    let outer = Channel { commands, events };
    let inner = Inner {
        commands: received,
        events: sender,
    };
    (outer, inner)
}

/// Runs a protocol until it ends, and reports how.
fn start<F>(inner: Inner, work: impl FnOnce(Inner) -> F + Send + 'static)
where
    F: std::future::Future<Output = Result<String, String>> + Send + 'static,
{
    let events = inner.events.clone();
    tokio::spawn(async move {
        let closed = match work(inner).await {
            Ok(reason) => Event::Closed {
                reason,
                error: false,
            },
            Err(reason) => Event::Closed {
                reason,
                error: true,
            },
        };
        let _ = events.send(closed).await;
    });
}

const CLOSED: &str = "Connection closed";
const LOST: &str = "The server ended the connection";

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}
