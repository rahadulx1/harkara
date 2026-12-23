use crate::{build::build, runner::RunEvent, runner::ScriptError, Item, Session, Settings};
use futures_util::{stream::FuturesUnordered, StreamExt};
use harkara_http::{Client, CookieJar, Response};
use harkara_model::{Auth, Request, Script};
use harkara_script::{body_stream, Assertion, Event};
use harkara_vars::{Scope, ScopeKind};
use serde_json::{json, Value};
use std::sync::Arc;

/// Iteration details behind `pm.info`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Cursor {
    pub position: usize,
    pub iteration: usize,
    pub length: usize,
    pub cycles: usize,
}

/// Results collected over all scripts of one phase.
#[derive(Default)]
pub(crate) struct Phase {
    pub assertions: Vec<Assertion>,
    pub errors: Vec<ScriptError>,
    /// `Some(None)` stops the run.
    pub next: Option<Option<String>>,
    pub skip: bool,
    pub visualizer: Option<Value>,
}

const SCOPES: [(&str, ScopeKind); 4] = [
    ("_variables", ScopeKind::Local),
    ("environment", ScopeKind::Environment),
    ("collectionVariables", ScopeKind::Collection),
    ("globals", ScopeKind::Global),
];

/// The response without its body, which goes to the script separately.
fn response_json(r: &Response) -> Value {
    let last = r.last();
    let header = |(k, v): &(String, String)| json!({"key": k, "value": v});
    json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "status": last.reason,
        "code": last.status,
        "header": last.response_headers.iter().map(header).collect::<Vec<_>>(),
        "stream": body_stream(0),
        "cookie": [],
        "responseTime": last.timing.total.as_millis() as u64,
        "responseSize": last.encoded_size,
    })
}

/// Runs the scripts of one phase in order. Changes to the request land in `item.request`.
pub(crate) async fn run_phase(
    session: &mut Session,
    item: &mut Item,
    listen: &str,
    response: Option<&Response>,
    cursor: Cursor,
    emit: &mut (dyn FnMut(RunEvent) + Send),
) -> Phase {
    let mut phase = Phase::default();
    let scripts = if listen == "test" {
        item.after.clone()
    } else {
        item.before.clone()
    };
    if scripts.is_empty() {
        return phase;
    }
    let mut context = json!({
        "data": session.variables.scope(ScopeKind::Data).as_object(),
        "cookies": cookies(session, item, response),
    });
    let mut bodies = vec![];
    if let Some(r) = response {
        context["response"] = response_json(r);
        bodies.push(Arc::new(r.body.to_vec()));
    }
    for (owner, script) in scripts {
        for (name, kind) in SCOPES {
            context[name] = json!({"values": session.variables.scope(kind).to_values()});
        }
        context["request"] = item.request.clone();
        let result = run_script(
            session, item, &owner, &script, &context, &bodies, cursor, &mut phase, emit,
        )
        .await;
        for (name, kind) in SCOPES {
            if result[name]["values"].is_array() {
                *session.variables.scope_mut(kind) = Scope::from_values(&result[name]["values"]);
            }
        }
        if listen == "prerequest" && result["request"].is_object() {
            item.request = result["request"].clone();
        }
        if let Some(next) = result["return"].get("nextRequest") {
            phase.next = Some(next.as_str().map(str::to_owned));
        }
        if let Some(v @ Value::Object(_)) = result["return"].get("visualizer") {
            phase.visualizer = Some(v.clone());
        }
        if phase.skip {
            break;
        }
    }
    phase
}

