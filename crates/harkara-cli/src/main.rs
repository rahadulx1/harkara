mod input;
mod report;
mod terminal;

use clap::{Args, Parser, Subcommand, ValueEnum};
use harkara_engine::{
    items,
    load::{run_load, LoadOptions, Profile},
    run, send_item, Packages, Registries, RunEvent, RunOptions, Session,
};
use harkara_formats::{docs, v3};
use harkara_http::{ClientCert, EventSink};
use harkara_mock::{
    capture::{self, Authority, Captured},
    Mock, Served,
};
use harkara_model::Collection;
use harkara_protocols::{
    grpc, grpc::Schema, mqtt, socketio, websocket, Channel, Command as Channelled, Data, Event,
};
use harkara_vars::{Scope, ScopeKind};
use report::Report;
use serde_json::{json, Value};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
use terminal::{console, printable, Terminal};

#[derive(Parser)]
#[command(
    name = "harkara",
    version,
    about = "Send API requests and run Postman collections"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Send one request and print the response body
    Send(Box<SendArgs>),
    /// Open a WebSocket, Socket.IO or MQTT connection. Lines you type are sent as messages
    Connect(Box<ConnectArgs>),
    /// Call a gRPC method, or list the methods of a server
    Grpc(Box<GrpcArgs>),
    /// Run a collection and its tests
    Run(Box<RunArgs>),
    /// Run a collection with many users at once and measure response times
    Load(Box<LoadArgs>),
    /// Answer requests on this computer with the saved examples of a collection
    Mock(MockArgs),
    /// Record the requests of other programs into a collection
    Capture(CaptureArgs),
    /// Write documentation of a collection
    Docs(DocsArgs),
    /// Turn a collection file into a folder in Postman's v3 format, or a folder into a file
    Convert(ConvertArgs),
}

#[derive(Args)]
struct ConnectArgs {
    /// ws://, wss://, mqtt:// or mqtts:// address, or http(s):// with --socketio
    url: String,
    #[command(flatten)]
    common: Common,
    /// Speak Socket.IO. The path of the address is the namespace
    #[arg(long)]
    socketio: bool,
    /// Header, as "Name: value"
    #[arg(short = 'H', long)]
    header: Vec<String>,
    /// Login data for Socket.IO, as JSON
    #[arg(long, value_name = "JSON", requires = "socketio")]
    auth: Option<String>,
    /// User and password for MQTT, as user:password
    #[arg(short, long)]
    user: Option<String>,
    /// Client id for MQTT
    #[arg(long, value_name = "ID", default_value = "")]
    client_id: String,
    /// MQTT topic to receive. Can be repeated
    #[arg(short, long, value_name = "TOPIC")]
    subscribe: Vec<String>,
    /// Topic (MQTT) or event name (Socket.IO) of the messages to send
    #[arg(long, value_name = "NAME")]
    to: Option<String>,
    /// Send this message, before those from the input. Can be repeated
    #[arg(short, long, value_name = "TEXT")]
    message: Vec<String>,
    /// Stay connected this long after the input ends, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 1000)]
    wait: u64,
}

#[derive(Args)]
struct GrpcArgs {
    /// grpc:// or grpcs:// address
    url: String,
    /// Method, as package.Service/Method. Lists all methods without it
    method: Option<String>,
    #[command(flatten)]
    common: Common,
    /// Proto file with the services. Asks the server without it. Can be repeated
    #[arg(long, value_name = "FILE")]
    proto: Vec<PathBuf>,
    /// Folder in which imports of proto files are searched. Can be repeated
    #[arg(short = 'I', long, value_name = "DIR")]
    include: Vec<PathBuf>,
    /// Metadata, as "Name: value"
    #[arg(short = 'H', long)]
    header: Vec<String>,
    /// Message, as JSON. Without it, messages come from the input: one per line when the method
    /// takes several, and the whole input otherwise
    #[arg(short, long, value_name = "JSON")]
    message: Vec<String>,
    /// Print an example message for the method and exit
    #[arg(long, requires = "method")]
    example: bool,
}

