//! Server-sent events, reported while their response is still open.

use std::{fmt, sync::Arc};

#[derive(Debug, Clone, PartialEq)]
pub struct ServerEvent {
    pub id: String,
    /// `message` when the server does not name it.
    pub event: String,
    pub data: String,
}

/// Hears about every event of `text/event-stream` responses.
#[derive(Clone)]
pub struct EventSink(Arc<dyn Fn(ServerEvent) + Send + Sync>);

impl EventSink {
    pub fn new(f: impl Fn(ServerEvent) + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }
}

impl fmt::Debug for EventSink {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("EventSink")
    }
}

/// Splits a stream into events, as the HTML standard describes.
pub(crate) struct Parser {
    sink: EventSink,
    line: Vec<u8>,
    first_line: bool,
    after_cr: bool,
    id: String,
    event: String,
    data: String,
}

impl Parser {
    pub fn new(sink: EventSink) -> Self {
        Self {
            sink,
            line: vec![],
            first_line: true,
            after_cr: false,
            id: String::new(),
            event: String::new(),
            data: String::new(),
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        for &b in bytes {
            let after_cr = std::mem::replace(&mut self.after_cr, b == b'\r');
            match b {
                b'\n' if after_cr => {}
                b'\r' | b'\n' => {
                    let line = std::mem::take(&mut self.line);
                    self.end_line(&line);
                }
                _ => self.line.push(b),
            }
        }
    }

    fn end_line(&mut self, mut line: &[u8]) {
        if std::mem::take(&mut self.first_line) {
            line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        }
        let line = String::from_utf8_lossy(line);
        if line.is_empty() {
            let mut event = std::mem::take(&mut self.event);
            let mut data = std::mem::take(&mut self.data);
            if data.pop().is_none() {
                return;
            }
            if event.is_empty() {
                event = "message".into();
            }
            let id = self.id.clone();
            return (self.sink.0)(ServerEvent { id, event, data });
        }
        let (field, value) = line.split_once(':').unwrap_or((&line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            "event" => self.event = value.into(),
            "id" if !value.contains('\0') => self.id = value.into(),
            _ => {}
        }
    }
}
