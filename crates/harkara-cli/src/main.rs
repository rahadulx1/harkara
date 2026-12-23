mod input;
mod report;
mod terminal;

use clap::{Args, Parser, Subcommand, ValueEnum};
use harkara_engine::{items, run, send_item, RunEvent, RunOptions, Session};
use harkara_model::Collection;
use harkara_vars::{Scope, ScopeKind};
use report::Report;
use serde_json::{json, Value};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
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
    /// Run a collection and its tests
    Run(Box<RunArgs>),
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
    /// Client certificate (PEM)
    #[arg(long, value_name = "FILE", requires = "ssl_client_key")]
    ssl_client_cert: Option<PathBuf>,
    /// Private key of the client certificate (PEM)
    #[arg(long, value_name = "FILE", requires = "ssl_client_cert")]
    ssl_client_key: Option<PathBuf>,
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
    /// Collection file (Postman v2.0 or v2.1)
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
        Command::Run(a) => run_collection(*a).await,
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
    if let (Some(cert), Some(key)) = (&c.ssl_client_cert, &c.ssl_client_key) {
        s.client_cert_pem = Some((input::read(cert)?, input::read(key)?));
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
        let (k, v) = h
            .split_once(':')
            .ok_or_else(|| format!("\"{h}\" is not a header; use \"Name: value\""))?;
        headers.push(json!({"key": k.trim(), "value": v.trim()}));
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
            out.write_all(&r.body)?;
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
    let name = original["name"].as_str().unwrap_or(scope);
    let file = json!({"id": id, "name": name, "values": values, "_postman_variable_scope": scope});
    serde_json::to_string_pretty(&file).map_err(|e| e.to_string())
}