#[derive(Args)]
struct CaptureArgs {
    /// Collection file to write
    output: PathBuf,
    /// Port on 127.0.0.1. 0 picks a free one
    #[arg(short, long, default_value_t = 5555)]
    port: u16,
    /// Record only requests to this host. Can be repeated
    #[arg(long)]
    host: Vec<String>,
    /// Folder of the certificate authority for HTTPS, created when missing
    #[arg(long, value_name = "FOLDER")]
    ca_dir: Option<PathBuf>,
    /// Do not check certificates of the real servers
    #[arg(short = 'k', long)]
    insecure: bool,
}

#[derive(Args)]
struct LoadArgs {
    /// Collection file
    collection: PathBuf,
    #[command(flatten)]
    common: Common,
    /// Users at the same time
    #[arg(short, long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..=10_000))]
    users: u32,
    /// Length of the test, in seconds
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..))]
    duration: u32,
    /// How the number of users changes
    #[arg(short, long, value_enum, default_value = "fixed")]
    profile: LoadProfile,
    /// Pause between the requests of a user, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 0)]
    delay_request: u64,
    /// Run only this folder or request. Can be repeated
    #[arg(long)]
    folder: Vec<String>,
    /// Data for iterations (JSON or CSV)
    #[arg(short = 'd', long, value_name = "FILE")]
    iteration_data: Option<PathBuf>,
    /// Exit with 1 when more than this percentage of requests fail
    #[arg(long, value_name = "PERCENT")]
    max_error_rate: Option<f64>,
}

#[derive(Clone, Copy, ValueEnum)]
enum LoadProfile {
    Fixed,
    RampUp,
    Spike,
    Peak,
}

#[derive(Args)]
struct MockArgs {
    /// Collection file
    collection: PathBuf,
    /// Environment file
    #[arg(short, long, value_name = "FILE")]
    environment: Option<PathBuf>,
    /// Port on this computer. 0 picks a free one
    #[arg(short, long, default_value_t = 4010)]
    port: u16,
    /// Wait before each answer, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 0)]
    delay: u64,
}

#[derive(Args)]
struct ConvertArgs {
    /// Collection file, or folder with *.request.yaml files
    input: PathBuf,
    /// New folder, or new .json file when the input is a folder
    output: PathBuf,
}

#[derive(Args)]
struct DocsArgs {
    /// Collection file
    collection: PathBuf,
    /// File to write: .html, or anything else for Markdown. Prints Markdown without it
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
}

#[derive(Args)]
struct Common {
    /// Environment file
    #[arg(short, long, value_name = "FILE")]
    environment: Option<PathBuf>,
    /// Globals file
    #[arg(short, long, value_name = "FILE")]
    globals: Option<PathBuf>,
    /// Set an environment variable
    #[arg(long, value_name = "KEY=VALUE", value_parser = input::pair)]
    env_var: Vec<(String, String)>,
    /// Set a global variable
    #[arg(long, value_name = "KEY=VALUE", value_parser = input::pair)]
    global_var: Vec<(String, String)>,
    /// Accept invalid TLS certificates
    #[arg(short = 'k', long)]
    insecure: bool,
    /// Do not follow redirects
    #[arg(long)]
    ignore_redirects: bool,
    /// Limit for each request, in milliseconds
    #[arg(long, value_name = "MS")]
    timeout_request: Option<u64>,
    /// Limit for each script, in milliseconds
    #[arg(long, value_name = "MS")]
    timeout_script: Option<u64>,
    /// Folder for files used in request bodies
    #[arg(long, value_name = "DIR")]
    working_dir: Option<PathBuf>,
    /// Refuse to read files outside the working folder
    #[arg(long)]
    no_insecure_file_read: bool,
    /// Client certificate for every host (PEM or PFX)
    #[arg(long, value_name = "FILE")]
    ssl_client_cert: Option<PathBuf>,
    /// Private key of the client certificate, if it is in its own file (PEM)
    #[arg(long, value_name = "FILE", requires = "ssl_client_cert")]
    ssl_client_key: Option<PathBuf>,
    /// Passphrase of a PFX client certificate
    #[arg(long, value_name = "TEXT", requires = "ssl_client_cert")]
    ssl_client_passphrase: Option<String>,
    /// Client certificates for some hosts, as a Newman certificate list (JSON)
    #[arg(long, value_name = "FILE")]
    ssl_client_cert_list: Option<PathBuf>,
    /// More CA certificates to trust (PEM)
    #[arg(long, value_name = "FILE")]
    ssl_extra_ca_certs: Option<PathBuf>,
}

