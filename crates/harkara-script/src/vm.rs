use crate::{flatted, Assertion, Command, Event, Execution, SandboxOptions};
use rquickjs::context::EvalOptions;
use rquickjs::{
    prelude::Opt, ArrayBuffer, CatchResultExt, Context, Ctx, Function, Object, Persistent, Runtime,
    TypedArray,
};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::{BinaryHeap, VecDeque};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use std::{cmp::Reverse, rc::Rc, sync::Arc};
use tokio::sync::mpsc::UnboundedSender;

const PRELUDE: &str = include_str!("../../../js/prelude.js");
const BRIDGE: &str = include_str!("../../../js/vendor/bridge.js");
const SANDBOX: &str = include_str!("../../../js/vendor/sandbox.js");

/// How often a waiting script checks whether its caller went away.
const CANCEL_CHECK: Duration = Duration::from_millis(50);
/// Lets the sandbox report its own timeout before the interrupt does.
const TIMEOUT_GRACE: Duration = Duration::from_millis(100);

/// Messages that one uninterrupted stretch of a script may pile up. They are outside of the memory
/// limit of the script.
const MAX_QUEUED: usize = 32 * 1024 * 1024;

/// Changes to Postman's bundle that keep response bodies out of JSON, where every byte would
/// take many, and decode text natively.
const PATCHES: [(&str, &str); 3] = [
    (
        r#""Base64"===e.type&&"string"==typeof e.data?"#,
        r#""Host"===e.type?__host.body(e.data,n):"Base64"===e.type&&"string"==typeof e.data?"#,
    ),
    (
        "n.isBuffer(e)?i.encodingExists(t)?",
        "n.isBuffer(e)?__host.isUtf8(t)?__host.text(e,t):i.encodingExists(t)?",
    ),
    // Nobody reads these from the result.
    (
        "toJSON(){return r.mapValues(this,function(e){",
        "toJSON(){return r.mapValues(r.omit(this,['response','data']),function(e){",
    ),
];

type JsFn = Persistent<Function<'static>>;
type JsValue = Persistent<rquickjs::Value<'static>>;

/// State shared with native callbacks. Everything runs on one thread.
#[derive(Default)]
struct Shared {
    outbox: RefCell<VecDeque<String>>,
    timers: RefCell<BinaryHeap<Reverse<(Instant, u64)>>>,
    /// Rejected promises without a handler so far, with their reasons.
    rejections: RefCell<Vec<(JsValue, JsValue)>>,
    events: RefCell<Option<UnboundedSender<Event>>>,
    /// Requests the caller has not answered yet.
    unanswered: Cell<usize>,
    deadline: Cell<Option<Instant>>,
    interrupted: Cell<bool>,
    /// Size of the messages in `outbox`.
    queued: Cell<usize>,
    bodies: RefCell<Vec<Arc<Vec<u8>>>>,
}

impl Shared {
    fn cancelled(&self) -> bool {
        self.events.borrow().as_ref().is_some_and(|e| e.is_closed())
    }

    fn is_flooded(&self) -> bool {
        self.queued.get() > MAX_QUEUED
    }
}

struct Vm {
    // Persistent values must be dropped before the runtime.
    fire: JsFn,
    dispatch: JsFn,
    uncaught: JsFn,
    shared: Rc<Shared>,
    context: Context,
    runtime: Runtime,
    memory_limit: usize,
}

impl Drop for Vm {
    fn drop(&mut self) {
        self.shared.rejections.borrow_mut().clear();
    }
}

pub(crate) fn serve(inbox: Receiver<Command>, options: SandboxOptions) {
    let mut vm: Option<Vm> = None;
    let mut waiting = VecDeque::new();
    loop {
        let (execution, events) = match waiting.pop_front() {
            Some(e) => e,
            None => match inbox.recv() {
                Ok(Command::Execute(e, events)) => (e, events),
                Ok(Command::Respond(..)) => continue,
                Ok(Command::WarmUp) => {
                    // A failure shows up again with the first script.
                    vm = vm.or_else(|| Vm::boot(&options).ok());
                    continue;
                }
                Err(_) => return,
            },
        };
        if events.is_closed() {
            continue;
        }
        let ready = match vm.take() {
            Some(v) => Ok(v),
            None => Vm::boot(&options),
        };
        let result = ready.and_then(|mut v| {
            v.run(&execution, events.clone(), &inbox, &mut waiting)?;
            Ok(v)
        });
        match result {
            Ok(v) => vm = Some(v),
            Err(message) => {
                let error = Some(json!({"name": "Error", "message": message}));
                let _ = events.send(Event::Done {
                    error,
                    execution: Value::Null,
                });
            }
        }
    }
}

