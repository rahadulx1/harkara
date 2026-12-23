//! A local server that answers with the saved examples of a collection.

pub mod capture;

use harkara_model::{url::Url, Collection};
use harkara_vars::{Scope, ScopeKind, Variables};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    header::{HeaderName, HeaderValue},
    server::conn::http1,
    service::service_fn,
    HeaderMap, Request, Response, StatusCode,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use percent_encoding::percent_decode_str;
use serde_json::{json, Value};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::net::TcpListener;

const BODY_LIMIT: usize = 64 * 1024 * 1024;
/// Set by the server for each answer, or no longer true for a saved body.
const AUTOMATIC: [&str; 4] = [
    "content-length",
    "content-encoding",
    "transfer-encoding",
    "connection",
];

struct Example {
    id: String,
    name: String,
    method: String,
    path: Vec<String>,
    query: Vec<(String, String)>,
    /// Of the request that the example answers.
    headers: Vec<(String, String)>,
    request_body: String,
    code: u16,
    answer_headers: Vec<(String, String)>,
    body: String,
}

/// What a request asked for and which example answered it.
#[derive(Debug, Clone)]
pub struct Served {
    pub method: String,
    pub path: String,
    pub code: u16,
    pub example: Option<String>,
}

pub struct Mock {
    examples: Vec<Example>,
    variables: Variables,
    delay: Duration,
}

fn pairs(list: &Value) -> Vec<(String, String)> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let rows = list.as_array().into_iter().flatten();
    rows.filter(|r| r["disabled"] != true)
        .map(|r| (text(&r["key"]), text(&r["value"])))
        .collect()
}

/// Whether a part of an example's path stands for any text.
fn is_open(part: &str) -> bool {
    part.starts_with(':') || part.contains("{{")
}

fn decode(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}

impl Mock {
    /// Variables of the collection fill gaps in `variables`.
    pub fn new(collection: &Collection, mut variables: Variables, delay: Duration) -> Self {
        *variables.scope_mut(ScopeKind::Collection) = Scope::from_values(collection.variables());
        let mut examples = vec![];
        collect(&collection.to_value()["item"], &mut examples);
        Self {
            examples,
            variables,
            delay,
        }
    }

    /// The number of saved examples.
    pub fn len(&self) -> usize {
        self.examples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.examples.is_empty()
    }

    fn find(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Option<&Example> {
        let path: Vec<String> = path
            .split('/')
            .filter(|p| !p.is_empty())
            .map(decode)
            .collect();
        let query: Vec<(String, String)> = query
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| p.split_once('=').unwrap_or((p, "")))
            .map(|(k, v)| (decode(k), decode(v)))
            .collect();
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        let code = header("x-mock-response-code").and_then(|c| c.trim().parse::<u16>().ok());
        let same_body = |e: &Example| {
            let example = self.variables.resolve(&e.request_body);
            match (
                serde_json::from_str::<Value>(&example),
                serde_json::from_slice::<Value>(body),
            ) {
                (Ok(a), Ok(b)) => a == b,
                _ => example.trim().as_bytes() == body.trim_ascii(),
            }
        };
        let same_header = |e: &Example, name: &str| {
            let wanted = e.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name));
            wanted.map(|(_, v)| self.variables.resolve(v)).as_deref() == header(name)
        };
        let fits = |e: &&Example| {
            (e.method == method || (method == "HEAD" && e.method == "GET"))
                && e.path.len() == path.len()
                && e.path.iter().zip(&path).all(|(a, b)| is_open(a) || a == b)
                && header("x-mock-response-name").is_none_or(|n| n == e.name)
                && header("x-mock-response-id").is_none_or(|i| i == e.id)
                && code.is_none_or(|c| c == e.code)
                && (header("x-mock-match-request-body") != Some("true") || same_body(e))
                && header("x-mock-match-request-headers")
                    .is_none_or(|names| names.split(',').all(|n| same_header(e, n.trim())))
        };
        let score = |e: &Example| {
            let exact = e.path.iter().filter(|p| !is_open(p)).count();
            let wanted = |(k, v): &&(String, String)| {
                let v = self.variables.resolve(v);
                query.iter().any(|(a, b)| a == k && *b == v)
            };
            let matching = e.query.iter().filter(wanted).count();
            let missing = e.query.len() - matching;
            (
                exact,
                matching,
                usize::MAX - missing,
                (200..300).contains(&e.code),
            )
        };
        // Of equal ones the first wins, and `max_by_key` would return the last.
        self.examples
            .iter()
            .filter(fits)
            .rev()
            .max_by_key(|e| score(e))
    }
}