#[derive(Args)]
struct SendArgs {
    /// URL, or the name of a request when --collection is given
    target: String,
    /// Take the request from this collection file
    #[arg(long, value_name = "FILE", conflicts_with_all = ["method", "header", "data", "user"])]
    collection: Option<PathBuf>,
    /// HTTP method. Defaults to GET, or POST with --data
    #[arg(short = 'X', long)]
    method: Option<String>,
    /// Header, as "Name: value"
    #[arg(short = 'H', long)]
    header: Vec<String>,
    /// Request body, or @FILE to send a file
    #[arg(short, long)]
    data: Option<String>,
    /// Basic auth, as user:password
    #[arg(short, long)]
    user: Option<String>,
    /// Print the status line and headers too
    #[arg(short, long)]
    include: bool,
    #[command(flatten)]
    common: Common,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Reporter {
    Cli,
    Json,
    Junit,
    Html,
}

#[derive(Clone, Copy, ValueEnum)]
enum Color {
    Auto,
    On,
    Off,
}

#[derive(Args)]
struct RunArgs {
    /// Collection file (Postman, OpenAPI, Insomnia, HAR or WSDL)
    collection: PathBuf,
    #[command(flatten)]
    common: Common,
    /// Number of iterations
    #[arg(short = 'n', long, value_parser = clap::value_parser!(u32).range(1..))]
    iteration_count: Option<u32>,
    /// Data for iterations (JSON or CSV)
    #[arg(short = 'd', long, value_name = "FILE")]
    iteration_data: Option<PathBuf>,
    /// Run only this folder or request. Can be repeated
    #[arg(long)]
    folder: Vec<String>,
    /// Pause between requests, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 0)]
    delay_request: u64,
    /// Limit for the whole run, in milliseconds
    #[arg(long, value_name = "MS")]
    timeout: Option<u64>,
    /// Stop at the first failure
    #[arg(long)]
    bail: bool,
    /// Exit with 0 even when tests fail
    #[arg(short = 'x', long)]
    suppress_exit_code: bool,
    /// Reports to produce
    #[arg(short, long, value_delimiter = ',', default_value = "cli")]
    reporters: Vec<Reporter>,
    #[arg(long, value_name = "FILE", default_value = "harkara-report.json")]
    reporter_json_export: PathBuf,
    #[arg(long, value_name = "FILE", default_value = "harkara-report.xml")]
    reporter_junit_export: PathBuf,
    #[arg(long, value_name = "FILE", default_value = "harkara-report.html")]
    reporter_html_export: PathBuf,
    /// Print nothing to the terminal
    #[arg(long)]
    silent: bool,
    #[arg(long, value_enum, default_value = "auto")]
    color: Color,
    /// Save the environment after the run
    #[arg(long, value_name = "FILE")]
    export_environment: Option<PathBuf>,
    /// Save the globals after the run
    #[arg(long, value_name = "FILE")]
    export_globals: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Send(a) => send(*a).await,
        Command::Connect(a) => connect(*a).await,
        Command::Grpc(a) => call(*a).await,
        Command::Run(a) => run_collection(*a).await,
        Command::Load(a) => load(*a).await,
        Command::Mock(a) => mock(a).await,
        Command::Capture(a) => capture(a).await,
        Command::Docs(a) => docs(a),
        Command::Convert(a) => convert(&a),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn session(c: &Common) -> Result<Session, String> {
    let mut session = Session::default();
    session.packages =
        data_folder().map(|d| Packages::new(&d.join("packages"), Registries::from_env()));
    *session.variables.scope_mut(ScopeKind::Environment) =
        input::scope(c.environment.as_deref(), &c.env_var)?;
    *session.variables.scope_mut(ScopeKind::Global) =
        input::scope(c.globals.as_deref(), &c.global_var)?;
    // As in Newman, 0 means no limit.
    let limit = |ms: Option<u64>| ms.filter(|ms| *ms > 0).map(Duration::from_millis);
    let s = &mut session.settings;
    s.verify_tls = !c.insecure;
    s.follow_redirects = !c.ignore_redirects;
    s.request_timeout = limit(c.timeout_request);
    s.script_timeout = limit(c.timeout_script);
    s.allow_outside_files = !c.no_insecure_file_read;
    if let Some(dir) = &c.working_dir {
        s.working_dir = dir.clone();
    }
    if let Some(list) = &c.ssl_client_cert_list {
        s.client_certs = input::certificates(list)?;
    }
    if let Some(cert) = &c.ssl_client_cert {
        let passphrase = c.ssl_client_passphrase.as_deref().unwrap_or_default();
        let cert = ClientCert::from_files("*", cert, c.ssl_client_key.as_deref(), passphrase);
        if let Err(e) = &cert.identity {
            return Err(e.clone());
        }
        s.client_certs.push(cert);
    }
    s.extra_ca_pem = c
        .ssl_extra_ca_certs
        .as_deref()
        .map(input::read)
        .transpose()?;
    Ok(session)
}

/// Builds a request from command line options.
fn ad_hoc(a: &SendArgs) -> Result<Collection, String> {
    let method = a
        .method
        .as_deref()
        .unwrap_or(if a.data.is_some() { "POST" } else { "GET" });
    let mut headers = vec![];
    for h in &a.header {
        let (k, v) = input::header(h)?;
        headers.push(json!({"key": k, "value": v}));
    }
    let body = a.data.as_deref().map(|d| match d.strip_prefix('@') {
        Some(file) => json!({"mode": "file", "file": {"src": file}}),
        None => {
            let is_json =
                serde_json::from_str::<Value>(d).is_ok_and(|v| v.is_object() || v.is_array());
            let language = if is_json { "json" } else { "text" };
            json!({"mode": "raw", "raw": d, "options": {"raw": {"language": language}}})
        }
    });
    let auth = a.user.as_deref().map(|u| {
        let (user, password) = u.split_once(':').unwrap_or((u, ""));
        json!({"type": "basic", "basic": {"username": user, "password": password}})
    });
    let request =
        json!({"method": method, "url": a.target, "header": headers, "body": body, "auth": auth});
    // Unlike a saved request, an explicit body is always sent.
    let item = json!({"name": a.target, "request": request, "protocolProfileBehavior": {"disableBodyPruning": true}});
    Collection::from_value(json!({"info": {"name": "send"}, "item": [item]}))
        .ok_or_else(|| "could not build the request".into())
}

async fn send(a: SendArgs) -> Result<bool, String> {
    let mut session = session(&a.common)?;
    let (collection, wanted) = match &a.collection {
        Some(path) => (input::collection(path)?, vec![a.target.clone()]),
        None => (ad_hoc(&a)?, vec![]),
    };
    *session.variables.scope_mut(ScopeKind::Collection) =
        Scope::from_values(collection.variables());
    let mut found = items(&collection, &wanted).map_err(|e| e.to_string())?;
    if found.len() != 1 {
        return Err(format!(
            "\"{}\" is a folder; use `harkara run --folder` for it",
            a.target
        ));
    }
    let live = Arc::new(AtomicBool::new(false));
    let seen = live.clone();
    session.settings.on_event = Some(EventSink::new(move |e| {
        seen.store(true, Ordering::Relaxed);
        let lines: String = e.data.lines().map(|l| format!("data: {l}\n")).collect();
        let _ = print(&format!("event: {}\n{lines}\n", e.event));
    }));
    let mut response = None;
    let mut emit = |e: RunEvent| match e {
        RunEvent::Response(r) => response = Some(r),
        RunEvent::Console { level, args } => eprintln!("{level}: {}", console(&args)),
        RunEvent::RequestError(m) => eprintln!("error: {}", printable(&m)),
        RunEvent::ScriptError(e) => eprintln!(
            "error: {}",
            printable(&format!("{} in {}: {}", e.name, e.script, e.message))
        ),
        RunEvent::Assertion(a) => {
            let mark = if a.skipped {
                "-"
            } else if a.passed {
                "✓"
            } else {
                "✗"
            };
            eprintln!("{mark} {}", printable(&a.name));
        }
        _ => {}
    };
    let execution = send_item(&mut session, found.remove(0), &mut emit).await;
    if let Some(r) = response {
        let mut out = std::io::stdout().lock();
        let mut print = || {
            if a.include {
                let last = r.last();
                writeln!(out, "{} {} {}", last.version, last.status, last.reason)?;
                for (k, v) in &last.response_headers {
                    writeln!(out, "{k}: {v}")?;
                }
                writeln!(out)?;
            }
            // Events were already printed when they arrived.
            if !live.load(Ordering::Relaxed) {
                out.write_all(&r.body)?;
            }
            out.flush()
        };
        // A closed pipe, as in `harkara send ... | head`, is not a failure.
        match print() {
            Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => return Err(e.to_string()),
            _ => {}
        }
    }
    Ok(execution.failures() == 0)
}

async fn connect(a: ConnectArgs) -> Result<bool, String> {
    let session = session(&a.common)?;
    let settings = session.settings.connection();
    let url = session.variables.resolve(&a.url);
    let channel = if url.starts_with("mqtt") {
        let login = a.user.as_deref();
        let options = mqtt::Options {
            client_id: a.client_id,
            login: login
                .map(|u| u.split_once(':').unwrap_or((u, "")))
                .map(|(u, p)| (u.into(), p.into())),
            ..Default::default()
        };
        mqtt::open(&session.client, &url, &settings, options).await?
    } else {
        let mut request = harkara_http::Request::new("GET", &url);
        for h in &a.header {
            let (k, v) = input::header(h)?;
            request
                .headers
                .push((k.into(), session.variables.resolve(v)));
        }
        if a.socketio {
            let auth = a.auth.as_deref().map(serde_json::from_str).transpose();
            let auth = auth.map_err(|e| format!("--auth is not JSON: {e}"))?;
            socketio::open(&session.client, request, &settings, auth).await?
        } else {
            websocket::open(&session.client, request, &settings).await?
        }
    };
    let message = |t: String| Channelled::Message {
        name: a.to.clone(),
        data: Data::Text(t),
    };
    let first = a.subscribe.iter().cloned().map(Channelled::Subscribe);
    let first: Vec<_> = first
        .chain(a.message.iter().cloned().map(message))
        .collect();
    for c in first {
        let _ = channel.commands.send(c).await;
    }
    talk(channel, &url, a.to, true, a.wait).await
}

/// Prints events and sends the lines of the input until the connection ends.
async fn talk(
    mut channel: Channel,
    url: &str,
    name: Option<String>,
    read_input: bool,
    wait: u64,
) -> Result<bool, String> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut reading = read_input;
    let mut close_at = (!reading).then(tokio::time::Instant::now);
    loop {
        tokio::select! {
            event = channel.events.recv() => match event {
                Some(Event::Opened(_)) => eprintln!("Connected to {}", printable(url)),
                Some(Event::Message { name, data }) => {
                    let data = match &data {
                        Data::Text(t) => printable(t).to_string(),
                        Data::Binary(b) => format!("({} bytes that are not text)", b.len()),
                    };
                    let name = name.map(|n| format!("{}\t", printable(&n))).unwrap_or_default();
                    print(&format!("{name}{data}\n"))?;
                }
                Some(Event::Notice(n)) => eprintln!("{}", printable(&n)),
                Some(Event::Closed { reason, error }) => {
                    eprintln!("{}", printable(&reason));
                    return Ok(!error);
                }
                None => return Ok(true),
            },
            line = lines.next_line(), if reading => match line.map_err(|e| e.to_string())? {
                Some(line) => {
                    let data = Data::Text(line);
                    let _ = channel.commands.send(Channelled::Message { name: name.clone(), data }).await;
                }
                None => {
                    reading = false;
                    close_at = Some(tokio::time::Instant::now() + Duration::from_millis(wait));
                }
            },
            _ = tokio::time::sleep_until(close_at.unwrap_or_else(tokio::time::Instant::now)), if close_at.is_some() => {
                close_at = None;
                let _ = channel.commands.send(Channelled::Close).await;
            }
        }
    }
}

async fn call(a: GrpcArgs) -> Result<bool, String> {
    let session = session(&a.common)?;
    let settings = session.settings.connection();
    let url = session.variables.resolve(&a.url);
    let mut metadata = vec![];
    for h in &a.header {
        let (k, v) = input::header(h)?;
        metadata.push((k.to_owned(), session.variables.resolve(v)));
    }
    let schema = match a.proto.is_empty() {
        true => Schema::from_server(&session.client, &url, &settings, metadata.clone()).await?,
        false => Schema::from_files(&a.proto, &a.include)?,
    };
    let methods = schema.methods();
    let Some(wanted) = a.method else {
        let kind = |m: &grpc::Method| match (m.client_streaming, m.server_streaming) {
            (false, false) => "",
            (true, false) => "  (stream of requests)",
            (false, true) => "  (stream of answers)",
            (true, true) => "  (streams both ways)",
        };
        let lines = methods.iter().map(|m| format!("{}{}\n", m.name, kind(m)));
        print(printable(&lines.collect::<String>()).as_ref())?;
        return Ok(true);
    };
    if a.example {
        print(&(schema.example(&wanted)? + "\n"))?;
        return Ok(true);
    }
    let channel = grpc::open(&session.client, &url, &settings, metadata, &schema, &wanted).await?;
    let streams = methods
        .iter()
        .any(|m| m.name == wanted && m.client_streaming);
    let mut messages: Vec<_> = a
        .message
        .iter()
        .map(|m| session.variables.resolve(m))
        .collect();
    let read_input = streams && messages.is_empty();
    if !streams && messages.is_empty() {
        let mut whole = String::new();
        if !std::io::stdin().is_terminal() {
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut whole)
                .map_err(|e| e.to_string())?;
        }
        messages.push(whole);
    }
    for m in messages {
        let data = Data::Text(m);
        let _ = channel
            .commands
            .send(Channelled::Message { name: None, data })
            .await;
    }
    talk(channel, &url, None, read_input, 0).await
}

