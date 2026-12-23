//! Report files. Request headers and bodies are left out, because they often hold credentials.

use harkara_engine::{Assertion, Execution, RunSummary};
use serde_json::{json, Value};
use std::fmt::Write;
use std::time::Duration;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub struct Report<'a> {
    pub collection: &'a str,
    pub summary: &'a RunSummary,
    pub started: OffsetDateTime,
    pub elapsed: Duration,
}

pub struct Failure {
    pub kind: &'static str,
    pub name: String,
    pub message: String,
    pub source: String,
    pub iteration: usize,
}

pub fn failed(a: &Assertion) -> bool {
    !a.passed && !a.skipped
}

pub fn error_message(a: &Assertion) -> &str {
    a.error
        .as_ref()
        .and_then(|e| e["message"].as_str())
        .unwrap_or("failed")
}

/// Folder and request names, without the collection.
pub fn full_name(e: &Execution) -> String {
    e.path.get(1..).unwrap_or_default().join(" / ")
}

fn response_time(e: &Execution) -> Duration {
    e.exchanges
        .last()
        .map(|x| x.timing.total)
        .unwrap_or_default()
}

impl Report<'_> {
    pub fn failures(&self) -> Vec<Failure> {
        let mut out = vec![];
        for e in &self.summary.executions {
            let mut add = |kind, name: &str, message: &str| {
                out.push(Failure {
                    kind,
                    name: name.into(),
                    message: message.into(),
                    source: full_name(e),
                    iteration: e.iteration,
                })
            };
            if let Some(m) = &e.request_error {
                add("RequestError", "request", m);
            }
            for s in &e.script_errors {
                add("ScriptError", &s.name, &s.message);
            }
            for a in e.assertions.iter().filter(|a| failed(a)) {
                add("AssertionError", &a.name, error_message(a));
            }
        }
        if let Some(m) = &self.summary.error {
            out.push(Failure {
                kind: "RunError",
                name: "run".into(),
                message: m.clone(),
                source: self.collection.into(),
                iteration: 0,
            });
        }
        out
    }

    /// Totals and failures for iterations, requests, scripts errors and assertions.
    pub fn stats(&self) -> Value {
        let all = &self.summary.executions;
        let count = |f: &dyn Fn(&Execution) -> usize| all.iter().map(f).sum::<usize>();
        json!({
            "iterations": {"total": self.summary.iterations, "pending": 0, "failed": 0},
            "requests": {
                "total": count(&|e| usize::from(!e.skipped)), "pending": 0,
                "failed": count(&|e| usize::from(e.request_error.is_some())),
            },
            "scripts": {"failed": count(&|e| e.script_errors.len())},
            "assertions": {
                "total": count(&|e| e.assertions.len()),
                "pending": count(&|e| e.assertions.iter().filter(|a| a.skipped).count()),
                "failed": count(&|e| e.assertions.iter().filter(|a| failed(a)).count()),
            },
        })
    }

    fn started(&self) -> String {
        self.started.format(&Rfc3339).unwrap_or_default()
    }

    pub fn json(&self) -> String {
        let execution = |e: &Execution| {
            let last = e.exchanges.last();
            json!({
                "item": {"name": e.name, "path": e.path},
                "cursor": {"iteration": e.iteration},
                "skipped": e.skipped,
                "request": last.map(|x| json!({"method": x.method, "url": x.url})),
                "response": last.map(|x| json!({
                    "code": x.status, "status": x.reason, "responseSize": e.response_size,
                    "responseTime": x.timing.total.as_millis() as u64,
                })),
                "requestError": e.request_error,
                "scriptErrors": e.script_errors.iter()
                    .map(|s| json!({"script": s.script, "name": s.name, "message": s.message})).collect::<Vec<_>>(),
                "assertions": e.assertions.iter()
                    .map(|a| json!({"assertion": a.name, "skipped": a.skipped, "error": a.error})).collect::<Vec<_>>(),
            })
        };
        let failure = |f: Failure| {
            json!({"error": {"name": f.kind, "test": f.name, "message": f.message},
                "source": {"name": f.source}, "cursor": {"iteration": f.iteration}})
        };
        let report = json!({
            "collection": {"info": {"name": self.collection}},
            "run": {
                "stats": self.stats(),
                "timings": {"started": self.started(), "duration": self.elapsed.as_millis() as u64},
                "executions": self.summary.executions.iter().map(execution).collect::<Vec<_>>(),
                "failures": self.failures().into_iter().map(failure).collect::<Vec<_>>(),
                "error": self.summary.error,
            },
        });
        serde_json::to_string_pretty(&report).expect("JSON values always serialize")
    }

    /// One suite per request and iteration.
    pub fn junit(&self) -> String {
        let all = &self.summary.executions;
        let tests: usize = all.iter().map(|e| e.assertions.len()).sum();
        let time: f64 = all.iter().map(|e| response_time(e).as_secs_f64()).sum();
        let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        let _ = writeln!(
            x,
            "<testsuites name=\"{}\" tests=\"{tests}\" time=\"{time:.3}\">",
            escape(self.collection)
        );
        for e in all {
            let name = escape(&full_name(e));
            let failures = e.assertions.iter().filter(|a| failed(a)).count();
            let errors = e.failures() - failures;
            let seconds = response_time(e).as_secs_f64();
            let _ = writeln!(
                x,
                "  <testsuite name=\"{name}\" id=\"{}\" timestamp=\"{}\" tests=\"{}\" failures=\"{failures}\" errors=\"{errors}\" time=\"{seconds:.3}\">",
                e.iteration, self.started(), e.assertions.len(),
            );
            for a in &e.assertions {
                let _ = write!(
                    x,
                    "    <testcase name=\"{}\" classname=\"{name}\" time=\"{seconds:.3}\"",
                    escape(&a.name)
                );
                if a.skipped {
                    x.push_str("><skipped/></testcase>\n");
                } else if a.passed {
                    x.push_str("/>\n");
                } else {
                    let m = escape(error_message(a));
                    let _ = writeln!(x, "><failure type=\"AssertionFailure\" message=\"{m}\">{m}</failure></testcase>");
                }
            }
            if errors > 0 {
                let request = e.request_error.iter().map(|m| format!("RequestError: {m}"));
                let scripts = e
                    .script_errors
                    .iter()
                    .map(|s| format!("{}: {}", s.name, s.message));
                let lines: Vec<_> = request.chain(scripts).collect();
                let _ = writeln!(
                    x,
                    "    <system-err>{}</system-err>",
                    escape(&lines.join("\n"))
                );
            }
            x.push_str("  </testsuite>\n");
        }
        if let Some(m) = &self.summary.error {
            let _ = writeln!(
                x,
                "  <testsuite name=\"run\" tests=\"1\" failures=\"0\" errors=\"1\"><testcase name=\"run\"><error message=\"{}\"/></testcase></testsuite>",
                escape(m)
            );
        }
        x.push_str("</testsuites>\n");
        x
    }

    /// A single page without scripts or outside resources.
    pub fn html(&self) -> String {
        let stats = self.stats();
        let title = escape(self.collection);
        let mut h = format!(
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>{title}</title>\n<style>{CSS}</style></head><body>\n<h1>{title}</h1>\n<p>{} &middot; {} ms</p>\n<table><tr><th></th><th>Total</th><th>Failed</th></tr>",
            self.started(),
            self.elapsed.as_millis()
        );
        for (label, key) in [
            ("Iterations", "iterations"),
            ("Requests", "requests"),
            ("Tests", "assertions"),
        ] {
            let _ = write!(
                h,
                "<tr><td>{label}</td><td>{}</td><td>{}</td></tr>",
                stats[key]["total"], stats[key]["failed"]
            );
        }
        h.push_str("</table>\n");
        if let Some(m) = &self.summary.error {
            let _ = writeln!(h, "<p class=\"bad\">{}</p>", escape(m));
        }
        for e in &self.summary.executions {
            let bad = e.failures() > 0;
            let status = match e.exchanges.last() {
                Some(x) => format!(
                    "{} {} &middot; {} ms",
                    x.status,
                    escape(&x.reason),
                    x.timing.total.as_millis()
                ),
                None if e.skipped => "skipped".into(),
                None => "no response".into(),
            };
            let _ = write!(
                h,
                "<details{}><summary class=\"{}\">{} <small>iteration {} &middot; {status}</small></summary><ul>",
                if bad { " open" } else { "" },
                if bad { "bad" } else { "ok" },
                escape(&full_name(e)),
                e.iteration + 1,
            );
            let errors = e.request_error.iter().cloned();
            for m in errors.chain(
                e.script_errors
                    .iter()
                    .map(|s| format!("{}: {}", s.name, s.message)),
            ) {
                let _ = write!(h, "<li class=\"bad\">{}</li>", escape(&m));
            }
            for a in &e.assertions {
                let (class, note) = match (a.skipped, a.passed) {
                    (true, _) => ("skip", " (skipped)".to_owned()),
                    (_, true) => ("ok", String::new()),
                    _ => ("bad", format!(": {}", error_message(a))),
                };
                let _ = write!(
                    h,
                    "<li class=\"{class}\">{}{}</li>",
                    escape(&a.name),
                    escape(&note)
                );
            }
            h.push_str("</ul></details>\n");
        }
        h.push_str("</body></html>\n");
        h
    }
}

const CSS: &str = "body{font:15px system-ui;max-width:60rem;margin:2rem auto;padding:0 1rem}\
td,th{padding:.3rem 1rem;text-align:left;border-bottom:1px solid #ccc}details{margin:.5rem 0}\
.ok{color:#176b34}.bad{color:#b3261e}.skip,small{color:#666}";

/// Escapes text for XML and HTML, and drops characters XML 1.0 forbids.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' | '\t' | '\r' => out.push(c),
            c if c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}') => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}
