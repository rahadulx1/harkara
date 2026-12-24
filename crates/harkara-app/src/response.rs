//! The response pane.

use crate::{action_button, cell, colors, preview, tab_button, LoadTest};
use gpui_kit::{
    assets::IconName,
    base::TestSupportExt,
    component::{
        button::{Button, ButtonVariants},
        input::{Editor, EditorState, Input, InputEvent, InputState},
        popover::Popover,
        scroll::Scrollbar,
        ActiveTheme, Selectable, Sizable, WindowExt,
    },
    div, img,
    prelude::*,
    px, uniform_list, Anchor, AnyElement, App, ClipboardItem, Context, Entity, HighlightStyle,
    Image, ImageFormat, ListHorizontalSizingBehavior, ScrollStrategy, SharedString, StyledText,
    Subscription, UniformListScrollHandle, Window,
};
use harkara_desk::{assist::json_colors, backend::Outcome, document::Document, preview::Page};
use harkara_http::{Response, SetCookie, Timing};
use std::{sync::Arc, time::Duration};

/// Bodies up to this size open in an editor, where text can be selected and folded. Larger ones
/// use a list, which opens at once at any size.
const EDITOR_LIMIT: usize = 256 * 1024;

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Body,
    Cookies,
    Headers,
    Tests,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Pretty,
    Raw,
    Preview,
    Visualize,
}

pub struct ResponsePane {
    outcome: Option<Arc<Outcome>>,
    pub sending: bool,
    section: Section,
    mode: Mode,
    editor: Entity<EditorState>,
    scroll: UniformListScrollHandle,
    search: Entity<InputState>,
    /// Lines with a match, and which of them is current.
    matches: Vec<usize>,
    current: usize,
    image: Option<Arc<Image>>,
    /// The response as a page, if it is HTML.
    page: Option<Arc<Page>>,
    visualizer: Option<Arc<Page>>,
    timing_open: bool,
    _changes: Subscription,
}

pub(crate) fn milliseconds(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    match ms {
        ms if ms >= 10_000.0 => format!("{:.1} s", ms / 1000.0),
        ms if ms >= 10.0 => format!("{ms:.0} ms"),
        ms => format!("{ms:.1} ms"),
    }
}

fn bytes(n: u64) -> String {
    match n {
        n if n < 1000 => format!("{n} B"),
        n if n < 1_000_000 => format!("{:.1} KB", n as f64 / 1e3),
        n => format!("{:.1} MB", n as f64 / 1e6),
    }
}

fn content_type(response: &Response) -> &str {
    response.last().header("content-type").unwrap_or_default()
}

fn image_of(response: &Response) -> Option<Arc<Image>> {
    let kind = content_type(response).split(';').next()?.trim();
    let format = ImageFormat::from_mime_type(kind)?;
    Some(Arc::new(Image::from_bytes(format, response.body.to_vec())))
}

/// The cookies that the response and the redirects before it set. The last one of a name wins.
fn cookies_of(response: &Response) -> Vec<SetCookie> {
    let mut found: Vec<SetCookie> = vec![];
    for exchange in &response.exchanges {
        for (name, value) in &exchange.response_headers {
            if name.eq_ignore_ascii_case("set-cookie") {
                let new = SetCookie::parse(value, &exchange.url);
                found.retain(|c| {
                    (&c.name, &c.domain, &c.path) != (&new.name, &new.domain, &new.path)
                });
                found.push(new);
            }
        }
    }
    found
}