async fn run_collection(a: RunArgs) -> Result<bool, String> {
    let collection = input::collection(&a.collection)?;
    let mut session = session(&a.common)?;
    let options = RunOptions {
        iterations: a.iteration_count.map(|n| n as usize),
        data: a
            .iteration_data
            .as_deref()
            .map(input::data)
            .transpose()?
            .unwrap_or_default(),
        folders: a.folder.clone(),
        delay: Duration::from_millis(a.delay_request),
        bail: a.bail,
        timeout: a.timeout.filter(|ms| *ms > 0).map(Duration::from_millis),
    };
    items(&collection, &options.folders).map_err(|e| e.to_string())?;

    let terminal = (!a.silent && a.reporters.contains(&Reporter::Cli)).then(|| Terminal {
        color: match a.color {
            Color::On => true,
            Color::Off => false,
            Color::Auto => {
                std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
            }
        },
        iterations: options.iterations.unwrap_or(options.data.len()).max(1),
    });
    let (started, clock) = (time::OffsetDateTime::now_utc(), Instant::now());
    let mut emit = |e: RunEvent| {
        if let Some(t) = &terminal {
            t.event(&e);
        }
    };
    let summary = run(&mut session, &collection, &options, &mut emit).await;
    let report = Report {
        collection: collection.name(),
        summary: &summary,
        started,
        elapsed: clock.elapsed(),
    };
    if let Some(t) = &terminal {
        t.summary(&report);
    }
    for reporter in &a.reporters {
        match reporter {
            Reporter::Cli => {}
            Reporter::Json => write(&a.reporter_json_export, &report.json())?,
            Reporter::Junit => write(&a.reporter_junit_export, &report.junit())?,
            Reporter::Html => write(&a.reporter_html_export, &report.html())?,
        }
    }
    for (path, kind, scope, source) in [
        (
            &a.export_environment,
            ScopeKind::Environment,
            "environment",
            &a.common.environment,
        ),
        (
            &a.export_globals,
            ScopeKind::Global,
            "globals",
            &a.common.globals,
        ),
    ] {
        if let Some(path) = path {
            let values = session.variables.scope(kind).to_values();
            write(path, &variables_file(source.as_deref(), scope, values)?)?;
        }
    }
    Ok(summary.failures() == 0 || a.suppress_exit_code)
}

