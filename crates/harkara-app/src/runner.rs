//! The collection runner tab.

use gpui_kit::{
    base::TestSupportExt,
    component::{
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Input, InputState},
        ActiveTheme, Sizable,
    },
    div,
    prelude::*,
    px, uniform_list, Context, Entity, EventEmitter, PathPromptOptions, SharedString, Window,
};
use harkara_desk::backend::{Execution, RunSettings};
use std::sync::Arc;

pub enum RunnerEvent {
    Start(RunSettings),
    Stop,
}

pub struct RunnerTab {
    pub collection: String,
    /// The folder or request to run. `None` runs everything.
    pub item: Option<String>,
    pub name: String,
    iterations: Entity<InputState>,
    delay: Entity<InputState>,
    stop_on_failure: bool,
    /// Name and text of the data file.
    data: Option<(String, String)>,
    steps: Vec<Arc<Execution>>,
    only_failures: bool,
    passed: usize,
    failed: usize,
    running: bool,
    /// Shown above the results when a run ends.
    summary: Option<(bool, String)>,
}

impl EventEmitter<RunnerEvent> for RunnerTab {}

impl RunnerTab {
    pub fn new(
        collection: String,
        item: Option<String>,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            collection,
            item,
            name,
            iterations: cx.new(|cx| InputState::new(window, cx).placeholder("1")),
            delay: cx.new(|cx| InputState::new(window, cx).placeholder("0")),
            stop_on_failure: false,
            data: None,
            steps: vec![],
            only_failures: false,
            passed: 0,
            failed: 0,
            running: false,
            summary: None,
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let number = |input: &Entity<InputState>| input.read(cx).value().trim().parse::<u64>().ok();
        let settings = RunSettings {
            iterations: number(&self.iterations).map(|n| n as usize),
            delay_ms: number(&self.delay).unwrap_or(0),
            stop_on_failure: self.stop_on_failure,
            data: self
                .data
                .as_ref()
                .map(|(_, text)| text.clone())
                .unwrap_or_default(),
        };
        self.steps.clear();
        (self.passed, self.failed) = (0, 0);
        self.running = true;
        self.summary = None;
        cx.emit(RunnerEvent::Start(settings));
        cx.notify();
    }

    pub fn step(&mut self, step: Arc<Execution>, cx: &mut Context<Self>) {
        self.passed += step.assertions.iter().filter(|a| a.passed).count();
        self.failed += step.failures();
        self.steps.push(step);
        cx.notify();
    }

    pub fn done(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.running = false;
        let counts = format!(
            "{} requests, {} passed, {} failed",
            self.steps.len(),
            self.passed,
            self.failed
        );
        let good = error.is_none() && self.failed == 0;
        let text = match error {
            Some(e) => format!("Ended early ({e}): {counts}"),
            None => format!("Finished: {counts}"),
        };
        self.summary = Some((good, text));
        cx.notify();
    }

