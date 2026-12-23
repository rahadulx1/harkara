//! Turns ES modules into CommonJS, with Sucrase (`js/vendor/sucrase.js`).

use crate::vm::eval;
use rquickjs::{CatchResultExt, Context, Function, Runtime};
use std::{
    cell::Cell,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

const SUCRASE: &str = include_str!("../../../js/vendor/sucrase.js");
/// For one file.
const LIMIT: Duration = Duration::from_secs(30);

type Job = (String, oneshot::Sender<Result<String, String>>);

/// Owns a thread, which starts with the first file and ends when this is dropped.
#[derive(Default)]
pub struct Converter {
    jobs: Option<mpsc::Sender<Job>>,
}

impl Converter {
    pub async fn convert(&mut self, code: String) -> Result<String, String> {
        let jobs = self.jobs.get_or_insert_with(|| {
            let (jobs, inbox) = mpsc::channel();
            std::thread::Builder::new()
                .name("convert".into())
                .stack_size(16 * 1024 * 1024)
                .spawn(move || serve(inbox))
                .expect("start the converter thread");
            jobs
        });
        let (answer, result) = oneshot::channel();
        let _ = jobs.send((code, answer));
        let stopped = |_| "the converter stopped".to_owned();
        result.await.map_err(stopped)?
    }
}

fn serve(inbox: mpsc::Receiver<Job>) {
    let Ok(runtime) = Runtime::new() else {
        return;
    };
    runtime.set_memory_limit(512 * 1024 * 1024);
    runtime.set_max_stack_size(8 * 1024 * 1024);
    let start = Rc::new(Cell::new(Instant::now()));
    let started = start.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || started.get().elapsed() > LIMIT)));
    let Ok(context) = Context::full(&runtime) else {
        return;
    };
    context.with(|ctx| {
        let Ok(transform) = eval::<Function>(&ctx, SUCRASE, "sucrase") else {
            return;
        };
        for (code, answer) in inbox {
            start.set(Instant::now());
            let result = transform.call::<_, String>((code,)).catch(&ctx);
            let _ = answer.send(result.map_err(|e| e.to_string()));
        }
    });
}