async fn load(a: LoadArgs) -> Result<bool, String> {
    let collection = input::collection(&a.collection)?;
    let first = session(&a.common)?;
    let data = a.iteration_data.as_deref().map(input::data).transpose()?;
    let options = LoadOptions {
        users: a.users as usize,
        duration: Duration::from_secs(a.duration.into()),
        profile: match a.profile {
            LoadProfile::Fixed => Profile::Fixed,
            LoadProfile::RampUp => Profile::RampUp,
            LoadProfile::Spike => Profile::Spike,
            LoadProfile::Peak => Profile::Peak,
        },
        delay: Duration::from_millis(a.delay_request),
        folders: a.folder,
        data: data.unwrap_or_default(),
    };
    // Users share connections but not cookies.
    let new = || {
        let mut s = Session::sharing(first.client.clone(), Default::default());
        s.settings = first.settings.clone();
        s.variables = first.variables.clone();
        s.packages = first.packages.clone();
        s
    };
    let r = run_load(&collection, &options, new).await?;
    let mut table = format!(
        "{} requests in {:.1} s, {:.1} requests/s\n\n{:<32} {:>9} {:>8} {:>9} {:>9} {:>9} {:>9} {:>9}  failed tests\n",
        r.total.requests, r.elapsed.as_secs_f64(), r.per_second(),
        "", "requests", "errors", "avg ms", "p50", "p90", "p95", "p99"
    );
    for s in r.items.iter().chain([&r.total]) {
        let name: String = printable(&s.name).chars().take(32).collect();
        let times = [
            s.average(),
            s.percentile(50.0),
            s.percentile(90.0),
            s.percentile(95.0),
            s.percentile(99.0),
        ];
        table += &format!(
            "{name:<32} {:>9} {:>7.1}%",
            s.requests,
            s.error_rate() * 100.0
        );
        for t in times {
            table += &format!(" {t:>9.1}");
        }
        table += &format!("  {}\n", s.failed_tests);
    }
    print(&table)?;
    let rate = r.total.error_rate() * 100.0;
    match a.max_error_rate {
        Some(max) if rate > max => {
            eprintln!("error: the error rate of {rate:.1}% is above {max}%");
            Ok(false)
        }
        _ => Ok(true),
    }
}