pub(crate) fn eval<'js, T: rquickjs::FromJs<'js>>(
    ctx: &Ctx<'js>,
    source: &str,
    name: &str,
) -> Result<T, String> {
    let mut options = EvalOptions::default();
    options.strict = false;
    options.filename = Some(name.into());
    ctx.eval_with_options(source, options)
        .catch(ctx)
        .map_err(|e| format!("{name}: {e}"))
}

fn url_parts(u: &url::Url) -> String {
    use url::quirks as q;
    json!({
        "href": q::href(u), "origin": q::origin(u), "protocol": q::protocol(u), "username": q::username(u),
        "password": q::password(u), "host": q::host(u), "hostname": q::hostname(u), "port": q::port(u),
        "pathname": q::pathname(u), "search": q::search(u), "hash": q::hash(u),
    })
    .to_string()
}

fn set_url_part(href: String, part: String, value: String) -> Option<String> {
    use url::quirks as q;
    let mut u = url::Url::parse(&href).ok()?;
    match part.as_str() {
        "protocol" => q::set_protocol(&mut u, &value).ok()?,
        "username" => q::set_username(&mut u, &value).ok()?,
        "password" => q::set_password(&mut u, &value).ok()?,
        "host" => q::set_host(&mut u, &value).ok()?,
        "hostname" => q::set_hostname(&mut u, &value).ok()?,
        "port" => q::set_port(&mut u, &value).ok()?,
        "pathname" => q::set_pathname(&mut u, &value),
        "search" => q::set_search(&mut u, &value),
        "hash" => q::set_hash(&mut u, &value),
        _ => return None,
    }
    Some(url_parts(&u))
}

fn digest(name: String, data: Vec<u8>) -> Option<Vec<u8>> {
    use sha1::Digest;
    Some(match name.as_str() {
        "SHA-1" => sha1::Sha1::digest(data).to_vec(),
        "SHA-256" => sha2::Sha256::digest(data).to_vec(),
        "SHA-384" => sha2::Sha384::digest(data).to_vec(),
        "SHA-512" => sha2::Sha512::digest(data).to_vec(),
        _ => return None,
    })
}

fn host_object<'js>(ctx: &Ctx<'js>, shared: &Rc<Shared>) -> rquickjs::Result<Object<'js>> {
    let host = Object::new(ctx.clone())?;
    let s = shared.clone();
    let start = move |id: u64, ms: f64| {
        let delay = Duration::from_secs_f64((ms / 1000.0).clamp(0.0, 1e9));
        s.timers
            .borrow_mut()
            .push(Reverse((Instant::now() + delay, id)));
    };
    host.set("startTimer", Function::new(ctx.clone(), start)?)?;
    host.set(
        "encodeUtf8",
        Function::new(ctx.clone(), |s: String| s.into_bytes())?,
    )?;
    let decode = |b: Vec<u8>| {
        String::from_utf8_lossy(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b)).into_owned()
    };
    host.set("decodeUtf8", Function::new(ctx.clone(), decode)?)?;
    let s = shared.clone();
    let body = move |ctx: Ctx<'js>, index: usize| {
        let body = s.bodies.borrow().get(index).cloned().unwrap_or_default();
        ArrayBuffer::new(ctx, body.to_vec())
    };
    host.set("body", Function::new(ctx.clone(), body)?)?;
    let text = |data: TypedArray<'js, u8>, strip: bool| {
        // SAFETY: the bytes are copied before any other JavaScript can run and change them.
        let bytes = unsafe { data.as_bytes() }.unwrap_or_default();
        let bom = bytes.strip_prefix(b"\xef\xbb\xbf").filter(|_| strip);
        String::from_utf8_lossy(bom.unwrap_or(bytes)).into_owned()
    };
    host.set("text", Function::new(ctx.clone(), text)?)?;
    let random = |n: usize| {
        (0..n.min(65536))
            .map(|_| rand::random::<u8>())
            .collect::<Vec<u8>>()
    };
    host.set("randomBytes", Function::new(ctx.clone(), random)?)?;
    host.set("digest", Function::new(ctx.clone(), digest)?)?;
    let parse = |url: String, base: Opt<Option<String>>| {
        let base = match base.0.flatten() {
            Some(b) => Some(url::Url::parse(&b).ok()?),
            None => None,
        };
        url::Url::options()
            .base_url(base.as_ref())
            .parse(&url)
            .ok()
            .map(|u| url_parts(&u))
    };
    host.set("parseUrl", Function::new(ctx.clone(), parse)?)?;
    host.set("setUrlPart", Function::new(ctx.clone(), set_url_part)?)?;
    Ok(host)
}

