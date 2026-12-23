//! Settings of a tab that keeps a connection open.

use harkara_http::{Client, Request, Settings};
use harkara_protocols::{grpc, mqtt, socketio, websocket, Channel, Command, Data};
pub use harkara_protocols::{
    grpc::Schema, Command as ChannelCommand, Data as ChannelData, Event as ChannelEvent,
};
use harkara_vars::Variables;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    WebSocket,
    SocketIo,
    Mqtt,
    Grpc,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::WebSocket, Kind::SocketIo, Kind::Mqtt, Kind::Grpc];

    pub fn label(self) -> &'static str {
        match self {
            Kind::WebSocket => "WebSocket",
            Kind::SocketIo => "Socket.IO",
            Kind::Mqtt => "MQTT",
            Kind::Grpc => "gRPC",
        }
    }
}

/// What the user typed. Variables are still in it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Setup {
    pub kind: Kind,
    pub url: String,
    /// One `Name: value` per line.
    pub headers: String,
    /// JSON for the Socket.IO server.
    pub auth: String,
    pub user: String,
    pub password: String,
    pub client_id: String,
    /// MQTT topics, one per line.
    pub topics: String,
    /// Proto files. Without them the server is asked.
    pub protos: Vec<String>,
    pub method: String,
    /// The event or topic of the next message.
    pub name: String,
    pub message: String,
}

impl Setup {
    pub fn to_value(&self) -> Value {
        json!({
            "kind": self.kind.label(),
            "url": self.url,
            "headers": self.headers,
            "auth": self.auth,
            "user": self.user,
            "password": self.password,
            "clientId": self.client_id,
            "topics": self.topics,
            "protos": self.protos,
            "method": self.method,
            "name": self.name,
            "message": self.message,
        })
    }

    pub fn from_value(v: &Value) -> Self {
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        let kind = Kind::ALL.into_iter().find(|k| v["kind"] == k.label());
        let protos = v["protos"].as_array().into_iter().flatten();
        Self {
            kind: kind.unwrap_or_default(),
            url: text("url"),
            headers: text("headers"),
            auth: text("auth"),
            user: text("user"),
            password: text("password"),
            client_id: text("clientId"),
            topics: text("topics"),
            protos: protos
                .filter_map(|p| p.as_str())
                .map(str::to_owned)
                .collect(),
            method: text("method"),
            name: text("name"),
            message: text("message"),
        }
    }

    /// The same settings with values in place of variables.
    pub(crate) fn resolved(&self, variables: &Variables) -> Self {
        let r = |s: &str| variables.resolve(s);
        Self {
            url: r(self.url.trim()),
            headers: r(&self.headers),
            auth: r(&self.auth),
            user: r(&self.user),
            password: r(&self.password),
            client_id: r(&self.client_id),
            topics: r(&self.topics),
            ..self.clone()
        }
    }

    fn header_list(&self) -> Result<Vec<(String, String)>, String> {
        let lines = self
            .headers
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty());
        lines
            .map(|l| match l.split_once(':') {
                Some((k, v)) => Ok((k.trim().to_owned(), v.trim().to_owned())),
                None => Err(format!("\"{l}\" is not a header. Write it as Name: value")),
            })
            .collect()
    }

    /// Reads the services of a gRPC server.
    pub(crate) async fn schema(&self, client: &Client, s: &Settings) -> Result<Schema, String> {
        if self.protos.is_empty() {
            return Schema::from_server(client, &self.url, s, self.header_list()?).await;
        }
        let files: Vec<PathBuf> = self.protos.iter().map(PathBuf::from).collect();
        let read = tokio::task::spawn_blocking(move || Schema::from_files(&files, &[]));
        read.await.map_err(|e| e.to_string())?
    }

    pub(crate) async fn open(&self, client: &Client, s: &Settings) -> Result<Channel, String> {
        if self.url.is_empty() {
            return Err("Enter an address first".into());
        }
        // Without a scheme, assume an unencrypted local server, as for requests.
        let with_scheme = |scheme: &str| match self.url.contains("://") {
            true => self.url.clone(),
            false => format!("{scheme}://{}", self.url),
        };
        let request = |scheme: &str| -> Result<Request, String> {
            let mut r = Request::new("GET", &with_scheme(scheme));
            r.headers = self.header_list()?;
            Ok(r)
        };
        match self.kind {
            Kind::WebSocket => websocket::open(client, request("ws")?, s).await,
            Kind::SocketIo => {
                let auth = Some(self.auth.trim()).filter(|a| !a.is_empty());
                let auth = auth.map(serde_json::from_str).transpose();
                let auth = auth.map_err(|e| format!("The login data is not JSON: {e}"))?;
                socketio::open(client, request("http")?, s, auth).await
            }
            Kind::Mqtt => {
                let options = mqtt::Options {
                    client_id: self.client_id.clone(),
                    login: Some((self.user.clone(), self.password.clone()))
                        .filter(|(u, _)| !u.is_empty()),
                    ..Default::default()
                };
                let channel = mqtt::open(client, &with_scheme("mqtt"), s, options).await?;
                let topics = self.topics.lines().map(str::trim);
                for topic in topics.filter(|t| !t.is_empty()) {
                    let _ = channel
                        .commands
                        .send(Command::Subscribe(topic.into()))
                        .await;
                }
                Ok(channel)
            }
            Kind::Grpc => {
                if self.method.is_empty() {
                    return Err("Load the methods and choose one first".into());
                }
                let schema = self.schema(client, s).await?;
                let headers = self.header_list()?;
                grpc::open(client, &self.url, s, headers, &schema, &self.method).await
            }
        }
    }
}

/// A method of a gRPC server, for the user to choose.
#[derive(Debug, Clone, PartialEq)]
pub struct MethodInfo {
    pub name: String,
    /// Takes more than one message.
    pub client_streaming: bool,
    pub server_streaming: bool,
    pub example: String,
}

pub(crate) fn methods(schema: &Schema) -> Vec<MethodInfo> {
    let info = |m: grpc::Method| MethodInfo {
        example: schema.example(&m.name).unwrap_or_default(),
        name: m.name,
        client_streaming: m.client_streaming,
        server_streaming: m.server_streaming,
    };
    schema.methods().into_iter().map(info).collect()
}

/// A message as the user typed it.
pub fn message(name: &str, text: String) -> Command {
    Command::Message {
        name: Some(name.to_owned()).filter(|n| !n.is_empty()),
        data: Data::Text(text),
    }
}