async fn mock(a: MockArgs) -> Result<bool, String> {
    let collection = input::collection(&a.collection)?;
    let mut variables = harkara_vars::Variables::default();
    *variables.scope_mut(ScopeKind::Environment) = input::scope(a.environment.as_deref(), &[])?;
    let mock = Mock::new(&collection, variables, Duration::from_millis(a.delay));
    if mock.is_empty() {
        return Err("the collection has no saved examples to answer with".into());
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", a.port))
        .await
        .map_err(|e| format!("could not listen on port {}: {e}", a.port))?;
    let address = listener.local_addr().map_err(|e| e.to_string())?;
    print(&format!(
        "Serving {} examples on http://{address}\n",
        mock.len()
    ))?;
    let log = |s: &Served| {
        let example = s.example.as_deref().unwrap_or("no example fits");
        let line = format!("{} {} -> {} {example}", s.method, s.path, s.code);
        let _ = print(&(printable(&line).to_string() + "\n"));
    };
    harkara_mock::serve(listener, Arc::new(mock), Arc::new(log)).await;
    Ok(true)
}

/// The data folder of the user, unless `HARKARA_DATA` replaces it.
fn data_folder() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    match (var("HARKARA_DATA"), std::env::consts::OS) {
        (Some(d), _) => Some(PathBuf::from(d)),
        (None, "macos") => {
            var("HOME").map(|h| PathBuf::from(h).join("Library/Application Support/Harkara"))
        }
        (None, "windows") => var("APPDATA").map(|d| PathBuf::from(d).join("Harkara")),
        _ => var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .map(|d| d.join("harkara")),
    }
}