impl Vm {
    fn boot(options: &SandboxOptions) -> Result<Self, String> {
        let text = |e: rquickjs::Error| e.to_string();
        let runtime = Runtime::new().map_err(text)?;
        runtime.set_memory_limit(options.memory_limit);
        runtime.set_max_stack_size(8 * 1024 * 1024);
        let shared = Rc::new(Shared::default());
        let s = shared.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            let stop = s.cancelled()
                || s.is_flooded()
                || s.deadline.get().is_some_and(|d| Instant::now() > d);
            if stop {
                s.interrupted.set(true);
            }
            stop
        })));
        let s = shared.clone();
        runtime.set_host_promise_rejection_tracker(Some(Box::new(
            move |ctx, promise, reason, handled| {
                let mut list = s.rejections.borrow_mut();
                if handled {
                    list.retain(|(p, _)| p.clone().restore(&ctx).map_or(true, |p| p != promise));
                } else {
                    list.push((
                        Persistent::save(&ctx, promise),
                        Persistent::save(&ctx, reason),
                    ));
                }
            },
        )));
        let context = Context::full(&runtime).map_err(text)?;
        let (fire, dispatch, uncaught) = context.with(|ctx| -> Result<_, String> {
            let globals = ctx.globals();
            let prelude: Function = eval(&ctx, PRELUDE, "prelude")?;
            let host = host_object(&ctx, &shared).map_err(text)?;
            let hooks: Object = prelude
                .call((host,))
                .catch(&ctx)
                .map_err(|e| e.to_string())?;
            let s = shared.clone();
            let emit = Function::new(ctx.clone(), move |m: String| {
                s.queued.set(s.queued.get() + m.len());
                s.outbox.borrow_mut().push_back(m)
            })
            .map_err(text)?;
            globals.set("__uvm_emit", emit).map_err(text)?;
            eval::<()>(&ctx, BRIDGE, "bridge")?;
            let hook = |name: &str| hooks.get::<_, Function>(name).map_err(text);
            let bridge: Object = globals.get("bridge").map_err(text)?;
            let raw_dispatch: Function = globals.get("__uvm_dispatch").map_err(text)?;
            let ends: Object = hook("finish")?.call((bridge, raw_dispatch)).map_err(text)?;
            globals.remove("__uvm_dispatch").map_err(text)?;
            let timeout: Function = globals.get("setTimeout").map_err(text)?;
            globals.set("__uvm_setTimeout", timeout).map_err(text)?;
            let mut source = SANDBOX.to_owned();
            for (from, to) in PATCHES {
                if source.matches(from).count() != 1 {
                    return Err(format!("the sandbox bundle has changed: {from}"));
                }
                source = source.replacen(from, to, 1);
            }
            let source = format!("(function(__host){{{source}\n}})");
            let start: Function = eval(&ctx, &source, "sandbox")?;
            start
                .call::<_, ()>((hooks.get::<_, Object>("bodies").map_err(text)?,))
                .catch(&ctx)
                .map_err(|e| format!("sandbox: {e}"))?;
            // The bundle keeps its own references; scripts must not see these.
            globals.remove("__uvm_emit").map_err(text)?;
            globals.remove("__uvm_setTimeout").map_err(text)?;
            Ok((
                Persistent::save(&ctx, hook("fire")?),
                Persistent::save(&ctx, ends.get::<_, Function>("dispatch").map_err(text)?),
                Persistent::save(&ctx, ends.get::<_, Function>("uncaught").map_err(text)?),
            ))
        })?;
        let vm = Self {
            fire,
            dispatch,
            uncaught,
            shared,
            context,
            runtime,
            memory_limit: options.memory_limit,
        };
        vm.send("initialize", vec![json!({})])?;
        let limit = Instant::now() + Duration::from_secs(10);
        while Instant::now() < limit {
            vm.turn()?;
            let started = vm
                .shared
                .outbox
                .borrow_mut()
                .drain(..)
                .any(|m| m.contains("\"initialize\""));
            if started {
                return Ok(vm);
            }
        }
        Err("the script sandbox did not start".into())
    }

    fn send(&self, name: &str, mut args: Vec<Value>) -> Result<(), String> {
        args.insert(0, Value::String(name.into()));
        self.call(&self.dispatch, (flatted::stringify(&Value::Array(args)),))
    }

    /// Calls into JavaScript. Errors that escape are handed to the sandbox, like a browser's
    /// `error` event.
    fn call<A>(&self, f: &JsFn, args: A) -> Result<(), String>
    where
        A: for<'js> rquickjs::function::IntoArgs<'js>,
    {
        self.context.with(|ctx| {
            let f = f.clone().restore(&ctx).map_err(|e| e.to_string())?;
            if f.call::<_, ()>(args).is_err() {
                let error = ctx.catch();
                if self.shared.interrupted.get() {
                    return Err(String::new());
                }
                let report = self
                    .uncaught
                    .clone()
                    .restore(&ctx)
                    .map_err(|e| e.to_string())?;
                let _ = report.call::<_, ()>((error,));
            }
            Ok(())
        })
    }

    /// Runs pending promise jobs and due timers.
    fn turn(&self) -> Result<(), String> {
        self.jobs()?;
        loop {
            let due = {
                let mut timers = self.shared.timers.borrow_mut();
                match timers.peek() {
                    Some(Reverse((at, _))) if *at <= Instant::now() => timers.pop().map(|t| t.0 .1),
                    _ => None,
                }
            };
            let Some(id) = due else { return Ok(()) };
            self.call(&self.fire, (id,))?;
            self.jobs()?;
            if !self.shared.outbox.borrow().is_empty() {
                return Ok(());
            }
        }
    }

    fn jobs(&self) -> Result<(), String> {
        loop {
            // An error leaves the other jobs queued, so drain again.
            let done = self.context.with(|ctx| ctx.drain_jobs().is_ok());
            if self.shared.interrupted.get() {
                return Err(String::new());
            }
            if done {
                break;
            }
        }
        let lost: Vec<_> = self.shared.rejections.borrow_mut().drain(..).collect();
        for (_, reason) in lost {
            self.context.with(|ctx| {
                let restored = (self.uncaught.clone().restore(&ctx), reason.restore(&ctx));
                if let (Ok(report), Ok(reason)) = restored {
                    let _ = report.call::<_, ()>((reason,));
                }
            });
        }
        Ok(())
    }

    /// Runs one script to the end. `Err` means this VM must be thrown away.
    fn run(
        &mut self,
        execution: &Execution,
        events: UnboundedSender<Event>,
        inbox: &Receiver<Command>,
        waiting: &mut VecDeque<(Box<Execution>, UnboundedSender<Event>)>,
    ) -> Result<(), String> {
        let shared = self.shared.clone();
        *shared.events.borrow_mut() = Some(events.clone());
        shared.deadline.set(
            execution
                .timeout
                .map(|t| Instant::now() + t + TIMEOUT_GRACE),
        );
        shared.interrupted.set(false);
        shared.queued.set(0);
        // Text and parsed JSON of a body take several times its size.
        let bodies: usize = execution.bodies.iter().map(|b| b.len()).sum();
        let limit = self.memory_limit.saturating_add(bodies.saturating_mul(10));
        self.runtime.set_memory_limit(limit);
        *shared.bodies.borrow_mut() = execution.bodies.clone();
        let result = self.drive(execution, &events, inbox, waiting);
        *shared.events.borrow_mut() = None;
        shared.deadline.set(None);
        shared.unanswered.set(0);
        shared.outbox.borrow_mut().clear();
        shared.bodies.borrow_mut().clear();
        result.map_err(|e| match e.is_empty() {
            true if shared.is_flooded() => {
                "the script was stopped because it wrote too much to the console at once".into()
            }
            true => "sandbox: synchronous script execution timeout".into(),
            false => e,
        })
    }

    fn drive(
        &self,
        execution: &Execution,
        events: &UnboundedSender<Event>,
        inbox: &Receiver<Command>,
        waiting: &mut VecDeque<(Box<Execution>, UnboundedSender<Event>)>,
    ) -> Result<(), String> {
        let id = &execution.id;
        let mut cursor = execution.cursor.clone();
        cursor["execution"] = id.as_str().into();
        let mut options = json!({"cursor": cursor, "legacy": execution.legacy});
        if let Some(t) = execution.timeout {
            options["timeout"] = (t.as_millis() as u64).into();
        }
        if let Some(packages) = &execution.packages {
            options["resolvedPackages"] = packages.clone();
        }
        let args = vec![
            id.as_str().into(),
            execution.event.clone(),
            execution.context.clone(),
            options,
        ];
        self.send("execute", args)?;
        loop {
            self.turn()?;
            loop {
                let Some(message) = self.shared.outbox.borrow_mut().pop_front() else {
                    self.shared.queued.set(0);
                    break;
                };
                if self.forward(id, &message, events)? {
                    return Ok(());
                }
            }
            if self.shared.cancelled() {
                return Err("the script was cancelled".into());
            }
            let next = self.shared.timers.borrow().peek().map(|t| t.0 .0);
            // With nothing left to wake it, the script can never finish. This happens after an
            // out-of-memory error, or when a script awaits a promise nobody resolves.
            if next.is_none() && self.shared.unanswered.get() == 0 {
                return Err(
                    "the script stopped without finishing; it may have run out of memory".into(),
                );
            }
            let pause = next.map_or(CANCEL_CHECK, |t| {
                t.saturating_duration_since(Instant::now())
                    .min(CANCEL_CHECK)
            });
            match inbox.recv_timeout(pause) {
                Ok(Command::Respond(event, mut args, body)) => {
                    if let (Some(body), Some(response)) = (body, args.get_mut(2)) {
                        let mut bodies = self.shared.bodies.borrow_mut();
                        response["stream"] = crate::body_stream(bodies.len());
                        bodies.push(body);
                    }
                    self.shared
                        .unanswered
                        .set(self.shared.unanswered.get().saturating_sub(1));
                    self.send(&format!("{event}{id}"), args)?
                }
                Ok(Command::Execute(e, events)) => waiting.push_back((e, events)),
                Ok(Command::WarmUp) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) if events.is_closed() => return Ok(()),
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(pause),
            }
        }
    }

    /// Turns a sandbox message into an event. Returns true after the final one.
    fn forward(
        &self,
        id: &str,
        message: &str,
        events: &UnboundedSender<Event>,
    ) -> Result<bool, String> {
        let Ok(Value::Array(mut m)) = flatted::parse(message) else {
            return Ok(false);
        };
        let name = m
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut arg = |i: usize| m.get_mut(i).map(Value::take).unwrap_or_default();
        let text = |v: Value| v.as_str().unwrap_or_default().to_owned();
        if name == "execution.console" {
            let args = flatted::parse(arg(3).as_str().unwrap_or("[]")).unwrap_or_default();
            let args = args.as_array().cloned().unwrap_or_default();
            let _ = events.send(Event::Console {
                level: text(arg(2)),
                args,
            });
            return Ok(false);
        }
        // Every other event is also sent with the execution ID, so the general ones are skipped.
        let Some(kind) = name.strip_suffix(id) else {
            return Ok(false);
        };
        let event = match kind {
            "execution.assertion." => {
                for a in arg(2).as_array().into_iter().flatten() {
                    let _ = events.send(Event::Assertion(Assertion {
                        name: a["name"].as_str().unwrap_or_default().into(),
                        passed: a["passed"] == true,
                        skipped: a["skipped"] == true,
                        error: Some(a["error"].clone()).filter(|e| !e.is_null()),
                    }));
                }
                return Ok(false);
            }
            "execution.error." => Event::Error(arg(2)),
            "execution.request." => Event::Request {
                event_id: arg(3),
                request: arg(4),
            },
            "execution.cookies." => Event::Cookies {
                event_id: arg(1),
                method: text(arg(3)),
                args: arg(4).as_array().cloned().unwrap_or_default(),
            },
            "execution.vault." => Event::Vault {
                event_id: arg(1),
                command: text(arg(2)),
                args: vec![arg(3), arg(4)],
            },
            "execution.skipRequest." => Event::SkipRequest,
            "execution.result." => {
                let error = Some(arg(1)).filter(|e| !e.is_null());
                let _ = events.send(Event::Done {
                    error,
                    execution: arg(2),
                });
                return Ok(true);
            }
            // Without an answer the script would wait forever.
            "execution.datasets." | "execution.datasets.stream." => {
                let error =
                    json!({"name": "Error", "message": "this feature is not available yet"});
                self.send(&name, vec![arg(1), error])?;
                return Ok(false);
            }
            "execution.run_collection_request." => {
                let error = json!({"name": "Error", "message": "pm.execution.runRequest is not available yet"});
                self.send(
                    &format!("execution.run_collection_request_response.{id}"),
                    vec![arg(3), error],
                )?;
                return Ok(false);
            }
            _ => return Ok(false),
        };
        if matches!(
            event,
            Event::Request { .. } | Event::Cookies { .. } | Event::Vault { .. }
        ) {
            self.shared.unanswered.set(self.shared.unanswered.get() + 1);
        }
        let _ = events.send(event);
        Ok(false)
    }
}
