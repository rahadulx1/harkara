use crate::{
    build::{build, resolve},
    prepare,
    scripts::{run_phase, Cursor, Phase},
    Item, Session,
};
use harkara_auth::respond;
use harkara_http::{Exchange, Response};
use harkara_model::Collection;
use harkara_script::Assertion;
use harkara_vars::{Scope, ScopeKind};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// Defaults to the number of data rows, or 1.
    pub iterations: Option<usize>,
    /// One object per iteration. The last row repeats when there are more iterations.
    pub data: Vec<Value>,
    /// Folder or request names, or paths such as `Users/Admin`. Empty runs everything.
    pub folders: Vec<String>,
    pub delay: Duration,
    /// Stop at the first failure.
    pub bail: bool,
    /// Limit for the whole run.
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScriptError {
    /// The collection, folder or request that owns the script.
    pub script: String,
    pub name: String,
    pub message: String,
}

/// Progress, in the order it happens.
#[derive(Debug, Clone)]
pub enum RunEvent {
    Iteration(usize),
    ItemStart {
        name: String,
        path: Vec<String>,
        iteration: usize,
    },
    Console {
        level: String,
        args: Vec<Value>,
    },
    Assertion(Assertion),
    ScriptError(ScriptError),
    Response(Arc<Response>),
    RequestError(String),
    Skipped,
    /// The finished request, without its body.
    ItemDone(Arc<Execution>),
}

/// The outcome of one request. Bodies are only in [`RunEvent::Response`], so long runs stay small.
#[derive(Debug, Clone, Default)]
pub struct Execution {
    pub name: String,
    pub path: Vec<String>,
    pub iteration: usize,
    pub exchanges: Vec<Exchange>,
    pub response_size: u64,
    pub assertions: Vec<Assertion>,
    pub script_errors: Vec<ScriptError>,
    pub request_error: Option<String>,
    pub skipped: bool,
    /// `template`, `data` and `options` of `pm.visualizer.set`.
    pub visualizer: Option<serde_json::Value>,
}

impl Execution {
    pub fn failures(&self) -> usize {
        let failed = self
            .assertions
            .iter()
            .filter(|a| !a.passed && !a.skipped)
            .count();
        failed + self.script_errors.len() + usize::from(self.request_error.is_some())
    }
}

#[derive(Debug, Clone, Default)]
pub struct RunSummary {
    pub iterations: usize,
    pub executions: Vec<Execution>,
    /// Why the run could not start or finish.
    pub error: Option<String>,
}

impl RunSummary {
    pub fn failures(&self) -> usize {
        self.executions
            .iter()
            .map(Execution::failures)
            .sum::<usize>()
            + usize::from(self.error.is_some())
    }
}

/// Runs one request with its scripts. The second value is what a script chose to run next.
async fn execute(
    session: &mut Session,
    mut item: Item,
    cursor: Cursor,
    emit: &mut (dyn FnMut(RunEvent) + Send),
) -> (Execution, Option<Option<String>>) {
    let mut out = Execution {
        name: item.name.clone(),
        path: item.path.clone(),
        iteration: cursor.iteration,
        ..Default::default()
    };
    emit(RunEvent::ItemStart {
        name: item.name.clone(),
        path: item.path.clone(),
        iteration: cursor.iteration,
    });
    let take = |out: &mut Execution, phase: Phase| {
        out.assertions.extend(phase.assertions);
        out.script_errors.extend(phase.errors);
        out.visualizer = phase.visualizer.or(out.visualizer.take());
        phase.next
    };
    let phase = run_phase(session, &mut item, "prerequest", None, cursor, emit).await;
    out.skipped = phase.skip;
    let mut next = take(&mut out, phase);
    if out.skipped {
        emit(RunEvent::Skipped);
        emit(RunEvent::ItemDone(Arc::new(out.clone())));
        return (out, next);
    }
    match transfer(session, &item).await {
        Ok(response) => {
            let response = Arc::new(response);
            out.exchanges = response.exchanges.clone();
            out.response_size = response.body.len() as u64;
            emit(RunEvent::Response(response.clone()));
            let phase = run_phase(session, &mut item, "test", Some(&response), cursor, emit).await;
            next = take(&mut out, phase).or(next);
        }
        Err(message) => {
            emit(RunEvent::RequestError(message.clone()));
            out.request_error = Some(message);
        }
    }
    emit(RunEvent::ItemDone(Arc::new(out.clone())));
    (out, next)
}