fn authority_folder() -> Result<PathBuf, String> {
    Ok(data_folder()
        .ok_or("use --ca-dir to choose a folder for the certificate")?
        .join("ca"))
}

async fn capture(a: CaptureArgs) -> Result<bool, String> {
    let folder = a.ca_dir.map_or_else(authority_folder, Ok)?;
    let authority = Arc::new(Authority::open(&folder)?);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", a.port))
        .await
        .map_err(|e| format!("could not listen on port {}: {e}", a.port))?;
    let address = listener.local_addr().map_err(|e| e.to_string())?;
    print(&format!(
        "Capturing. Use this HTTP and HTTPS proxy in the other program: http://{address}\n"
    ))?;
    eprintln!(
        "For HTTPS, that program must trust {}\nPress Ctrl+C to stop and write {}",
        folder.join("ca.pem").display(),
        a.output.display()
    );
    let requests = Arc::new(Mutex::new(vec![]));
    let seen = requests.clone();
    let log = move |c: Captured| {
        let host = harkara_model::url::Url::parse(&c.url).to_wire(true).host;
        if !a.host.is_empty() && !a.host.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
            return;
        }
        let status = c.status.map_or("no answer".into(), |s| s.to_string());
        let line = format!("{} {} -> {status}", c.method, c.url);
        let _ = print(&(printable(&line).to_string() + "\n"));
        seen.lock().unwrap_or_else(|e| e.into_inner()).push(c);
    };
    let settings = harkara_http::Settings {
        verify_tls: !a.insecure,
        ..Default::default()
    };
    tokio::select! {
        _ = capture::serve(listener, authority, settings, Arc::new(log)) => {}
        r = tokio::signal::ctrl_c() => r.map_err(|e| e.to_string())?,
    }
    let requests = requests.lock().unwrap_or_else(|e| e.into_inner());
    let collection = capture::collection("Captured requests", &requests);
    let text = serde_json::to_string_pretty(&collection).map_err(|e| e.to_string())?;
    write(&a.output, &text)?;
    eprintln!(
        "\nWrote {} requests to {}. They may contain passwords and cookies.",
        requests.len(),
        a.output.display()
    );
    Ok(true)
}

