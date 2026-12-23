//! Runs Postman scripts.
//!
//! The `pm` API is Postman's own sandbox bundle (`js/vendor`), hosted in QuickJS. Each
//! [`Sandbox`] owns one thread, because a QuickJS runtime cannot move between threads. Scripts
//! have no file, process or network access: requests and cookies are handed to the caller as
//! [`Event`]s, and the caller decides how to answer.

mod convert;
pub mod flatted;
mod vm;

pub use convert::Converter;

use serde_json::Value;
use std::{
    sync::{mpsc, Arc},
    time::Duration,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// A response body, shared with the thread of the script.
pub type SharedBody = Arc<Vec<u8>>;

#[derive(Debug, Clone)]
pub struct SandboxOptions {
    pub memory_limit: usize,
}

impl Default for SandboxOptions {
    fn default() -> Self {
        Self {
            memory_limit: 128 * 1024 * 1024,
        }
    }
}

/// One script run.
#[derive(Debug, Clone)]
pub struct Execution {
    pub id: String,
    /// Postman event JSON: `{listen, script: {exec}}`.
    pub event: Value,
    /// Variables, request, response and cookies visible to the script.
    pub context: Value,
    /// Iteration details behind `pm.info`.
    pub cursor: Value,
    pub legacy: Value,
    pub timeout: Option<Duration>,
    /// Response bodies. JSON refers to one as [`body_stream`].
    pub bodies: Vec<SharedBody>,
    /// Packages for `pm.require`, as `{name: {data} or {error}}`. Without any, there is no
    /// `pm.require`.
    pub packages: Option<Value>,
}

/// The `stream` of a response whose body is handed over separately, without a detour through JSON.
pub fn body_stream(index: usize) -> Value {
    serde_json::json!({"type": "Host", "data": index})
}

#[derive(Debug, Clone, PartialEq)]
pub struct Assertion {
    pub name: String,
    pub passed: bool,
    pub skipped: bool,
    pub error: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Console {
        level: String,
        args: Vec<Value>,
    },
    Assertion(Assertion),
    /// An uncaught error. The script may still finish.
    Error(Value),
    /// `pm.sendRequest`. Answer with [`Sandbox::respond_request`].
    Request {
        event_id: Value,
        request: Value,
    },
    /// Cookie jar access. Answer with [`Sandbox::respond_cookies`].
    Cookies {
        event_id: Value,
        method: String,
        args: Vec<Value>,
    },
    /// `pm.vault`. Answer with [`Sandbox::respond_vault`].
    Vault {
        event_id: Value,
        /// `get`, `set` or `unset`.
        command: String,
        args: Vec<Value>,
    },
    SkipRequest,
    /// Always the last event.
    Done {
        error: Option<Value>,
        execution: Value,
    },
}

enum Command {
    Execute(Box<Execution>, UnboundedSender<Event>),
    WarmUp,
    /// Event name prefix and arguments; the running execution's ID is appended.
    Respond(&'static str, Vec<Value>, Option<SharedBody>),
}

/// A handle to one script thread. Scripts sent to the same sandbox run one after another.
#[derive(Clone)]
pub struct Sandbox {
    commands: mpsc::Sender<Command>,
}

impl Sandbox {
    pub fn new(options: SandboxOptions) -> Self {
        let (commands, inbox) = mpsc::channel();
        std::thread::Builder::new()
            .name("script".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || vm::serve(inbox, options))
            .expect("start the script thread");
        Self { commands }
    }

    /// Gets ready for the first script in the background.
    pub fn warm_up(&self) {
        let _ = self.commands.send(Command::WarmUp);
    }

    /// Starts a script. Dropping the receiver stops it.
    pub fn execute(&self, execution: Execution) -> UnboundedReceiver<Event> {
        let (events, receiver) = unbounded_channel();
        // If the thread died, the receiver closes at once and the caller sees no `Done`.
        let _ = self
            .commands
            .send(Command::Execute(Box::new(execution), events));
        receiver
    }

    /// Answers [`Event::Request`] with a Postman response object or an error message.
    /// Without a body, the response must hold its own `stream`.
    pub fn respond_request(
        &self,
        event_id: &Value,
        result: Result<(Value, Option<SharedBody>), String>,
    ) {
        let (result, body) = match result {
            Ok((response, body)) => (Ok(response), body),
            Err(e) => (Err(e), None),
        };
        self.respond("execution.response.", event_id, result, body);
    }

    pub fn respond_cookies(&self, event_id: &Value, result: Result<Value, String>) {
        self.respond("execution.cookies.", event_id, result, None);
    }

    pub fn respond_vault(&self, event_id: &Value, result: Result<Value, String>) {
        self.respond("execution.vault.", event_id, result, None);
    }

    fn respond(
        &self,
        event: &'static str,
        event_id: &Value,
        result: Result<Value, String>,
        body: Option<SharedBody>,
    ) {
        let id = event_id.clone();
        let args = match result {
            Ok(v) => vec![id, Value::Null, v],
            Err(message) => vec![id, serde_json::json!({"name": "Error", "message": message})],
        };
        let _ = self.commands.send(Command::Respond(event, args, body));
    }
}