fn collect(items: &Value, out: &mut Vec<Example>) {
    for item in items.as_array().into_iter().flatten() {
        collect(&item["item"], out);
        for r in item["response"].as_array().into_iter().flatten() {
            let request = match &r["originalRequest"] {
                Value::Null => &item["request"],
                original => original,
            };
            // A request may be written as just its URL.
            let url = if request.is_string() {
                request
            } else {
                &request["url"]
            };
            let url = Url::from_value(url);
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            let query = url.query.iter().filter(|p| !p.disabled);
            out.push(Example {
                id: r["id"]
                    .as_str()
                    .or(r["_postman_id"].as_str())
                    .unwrap_or_default()
                    .to_owned(),
                name: text(&r["name"]),
                method: request["method"].as_str().unwrap_or("GET").to_uppercase(),
                path: url
                    .path
                    .iter()
                    .flatten()
                    .filter(|p| !p.is_empty())
                    .map(|p| decode(p))
                    .collect(),
                query: query
                    .map(|p| {
                        (
                            decode(p.key.as_deref().unwrap_or_default()),
                            decode(p.value.as_deref().unwrap_or_default()),
                        )
                    })
                    .collect(),
                headers: pairs(&request["header"]),
                request_body: text(&request["body"]["raw"]),
                code: r["code"]
                    .as_u64()
                    .and_then(|c| u16::try_from(c).ok())
                    .unwrap_or(200),
                answer_headers: pairs(&r["header"]),
                body: text(&r["body"]),
            });
        }
    }
}

type Answer = Response<Full<Bytes>>;

async fn respond(mock: &Mock, request: Request<Incoming>) -> (Answer, Served) {
    let (parts, body) = request.into_parts();
    let (method, path) = (
        parts.method.as_str().to_owned(),
        parts.uri.path().to_owned(),
    );
    let mut served = Served {
        method,
        path,
        code: 0,
        example: None,
    };
    let mut answer = Response::new(Full::default());
    match Limited::new(body, BODY_LIMIT).collect().await {
        Err(_) => *answer.status_mut() = StatusCode::PAYLOAD_TOO_LARGE,
        Ok(body) => {
            let query = parts.uri.query().unwrap_or_default();
            let found = mock.find(
                &served.method,
                &served.path,
                query,
                &parts.headers,
                &body.to_bytes(),
            );
            let preflight = served.method == "OPTIONS"
                && parts.headers.contains_key("access-control-request-method");
            if let Some(e) = found {
                tokio::time::sleep(mock.delay).await;
                served.example = Some(e.name.clone());
                *answer.status_mut() = StatusCode::from_u16(e.code).unwrap_or(StatusCode::OK);
                for (k, v) in &e.answer_headers {
                    let v = mock.variables.resolve(v);
                    let pair = (HeaderName::try_from(k.as_str()), HeaderValue::try_from(v));
                    if let (Ok(k), Ok(v)) = pair {
                        if !AUTOMATIC.contains(&k.as_str()) {
                            answer.headers_mut().append(k, v);
                        }
                    }
                }
                *answer.body_mut() = mock.variables.resolve(&e.body).into();
            } else if preflight {
                *answer.status_mut() = StatusCode::NO_CONTENT;
                let headers = answer.headers_mut();
                let any = HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS");
                headers.insert("access-control-allow-methods", any);
                if let Some(wanted) = parts.headers.get("access-control-request-headers") {
                    headers.insert("access-control-allow-headers", wanted.clone());
                }
            } else {
                *answer.status_mut() = StatusCode::NOT_FOUND;
                let message = format!("No saved example fits {} {}", served.method, served.path);
                let error =
                    json!({"error": {"name": "mockRequestNotFoundError", "message": message}});
                answer
                    .headers_mut()
                    .insert("content-type", HeaderValue::from_static("application/json"));
                *answer.body_mut() = error.to_string().into();
            }
        }
    }
    // Web pages on other addresses may use the mock, as with Postman's.
    let headers = answer.headers_mut();
    headers
        .entry("access-control-allow-origin")
        .or_insert(HeaderValue::from_static("*"));
    served.code = answer.status().as_u16();
    (answer, served)
}

/// Serves until the future is dropped. `log` hears about every request.
pub async fn serve(
    listener: TcpListener,
    mock: Arc<Mock>,
    log: Arc<dyn Fn(&Served) + Send + Sync>,
) {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            // Out of file handles, for example. Waiting gives others time to close.
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        while connections.try_join_next().is_some() {}
        let (mock, log) = (mock.clone(), log.clone());
        connections.spawn(async move {
            let service = service_fn(|request| async {
                let (answer, served) = respond(&mock, request).await;
                log(&served);
                Ok::<_, Infallible>(answer)
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}
