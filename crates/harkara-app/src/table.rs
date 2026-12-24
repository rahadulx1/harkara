//! The key-value table used for parameters, headers, forms and environments.

use crate::cell;
use gpui_kit::{
    assets::IconName,
    component::{
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        ActiveTheme, Selectable, Sizable,
    },
    div,
    prelude::*,
    px, Context, Entity, EventEmitter, PathPromptOptions, Pixels, Subscription, Window,
};
use harkara_desk::draft::{bulk_text, parse_bulk, Row};

/// The width of the first and last column, which hold a checkbox and a button.
const EDGE: Pixels = px(34.);

#[derive(Clone, Copy, PartialEq)]
pub enum TableKind {
    Params,
    /// The rows come from the URL, so they cannot be added or renamed.
    PathVariables,
    Headers,
    Form,
    UrlEncoded,
    /// `description` holds the local value and `file` means secret.
    Environment,
}

pub enum TableEvent {
    Changed,
    /// The user typed into this input.
    Typing(Entity<InputState>),
}

struct Line {
    row: Row,
    inputs: [Entity<InputState>; 3],
    _changes: [Subscription; 3],
}

pub struct Table {
    kind: TableKind,
    lines: Vec<Line>,
    bulk: Option<(Entity<TextareaState>, Subscription)>,
}

impl EventEmitter<TableEvent> for Table {}

fn texts(row: &Row) -> [&str; 3] {
    [&row.key, &row.value, &row.description]
}

impl Table {
    pub fn new(kind: TableKind, rows: &[Row], window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut table = Self {
            kind,
            lines: vec![],
            bulk: None,
        };
        table.set_rows(rows, window, cx);
        table
    }

    /// The rows without the empty last line.
    pub fn rows(&self) -> Vec<Row> {
        let used = self.lines.iter().map(|l| &l.row);
        used.filter(|r| !r.is_blank()).cloned().collect()
    }

    pub fn count(&self) -> usize {
        let used = self.lines.iter().map(|l| &l.row);
        used.filter(|r| r.enabled && !r.is_blank()).count()
    }

    pub fn set_rows(&mut self, rows: &[Row], window: &mut Window, cx: &mut Context<Self>) {
        self.lines.truncate(rows.len());
        for (i, row) in rows.iter().enumerate() {
            let Some(line) = self.lines.get_mut(i) else {
                self.push(row.clone(), window, cx);
                continue;
            };
            for (input, (old, new)) in line
                .inputs
                .iter()
                .zip(texts(&line.row).into_iter().zip(texts(row)))
            {
                if old != new {
                    let new = new.to_owned();
                    input.update(cx, |s, cx| s.set_value(new, window, cx));
                }
            }
            if line.row.file != row.file && self.kind == TableKind::Environment {
                line.mask(row.file, window, cx);
            }
            line.row = row.clone();
        }
        self.add_blank(window, cx);
        cx.notify();
    }

    fn add_blank(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let full = self.lines.last().is_none_or(|l| !l.row.is_blank());
        if full && self.kind != TableKind::PathVariables {
            self.push(Row::new("", ""), window, cx);
        }
    }