/// A table with a head and visible lines. Each row has a name for screen readers, then its cells.
/// The cells of the column `copied` have a button that copies them, because long ones are cut off.
fn grid(
    columns: &[(&'static str, f32)],
    rows: Vec<(String, Vec<String>)>,
    copied: usize,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let border = theme.border;
    let widths: Vec<f32> = columns.iter().map(|(_, w)| *w).collect();
    let sized = |i: usize, width: f32, cx: &App| {
        let mut d = cell(i == 0, cx).px_2().flex_basis(px(0.));
        d.style().flex_grow = Some(width);
        d
    };
    let head = columns
        .iter()
        .enumerate()
        .map(|(i, (name, width))| sized(i, *width, cx).child(*name));
    let head = div()
        .flex()
        .flex_none()
        .h(px(28.))
        .bg(theme.table_head)
        .border_b_1()
        .border_color(border)
        .text_xs()
        .text_color(theme.table_head_foreground)
        .children(head);
    let list = uniform_list("grid", rows.len(), move |range, _, cx| {
        range
            .map(|row| {
                let (label, cells) = &rows[row];
                let cells = cells.iter().zip(&widths).enumerate().map(|(i, (text, w))| {
                    let value = text.clone();
                    sized(i, *w, cx)
                        .child(div().flex_1().min_w_0().truncate().child(text.clone()))
                        .when(i == copied, |d| {
                            d.child(
                                action_button(("copy-cell", row), IconName::Copy, "Copy the value")
                                    .xsmall()
                                    .on_click(move |_, window, cx| {
                                        let item = ClipboardItem::new_string(value.clone());
                                        cx.write_to_clipboard(item);
                                        window.push_notification("Copied", cx);
                                    }),
                            )
                        })
                });
                div()
                    .id(("row", row))
                    .test_support()
                    .aria_label(SharedString::from(label.clone()))
                    .flex()
                    .w_full()
                    .h(px(30.))
                    .border_b_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(border)
                    .children(cells.collect::<Vec<_>>())
            })
            .collect()
    });
    // Many columns scroll sideways in a narrow pane instead of being squeezed.
    let least = if columns.len() > 2 { 820. } else { 0. };
    div()
        .id("grid-scroll")
        .size_full()
        .overflow_x_scroll()
        .p_3()
        .child(
            div()
                .size_full()
                .min_w(px(least))
                .flex()
                .flex_col()
                .child(head.border_t_1().border_l_1().border_r_1())
                .child(list.flex_1()),
        )
        .into_any_element()
}

impl ResponsePane {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search the response"));
        let changes = cx.subscribe_in(&search, window, |this, _, event, _, cx| match event {
            InputEvent::Change => this.find(cx),
            InputEvent::PressEnter { shift, .. } => this.step(if *shift { -1 } else { 1 }, cx),
            _ => {}
        });
        let editor = cx.new(|cx| {
            let state = EditorState::new(window, cx)
                .language("json")
                .line_number(true);
            state.folding(true).searchable(true)
        });
        editor.update(cx, |s, cx| s.set_readonly(true, cx));
        Self {
            outcome: None,
            sending: false,
            section: Section::Body,
            mode: Mode::Pretty,
            editor,
            scroll: UniformListScrollHandle::new(),
            search,
            matches: vec![],
            current: 0,
            image: None,
            page: None,
            visualizer: None,
            timing_open: false,
            _changes: changes,
        }
    }

    pub fn show(&mut self, outcome: Arc<Outcome>, window: &mut Window, cx: &mut Context<Self>) {
        self.sending = false;
        let response = outcome.response.as_deref();
        self.image = response.and_then(image_of);
        let html = response.filter(|r| content_type(r).contains("html") && !r.body.is_empty());
        self.page = html.map(|r| {
            let kind = r.last().header("content-type").unwrap_or("text/html");
            Arc::new(Page::html(&r.body, kind))
        });
        let visualizer = outcome.execution.visualizer.as_ref();
        self.visualizer = visualizer.map(|v| Arc::new(Page::visualizer(v)));
        self.mode = if self.visualizer.is_some() {
            Mode::Visualize
        } else if self.image.is_some() {
            Mode::Preview
        } else {
            Mode::Pretty
        };
        self.outcome = Some(outcome);
        self.fill_editor(window, cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.find(cx);
        cx.notify();
    }

    fn document(&self) -> Option<&Arc<Document>> {
        let outcome = self.outcome.as_ref()?;
        match self.mode {
            Mode::Pretty => outcome.pretty.as_ref().or(outcome.raw.as_ref()),
            _ => outcome.raw.as_ref(),
        }
    }

    fn in_editor(&self) -> bool {
        self.document()
            .is_some_and(|d| d.bytes().len() <= EDITOR_LIMIT)
    }

    fn fill_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = match self.document().filter(|_| self.in_editor()) {
            Some(d) => String::from_utf8_lossy(d.bytes()).into_owned(),
            None => String::new(),
        };
        let response = self.outcome.as_ref().and_then(|o| o.response.as_deref());
        let kind = response.map(content_type).unwrap_or_default();
        let is_json = self.outcome.as_ref().is_some_and(|o| o.pretty.is_some());
        let wrap = self.mode != Mode::Raw;
        let language = match kind {
            // Raw is the text as it came, without colors.
            _ if self.mode == Mode::Raw => "text",
            _ if is_json => "json",
            k if k.contains("html") || k.contains("xml") => "html",
            k if k.contains("javascript") => "javascript",
            _ => "text",
        };
        self.editor.update(cx, |s, cx| {
            s.set_highlighter(language, cx);
            s.set_soft_wrap(wrap, window, cx);
            s.set_value(text, window, cx);
        });
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = mode;
        self.fill_editor(window, cx);
        self.find(cx);
        cx.notify();
    }

    /// Searches a large body. The editor brings its own search.
    fn find(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value();
        self.current = 0;
        self.matches = match self.document() {
            Some(d) if !text.is_empty() => d.search(&text),
            _ => vec![],
        };
        self.reveal();
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self.matches.len() as isize;
        if count > 0 {
            self.current = (self.current as isize + by).rem_euclid(count) as usize;
            self.reveal();
            cx.notify();
        }
    }

    fn reveal(&self) {
        if let Some(line) = self.matches.get(self.current) {
            self.scroll.scroll_to_item(*line, ScrollStrategy::Center);
        }
    }

    fn save(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(response) = self.outcome.as_ref().and_then(|o| o.response.clone()) else {
            return;
        };
        let folder = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let path = cx.prompt_for_new_path(&folder.unwrap_or_default(), Some("response"));
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let write = cx.background_spawn(async move { std::fs::write(path, &*response.body) });
            let result = write.await;
            let _ = cx.update(|window, cx| match result {
                Ok(()) => window.push_notification("Response saved", cx),
                Err(e) => window.push_notification(format!("Could not save the response: {e}"), cx),
            });
        })
        .detach();
    }

    fn render_lines(&self, document: Arc<Document>, cx: &mut Context<Self>) -> AnyElement {
        let palette = colors(cx);
        let is_json =
            self.mode == Mode::Pretty && self.outcome.as_ref().is_some_and(|o| o.pretty.is_some());
        let theme = cx.theme();
        let (muted, marked) = (theme.muted_foreground, theme.warning.opacity(0.35));
        let current = self.matches.get(self.current).copied();
        let font = theme.mono_font_family.clone();
        let digits = document.len().to_string().len() as f32;
        let widest = document.widest();
        let list = uniform_list("response-lines", document.len(), move |range, _, _| {
            range
                .map(|index| {
                    let line = document.line(index).replace('\t', "    ");
                    let styles: Vec<_> = match is_json {
                        true => json_colors(&line)
                            .into_iter()
                            .map(|(r, c)| (r, HighlightStyle::color(palette(c))))
                            .collect(),
                        false => vec![],
                    };
                    div()
                        .flex()
                        .h(px(18.))
                        .whitespace_nowrap()
                        .when(current == Some(index), |d| d.bg(marked))
                        .child(
                            div()
                                .w(px(digits * 8. + 20.))
                                .flex_none()
                                .pr_3()
                                .text_right()
                                .text_color(muted)
                                .child((index + 1).to_string()),
                        )
                        .child(StyledText::new(line).with_highlights(styles))
                })
                .collect()
        })
        .with_width_from_item(Some(widest))
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .track_scroll(&self.scroll)
        .font_family(font)
        .text_size(px(12.))
        .size_full();
        div()
            .relative()
            .size_full()
            .child(list)
            .child(Scrollbar::new(&self.scroll))
            .into_any_element()
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(document) = self.document().cloned() else {
            return div().into_any_element();
        };
        let small = self.in_editor();
        let mode = |id: &'static str, label: &'static str, mode: Mode, cx: &mut Context<Self>| {
            Button::new(id)
                .xsmall()
                .ghost()
                .label(label)
                .selected(self.mode == mode)
                .on_click(cx.listener(move |this, _, window, cx| this.set_mode(mode, window, cx)))
        };
        let count = self.matches.len();
        let found = match count {
            0 if self.search.read(cx).value().is_empty() => String::new(),
            0 => "no match".into(),
            n => format!("{} of {n}", self.current + 1),
        };
        let toolbar = div()
            .flex()
            .items_center()
            .gap_1()
            .px_3()
            .h(px(32.))
            .child(mode("pretty", "Pretty", Mode::Pretty, cx))
            .child(mode("raw", "Raw", Mode::Raw, cx))
            .when(self.image.is_some() || self.page.is_some(), |d| {
                d.child(mode("preview", "Preview", Mode::Preview, cx))
            })
            .when(self.visualizer.is_some(), |d| {
                d.child(mode("visualize", "Visualize", Mode::Visualize, cx))
            })
            .child(div().flex_1())
            .when(
                !small && !matches!(self.mode, Mode::Preview | Mode::Visualize),
                |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(found),
                    )
                    .child(
                        div().w(px(220.)).child(
                            Input::new(&self.search)
                                .xsmall()
                                .aria_label("Search the response"),
                        ),
                    )
                },
            )
            .child(
                action_button("copy-body", IconName::Copy, "Copy the body").on_click(cx.listener(
                    |this, _, window, cx| {
                        if let Some(d) = this.document() {
                            let text = String::from_utf8_lossy(d.bytes()).into_owned();
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            window.push_notification("Copied", cx);
                        }
                    },
                )),
            );
        let page = match self.mode {
            Mode::Preview => self.page.clone(),
            Mode::Visualize => self.visualizer.clone(),
            _ => None,
        };
        let content = match &self.image {
            _ if page.is_some() && !preview::SUPPORTED => div()
                .p_4()
                .text_color(cx.theme().muted_foreground)
                .child("Previews need macOS or Windows. Save the response to open it in a browser.")
                .into_any_element(),
            _ if page.is_some() => div()
                .id("page")
                .test_support()
                .aria_label("Page")
                .size_full()
                .children(page.map(preview::preview))
                .into_any_element(),
            Some(image) if self.mode == Mode::Preview => div()
                .size_full()
                .p_3()
                .child(img(image.clone()).max_w_full().max_h_full())
                .into_any_element(),
            _ if small => Editor::new(&self.editor)
                .aria_label("Response body")
                .appearance(false)
                .h_full()
                .into_any_element(),
            _ => self.render_lines(document, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    fn render_pairs(
        &self,
        pairs: Vec<(String, String)>,
        empty: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if pairs.is_empty() {
            return div()
                .p_4()
                .text_color(cx.theme().muted_foreground)
                .child(empty)
                .into_any_element();
        }
        let pairs: Vec<_> = pairs
            .into_iter()
            .map(|(k, v)| (format!("{k}: {v}"), vec![k, v]))
            .collect();
        grid(&[("Key", 1.), ("Value", 2.5)], pairs, 1, cx)
    }

    fn render_cookies(&self, response: &Response, cx: &mut Context<Self>) -> AnyElement {
        let cookies = cookies_of(response);
        if cookies.is_empty() {
            return div()
                .p_4()
                .text_color(cx.theme().muted_foreground)
                .child("The response set no cookies")
                .into_any_element();
        }
        let columns = [
            ("Name", 1.1),
            ("Value", 1.6),
            ("Domain", 1.1),
            ("Path", 0.7),
            ("Expires", 2.2),
            ("HttpOnly", 0.7),
            ("Secure", 0.7),
        ];
        let rows = cookies.into_iter().map(|c| {
            let (http_only, secure) = (c.http_only.to_string(), c.secure.to_string());
            let label = format!("Cookie {}={}", c.name, c.value);
            let cells = vec![
                c.name, c.value, c.domain, c.path, c.expires, http_only, secure,
            ];
            (label, cells)
        });
        grid(&columns, rows.collect(), 1, cx)
    }

    /// The connection and the sizes, behind one button.
    fn render_network(&self, response: &Response) -> impl IntoElement {
        let last = response.last();
        let mut rows = vec![("Protocol", last.version.to_owned())];
        if let Some(address) = last.remote {
            rows.push(("Remote address", address.to_string()));
        }
        rows.push(("TLS", last.tls.clone().unwrap_or("not used".into())));
        let connection = if last.reused { "reused" } else { "new" };
        rows.push(("Connection", connection.into()));
        rows.push(("Request size", bytes(last.request_size)));
        rows.push(("Received body", bytes(last.encoded_size)));
        rows.push(("Decoded body", bytes(response.body.len() as u64)));
        if response.exchanges.len() > 1 {
            let count = response.exchanges.len() - 1;
            rows.push(("Redirects", count.to_string()));
        }
        Popover::new("network-details")
            .anchor(Anchor::TopRight)
            .trigger(action_button("network", IconName::Globe, "Network").xsmall())
            .content(move |_, _, cx| {
                let muted = cx.theme().muted_foreground;
                let rows = rows.iter().enumerate().map(|(i, (name, value))| {
                    div()
                        .id(("network-row", i))
                        .test_support()
                        .aria_label(SharedString::from(format!("{name}: {value}")))
                        .flex()
                        .gap_3()
                        .child(div().w(px(110.)).flex_none().text_color(muted).child(*name))
                        .child(value.clone())
                });
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_xs()
                    .children(rows.collect::<Vec<_>>())
            })
    }

    fn render_tests(&self, outcome: &Outcome, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let mut rows = vec![];
        for error in &outcome.execution.script_errors {
            let text = format!("{} in {}: {}", error.name, error.script, error.message);
            rows.push(("Script error", theme.danger, text, String::new()));
        }
        for a in &outcome.execution.assertions {
            let (word, color) = match (a.skipped, a.passed) {
                (true, _) => ("Skipped", theme.muted_foreground),
                (_, true) => ("Passed", theme.success),
                _ => ("Failed", theme.danger),
            };
            let error = a
                .error
                .as_ref()
                .and_then(|e| e["message"].as_str())
                .unwrap_or_default()
                .to_owned();
            rows.push((word, color, a.name.clone(), error));
        }
        if rows.is_empty() {
            let text = "No tests ran. Add them under Scripts, in the post-response script.";
            return div()
                .p_4()
                .text_color(theme.muted_foreground)
                .child(text)
                .into_any_element();
        }
        let rows = rows
            .into_iter()
            .enumerate()
            .map(|(i, (word, color, name, error))| {
                div()
                    .id(("test", i))
                    .test_support()
                    .aria_label(SharedString::from(format!("{word}: {name}")))
                    .flex()
                    .items_start()
                    .gap_3()
                    .px_3()
                    .py_1()
                    .child(div().w(px(84.)).flex_none().text_color(color).child(word))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(name)
                            .when(!error.is_empty(), |d| {
                                d.child(div().text_xs().text_color(color).child(error))
                            }),
                    )
            });
        div()
            .id("tests")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn render_timing(&self, timing: &Timing, cx: &mut Context<Self>) -> impl IntoElement {
        let phase = |name: &'static str, d: Option<Duration>| {
            let text = d.map_or("reused".into(), milliseconds);
            div().flex().gap_1().child(name).child(text)
        };
        div()
            .flex()
            .gap_4()
            .px_3()
            .h(px(26.))
            .items_center()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(phase("DNS", timing.dns))
            .child(phase("TCP", timing.connect))
            .when(timing.tls.is_some(), |d| d.child(phase("TLS", timing.tls)))
            .child(phase("Waiting", Some(timing.wait)))
            .child(phase("Download", Some(timing.download)))
    }
}

