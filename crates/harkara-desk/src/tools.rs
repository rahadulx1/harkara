//! Mock servers, capturing and load tests, which run in a tab until they are stopped.

use harkara_engine::{
    load::{run_load, LoadOptions, Profile},
    Session,
};
use harkara_mock::{
    capture::{self, Authority, Captured},
    Mock, Served,
};
use harkara_model::Collection;
use serde_json::Value;
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpListener;

/// What to run, and with which settings.
#[derive(Debug, Clone, PartialEq)]
pub enum Tool {
    Mock {
        collection: String,
        environment: Option<String>,
        /// 0 picks a free one.
        port: u16,
        delay_ms: u64,
    },
    Capture {
        port: u16,
    },
    Load {
        collection: String,
        /// A folder or request. `None` runs everything.
        item: Option<String>,
        environment: Option<String>,
        users: usize,
        seconds: u64,
        profile: Profile,
        delay_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolEvent {
    Started(String),
    Line(String),
    Done(Result<String, String>),
}

pub(crate) type Say = Arc<dyn Fn(ToolEvent) + Send + Sync>;
/// Ends with a last message. Most are stopped before that.
pub(crate) type Work = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;
pub(crate) type Requests = Arc<Mutex<Vec<Captured>>>;

async fn listen(port: u16) -> Result<(TcpListener, String), String> {
    let failed = |e| format!("could not listen on port {port}: {e}");
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(failed)?;
    let address = listener.local_addr().map_err(failed)?;
    Ok((listener, format!("http://{address}")))
}

pub(crate) fn mock(mock: Mock, port: u16, say: Say) -> Work {
    Box::pin(async move {
        if mock.is_empty() {
            return Err("the collection has no saved examples to answer with".into());
        }
        let (listener, address) = listen(port).await?;
        say(ToolEvent::Started(format!(
            "{address} answers with {} examples",
            mock.len()
        )));
        let log = move |s: &Served| {
            let example = s.example.as_deref().unwrap_or("no example fits");
            say(ToolEvent::Line(format!(
                "{} {} → {} {example}",
                s.method, s.path, s.code
            )));
        };
        harkara_mock::serve(listener, Arc::new(mock), Arc::new(log)).await;
        Ok("Stopped".into())
    })
}

pub(crate) fn capture(
    folder: PathBuf,
    port: u16,
    settings: harkara_http::Settings,
    requests: Requests,
    say: Say,
) -> Work {
    Box::pin(async move {
        let authority = Arc::new(Authority::open(&folder)?);
        let (listener, address) = listen(port).await?;
        say(ToolEvent::Started(format!(
            "{address} is the HTTP and HTTPS proxy for other programs. For HTTPS, they must trust {}",
            folder.join("ca.pem").display()
        )));
        let log = move |c: Captured| {
            let status = c.status.map_or("no answer".into(), |s| s.to_string());
            say(ToolEvent::Line(format!(
                "{} {} → {status}",
                c.method, c.url
            )));
            requests.lock().unwrap_or_else(|e| e.into_inner()).push(c);
        };
        capture::serve(listener, authority, settings, Arc::new(log)).await;
        Ok("Stopped".into())
    })
}

/// What was captured, unless that is nothing.
pub(crate) fn captured(requests: &Requests) -> Option<Value> {
    let requests = requests.lock().unwrap_or_else(|e| e.into_inner());
    (!requests.is_empty()).then(|| capture::collection("Captured requests", &requests))
}

pub(crate) fn load(
    collection: Collection,
    options: LoadOptions,
    session: Session,
    say: Say,
) -> Work {
    Box::pin(async move {
        let seconds = options.duration.as_secs();
        say(ToolEvent::Started(format!(
            "Up to {} users for {seconds} s",
            options.users
        )));
        let report = run_load(&collection, &options, || session.for_other_user()).await?;
        for line in report.table().lines() {
            say(ToolEvent::Line(line.into()));
        }
        Ok(report.summary())
    })
}

pub(crate) fn load_options(
    users: usize,
    seconds: u64,
    profile: Profile,
    delay_ms: u64,
) -> LoadOptions {
    LoadOptions {
        users: users.clamp(1, 10_000),
        duration: Duration::from_secs(seconds.clamp(1, 24 * 3600)),
        profile,
        delay: Duration::from_millis(delay_ms),
        ..Default::default()
    }
}