    fn push(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let hints = match self.kind {
            TableKind::Environment => ["Variable", "Shared value", "Local value"],
            _ => ["Key", "Value", "Description"],
        };
        let mut column = 0;
        let inputs = texts(&row).map(|text| {
            let (text, hint) = (text.to_owned(), hints[column]);
            column += 1;
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(text)
            })
        });
        let changes = [0, 1, 2].map(|column| {
            let input = &inputs[column];
            cx.subscribe_in(input, window, move |this, input, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.typed(input, column, window, cx);
                }
            })
        });
        let line = Line {
            row,
            inputs,
            _changes: changes,
        };
        if self.kind == TableKind::Environment && line.row.file {
            line.mask(true, window, cx);
        }
        self.lines.push(line);
    }

    fn typed(
        &mut self,
        input: &Entity<InputState>,
        column: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).value().to_string();
        let Some(line) = self.lines.iter_mut().find(|l| l.inputs[column] == *input) else {
            return;
        };
        match column {
            0 => line.row.key = text,
            1 => line.row.value = text,
            _ => line.row.description = text,
        }
        self.add_blank(window, cx);
        cx.emit(TableEvent::Changed);
        cx.emit(TableEvent::Typing(input.clone()));
        cx.notify();
    }

    fn toggle_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bulk.take().is_none() {
            let text = bulk_text(&self.rows());
            let state = cx.new(|cx| TextareaState::new(window, cx).default_value(text));
            let changes = cx.subscribe_in(&state, window, |this, state, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let rows = parse_bulk(&state.read(cx).value());
                    this.set_rows(&rows, window, cx);
                    cx.emit(TableEvent::Changed);
                }
            });
            self.bulk = Some((state, changes));
        }
        cx.notify();
    }

    fn edit(&mut self, index: usize, cx: &mut Context<Self>, change: impl FnOnce(&mut Row)) {
        if let Some(line) = self.lines.get_mut(index) {
            change(&mut line.row);
            cx.emit(TableEvent::Changed);
            cx.notify();
        }
    }

    fn choose_file(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.first().map(|p| p.display().to_string()) else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(line) = this.lines.get(index) {
                    line.inputs[1].update(cx, |s, cx| s.set_value(path.clone(), window, cx));
                }
                this.edit(index, cx, |row| row.value = path);
                this.add_blank(window, cx);
            });
        })
        .detach();
    }

    fn render_line(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let line = &self.lines[index];
        let blank = line.row.is_blank();
        let names = match self.kind {
            TableKind::Environment => ["Variable", "Shared value", "Local value"],
            TableKind::PathVariables => ["Path variable", "Path value", "Description"],
            _ => ["Key", "Value", "Description"],
        };
        let input = |column: usize| {
            div().flex_1().min_w_0().child(
                Input::new(&line.inputs[column])
                    .small()
                    .aria_label(names[column])
                    .appearance(false)
                    .readonly(column == 0 && self.kind == TableKind::PathVariables),
            )
        };
        let file = line.row.file;
        let editable = self.kind != TableKind::PathVariables && !blank;
        div()
            .id(("line", index))
            .flex()
            .h(px(32.))
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                cell(true, cx)
                    .w(EDGE)
                    .flex_none()
                    .justify_center()
                    .when(editable, |d| {
                        d.child(
                            Checkbox::new(("enabled", index))
                                .accessibility_label("Enabled")
                                .checked(line.row.enabled)
                                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                    let on = *on;
                                    this.edit(index, cx, |r| r.enabled = on);
                                })),
                        )
                    }),
            )
            .child(cell(false, cx).flex_1().child(input(0)).when(
                self.kind == TableKind::Form && !blank,
                |d| {
                    d.child(
                        Button::new(("type", index))
                            .xsmall()
                            .ghost()
                            .label(if file { "File" } else { "Text" })
                            .tooltip("Switch between text and file")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.edit(index, cx, |r| r.file = !r.file);
                            })),
                    )
                },
            ))
            .child(cell(false, cx).flex_1().child(input(1)).when(
                self.kind == TableKind::Form && file,
                |d| {
                    d.child(
                        Button::new(("choose", index))
                            .xsmall()
                            .label("Choose")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_file(index, window, cx)
                            })),
                    )
                },
            ))
            .child(cell(false, cx).flex_1().child(input(2)).when(
                self.kind == TableKind::Environment && !blank,
                |d| {
                    let (icon, tip) = match file {
                        true => (IconName::EyeOff, "Secret: hidden here"),
                        false => (IconName::Eye, "Make this a secret"),
                    };
                    d.child(
                        Button::new(("secret", index))
                            .xsmall()
                            .ghost()
                            .icon(icon)
                            .accessibility_label("Secret")
                            .tooltip(tip)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(line) = this.lines.get(index) {
                                    line.mask(!line.row.file, window, cx);
                                }
                                this.edit(index, cx, |r| r.file = !r.file);
                            })),
                    )
                },
            ))
            .child(
                cell(false, cx)
                    .w(EDGE)
                    .flex_none()
                    .justify_center()
                    .when(editable, |d| {
                        d.child(
                            Button::new(("remove", index))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Trash)
                                .accessibility_label("Remove")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if index < this.lines.len() {
                                        this.lines.remove(index);
                                    }
                                    cx.emit(TableEvent::Changed);
                                    cx.notify();
                                })),
                        )
                    }),
            )
    }

    fn render_head(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let names = match self.kind {
            TableKind::Environment => ["Variable", "Shared value", "Local value"],
            _ => ["Key", "Value", "Description"],
        };
        div()
            .flex()
            .h(px(28.))
            .bg(theme.table_head)
            .text_xs()
            .text_color(theme.table_head_foreground)
            .child(cell(true, cx).w(EDGE).flex_none())
            .children(names.map(|name| cell(false, cx).flex_1().px_2().child(name)))
            .child(cell(false, cx).w(EDGE).flex_none())
    }
}

impl Line {
    fn mask(&self, on: bool, window: &mut Window, cx: &mut Context<Table>) {
        for input in &self.inputs[1..] {
            input.update(cx, |s, cx| s.set_masked(on, window, cx));
        }
    }
}

impl Render for Table {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Bulk text has no place for files, secrets or descriptions.
        let can_bulk = matches!(
            self.kind,
            TableKind::Params | TableKind::Headers | TableKind::UrlEncoded
        );
        let title = match self.kind {
            TableKind::Params => "Query parameters",
            TableKind::PathVariables => "Path variables",
            TableKind::Headers => "Headers",
            TableKind::Form | TableKind::UrlEncoded => "Fields",
            TableKind::Environment => "Variables",
        };
        let lines: Vec<_> = (0..self.lines.len())
            .map(|i| self.render_line(i, cx).into_any_element())
            .collect();
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .h(px(30.))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(title)
                    .when(can_bulk, |d| {
                        d.child(
                            Button::new("bulk")
                                .xsmall()
                                .ghost()
                                .selected(self.bulk.is_some())
                                .label("Bulk edit")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.toggle_bulk(window, cx)),
                                ),
                        )
                    }),
            )
            .map(|d| match &self.bulk {
                Some((state, _)) => d.child(
                    div()
                        .px_3()
                        .h(px(220.))
                        .child(Textarea::new(state).aria_label("Bulk edit").h(px(210.))),
                ),
                None => d.child(
                    div()
                        .mx_3()
                        .mb_3()
                        .border_1()
                        .border_color(cx.theme().border)
                        .rounded(cx.theme().radius)
                        .overflow_hidden()
                        .child(self.render_head(cx))
                        .children(lines),
                ),
            })
    }
}