    fn choose_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.pop() else {
                return;
            };
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let text = cx
                .background_spawn(async move { std::fs::read_to_string(path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match text {
                    Ok(text) => this.data = Some((name, text)),
                    Err(e) => this.summary = Some((false, format!("Could not read {name}: {e}"))),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for RunnerTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (good, bad, muted, border) = (
            theme.success,
            theme.danger,
            theme.muted_foreground,
            theme.border,
        );
        let heading = SharedString::from(format!("Run {}", self.name));
        let field = |label: &'static str, id: &'static str, input: &Entity<InputState>| {
            div().flex().items_center().gap_2().child(label).child(
                div()
                    .w(px(90.))
                    .child(Input::new(input).id(id).small().aria_label(label)),
            )
        };
        let run = match self.running {
            true => Button::new("run")
                .label("Stop")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(RunnerEvent::Stop))),
            false => Button::new("run")
                .primary()
                .label("Run")
                .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
        };
        let data = match &self.data {
            Some((name, _)) => format!("Data: {name}"),
            None => "Choose a data file".into(),
        };
        let setup = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .p_3()
            .border_b_1()
            .border_color(border)
            .child(field("Iterations", "iterations", &self.iterations))
            .child(field("Delay in ms", "delay", &self.delay))
            .child(
                Button::new("data")
                    .small()
                    .label(data)
                    .on_click(cx.listener(|this, _, window, cx| this.choose_data(window, cx))),
            )
            .when(self.data.is_some(), |d| {
                d.child(
                    Button::new("no-data")
                        .small()
                        .ghost()
                        .label("Remove data")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.data = None;
                            cx.notify();
                        })),
                )
            })
            .child(
                Checkbox::new("stop-on-failure")
                    .label("Stop at the first failure")
                    .checked(self.stop_on_failure)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.stop_on_failure = *on;
                        cx.notify();
                    })),
            )
            .child(run);
        let status = match (&self.summary, self.running) {
            (Some((ok, text)), _) => Some((if *ok { good } else { bad }, text.clone())),
            (None, true) => Some((
                muted,
                format!(
                    "Running: {} requests, {} passed, {} failed",
                    self.steps.len(),
                    self.passed,
                    self.failed
                ),
            )),
            _ => None,
        };
        // Only the indexes are collected, so long runs stay cheap to draw.
        let shown: Vec<usize> = match self.only_failures {
            true => (0..self.steps.len())
                .filter(|i| self.steps[*i].failures() > 0)
                .collect(),
            false => (0..self.steps.len()).collect(),
        };
        let list = uniform_list(
            "steps",
            shown.len(),
            cx.processor(
                move |this: &mut Self, range: std::ops::Range<usize>, _, _| {
                    range
                        .filter_map(|row| {
                            shown
                                .get(row)
                                .and_then(|i| this.steps.get(*i))
                                .map(|s| (row, s))
                        })
                        .map(|(row, step)| {
                            let failed = step.failures() > 0;
                            let (word, color) = match (step.skipped, failed) {
                                (true, _) => ("skipped", muted),
                                (_, true) => ("failed", bad),
                                _ => ("passed", good),
                            };
                            let last = step.exchanges.last();
                            let status = last.map_or(String::new(), |x| x.status.to_string());
                            let ms: u128 = step
                                .exchanges
                                .iter()
                                .map(|x| x.timing.total.as_millis())
                                .sum();
                            let first_failure = step
                                .request_error
                                .clone()
                                .or_else(|| step.script_errors.first().map(|e| e.message.clone()))
                                .or_else(|| {
                                    step.assertions
                                        .iter()
                                        .find(|a| !a.passed && !a.skipped)
                                        .map(|a| a.name.clone())
                                })
                                .unwrap_or_default();
                            let tests = step.assertions.len();
                            let passed = step.assertions.iter().filter(|a| a.passed).count();
                            div()
                                .id(("step", row))
                                .test_support()
                                .aria_label(SharedString::from(format!(
                                    "Iteration {}: {}, {word}",
                                    step.iteration + 1,
                                    step.name
                                )))
                                .flex()
                                .items_center()
                                .gap_3()
                                .px_3()
                                .h(px(28.))
                                .border_b_1()
                                .border_color(border)
                                .child(
                                    div()
                                        .w(px(36.))
                                        .flex_none()
                                        .text_color(muted)
                                        .child((step.iteration + 1).to_string()),
                                )
                                .child(div().w(px(60.)).flex_none().text_color(color).child(word))
                                .child(
                                    div()
                                        .w(px(260.))
                                        .flex_none()
                                        .truncate()
                                        .child(step.name.clone()),
                                )
                                .child(div().w(px(44.)).flex_none().child(status))
                                .child(
                                    div()
                                        .w(px(70.))
                                        .flex_none()
                                        .text_color(muted)
                                        .child(format!("{ms} ms")),
                                )
                                .child(
                                    div()
                                        .w(px(80.))
                                        .flex_none()
                                        .text_color(muted)
                                        .child(format!("{passed}/{tests} tests")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(bad)
                                        .child(first_failure),
                                )
                        })
                        .collect::<Vec<_>>()
                },
            ),
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("runner-title")
                    .test_support()
                    .aria_label(heading.clone())
                    .px_3()
                    .pt_3()
                    .text_base()
                    .child(heading),
            )
            .child(setup)
            .children(status.map(|(color, text)| {
                let text = SharedString::from(text);
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .h(px(34.))
                    .child(
                        div()
                            .id("run-status")
                            .test_support()
                            .aria_label(text.clone())
                            .text_color(color)
                            .child(text),
                    )
                    .child(
                        Checkbox::new("only-failures")
                            .label("Only failures")
                            .checked(self.only_failures)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.only_failures = *on;
                                cx.notify();
                            })),
                    )
            }))
            .child(list.flex_1())
    }
}