fn docs(a: DocsArgs) -> Result<bool, String> {
    let collection = input::collection(&a.collection)?;
    let is_html = |p: &PathBuf| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("html"))
    };
    match &a.output {
        Some(path) if is_html(path) => write(path, &docs::html(&collection))?,
        Some(path) => write(path, &docs::markdown(&collection))?,
        None => print(&docs::markdown(&collection))?,
    }
    Ok(true)
}

fn convert(a: &ConvertArgs) -> Result<bool, String> {
    let collection = input::collection(&a.input)?;
    let used = std::fs::read_dir(&a.output).map_or(a.output.exists(), |mut d| d.next().is_some());
    if used {
        return Err(format!("{} exists already", a.output.display()));
    }
    let value = harkara_formats::export_v21(&collection);
    if a.input.is_dir() {
        let text = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
        write(&a.output, &text)?;
        return Ok(true);
    }
    let written = v3::write(&value);
    input::warn(&written.report);
    std::fs::create_dir_all(&a.output).map_err(|e| e.to_string())?;
    for (name, text) in &written.files {
        v3::write_file(&a.output, name, Some(text)).map_err(|e| format!("{name}: {e}"))?;
    }
    Ok(true)
}

/// Prints at once. A closed pipe, as in `harkara docs ... | head`, is not a failure.
fn print(text: &str) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(e.to_string()),
        _ => Ok(()),
    }
}

fn write(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    std::fs::write(path, content).map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// Keeps the id and name of the file the variables came from.
fn variables_file(source: Option<&Path>, scope: &str, values: Value) -> Result<String, String> {
    let original: Value = match source {
        Some(p) => {
            serde_json::from_str(input::read(p)?.trim_start_matches('\u{feff}')).unwrap_or_default()
        }
        None => Value::Null,
    };
    let id = original["id"]
        .as_str()
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    let name = original["name"].as_str().unwrap_or(scope).to_owned();
    // Keep types, descriptions and variables that are switched off.
    let old = original["values"].as_array().cloned().unwrap_or_default();
    let is_on = |v: &Value| v["enabled"] != false && v["disabled"] != true;
    let mut new = values.as_array().cloned().unwrap_or_default();
    let mut merged = vec![];
    for mut entry in old {
        if is_on(&entry) {
            let Some(at) = new.iter().position(|v| v["key"] == entry["key"]) else {
                continue;
            };
            entry["value"] = new.remove(at)["value"].take();
        }
        merged.push(entry);
    }
    merged.append(&mut new);
    let mut file = match original {
        Value::Object(m) => Value::Object(m),
        _ => json!({}),
    };
    file["id"] = id.into();
    file["name"] = name.into();
    file["values"] = merged.into();
    file["_postman_variable_scope"] = scope.into();
    serde_json::to_string_pretty(&file).map_err(|e| e.to_string())
}