async fn transfer(session: &Session, item: &Item) -> Result<Response, String> {
    let (request, mut auth) = resolve(&item.request, item.auth.as_ref(), &session.variables);
    if let Some(auth) = &mut auth {
        crate::oauth2::apply(session, auth).await?;
    }
    let jar = (item.behavior["disableCookies"] != true).then_some(&*session.cookies);
    let mut earlier = vec![];
    let own = auth.as_ref().filter(|a| a.kind == "ntlm");
    let own = own.map(|_| uuid::Uuid::new_v4().to_string());
    loop {
        let built = build(
            request.clone(),
            auth.as_ref(),
            &item.behavior,
            &session.settings,
        );
        let (request, mut http) = built.map_err(|e| e.to_string())?;
        http.private_connection = own.clone();
        let mut response = session
            .client
            .send(request, &http, jar)
            .await
            .map_err(|e| e.to_string())?;
        let last = response.last();
        let again = match &mut auth {
            Some(a) => {
                respond(a, last.status, &last.response_headers).map_err(|e| e.to_string())?
            }
            None => false,
        };
        earlier.append(&mut response.exchanges);
        if !again {
            response.exchanges = earlier;
            return Ok(response);
        }
    }
}

/// Sends a single request with its scripts, as the Send button does.
pub async fn send_item(
    session: &mut Session,
    item: Item,
    emit: &mut (dyn FnMut(RunEvent) + Send),
) -> Execution {
    execute(
        session,
        item,
        Cursor {
            length: 1,
            cycles: 1,
            ..Default::default()
        },
        emit,
    )
    .await
    .0
}

/// Runs a collection. Variable changes stay in the session. Dropping the future stops the run.
pub async fn run(
    session: &mut Session,
    collection: &Collection,
    options: &RunOptions,
    emit: &mut (dyn FnMut(RunEvent) + Send),
) -> RunSummary {
    let mut summary = RunSummary::default();
    let items = match prepare::items(collection, &options.folders) {
        Ok(i) => i,
        Err(e) => {
            summary.error = Some(e.to_string());
            return summary;
        }
    };
    *session.variables.scope_mut(ScopeKind::Collection) =
        Scope::from_values(collection.variables());
    let cycles = options.iterations.unwrap_or(options.data.len()).max(1);
    // The last request with a name wins, as in Postman.
    let find = |name: &str| {
        items
            .iter()
            .rposition(|i| i.id == name)
            .or_else(|| items.iter().rposition(|i| i.name == name))
    };
    let deadline = options.timeout.map(|t| tokio::time::Instant::now() + t);
    let mut first = true;
    for iteration in 0..cycles {
        emit(RunEvent::Iteration(iteration));
        summary.iterations += 1;
        let row = options.data.get(iteration).or(options.data.last());
        let row = row.and_then(Value::as_object).cloned().unwrap_or_default();
        *session.variables.scope_mut(ScopeKind::Data) = Scope::from_object(row);
        let mut position = 0;
        while let Some(item) = items.get(position) {
            if !first && !options.delay.is_zero() {
                tokio::time::sleep(options.delay).await;
            }
            first = false;
            let cursor = Cursor {
                position,
                iteration,
                length: items.len(),
                cycles,
            };
            let step = execute(session, item.clone(), cursor, emit);
            let step = match deadline {
                Some(at) => tokio::time::timeout_at(at, step).await,
                None => Ok(step.await),
            };
            let Ok((execution, next)) = step else {
                summary.error = Some("the run timed out".into());
                return summary;
            };
            let failed = execution.failures() > 0;
            summary.executions.push(execution);
            if failed && options.bail {
                return summary;
            }
            position = match next {
                None => position + 1,
                Some(target) => match target.as_deref().and_then(find) {
                    Some(p) => p,
                    None => break,
                },
            };
        }
    }
    summary
}
