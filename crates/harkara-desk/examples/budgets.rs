//! Measures the budgets of `plan.md` section 3 that need no window, and fails when one is missed.
//!
//! cargo run --release -p harkara-desk --example budgets

use futures_util::StreamExt;
use harkara_desk::backend::{Backend, Command, Event};
use harkara_store::MemoryKey;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

struct App {
    backend: Backend,
    events: futures_channel::mpsc::UnboundedReceiver<Event>,
}

impl App {
    async fn wait(&mut self, wanted: impl Fn(&Event) -> bool) {
        while !wanted(&self.events.next().await.expect("the backend runs")) {}
    }

    async fn send(&mut self, id: &str, item: &Value) {
        let (item_id, item, environment) = (Some(id.into()), item.clone(), None);
        self.backend.send(Command::Send {
            tab: 1,
            item_id,
            item,
            environment,
        });
        self.wait(|e| matches!(e, Event::Sent { .. })).await;
    }
}

fn median(mut all: Vec<Duration>) -> Duration {
    all.sort();
    all[all.len() / 2]
}

#[tokio::main]
async fn main() {
    let (host, _log) = echo_server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (backend, events) = Backend::start(dir.path().join("h.db"), Box::new(MemoryKey::default()));
    let mut app = App { backend, events };
    app.wait(|e| matches!(e, Event::Ready(_))).await;
    let mut failed = false;
    let mut report = |name: &str, took: Duration, limit: u64| {
        let ok = took <= Duration::from_millis(limit);
        failed |= !ok;
        let mark = if ok { "ok  " } else { "SLOW" };
        println!(
            "{mark} {name}: {:.2} ms, limit {limit} ms",
            took.as_secs_f64() * 1000.0
        );
    };

    let item = |i: usize| {
        json!({"name": format!("Request {i}"), "request": {"method": "POST", "url": format!("https://example.com/items/{i}?a=1"),
            "header": [{"key": "Accept", "value": "application/json"}], "body": {"mode": "raw", "raw": "{\"some\": \"body\"}"}}})
    };
    let folder = |f: usize| json!({"name": format!("Folder {f}"), "item": (0..50).map(|i| item(f * 50 + i)).collect::<Vec<_>>()});
    let items: Vec<_> = (0..100).map(folder).collect();
    let text = json!({"info": {"name": "Large", "schema": "v2.1.0"}, "item": items}).to_string();
    let start = Instant::now();
    app.backend.send(Command::Import(text));
    let id = loop {
        if let Some(Event::Collections(c)) = app.events.next().await {
            break c[0].rows[1].id.clone();
        }
    };
    report("import 5,000 requests", start.elapsed(), 2000);

    // Both include the network on this computer, the history entry and preparing the display.
    let plain = json!({"name": "R", "request": format!("http://{host}/get")});
    let mut scripted = plain.clone();
    scripted["event"] = json!([{"listen": "test", "script": {"exec": ["pm.test('ok', () => pm.response.to.have.status(200))"]}}]);
    let mut medians = vec![];
    for item in [&plain, &scripted] {
        app.send(&id, item).await;
        let mut all = vec![];
        for _ in 0..200 {
            let start = Instant::now();
            app.send(&id, item).await;
            all.push(start.elapsed());
        }
        medians.push(median(all));
    }
    report("send a request, everything included", medians[0], 2);
    report("add a pm.test", medians[1].saturating_sub(medians[0]), 10);
    std::process::exit(failed.into());
}
