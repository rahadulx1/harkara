//! The tab for WebSocket, Socket.IO, MQTT and gRPC.

use gpui_kit::{
    base::TestSupportExt,
    component::{
        button::{Button, ButtonVariants},
        input::{Editor, EditorState, Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        resizable::{resizable_panel, v_resizable},
        ActiveTheme, Disableable, Sizable,
    },
    div,
    prelude::*,
    px, uniform_list, Context, Entity, EventEmitter, PathPromptOptions, ScrollStrategy,
    SharedString, Subscription, UniformListScrollHandle, Window,
};
use harkara_desk::{
    connection::{message, ChannelCommand, ChannelData, ChannelEvent, Kind, MethodInfo, Setup},
    document::pretty_json,
};
use std::collections::VecDeque;

/// Older messages are dropped above either limit.
const MOST_LINES: usize = 10_000;
const MOST_BYTES: usize = 64 << 20;
/// Longer messages are shown without formatting.
const FORMAT_LIMIT: usize = 1 << 20;

pub enum ConnectionEvent {
    Changed,
    Connect,
    Cancel,
    Tell(ChannelCommand),
    LoadMethods,
}

#[derive(PartialEq, Clone, Copy)]
enum State {
    Closed,
    Opening,
    Open,
}

#[derive(PartialEq, Clone, Copy)]
enum Direction {
    Sent,
    Received,
    /// Not a message, but something that happened.
    Note,
}

struct Line {
    number: u64,
    direction: Direction,
    name: String,
    data: ChannelData,
    /// The start of the message in one line.
    preview: SharedString,
}

pub struct ConnectionTab {
    setup: Setup,
    url: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    client_id: Entity<InputState>,
    name: Entity<InputState>,
    headers: Entity<EditorState>,
    auth: Entity<EditorState>,
    topics: Entity<EditorState>,
    message: Entity<EditorState>,
    details: Entity<EditorState>,
    state: State,
    /// Shown next to the address, with whether it is an error.
    note: Option<(bool, SharedString)>,
    methods: Vec<MethodInfo>,
    loading: bool,
    lines: VecDeque<Line>,
    bytes: usize,
    next_line: u64,
    selected: Option<u64>,
    scroll: UniformListScrollHandle,
    _changes: Vec<Subscription>,
}

impl EventEmitter<ConnectionEvent> for ConnectionTab {}

fn preview(data: &ChannelData) -> SharedString {
    match data {
        ChannelData::Text(t) => {
            let words: String = t.chars().take(300).collect();
            words
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .into()
        }
        ChannelData::Binary(b) => format!("{} bytes that are not text", b.len()).into(),
    }
}

impl ConnectionTab {
    pub fn new(setup: Setup, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut changes = vec![];
        let mut input = |hint: &'static str,
                         text: &str,
                         secret: bool,
                         set: fn(&mut Setup, String),
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            let text = text.to_owned();
            let input = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder(hint).masked(secret);
                s.set_value(text, window, cx);
                s
            });
            changes.push(cx.subscribe(
                &input,
                move |this: &mut Self, input, event, cx| match event {
                    InputEvent::Change => {
                        set(&mut this.setup, input.read(cx).value().to_string());
                        cx.emit(ConnectionEvent::Changed);
                    }
                    InputEvent::PressEnter { .. } if input == this.url => this.toggle(cx),
                    _ => {}
                },
            ));
            input
        };
        let url = input(
            "ws://localhost:8080/path",
            &setup.url,
            false,
            |s, t| s.url = t,
            window,
            cx,
        );
        let user = input("User", &setup.user, false, |s, t| s.user = t, window, cx);
        let password = input(
            "Password",
            &setup.password,
            true,
            |s, t| s.password = t,
            window,
            cx,
        );
        let client_id = input(
            "Chosen by the server",
            &setup.client_id,
            false,
            |s, t| s.client_id = t,
            window,
            cx,
        );
        let name = input(
            "Topic or event",
            &setup.name,
            false,
            |s, t| s.name = t,
            window,
            cx,
        );
        let mut editor = |language: &'static str,
                          text: &str,
                          set: fn(&mut Setup, String),
                          window: &mut Window,
                          cx: &mut Context<Self>| {
            let text = text.to_owned();
            let editor = cx.new(|cx| {
                let mut s = EditorState::new(window, cx).language(language.to_owned());
                s.set_value(text, window, cx);
                s
            });
            changes.push(
                cx.subscribe(&editor, move |this: &mut Self, editor, event, cx| {
                    if let InputEvent::Change = event {
                        set(&mut this.setup, editor.read(cx).value().to_string());
                        cx.emit(ConnectionEvent::Changed);
                    }
                }),
            );
            editor
        };
        let headers = editor("text", &setup.headers, |s, t| s.headers = t, window, cx);
        let auth = editor("json", &setup.auth, |s, t| s.auth = t, window, cx);
        let topics = editor("text", &setup.topics, |s, t| s.topics = t, window, cx);
        let message = editor("json", &setup.message, |s, t| s.message = t, window, cx);
        Self {
            setup,
            url,
            user,
            password,
            client_id,
            name,
            headers,
            auth,
            topics,
            message,
            details: cx.new(|cx| EditorState::new(window, cx).language("json".to_owned())),
            state: State::Closed,
            note: None,
            methods: vec![],
            loading: false,
            lines: VecDeque::new(),
            bytes: 0,
            next_line: 0,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            _changes: changes,
        }
    }

    pub fn setup(&self) -> &Setup {
        &self.setup
    }

    pub fn title(&self) -> String {
        match self.setup.url.trim() {
            "" => format!("New {} connection", self.setup.kind.label()),
            url => url
                .split_once("://")
                .map_or(url, |(_, rest)| rest)
                .to_owned(),
        }
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        match self.state {
            State::Closed => {
                self.state = State::Opening;
                self.note = None;
                cx.emit(ConnectionEvent::Connect);
            }
            State::Opening => cx.emit(ConnectionEvent::Cancel),
            // Closing gRPC input is a different action, so its call is cancelled here.
            State::Open if self.setup.kind == Kind::Grpc => cx.emit(ConnectionEvent::Cancel),
            State::Open => cx.emit(ConnectionEvent::Tell(ChannelCommand::Close)),
        }
        cx.notify();
    }

    fn push(&mut self, direction: Direction, name: String, data: ChannelData) {
        self.bytes += data.as_bytes().len();
        self.lines.push_back(Line {
            number: self.next_line,
            direction,
            name,
            preview: preview(&data),
            data,
        });
        self.next_line += 1;
        while self.lines.len() > MOST_LINES || (self.bytes > MOST_BYTES && self.lines.len() > 1) {
            if let Some(old) = self.lines.pop_front() {
                self.bytes -= old.data.as_bytes().len();
            }
        }
    }

    pub fn events(&mut self, events: Vec<ChannelEvent>, cx: &mut Context<Self>) {
        for event in events {
            match event {
                ChannelEvent::Opened(_) => {
                    self.state = State::Open;
                    self.note = None;
                }
                ChannelEvent::Message { name, data } => {
                    self.push(Direction::Received, name.unwrap_or_default(), data);
                }
                ChannelEvent::Notice(n) => {
                    self.push(Direction::Note, String::new(), ChannelData::Text(n));
                }
                ChannelEvent::Closed { reason, error } => {
                    self.state = State::Closed;
                    self.push(
                        Direction::Note,
                        String::new(),
                        ChannelData::Text(reason.clone()),
                    );
                    self.note = Some((error, reason.into()));
                }
            }
        }
        // New messages stay in view until the user picks one to read.
        if self.selected.is_none() {
            let last = self.lines.len().saturating_sub(1);
            self.scroll.scroll_to_item(last, ScrollStrategy::Bottom);
        }
        cx.notify();
    }

    pub fn show_methods(
        &mut self,
        result: Result<Vec<MethodInfo>, String>,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        match result {
            Ok(methods) => {
                self.note = Some((false, format!("Found {} methods", methods.len()).into()));
                self.methods = methods;
            }
            Err(e) => self.note = Some((true, e.into())),
        }
        cx.notify();
    }

    fn method(&self) -> Option<&MethodInfo> {
        self.methods.iter().find(|m| m.name == self.setup.method)
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let (name, text) = (self.setup.name.clone(), self.setup.message.clone());
        // A gRPC call starts with its first message.
        if self.state == State::Closed && self.setup.kind == Kind::Grpc {
            self.toggle(cx);
        }
        cx.emit(ConnectionEvent::Tell(message(&name, text.clone())));
        self.push(Direction::Sent, name, ChannelData::Text(text));
        cx.notify();
    }

    fn choose_protos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let names = paths.iter().map(|p| p.display().to_string());
                this.setup.protos = names.collect();
                this.load_methods(cx);
            });
        })
        .detach();
    }

    fn load_methods(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.note = None;
        cx.emit(ConnectionEvent::Changed);
        cx.emit(ConnectionEvent::LoadMethods);
        cx.notify();
    }

    fn select(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected == Some(number) {
            self.selected = None;
            return cx.notify();
        }
        let Some(line) = self.lines.iter().find(|l| l.number == number) else {
            return;
        };
        let text = match &line.data {
            ChannelData::Text(t) if t.len() <= FORMAT_LIMIT => pretty_json(t.as_bytes())
                .and_then(|p| String::from_utf8(p).ok())
                .unwrap_or_else(|| t.clone()),
            ChannelData::Text(t) => t.clone(),
            ChannelData::Binary(b) => {
                let shown = b.iter().take(4096).map(|b| format!("{b:02x}"));
                shown.collect::<Vec<_>>().join(" ")
            }
        };
        self.details
            .update(cx, |d, cx| d.set_value(text, window, cx));
        self.selected = Some(number);
        cx.notify();
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = cx.entity().downgrade();
        let label = self.setup.kind.label();
        let kind = Button::new("connection-kind")
            .label(label)
            .accessibility_label(format!("Protocol {label}"))
            .dropdown_caret(true)
            .disabled(self.state != State::Closed)
            .dropdown_menu(move |mut menu, _, _| {
                for kind in Kind::ALL {
                    let tab = tab.clone();
                    menu = menu.item(PopupMenuItem::new(kind.label()).on_click(move |_, _, cx| {
                        let _ = tab.update(cx, |t, cx| {
                            t.setup.kind = kind;
                            t.note = None;
                            cx.emit(ConnectionEvent::Changed);
                            cx.notify();
                        });
                    }));
                }
                menu
            });
        let connect = Button::new("connect").w(px(110.));
        let connect = match self.state {
            State::Closed if self.setup.kind == Kind::Grpc => connect.label("Open call"),
            State::Closed => connect.primary().label("Connect"),
            State::Opening => connect.label("Cancel"),
            State::Open if self.setup.kind == Kind::Grpc => connect.label("Cancel call"),
            State::Open => connect.label("Disconnect"),
        };
        div()
            .flex()
            .gap_2()
            .p_3()
            .child(kind)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.url)
                        .id("connection-url")
                        .aria_label("Address"),
                ),
            )
            .child(connect.on_click(cx.listener(|this, _, _, cx| this.toggle(cx))))
    }

    fn render_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let area = |label: &'static str, state: &Entity<EditorState>| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(muted).child(label))
                .child(
                    div()
                        .h(px(76.))
                        .border_1()
                        .border_color(border)
                        .rounded_md()
                        .child(
                            Editor::new(state)
                                .aria_label(label)
                                .appearance(false)
                                .h_full(),
                        ),
                )
        };
        let field = |label: &'static str, state: &Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .w(px(180.))
                .child(div().text_xs().text_color(muted).child(label))
                .child(Input::new(state).small().aria_label(label))
        };
        let row = div().flex().gap_3().px_3().pb_3();
        match self.setup.kind {
            Kind::WebSocket => {
                row.child(area("Headers, one per line as Name: value", &self.headers))
            }
            Kind::SocketIo => row
                .child(area("Headers, one per line as Name: value", &self.headers))
                .child(area("Login data as JSON", &self.auth)),
            Kind::Mqtt => row
                .child(area("Topics to receive, one per line", &self.topics))
                .child(field("User", &self.user))
                .child(field("Password", &self.password))
                .child(field("Client id", &self.client_id)),
            Kind::Grpc => row
                .child(area("Metadata, one per line as Name: value", &self.headers))
                .child(self.render_methods(cx)),
        }
    }

    fn render_methods(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = cx.entity().downgrade();
        let methods: Vec<_> = self.methods.iter().map(|m| m.name.clone()).collect();
        let label = match self.setup.method.as_str() {
            "" if methods.is_empty() => "Load the methods first".to_owned(),
            "" => "Choose a method".into(),
            m => m.into(),
        };
        let choose = Button::new("method-choice")
            .small()
            .label(label.clone())
            .accessibility_label(format!("Method: {label}"))
            .dropdown_caret(true)
            .disabled(methods.is_empty())
            .dropdown_menu(move |mut menu, _, _| {
                for name in &methods {
                    let (tab, wanted) = (tab.clone(), name.clone());
                    let item = PopupMenuItem::new(name.clone());
                    menu = menu.item(item.on_click(move |_, window, cx| {
                        let _ = tab.update(cx, |t, cx| {
                            t.setup.method = wanted.clone();
                            // Do not throw away what the user wrote.
                            let own = t.setup.message.trim();
                            if own.is_empty() || t.methods.iter().any(|m| m.example == own) {
                                let text = t.method().map(|m| m.example.clone());
                                let text = text.unwrap_or_default();
                                t.setup.message = text.clone();
                                t.message.update(cx, |m, cx| m.set_value(text, window, cx));
                            }
                            cx.emit(ConnectionEvent::Changed);
                            cx.notify();
                        });
                    }));
                }
                menu.scrollable(true)
            });
        let source = match self.setup.protos.len() {
            0 => "The server describes its methods".to_owned(),
            1 => format!("From {}", self.setup.protos[0]),
            n => format!("From {n} proto files"),
        };
        let load = match self.loading {
            true => "Loading…",
            false => "Load methods",
        };
        div()
            .w(px(420.))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .truncate()
                    .text_color(cx.theme().muted_foreground)
                    .child(source),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("load-methods")
                            .small()
                            .label(load)
                            .disabled(self.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.load_methods(cx))),
                    )
                    .child(
                        Button::new("protos")
                            .small()
                            .ghost()
                            .label("Choose proto files")
                            .on_click(cx.listener(|this, _, w, cx| this.choose_protos(w, cx))),
                    )
                    .when(!self.setup.protos.is_empty(), |d| {
                        d.child(
                            Button::new("no-protos")
                                .small()
                                .ghost()
                                .label("Ask the server")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.setup.protos.clear();
                                    this.load_methods(cx);
                                })),
                        )
                    }),
            )
            .child(choose)
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = self.setup.kind;
        let name = match kind {
            Kind::SocketIo => Some("Event name"),
            Kind::Mqtt => Some("Topic"),
            _ => None,
        };
        let ready = match kind {
            Kind::Grpc => !self.setup.method.is_empty() && self.state != State::Opening,
            _ => self.state == State::Open,
        };
        let more = kind == Kind::Grpc && self.method().is_some_and(|m| m.client_streaming);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(&self.message)
                        .aria_label("Message")
                        .appearance(false)
                        .h_full(),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .children(name.map(|label| {
                        let input = Input::new(&self.name).small().aria_label(label);
                        div().w(px(240.)).child(input)
                    }))
                    .child(div().flex_1())
                    .when(more, |d| {
                        d.child(
                            Button::new("end-input")
                                .small()
                                .label("End of messages")
                                .disabled(self.state != State::Open)
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(ConnectionEvent::Tell(ChannelCommand::Close))
                                })),
                        )
                    })
                    .child(
                        Button::new("send-message")
                            .small()
                            .primary()
                            .label(if kind == Kind::Grpc && self.state == State::Closed {
                                "Call"
                            } else {
                                "Send"
                            })
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                    ),
            )
    }

    fn render_log(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, sent, received) = (
            theme.muted_foreground,
            theme.border,
            theme.blue,
            theme.success,
        );
        let highlight = theme.list_active;
        let list = uniform_list(
            "messages",
            self.lines.len(),
            cx.processor(
                move |this: &mut Self, range: std::ops::Range<usize>, _, cx| {
                    let lines = range.filter_map(|i| this.lines.get(i));
                    let rows = lines.map(|l| {
                        let (word, color) = match l.direction {
                            Direction::Sent => ("Sent", sent),
                            Direction::Received => ("Received", received),
                            Direction::Note => ("Note", muted),
                        };
                        let number = l.number;
                        div()
                            .id(("message-line", number))
                            .test_support()
                            .aria_label(SharedString::from(format!("{word}: {}", l.preview)))
                            .w_full()
                            .h(px(26.))
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_3()
                            .border_b_1()
                            .border_color(border)
                            .when(this.selected == Some(number), |d| d.bg(highlight))
                            .child(div().w(px(64.)).flex_none().text_color(color).child(word))
                            .when(!l.name.is_empty(), |d| {
                                let name = l.name.clone();
                                d.child(
                                    div()
                                        .max_w(px(220.))
                                        .flex_none()
                                        .truncate()
                                        .text_color(muted)
                                        .child(name),
                                )
                            })
                            .child(div().flex_1().min_w_0().truncate().child(l.preview.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select(number, window, cx)
                            }))
                    });
                    rows.collect::<Vec<_>>()
                },
            ),
        )
        .track_scroll(&self.scroll);
        let state: SharedString = match self.state {
            State::Closed => "Not connected".into(),
            State::Opening => "Connecting".into(),
            State::Open => "Connected".into(),
        };
        let note = self.note.clone();
        let bad = theme.danger;
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .h(px(32.))
                    .border_y_1()
                    .border_color(border)
                    .child(
                        div()
                            .id("connection-state")
                            .test_support()
                            .aria_label(state.clone())
                            .flex_none()
                            .text_color(if self.state == State::Open {
                                received
                            } else {
                                muted
                            })
                            .child(state),
                    )
                    .child(div().flex_1().min_w_0().truncate().children(note.map(
                        |(error, text)| {
                            let color = if error { bad } else { muted };
                            div()
                                .id("connection-note")
                                .test_support()
                                .aria_label(text.clone())
                                .truncate()
                                .text_color(color)
                                .child(text)
                        },
                    )))
                    .child(
                        Button::new("clear-messages")
                            .xsmall()
                            .ghost()
                            .label("Clear")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.lines.clear();
                                this.bytes = 0;
                                this.selected = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(list.flex_1())
            .when(self.selected.is_some(), |d| {
                d.child(
                    div()
                        .h(px(200.))
                        .flex_none()
                        .border_t_1()
                        .border_color(border)
                        .child(
                            Editor::new(&self.details)
                                .aria_label("Whole message")
                                .appearance(false)
                                .disabled(true)
                                .h_full(),
                        ),
                )
            })
    }
}

impl Render for ConnectionTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_bar(cx))
            .child(self.render_options(cx))
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("connection-split")
                        .child(
                            resizable_panel()
                                .size(px(200.))
                                .child(self.render_composer(cx)),
                        )
                        .child(resizable_panel().child(self.render_log(cx))),
                ),
            )
    }
}