impl Render for ResponsePane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let frame = div().size_full().flex().flex_col().bg(theme.background);
        let message = |text: SharedString, color| {
            div()
                .id("message")
                .test_support()
                .aria_label(text.clone())
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .text_color(color)
                .child(text)
        };
        if self.sending {
            return frame.child(message("Sending…".into(), theme.muted_foreground));
        }
        let Some(outcome) = self.outcome.clone() else {
            return frame.child(message(
                "Send the request to see the response".into(),
                theme.muted_foreground,
            ));
        };
        let Some(response) = &outcome.response else {
            let text = match &outcome.execution.request_error {
                Some(e) => format!("Could not send the request: {e}"),
                None => "A script skipped this request".into(),
            };
            return frame.child(message(text.into(), theme.danger));
        };
        let last = response.last();
        let status = format!("{} {}", last.status, last.reason);
        let color = match last.status {
            200..=299 => theme.success,
            300..=399 => theme.info,
            _ => theme.danger,
        };
        let cookies = cookies_of(response).len();
        let tests = &outcome.execution.assertions;
        let passed = tests.iter().filter(|a| a.passed).count();
        let tests_label = match tests.len() {
            0 => "Tests".into(),
            n => format!("Tests {passed}/{n}"),
        };
        let tab = |id: &'static str, label: String, section: Section, cx: &mut Context<Self>| {
            tab_button(id, label, self.section == section).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.section = section;
                    cx.notify();
                },
            ))
        };
        let radius = theme.radius;
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .min_h(px(38.))
            .border_b_1()
            .border_color(theme.border)
            .child(tab("response-body", "Body".into(), Section::Body, cx))
            .child(tab(
                "response-cookies",
                match cookies {
                    0 => "Cookies".into(),
                    n => format!("Cookies {n}"),
                },
                Section::Cookies,
                cx,
            ))
            .child(tab(
                "response-headers",
                format!("Headers {}", last.response_headers.len()),
                Section::Headers,
                cx,
            ))
            .child(tab("response-tests", tests_label, Section::Tests, cx))
            .child(div().flex_1())
            .child(
                div()
                    .id("status")
                    .test_support()
                    .aria_label(SharedString::from(format!("Status {status}")))
                    .px_2()
                    .py_0p5()
                    .rounded(radius)
                    .bg(color.opacity(0.18))
                    .text_xs()
                    .text_color(color)
                    .child(status),
            )
            .child(
                Button::new("timing")
                    .xsmall()
                    .ghost()
                    .label(milliseconds(response.total_time()))
                    .tooltip("Show where the time went")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.timing_open = !this.timing_open;
                        cx.notify();
                    })),
            )
            .child(div().text_xs().child(bytes(response.body.len() as u64)))
            .child(self.render_network(response))
            .child(
                Button::new("load-test")
                    .xsmall()
                    .icon(IconName::Gauge)
                    .label("Load test")
                    .tooltip("Send the saved request with many users at once")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(LoadTest), cx)),
            )
            .child(
                Button::new("save-response")
                    .xsmall()
                    .icon(IconName::Download)
                    .label("Save response")
                    .tooltip("Save the body to a file")
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            );
        let timing = last.timing;
        let content = match self.section {
            Section::Body => self.render_body(cx),
            Section::Cookies => self.render_cookies(response, cx),
            Section::Headers => self.render_pairs(last.response_headers.clone(), "No headers", cx),
            Section::Tests => self.render_tests(&outcome, cx),
        };
        frame
            .child(header)
            .when(self.timing_open, |d| {
                d.child(self.render_timing(&timing, cx))
            })
            .child(div().flex_1().min_h_0().child(content))
    }
}