fn cookies(session: &Session, item: &Item, response: Option<&Response>) -> Value {
    let url = match response {
        Some(r) => r.last().url.clone(),
        None => {
            let raw = harkara_model::url::Url::from_value(&item.request["url"]).to_string();
            harkara_model::url::Url::parse(&session.variables.resolve(&raw))
                .to_wire(false)
                .href
        }
    };
    let cookie = |c: harkara_http::Cookie| {
        json!({"name": c.name, "value": c.value, "domain": c.domain, "path": c.path,
            "secure": c.secure, "httpOnly": c.http_only})
    };
    session
        .cookies
        .for_url(&url)
        .into_iter()
        .map(cookie)
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn run_script(
    session: &mut Session,
    item: &Item,
    owner: &str,
    script: &Script,
    context: &Value,
    bodies: &[Arc<Vec<u8>>],
    cursor: Cursor,
    phase: &mut Phase,
    emit: &mut (dyn FnMut(RunEvent) + Send),
) -> Value {
    let packages = match &session.packages {
        Some(packages) => {
            let lines = &script.event["script"]["exec"];
            let code = match lines.as_array() {
                Some(l) => l
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n"),
                None => lines.as_str().unwrap_or_default().to_owned(),
            };
            let names = harkara_packages::specifiers(&code);
            Some(
                packages
                    .resolve(&names, &session.client, &session.settings.connection())
                    .await,
            )
        }
        None => None,
    };
    let sandbox = session.sandbox();
    let mut events = sandbox.execute(harkara_script::Execution {
        id: uuid::Uuid::new_v4().to_string(),
        event: script.event.clone(),
        context: context.clone(),
        cursor: json!({"position": cursor.position, "iteration": cursor.iteration,
            "length": cursor.length, "cycles": cursor.cycles}),
        legacy: json!({"_itemId": item.id, "_itemName": item.name, "_itemPath": item.path, "_eventItemName": owner}),
        timeout: session.settings.script_timeout,
        bodies: bodies.to_vec(),
        packages,
    });
    let fail = |phase: &mut Phase, error: &Value, emit: &mut (dyn FnMut(RunEvent) + Send)| {
        let text = |k: &str, default: &str| error[k].as_str().unwrap_or(default).to_owned();
        let e = ScriptError {
            script: owner.into(),
            name: text("name", "Error"),
            message: text("message", "unknown error"),
        };
        // The sandbox reports the same error as an event and as the result.
        if !phase.errors.contains(&e) {
            emit(RunEvent::ScriptError(e.clone()));
            phase.errors.push(e);
        }
    };
    let mut requests = FuturesUnordered::new();
    loop {
        let event = tokio::select! {
            Some((id, result)) = requests.next(), if !requests.is_empty() => {
                sandbox.respond_request(&id, result);
                continue;
            }
            event = events.recv() => event,
        };
        match event {
            Some(Event::Console { level, args }) => emit(RunEvent::Console { level, args }),
            Some(Event::Assertion(a)) => {
                emit(RunEvent::Assertion(a.clone()));
                phase.assertions.push(a);
            }
            Some(Event::Error(e)) => fail(phase, &e, emit),
            Some(Event::Request { event_id, request }) => {
                let transport = (
                    session.client.clone(),
                    session.cookies.clone(),
                    session.settings.clone(),
                );
                requests.push(async move { (event_id, script_request(transport, request).await) });
            }
            Some(Event::Cookies {
                event_id,
                method,
                args,
            }) => {
                let allowed = session.cookie_domains.as_deref();
                let result = cookie_call(&session.cookies, allowed, &method, &args);
                sandbox.respond_cookies(&event_id, result);
            }
            Some(Event::Vault {
                event_id,
                command,
                args,
            }) => {
                let vault = session.variables.vault.as_mut();
                let vault = vault.filter(|_| session.script_vault);
                sandbox.respond_vault(&event_id, vault_call(vault, &command, &args));
            }
            Some(Event::SkipRequest) => phase.skip = true,
            Some(Event::Done { error, execution }) => {
                if let Some(e) = error {
                    fail(phase, &e, emit);
                }
                return execution;
            }
            None => {
                fail(
                    phase,
                    &json!({"message": "the script engine stopped"}),
                    emit,
                );
                session.sandbox = None;
                return Value::Null;
            }
        }
    }
}

/// `pm.sendRequest`. Scripts may not upload files, as in Postman.
async fn script_request(
    (client, jar, settings): (Client, Arc<CookieJar>, Settings),
    mut request: Value,
) -> Result<(Value, Option<Arc<Vec<u8>>>), String> {
    if request["body"]["mode"] == "file" {
        request["body"] = Value::Null;
    }
    if let Some(parts) = request["body"]["formdata"].as_array_mut() {
        parts.retain(|p| p["type"] != "file");
    }
    // Postman does not resolve variables here either.
    let auth = Auth::from_value(&request["auth"]);
    let behavior = json!({"disableBodyPruning": true});
    let (request, http) = build(
        Request::from_value(&request),
        auth.as_ref(),
        &behavior,
        &settings,
    )
    .map_err(|e| e.to_string())?;
    let response = client
        .send(request, &http, Some(&jar))
        .await
        .map_err(|e| e.to_string())?;
    let body = Arc::new(response.body.to_vec());
    Ok((response_json(&response), Some(body)))
}

fn vault_call(
    vault: Option<&mut serde_json::Map<String, Value>>,
    command: &str,
    args: &[Value],
) -> Result<Value, String> {
    let vault = vault.ok_or("this collection has no permission to use the vault")?;
    let name = args.first().and_then(Value::as_str);
    let name = name.ok_or("pm.vault needs the name of a secret")?;
    Ok(match command {
        "get" => vault.get(name).cloned().unwrap_or_default(),
        "set" => {
            let value = args.get(1).cloned().unwrap_or_default();
            vault.insert(name.into(), value);
            Value::Null
        }
        _ => {
            vault.remove(name);
            Value::Null
        }
    })
}

/// The `tough-cookie` store methods the sandbox calls.
fn cookie_call(
    jar: &CookieJar,
    allowed: Option<&[String]>,
    method: &str,
    args: &[Value],
) -> Result<Value, String> {
    let is_allowed = |domain: &str| {
        let covers = |a: &String| {
            domain == a
                || domain
                    .strip_suffix(a.as_str())
                    .is_some_and(|d| d.ends_with('.'))
        };
        allowed.is_none_or(|list| list.iter().any(covers))
    };
    let domain = match method {
        "getAllCookies" => None,
        "putCookie" => args.first().and_then(|c| c["domain"].as_str()),
        "updateCookie" => args.get(1).and_then(|c| c["domain"].as_str()),
        _ => args.first().and_then(Value::as_str),
    };
    let domain = domain.unwrap_or_default().trim_start_matches('.');
    if method != "getAllCookies" && !is_allowed(domain) {
        return Err(format!(
            "CookieStore: programmatic access to \"{domain}\" is denied"
        ));
    }
    let arg = |i: usize| args.get(i).and_then(Value::as_str).unwrap_or_default();
    let to_tough = |c: &harkara_http::Cookie| {
        json!({"key": c.name, "value": c.value, "domain": c.domain, "path": c.path, "secure": c.secure,
            "httpOnly": c.http_only, "hostOnly": true})
    };
    let put = |c: &Value| {
        let text = |k: &str| c[k].as_str().unwrap_or_default();
        let domain = text("domain");
        let path = if text("path").is_empty() {
            "/"
        } else {
            text("path")
        };
        let mut line = format!("{}={}; Path={path}", text("key"), text("value"));
        if c["hostOnly"] != true {
            line.push_str(&format!("; Domain={domain}"));
        }
        if let Some(expires) = c["expires"].as_str().filter(|e| *e != "Infinity") {
            line.push_str(&format!("; Expires={expires}"));
        }
        if let Some(age) = c["maxAge"].as_i64() {
            line.push_str(&format!("; Max-Age={age}"));
        }
        for (key, name) in [("secure", "Secure"), ("httpOnly", "HttpOnly")] {
            if c[key] == true {
                line.push_str(&format!("; {name}"));
            }
        }
        jar.store(&line, &format!("https://{domain}{path}"));
    };
    let on_domain = |c: &harkara_http::Cookie| {
        c.domain == arg(0)
            || arg(0)
                .strip_suffix(&c.domain)
                .is_some_and(|h| h.ends_with('.'))
    };
    Ok(match method {
        "findCookie" => {
            let found = jar
                .all()
                .into_iter()
                .find(|c| c.domain == arg(0) && c.path == arg(1) && c.name == arg(2));
            found.as_ref().map(to_tough).unwrap_or_default()
        }
        "findCookies" => {
            let path = arg(1);
            let on_path = |c: &harkara_http::Cookie| {
                path.is_empty()
                    || path == c.path
                    || path.starts_with(&format!("{}/", c.path.trim_end_matches('/')))
            };
            jar.all()
                .iter()
                .filter(|c| on_domain(c) && on_path(c))
                .map(to_tough)
                .collect()
        }
        "getAllCookies" => {
            let all = jar.all();
            all.iter()
                .filter(|c| is_allowed(&c.domain))
                .map(to_tough)
                .collect()
        }
        "putCookie" => {
            put(args.first().unwrap_or(&Value::Null));
            Value::Null
        }
        "updateCookie" => {
            put(args.get(1).unwrap_or(&Value::Null));
            Value::Null
        }
        "removeCookie" => {
            jar.remove(arg(0), arg(1), arg(2));
            Value::Null
        }
        "removeCookies" => {
            for c in jar
                .all()
                .iter()
                .filter(|c| c.domain == arg(0) && (arg(1).is_empty() || c.path == arg(1)))
            {
                jar.remove(&c.domain, &c.path, &c.name);
            }
            Value::Null
        }
        other => return Err(format!("CookieStore: invalid method name '{other}'")),
    })
}
