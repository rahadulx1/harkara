//! gRPC calls with messages written as JSON. The schema comes from proto files or the server.

use crate::{channel, start, text, Channel, Command, Data, Event, Inner, CLOSED};
use bytes::{Buf, Bytes, BytesMut};
use h2::client::{ResponseFuture, SendRequest};
use harkara_http::{Client, Headers, HttpVersion, Request, Settings};
use prost::Message as _;
use prost_reflect::{
    prost_types::{DescriptorProto, FileDescriptorProto},
    DescriptorPool, DynamicMessage, FieldDescriptor, Kind, MessageDescriptor, MethodDescriptor,
    SerializeOptions,
};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::poll_fn,
    path::PathBuf,
    time::Duration,
};

const LARGEST: usize = 64 << 20;
const CODES: [&str; 17] = [
    "OK",
    "CANCELLED",
    "UNKNOWN",
    "INVALID_ARGUMENT",
    "DEADLINE_EXCEEDED",
    "NOT_FOUND",
    "ALREADY_EXISTS",
    "PERMISSION_DENIED",
    "RESOURCE_EXHAUSTED",
    "FAILED_PRECONDITION",
    "ABORTED",
    "OUT_OF_RANGE",
    "UNIMPLEMENTED",
    "INTERNAL",
    "UNAVAILABLE",
    "DATA_LOSS",
    "UNAUTHENTICATED",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Method {
    /// `package.Service/Method`
    pub name: String,
    pub client_streaming: bool,
    pub server_streaming: bool,
}

#[derive(Debug, Clone)]
pub struct Schema(DescriptorPool);

impl Schema {
    /// Reads proto files. Imports are searched in `includes` and next to the files.
    pub fn from_files(files: &[PathBuf], includes: &[PathBuf]) -> Result<Self, String> {
        let mut folders = includes.to_vec();
        for f in files {
            let parent = f.parent().filter(|p| !p.as_os_str().is_empty());
            let parent = parent.map_or_else(|| PathBuf::from("."), Into::into);
            if !folders.contains(&parent) {
                folders.push(parent);
            }
        }
        let set = protox::compile(files, folders).map_err(|e| {
            let place = e.file().map(|f| format!("{f}: ")).unwrap_or_default();
            format!("{place}{e}")
        })?;
        let pool = DescriptorPool::from_file_descriptor_set(set).map_err(text)?;
        Ok(Self(pool))
    }

    /// Asks the server with the gRPC reflection service.
    pub async fn from_server(
        client: &Client,
        address: &str,
        settings: &Settings,
        metadata: Headers,
    ) -> Result<Self, String> {
        let work = async {
            let mut last = String::new();
            for version in ["v1", "v1alpha"] {
                let path =
                    format!("grpc.reflection.{version}.ServerReflection/ServerReflectionInfo");
                let call = Call::open(client, address, settings, &metadata, &path).await?;
                match reflect(call).await {
                    Ok(s) => return Ok(s),
                    Err(Status(code, message)) => {
                        last = describe(code, &message);
                        if code != 12 {
                            break;
                        }
                    }
                }
            }
            Err(format!("the server did not describe its services: {last}"))
        };
        let limit = settings.timeout.unwrap_or(Duration::from_secs(30));
        let done = tokio::time::timeout(limit, work).await;
        done.map_err(|_| "the server did not answer in time")?
    }

    pub fn methods(&self) -> Vec<Method> {
        let services: Vec<_> = self.0.services().collect();
        let methods = services.iter().flat_map(|s| s.methods());
        methods
            .map(|m| Method {
                name: format!("{}/{}", m.parent_service().full_name(), m.name()),
                client_streaming: m.is_client_streaming(),
                server_streaming: m.is_server_streaming(),
            })
            .collect()
    }

    fn method(&self, name: &str) -> Result<MethodDescriptor, String> {
        let name = name.trim_start_matches('/');
        let (service, method) = name.rsplit_once(['/', '.']).unwrap_or((name, ""));
        let service = self.0.get_service_by_name(service);
        let found = service.and_then(|s| s.methods().find(|m| m.name() == method));
        found.ok_or_else(|| format!("the schema has no method {name}"))
    }

    /// A message for the method with every field, as indented JSON.
    pub fn example(&self, method: &str) -> Result<String, String> {
        let input = self.method(method)?.input();
        let value = example(&input, &mut vec![]);
        serde_json::to_string_pretty(&value).map_err(text)
    }
}

fn example(m: &MessageDescriptor, open: &mut Vec<String>) -> Value {
    // These have their own form in JSON.
    match m.full_name() {
        "google.protobuf.Timestamp" => return "1970-01-01T00:00:00Z".into(),
        "google.protobuf.Duration" => return "0s".into(),
        "google.protobuf.FieldMask" => return "".into(),
        "google.protobuf.Struct" | "google.protobuf.Any" => return json!({}),
        "google.protobuf.ListValue" => return json!([]),
        "google.protobuf.Value" => return Value::Null,
        name if name.starts_with("google.protobuf.") && name.ends_with("Value") => {
            return m.get_field(1).map_or(Value::Null, |f| single(&f, open));
        }
        name if open.iter().any(|o| o == name) || open.len() > 8 => return Value::Null,
        name => open.push(name.into()),
    }
    let mut out = Map::new();
    let mut chosen = HashSet::new();
    for f in m.fields() {
        // Only one field of a group may be set.
        let group = f.containing_oneof().filter(|o| !o.is_synthetic());
        if group.is_some_and(|g| !chosen.insert(g.name().to_owned())) {
            continue;
        }
        let value = if f.is_map() {
            let Kind::Message(entry) = f.kind() else {
                continue;
            };
            let key = match entry.map_entry_key_field().kind() {
                Kind::String => "",
                Kind::Bool => "false",
                _ => "0",
            };
            json!({key: single(&entry.map_entry_value_field(), open)})
        } else if f.is_list() {
            json!([single(&f, open)])
        } else {
            single(&f, open)
        };
        out.insert(f.json_name().into(), value);
    }
    open.pop();
    out.into()
}

fn single(f: &FieldDescriptor, open: &mut Vec<String>) -> Value {
    match f.kind() {
        Kind::Message(m) => example(&m, open),
        Kind::Enum(e) => e.default_value().name().into(),
        Kind::String | Kind::Bytes => "".into(),
        Kind::Bool => false.into(),
        Kind::Double | Kind::Float => 0.0.into(),
        // JSON numbers are not exact enough for 64 bits.
        Kind::Int64 | Kind::Uint64 | Kind::Sint64 | Kind::Fixed64 | Kind::Sfixed64 => "0".into(),
        _ => 0.into(),
    }
}

/// Code and message.
struct Status(u32, String);

impl From<h2::Error> for Status {
    fn from(e: h2::Error) -> Self {
        Self(14, e.to_string())
    }
}

fn describe(code: u32, message: &str) -> String {
    let name = CODES.get(code as usize).copied();
    let name = name.map_or_else(|| format!("code {code}"), str::to_owned);
    match message {
        "" => name,
        m => format!("{name}: {m}"),
    }
}

/// Undoes the percent encoding of `grpc-message`.
fn decode(s: &str) -> String {
    let (mut out, mut rest) = (vec![], s.as_bytes());
    while let Some((&b, tail)) = rest.split_first() {
        let hex = tail.get(..2).filter(|_| b == b'%');
        let hex = hex.and_then(|h| std::str::from_utf8(h).ok());
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(decoded) => {
                out.push(decoded);
                rest = &tail[2..];
            }
            None => {
                out.push(b);
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn status(headers: &http::HeaderMap) -> Option<Status> {
    let get = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
    let code = get("grpc-status")?.parse().unwrap_or(2);
    Some(Status(
        code,
        decode(get("grpc-message").unwrap_or_default()),
    ))
}

struct Sending(h2::SendStream<Bytes>);

impl Sending {
    async fn message(&mut self, body: &[u8]) -> Result<(), h2::Error> {
        let mut data = BytesMut::with_capacity(body.len() + 5);
        data.extend_from_slice(&[0]);
        data.extend_from_slice(&(body.len() as u32).to_be_bytes());
        data.extend_from_slice(body);
        let mut data = data.freeze();
        while !data.is_empty() {
            self.0.reserve_capacity(data.len());
            let ready = poll_fn(|cx| self.0.poll_capacity(cx)).await;
            let Some(n) = ready.transpose()? else {
                // The server ended the call. Its status tells why.
                return Ok(());
            };
            self.0.send_data(data.split_to(n.min(data.len())), false)?;
        }
        Ok(())
    }

    fn end(&mut self) {
        let _ = self.0.send_data(Bytes::new(), true);
    }
}

struct Receiving {
    head: Option<ResponseFuture>,
    body: Option<h2::RecvStream>,
    buffer: BytesMut,
    /// The connection ends when the last sender is gone.
    _sender: SendRequest<Bytes>,
}

impl Receiving {
    /// Waits for the start of the answer.
    async fn headers(&mut self) -> Result<Headers, Status> {
        let Some(head) = &mut self.head else {
            return Ok(vec![]);
        };
        let answer = head.await?;
        self.head = None;
        if let Some(s) = status(answer.headers()) {
            // The answer has no messages. An OK here is unusual, but valid.
            if s.0 != 0 {
                return Err(s);
            }
        }
        if answer.status() != http::StatusCode::OK {
            let code = match answer.status().as_u16() {
                400 => 13,
                401 => 16,
                403 => 7,
                404 => 12,
                429 | 502..=504 => 14,
                _ => 2,
            };
            return Err(Status(
                code,
                format!("the server answered HTTP {}", answer.status()),
            ));
        }
        let value = |v: &http::HeaderValue| String::from_utf8_lossy(v.as_bytes()).into_owned();
        let headers = answer.headers().iter();
        let headers = headers.map(|(k, v)| (k.to_string(), value(v))).collect();
        self.body = Some(answer.into_body());
        Ok(headers)
    }

    /// The next message, or `None` after a successful end. Can be cancelled without losing data.
    async fn message(&mut self) -> Result<Option<Bytes>, Status> {
        let Some(body) = &mut self.body else {
            return Ok(None);
        };
        loop {
            if self.buffer.len() >= 5 {
                let len = u32::from_be_bytes([
                    self.buffer[1],
                    self.buffer[2],
                    self.buffer[3],
                    self.buffer[4],
                ]);
                let len = len as usize;
                if self.buffer[0] != 0 {
                    return Err(Status(
                        13,
                        "the server compressed a message without being asked".into(),
                    ));
                }
                if len > LARGEST {
                    return Err(Status(8, format!("a message of {len} bytes is too large")));
                }
                if self.buffer.len() >= 5 + len {
                    self.buffer.advance(5);
                    return Ok(Some(self.buffer.split_to(len).freeze()));
                }
            }
            match body.data().await {
                Some(chunk) => {
                    let chunk = chunk?;
                    body.flow_control().release_capacity(chunk.len())?;
                    self.buffer.extend_from_slice(&chunk);
                }
                None => {
                    let trailers = body.trailers().await?;
                    return match trailers.as_ref().and_then(status) {
                        Some(Status(0, _)) => Ok(None),
                        Some(s) => Err(s),
                        None => Err(Status(2, "the answer ended without a status".into())),
                    };
                }
            }
        }
    }
}

struct Call {
    sending: Sending,
    receiving: Receiving,
}

impl Call {
    async fn open(
        client: &Client,
        address: &str,
        settings: &Settings,
        metadata: &Headers,
        method: &str,
    ) -> Result<Self, String> {
        let (scheme, rest) = address.split_once("://").unwrap_or(("grpc", address));
        let scheme = match scheme {
            "grpc" | "http" => "http",
            "grpcs" | "https" => "https",
            other => return Err(format!("{other}:// is not a gRPC address")),
        };
        let url = Request::new("POST", &format!("{scheme}://{rest}")).url;
        let settings = Settings {
            version: HttpVersion::Http2,
            ..settings.clone()
        };
        let stream = client.open(&url, &settings).await.map_err(text)?;
        let mut builder = h2::client::Builder::new();
        builder.initial_window_size(4 << 20).enable_push(false);
        let (sender, connection) = builder.handshake(stream).await.map_err(text)?;
        tokio::spawn(connection);
        let mut head = http::Request::builder()
            .method("POST")
            .version(http::Version::HTTP_2)
            .uri(format!("{scheme}://{}/{method}", url.authority))
            .header("te", "trailers")
            .header("content-type", "application/grpc")
            .header("user-agent", "HarkaraRuntime");
        for (k, v) in metadata {
            head = head.header(k.to_ascii_lowercase(), v.as_bytes());
        }
        let head = head.body(()).map_err(text)?;
        let mut sender = sender.ready().await.map_err(text)?;
        let (answer, sending) = sender.send_request(head, false).map_err(text)?;
        Ok(Self {
            sending: Sending(sending),
            receiving: Receiving {
                head: Some(answer),
                body: None,
                buffer: BytesMut::new(),
                _sender: sender,
            },
        })
    }
}

/// Starts a call. The input ends with the first message when the method takes only one, and with
/// [`Command::Close`] otherwise. Dropping the channel cancels the call.
pub async fn open(
    client: &Client,
    address: &str,
    settings: &Settings,
    metadata: Headers,
    schema: &Schema,
    method: &str,
) -> Result<Channel, String> {
    let method = schema.method(method)?;
    let path = format!("{}/{}", method.parent_service().full_name(), method.name());
    let work = Call::open(client, address, settings, &metadata, &path);
    let limit = settings.timeout.unwrap_or(Duration::from_secs(60));
    let call = tokio::time::timeout(limit, work).await;
    let call = call.map_err(|_| "the server did not answer in time")??;
    let (outer, inner) = channel();
    start(inner, move |inner| run(call, method, inner));
    Ok(outer)
}

fn to_message(kind: MessageDescriptor, json: &str) -> Result<Vec<u8>, String> {
    let json = if json.trim().is_empty() { "{}" } else { json };
    let mut from = serde_json::Deserializer::from_str(json);
    let message = DynamicMessage::deserialize(kind, &mut from).map_err(text)?;
    from.end().map_err(text)?;
    Ok(message.encode_to_vec())
}

fn to_json(kind: MessageDescriptor, body: Bytes) -> Result<String, String> {
    let message = DynamicMessage::decode(kind, body).map_err(text)?;
    let options = SerializeOptions::new().skip_default_fields(false);
    let mut out = vec![];
    let mut json = serde_json::Serializer::pretty(&mut out);
    message
        .serialize_with_options(&mut json, &options)
        .map_err(text)?;
    String::from_utf8(out).map_err(text)
}

async fn run(call: Call, method: MethodDescriptor, inner: Inner) -> Result<String, String> {
    let Inner {
        mut commands,
        events,
    } = inner;
    let Call {
        mut sending,
        mut receiving,
    } = call;
    // Reading goes on while a large message waits for the server.
    let write = async {
        let mut ended = false;
        while let Some(command) = commands.recv().await {
            let notice = match command {
                Command::Close if ended => continue,
                _ if ended => "The input of this call has ended".into(),
                Command::Message { data, .. } => {
                    match to_message(method.input(), &String::from_utf8_lossy(data.as_bytes())) {
                        Ok(body) => {
                            // The reading side reports why the call ended.
                            let _ = sending.message(&body).await;
                            if !method.is_client_streaming() {
                                sending.end();
                                ended = true;
                            }
                            continue;
                        }
                        Err(e) => format!(
                            "The message does not fit {}: {e}",
                            method.input().full_name()
                        ),
                    }
                }
                Command::Close => {
                    sending.end();
                    ended = true;
                    continue;
                }
                _ => "gRPC has no topics".into(),
            };
            let _ = events.send(Event::Notice(notice)).await;
        }
    };
    let read = async {
        let failed = |s: Status| describe(s.0, &s.1);
        let headers = receiving.headers().await.map_err(failed)?;
        let _ = events.send(Event::Opened(headers)).await;
        while let Some(body) = receiving.message().await.map_err(failed)? {
            let data = Data::Text(to_json(method.output(), body)?);
            let _ = events.send(Event::Message { name: None, data }).await;
        }
        Ok("OK".to_owned())
    };
    tokio::select! {
        done = read => done,
        // Nobody listens any more. Dropping the call resets it.
        () = write => Ok(CLOSED.into()),
    }
}

/// The messages of `grpc.reflection.v1`. Its `oneof`s are plain fields here, which looks the same
/// on the wire.
#[derive(Clone, PartialEq, prost::Message)]
struct Question {
    #[prost(string, tag = "1")]
    host: String,
    #[prost(string, optional, tag = "3")]
    file: Option<String>,
    #[prost(string, optional, tag = "4")]
    symbol: Option<String>,
    #[prost(string, optional, tag = "7")]
    list: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Reply {
    #[prost(message, optional, tag = "4")]
    files: Option<Files>,
    #[prost(message, optional, tag = "6")]
    services: Option<Services>,
    #[prost(message, optional, tag = "7")]
    error: Option<Problem>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Files {
    #[prost(bytes = "vec", repeated, tag = "1")]
    list: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Services {
    #[prost(message, repeated, tag = "1")]
    list: Vec<Service>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Service {
    #[prost(string, tag = "1")]
    name: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Problem {
    #[prost(int32, tag = "1")]
    code: i32,
    #[prost(string, tag = "2")]
    message: String,
}

async fn ask(call: &mut Call, question: Question) -> Result<Reply, Status> {
    call.sending.message(&question.encode_to_vec()).await?;
    call.receiving.headers().await?;
    let body = call.receiving.message().await?;
    let body = body.ok_or_else(|| Status(2, "the answer ended early".into()))?;
    let reply = Reply::decode(body).map_err(|e| Status(13, e.to_string()))?;
    match reply.error {
        Some(e) => Err(Status(e.code as u32, e.message)),
        None => Ok(reply),
    }
}

fn each_message<'a>(
    list: &'a [DescriptorProto],
    prefix: &str,
    f: &mut dyn FnMut(&'a DescriptorProto, &str),
) {
    for m in list {
        let name = format!("{prefix}{}", m.name());
        f(m, &name);
        each_message(&m.nested_type, &format!("{name}."), f);
    }
}

/// Full names of the messages and enums in a file.
fn defined(file: &FileDescriptorProto) -> Vec<String> {
    let prefix = match file.package() {
        "" => String::new(),
        p => format!("{p}."),
    };
    let enums = file.enum_type.iter();
    let mut out: Vec<_> = enums.map(|e| format!("{prefix}{}", e.name())).collect();
    each_message(&file.message_type, &prefix, &mut |m, name| {
        out.push(name.into());
        out.extend(m.enum_type.iter().map(|e| format!("{name}.{}", e.name())));
    });
    out
}

/// Full names of the types that a file needs. Names without a leading dot are not certain.
fn used(file: &FileDescriptorProto) -> Vec<String> {
    let mut out = vec![];
    each_message(&file.message_type, "", &mut |m, _| {
        out.extend(m.field.iter().map(|f| f.type_name().to_owned()));
    });
    for m in file.service.iter().flat_map(|s| &s.method) {
        out.extend([m.input_type().to_owned(), m.output_type().to_owned()]);
    }
    let full = out.iter().map(|t| t.trim_start_matches('.').to_owned());
    full.filter(|t| !t.is_empty()).collect()
}

async fn reflect(mut call: Call) -> Result<Schema, Status> {
    let bad = |e: String| Status(13, e);
    let list = Question {
        list: Some(String::new()),
        ..Default::default()
    };
    let services = ask(&mut call, list).await?.services.unwrap_or_default();
    let services = services.list.into_iter().map(|s| s.name);
    let mut questions: Vec<_> = services
        .filter(|s| !s.starts_with("grpc.reflection."))
        .map(|s| Question {
            symbol: Some(s),
            ..Default::default()
        })
        .collect();
    let mut files: BTreeMap<String, FileDescriptorProto> = BTreeMap::new();
    let mut asked = HashSet::new();
    while let Some(q) = questions.pop() {
        let reply = match ask(&mut call, q).await {
            Ok(r) => r,
            // It may not matter. Otherwise the check of the whole schema reports it.
            Err(_) if !asked.is_empty() => continue,
            Err(e) => return Err(e),
        };
        for file in reply.files.unwrap_or_default().list {
            let file = FileDescriptorProto::decode(&*file).map_err(|e| bad(e.to_string()))?;
            files.insert(file.name().to_owned(), file);
        }
        if questions.is_empty() {
            let dependencies = files.values().flat_map(|f| &f.dependency);
            let dependencies = dependencies.filter(|d| !files.contains_key(*d));
            let known: HashSet<String> = files.values().flat_map(defined).collect();
            // Some servers forget to list imports, so types are looked up as well.
            let types = files.values().flat_map(used).filter(|t| !known.contains(t));
            let all = dependencies.map(|d| Question {
                file: Some(d.clone()),
                ..Default::default()
            });
            let all: Vec<_> = all
                .chain(types.map(|t| Question {
                    symbol: Some(t),
                    ..Default::default()
                }))
                .collect();
            questions.extend(all.into_iter().filter(|q| asked.insert(q.encode_to_vec())));
        }
    }
    call.sending.end();
    let homes: HashMap<String, String> = files
        .values()
        .flat_map(|f| defined(f).into_iter().map(|t| (t, f.name().to_owned())))
        .collect();
    for f in files.values_mut() {
        for home in used(f).iter().filter_map(|t| homes.get(t)) {
            if home != f.name() && !f.dependency.contains(home) {
                f.dependency.push(home.clone());
            }
        }
    }
    let mut pool = DescriptorPool::new();
    pool.add_file_descriptor_protos(files.into_values())
        .map_err(|e| bad(e.to_string()))?;
    Ok(Schema(pool))
}
