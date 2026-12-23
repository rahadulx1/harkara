//! The tab of a mock server, a capture or a load test.

use gpui_kit::{
    base::TestSupportExt,
    component::{
        button::{Button, ButtonVariants},
        input::{Input, InputState},
        ActiveTheme, Disableable, Selectable, Sizable,
    },
    div,
    prelude::*,
    px, uniform_list, Context, Entity, EventEmitter, SharedString, Window,
};
use harkara_desk::backend::{Tool, ToolEvent};
use harkara_engine::load::Profile;

/// Older lines are dropped. A busy server would fill the memory otherwise.
const MAX_LINES: usize = 10_000;

const PROFILES: [(&str, Profile); 4] = [
    ("Fixed", Profile::Fixed),
    ("Ramp up", Profile::RampUp),
    ("Spike", Profile::Spike),
    ("Peak", Profile::Peak),
];

pub enum ToolTabEvent {
    /// The window answers with [`ToolTab::start`], because it knows the environment.
    Start,
    Stop,
}

/// What the tab runs.
#[derive(Clone)]
pub enum ToolKind {
    Mock {
        collection: String,
    },
    Capture,
    Load {
        collection: String,
        item: Option<String>,
    },
}

pub struct ToolTab {
    kind: ToolKind,
    title: String,
    /// Label, id and input of each number.
    fields: Vec<(&'static str, &'static str, Entity<InputState>)>,
    profile: Profile,
    lines: std::collections::VecDeque<String>,
    running: bool,
    /// Whether all is well, and what happens.
    status: Option<(bool, String)>,
}

impl EventEmitter<ToolTabEvent> for ToolTab {}

impl ToolTab {
    pub fn new(kind: ToolKind, name: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (title, fields): (_, &[_]) = match kind {
            ToolKind::Mock { .. } => (
                format!("Mock {name}"),
                &[
                    ("Port", "tool-port", "4010"),
                    ("Delay in ms", "tool-delay", "0"),
                ],
            ),
            ToolKind::Capture => ("Capture".into(), &[("Port", "tool-port", "4011")]),
            ToolKind::Load { .. } => (
                format!("Load test {name}"),
                &[
                    ("Users", "tool-users", "10"),
                    ("Seconds", "tool-seconds", "30"),
                    ("Delay in ms", "tool-delay", "0"),
                ],
            ),
        };
        let mut input = |value: &str| {
            let input = cx.new(|cx| InputState::new(window, cx));
            input.update(cx, |s, cx| s.set_value(value.to_owned(), window, cx));
            input
        };
        Self {
            kind,
            title,
            fields: fields
                .iter()
                .map(|(l, id, v)| (*l, *id, input(v)))
                .collect(),
            profile: Profile::Fixed,
            lines: Default::default(),
            running: false,
            status: None,
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// Reads the inputs. Without a result, the tab says what is wrong.
    pub fn start(&mut self, environment: Option<String>, cx: &mut Context<Self>) -> Option<Tool> {
        let mut numbers = vec![];
        for (label, _, input) in &self.fields {
            let text = input.read(cx).value();
            let max = if *label == "Port" { 65_535 } else { u64::MAX };
            match text.trim().parse::<u64>().ok().filter(|n| *n <= max) {
                Some(n) => numbers.push(n),
                None => {
                    self.status = Some((false, format!("{label} is not a valid number")));
                    cx.notify();
                    return None;
                }
            }
        }
        let tool = match self.kind.clone() {
            ToolKind::Mock { collection } => Tool::Mock {
                collection,
                environment,
                port: numbers[0] as u16,
                delay_ms: numbers[1],
            },
            ToolKind::Capture => Tool::Capture {
                port: numbers[0] as u16,
            },
            ToolKind::Load { collection, item } => Tool::Load {
                collection,
                item,
                environment,
                users: numbers[0] as usize,
                seconds: numbers[1],
                profile: self.profile,
                delay_ms: numbers[2],
            },
        };
        self.lines.clear();
        self.running = true;
        self.status = Some((true, "Starting…".into()));
        cx.notify();
        Some(tool)
    }

    pub fn event(&mut self, event: ToolEvent, cx: &mut Context<Self>) {
        match event {
            ToolEvent::Started(text) => self.status = Some((true, text)),
            ToolEvent::Line(line) => {
                if self.lines.len() == MAX_LINES {
                    self.lines.pop_front();
                }
                self.lines.push_back(line);
            }
            ToolEvent::Done(result) => {
                self.running = false;
                self.status = Some(match result {
                    Ok(text) => (true, text),
                    Err(text) => (false, text),
                });
            }
        }
        cx.notify();
    }
}

impl Render for ToolTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (good, bad, muted, border) = (
            theme.success,
            theme.danger,
            theme.muted_foreground,
            theme.border,
        );
        let mono = theme.mono_font_family.clone();
        let (running, heading) = (self.running, SharedString::from(self.title.clone()));
        let fields = self.fields.iter().map(|(label, id, input)| {
            let input = Input::new(input)
                .id(*id)
                .small()
                .disabled(running)
                .aria_label(*label);
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(*label)
                .child(div().w(px(90.)).child(input))
        });
        let is_load = matches!(self.kind, ToolKind::Load { .. });
        let profiles = PROFILES.iter().enumerate().filter(|_| is_load);
        let profiles = profiles.map(|(i, (label, profile))| {
            Button::new(("profile", i))
                .small()
                .ghost()
                .label(*label)
                .disabled(running)
                .selected(self.profile == *profile)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.profile = *profile;
                    cx.notify();
                }))
        });
        let run = match running {
            true => Button::new("tool-run")
                .label("Stop")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(ToolTabEvent::Stop))),
            false => Button::new("tool-run")
                .primary()
                .label("Start")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(ToolTabEvent::Start))),
        };
        let setup = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .p_3()
            .border_b_1()
            .border_color(border)
            .children(fields)
            .children(is_load.then(|| div().flex().gap_1().children(profiles)))
            .child(run);
        let hint = match self.kind {
            ToolKind::Mock { .. } => "Answers requests on this computer with the saved examples.",
            ToolKind::Capture => {
                "Records the requests of other programs. Stopping turns them into a collection."
            }
            ToolKind::Load { .. } => {
                "Runs the requests with many users at once. Only test servers that you may put under load."
            }
        };
        let (color, text) = match &self.status {
            Some((ok, text)) => (if *ok { good } else { bad }, text.clone()),
            None => (muted, hint.into()),
        };
        let text = SharedString::from(text);
        let list = uniform_list(
            "tool-lines",
            self.lines.len(),
            cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, _| {
                range
                    .filter_map(|i| this.lines.get(i).map(|line| (i, line)))
                    .map(|(i, line)| {
                        div()
                            .id(("tool-line", i))
                            .test_support()
                            .aria_label(SharedString::from(line.clone()))
                            .px_3()
                            .h(px(22.))
                            .whitespace_nowrap()
                            .child(line.clone())
                    })
                    .collect::<Vec<_>>()
            }),
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("tool-title")
                    .test_support()
                    .aria_label(heading.clone())
                    .px_3()
                    .pt_3()
                    .text_base()
                    .child(heading),
            )
            .child(setup)
            .child(
                div()
                    .id("tool-status")
                    .test_support()
                    .aria_label(text.clone())
                    .px_3()
                    .py_2()
                    .text_color(color)
                    .child(text),
            )
            .child(list.flex_1().font_family(mono).text_sm())
    }
}
