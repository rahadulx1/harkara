//! The list of what a GraphQL server offers.

use gpui_kit::{
    assets::IconName,
    base::TestSupportExt,
    component::{
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
        tooltip::Tooltip,
        ActiveTheme, Icon, Sizable,
    },
    div,
    prelude::*,
    px, uniform_list, Context, Entity, EventEmitter, Role, SharedString, Subscription, Window,
};
use harkara_desk::graphql::{Row, Schema};
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};

/// The user wants this operation, with sample variables.
pub struct Insert(pub String, pub Value);

pub struct Explorer {
    schema: Arc<Schema>,
    search: Entity<InputState>,
    open: HashSet<String>,
    rows: Vec<Row>,
    _changes: Subscription,
}

impl EventEmitter<Insert> for Explorer {}

impl Explorer {
    pub fn new(schema: Arc<Schema>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search operations"));
        let changes = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.refresh(cx);
            }
        });
        let mut this = Self {
            schema,
            search,
            open: HashSet::new(),
            rows: vec![],
            _changes: changes,
        };
        this.refresh(cx);
        this
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.rows = self.schema.rows(&self.open, &self.search.read(cx).value());
        cx.notify();
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let row = &self.rows[index];
        let theme = cx.theme();
        let (muted, hover) = (theme.muted_foreground, theme.list_hover);
        let (path, details) = (row.path.clone(), SharedString::from(row.details.clone()));
        let is_open = self.open.contains(&row.path);
        let icon = if is_open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let arrow = row.opens.then(|| Icon::new(icon).xsmall());
        div()
            .id(("schema-row", index))
            .role(Role::TreeItem)
            .aria_label(SharedString::from(row.name.clone()))
            .flex()
            .items_center()
            .gap_1()
            .h(px(24.))
            .w_full()
            .pl(px(6. + row.depth as f32 * 12.))
            .pr_1()
            .text_sm()
            .hover(move |d| d.bg(hover))
            .child(div().w(px(14.)).flex_none().children(arrow))
            .child(div().flex_none().child(row.name.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(muted)
                    .child(row.kind.clone()),
            )
            .when(row.depth == 1, |d| {
                let path = row.path.clone();
                d.child(
                    Button::new(("schema-use", index))
                        .xsmall()
                        .ghost()
                        .label("Use")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some((query, variables)) = this.schema.operation(&path) {
                                cx.emit(Insert(query, variables));
                            }
                        })),
                )
            })
            .when(!details.is_empty(), |d| {
                d.tooltip(move |window, cx| Tooltip::new(details.clone()).build(window, cx))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.open.remove(&path) {
                    this.open.insert(path.clone());
                }
                this.refresh(cx);
            }))
            .test_support()
    }
}

impl Render for Explorer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = uniform_list(
            "schema-rows",
            self.rows.len(),
            cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| this.render_row(i, cx).into_any_element())
                    .collect::<Vec<_>>()
            }),
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().p_1().child(
                    Input::new(&self.search)
                        .id("schema-search")
                        .small()
                        .aria_label("Search operations"),
                ),
            )
            .child(div().flex_1().min_h_0().child(list.size_full()))
    }
}
