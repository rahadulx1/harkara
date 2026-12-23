//! Collections, environments and history.

use crate::{
    action_button,
    app::{Harkara, Side},
    method_color, tab_button,
    tool::ToolKind,
};
use gpui_kit::{
    assets::IconName,
    base::TestSupportExt,
    component::{
        menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
        tooltip::Tooltip,
        ActiveTheme, Icon, Sizable,
    },
    div,
    prelude::*,
    px, uniform_list, AnyElement, App, Context, Div, Role, SharedString, Stateful, WeakEntity,
    Window,
};
use harkara_desk::{
    assist::{visible_rows, SideRow},
    backend::{Command, MoveTo},
    draft::Draft,
};
use harkara_store::Kind;
use serde_json::json;

type Action = Box<dyn Fn(&mut Harkara, &mut Window, &mut Context<Harkara>)>;

/// A request or folder on its way to another place.
#[derive(Clone)]
struct DraggedItem {
    id: String,
    name: SharedString,
    /// Its collection and row, as at the start.
    at: (usize, usize),
}

/// Follows the pointer.
pub(crate) struct DragLabel(pub SharedString);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .text_sm()
            .child(self.0.clone())
    }
}

/// Adds a menu entry that acts on the window.
fn entry(
    menu: PopupMenu,
    app: &WeakEntity<Harkara>,
    label: &'static str,
    action: impl Fn(&mut Harkara, &mut Window, &mut Context<Harkara>) + 'static,
) -> PopupMenu {
    let (app, action): (_, Action) = (app.clone(), Box::new(action));
    menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let _ = app.update(cx, |a, cx| action(a, window, cx));
    }))
}

fn row(id: impl Into<gpui_kit::ElementId>, label: String, depth: usize, cx: &App) -> Stateful<Div> {
    let hover = cx.theme().list_hover;
    div()
        .id(id)
        .role(Role::TreeItem)
        .aria_label(SharedString::from(label))
        .flex()
        .items_center()
        .gap_1()
        .h(px(26.))
        .w_full()
        .pl(px(8. + depth as f32 * 14.))
        .pr_2()
        .text_sm()
        .hover(move |d| d.bg(hover))
}

impl Harkara {
    fn toggle(&mut self, id: &str, is_collection: bool, cx: &mut Context<Self>) {
        let set = if is_collection {
            &mut self.closed
        } else {
            &mut self.open
        };
        if !set.remove(id) {
            set.insert(id.to_owned());
        }
        cx.notify();
    }

    fn render_side_row(&self, index: usize, at: SideRow, cx: &mut Context<Self>) -> AnyElement {
        let app = cx.entity().downgrade();
        let muted = cx.theme().muted_foreground;
        let arrow = |open: bool| {
            let icon = if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            };
            Icon::new(icon).xsmall().text_color(muted)
        };
        match at {
            SideRow::Collection(c) => {
                let tree = &self.collections[c];
                let (id, name) = (tree.id.clone(), tree.name.clone());
                let folder = tree.folder.clone();
                let place = folder
                    .as_ref()
                    .map(|f| SharedString::from(f.display().to_string()));
                let toggled = id.clone();
                let (target, over) = (id.clone(), cx.theme().drop_target);
                row(("side", index), format!("Collection {name}"), 0, cx)
                    .test_support()
                    .child(arrow(!self.closed.contains(&id)))
                    .child(div().truncate().child(name.clone()))
                    .children(place.map(|place| {
                        div()
                            .id(("side-folder", index))
                            .child(Icon::new(IconName::Folder).xsmall().text_color(muted))
                            .tooltip(move |window, cx| Tooltip::new(place.clone()).build(window, cx))
                    }))
                    .drag_over::<DraggedItem>(move |s, _, _, _| s.bg(over))
                    .on_drop(cx.listener(move |this, item: &DraggedItem, _, _| {
                        this.send(Command::Move {
                            id: item.id.clone(),
                            to: MoveTo::Collection(target.clone()),
                        });
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(&toggled, true, cx)))
                    .context_menu(move |menu, _, _| {
                        let (i, n) = (id.clone(), name.clone());
                        let menu = entry(menu, &app, "Run", move |a, window, cx| {
                            a.open_runner(i.clone(), None, n.clone(), window, cx);
                        });
                        let c = id.clone();
                        let menu = entry(menu, &app, "Edit", move |a, _, _| {
                            a.send(Command::OpenParent { collection: c.clone(), folder: None });
                        });
                        let new_item = |item: serde_json::Value| {
                            let id = id.clone();
                            move |a: &mut Harkara, _: &mut Window, _: &mut Context<Harkara>| {
                                a.send(Command::Add { collection: id.clone(), folder: None, item: item.clone(), tab: None });
                            }
                        };
                        let menu = entry(menu, &app, "Add request", new_item(json!({"name": "New request", "request": {"method": "GET", "header": [], "url": ""}})));
                        let menu = entry(menu, &app, "Add folder", new_item(json!({"name": "New folder", "item": []})));
                        let (i, n) = (id.clone(), name.clone());
                        let menu = entry(menu, &app, "Rename", move |a, window, cx| {
                            let id = i.clone();
                            a.ask_name("Rename collection", &n, window, cx, move |a, name, _| {
                                a.send(Command::RenameCollection { id: id.clone(), name });
                            });
                        });
                        let (i, n) = (id.clone(), name.clone());
                        let menu = entry(menu, &app, "Export", move |a, window, cx| {
                            let id = i.clone();
                            a.ask_path(&format!("{n}.postman_collection.json"), window, cx, move |a, path| {
                                a.send(Command::Export { collection: id.clone(), path });
                            });
                        });
                        let (i, n) = (id.clone(), name.clone());
                        let menu = entry(menu, &app, "Load test", move |a, window, cx| {
                            let kind = ToolKind::Load { collection: i.clone(), item: None };
                            a.open_tool(kind, &n, window, cx);
                        });
                        let (i, n) = (id.clone(), name.clone());
                        let menu = entry(menu, &app, "Mock server", move |a, window, cx| {
                            a.open_tool(ToolKind::Mock { collection: i.clone() }, &n, window, cx);
                        });
                        let (i, n) = (id.clone(), name.clone());
                        let menu = entry(menu, &app, "Write documentation", move |a, window, cx| {
                            let id = i.clone();
                            a.ask_path(&format!("{n}.html"), window, cx, move |a, path| {
                                a.send(Command::ExportDocs { collection: id.clone(), path });
                            });
                        });
                        let (i, n) = (id.clone(), name.clone());
                        let menu = match folder.is_some() {
                            true => entry(menu, &app, "Disconnect the folder", move |a, _, _| {
                                a.send(Command::CloseFolder(i.clone()));
                            }),
                            false => entry(menu, &app, "Save to a folder", move |a, window, cx| {
                                let id = i.clone();
                                a.ask_path(&n, window, cx, move |a, path| {
                                    a.send(Command::SaveToFolder { collection: id.clone(), path });
                                });
                            }),
                        };
                        let (i, n) = (id.clone(), name.clone());
                        let files = if folder.is_some() { " The files in its folder stay." } else { "" };
                        entry(menu, &app, "Delete", move |a, window, cx| {
                            let id = i.clone();
                            a.confirm(format!("Delete the collection “{n}” and everything in it?{files}"), "Delete", window, cx, move |a, _, _| {
                                a.send(Command::DeleteCollection(id.clone()));
                            });
                        })
                    })
                    .into_any_element()
            }
            SideRow::Item(c, i) => {
                let tree = &self.collections[c];
                let item = &tree.rows[i];
                let is_folder = item.kind == Kind::Folder;
                let (id, name, collection) = (item.id.clone(), item.name.clone(), tree.id.clone());
                let label = match is_folder {
                    true => format!("Folder {name}"),
                    false => format!("{} {name}", item.method),
                };
                let clicked = id.clone();
                let base = row(("side", index), label, item.depth + 1, cx).test_support();
                let base = match is_folder {
                    true => base
                        .child(arrow(self.open.contains(&id)))
                        .child(Icon::new(IconName::Folder).xsmall().text_color(muted)),
                    false => {
                        let method = match item.method.as_str() {
                            "DELETE" => "DEL".into(),
                            "OPTIONS" => "OPT".into(),
                            m => m.chars().take(5).collect::<String>(),
                        };
                        base.child(
                            div()
                                .w(px(40.))
                                .flex_none()
                                .text_size(px(10.))
                                .text_color(method_color(&item.method, cx))
                                .child(method),
                        )
                    }
                };
                let dragged = DraggedItem {
                    id: id.clone(),
                    name: name.clone().into(),
                    at: (c, i),
                };
                let (target, over) = (id.clone(), cx.theme().drop_target);
                base.child(div().truncate().child(name.clone()))
                    .on_drag(dragged, |item, _, _, cx| {
                        let name = item.name.clone();
                        cx.new(|_| DragLabel(name))
                    })
                    .drag_over::<DraggedItem>(move |s, _, _, _| s.bg(over))
                    .on_drop(cx.listener(move |this, item: &DraggedItem, _, _| {
                        let to = target.clone();
                        if item.id == to {
                            return;
                        }
                        this.send(Command::Move {
                            id: item.id.clone(),
                            to: match (is_folder, item.at < (c, i) && item.at.0 == c) {
                                (true, _) => MoveTo::Folder(to),
                                (_, true) => MoveTo::After(to),
                                _ => MoveTo::Before(to),
                            },
                        });
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| match is_folder {
                        true => this.toggle(&clicked, false, cx),
                        false => this.send(Command::Open(clicked.clone())),
                    }))
                    .context_menu(move |mut menu, _, _| {
                        if is_folder {
                            let (c, i, n) = (collection.clone(), id.clone(), name.clone());
                            menu = entry(menu, &app, "Run", move |a, window, cx| {
                                a.open_runner(c.clone(), Some(i.clone()), n.clone(), window, cx);
                            });
                            let (c, i, n) = (collection.clone(), id.clone(), name.clone());
                            menu = entry(menu, &app, "Load test", move |a, window, cx| {
                                let kind = ToolKind::Load { collection: c.clone(), item: Some(i.clone()) };
                                a.open_tool(kind, &n, window, cx);
                            });
                            let (c, i) = (collection.clone(), id.clone());
                            menu = entry(menu, &app, "Edit", move |a, _, _| {
                                a.send(Command::OpenParent { collection: c.clone(), folder: Some(i.clone()) });
                            });
                            for (label, item) in [
                                ("Add request", json!({"name": "New request", "request": {"method": "GET", "header": [], "url": ""}})),
                                ("Add folder", json!({"name": "New folder", "item": []})),
                            ] {
                                let (collection, folder) = (collection.clone(), id.clone());
                                menu = entry(menu, &app, label, move |a, _, _| {
                                    a.open.insert(folder.clone());
                                    a.send(Command::Add { collection: collection.clone(), folder: Some(folder.clone()), item: item.clone(), tab: None });
                                });
                            }
                        }
                        let (i, n) = (id.clone(), name.clone());
                        menu = entry(menu, &app, "Rename", move |a, window, cx| {
                            let id = i.clone();
                            a.ask_name("Rename", &n, window, cx, move |a, name, cx| {
                                a.renamed(&id, &name, cx);
                                a.send(Command::Rename { id: id.clone(), name });
                            });
                        });
                        let i = id.clone();
                        menu = entry(menu, &app, "Duplicate", move |a, _, _| a.send(Command::Duplicate(i.clone())));
                        let (i, n) = (id.clone(), name.clone());
                        entry(menu, &app, "Delete", move |a, window, cx| {
                            let id = i.clone();
                            a.confirm(format!("Delete “{n}”?"), "Delete", window, cx, move |a, _, _| {
                                a.send(Command::Delete(id.clone()));
                            });
                        })
                    })
                    .into_any_element()
            }
        }
    }

    fn render_environment_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let environment = &self.environments[index];
        let (id, name) = (environment.id.clone(), environment.name.clone());
        let app = cx.entity().downgrade();
        let clicked = id.clone();
        row(("side", index), format!("Environment {name}"), 0, cx)
            .test_support()
            .child(div().truncate().child(name.clone()))
            .on_click(cx.listener(move |this, _, _, _| {
                this.send(Command::OpenEnvironment(clicked.clone()))
            }))
            .context_menu(move |menu, _, _| {
                let i = id.clone();
                let menu = entry(menu, &app, "Use", move |a, _, cx| {
                    a.set_environment(Some(i.clone()), cx)
                });
                let (i, n) = (id.clone(), name.clone());
                let menu = entry(menu, &app, "Export", move |a, window, cx| {
                    let id = i.clone();
                    a.ask_path(
                        &format!("{n}.postman_environment.json"),
                        window,
                        cx,
                        move |a, path| {
                            a.send(Command::ExportEnvironment {
                                id: id.clone(),
                                path,
                            });
                        },
                    );
                });
                let (i, n) = (id.clone(), name.clone());
                entry(menu, &app, "Delete", move |a, window, cx| {
                    let id = i.clone();
                    a.confirm(
                        format!("Delete the environment “{n}”?"),
                        "Delete",
                        window,
                        cx,
                        move |a, _, _| {
                            a.send(Command::DeleteEnvironment(id.clone()));
                        },
                    );
                })
            })
            .into_any_element()
    }

    fn render_history_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let entry = &self.history[index];
        let (status, color) = match entry.status {
            Some(s) if s < 400 => (s.to_string(), cx.theme().success),
            Some(s) => (s.to_string(), cx.theme().danger),
            None => ("failed".into(), cx.theme().danger),
        };
        row(
            ("side", index),
            format!("{} {}", entry.method, entry.url),
            0,
            cx,
        )
        .test_support()
        .child(
            div()
                .w(px(44.))
                .flex_none()
                .text_size(px(10.))
                .text_color(method_color(&entry.method, cx))
                .child(entry.method.clone()),
        )
        .child(div().flex_1().min_w_0().truncate().child(entry.url.clone()))
        .child(div().text_xs().text_color(color).child(status))
        .on_click(cx.listener(move |this, _, window, cx| {
            if let Some(entry) = this.history.get(index) {
                let draft = Draft::from_item(&entry.request);
                this.open_request(None, draft, window, cx);
            }
        }))
        .into_any_element()
    }

    pub(crate) fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let side = |id: &'static str, label: &'static str, side: Side, cx: &mut Context<Self>| {
            tab_button(id, label, self.side == side)
                .xsmall()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.side = side;
                    cx.notify();
                }))
        };
        let rows = match self.side {
            Side::Collections => visible_rows(&self.collections, &self.closed, &self.open),
            _ => vec![],
        };
        let (count, empty) = match self.side {
            Side::Collections => (rows.len(), "Import a collection or create one with +"),
            Side::Environments => (self.environments.len(), "Create an environment with +"),
            Side::History => (self.history.len(), "Sent requests appear here"),
        };
        let kind = self.side;
        let list = uniform_list(
            "side-rows",
            count,
            cx.processor(
                move |this: &mut Self, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|i| match kind {
                            Side::Collections => this.render_side_row(i, rows[i], cx),
                            Side::Environments => this.render_environment_row(i, cx),
                            Side::History => this.render_history_row(i, cx),
                        })
                        .collect::<Vec<_>>()
                },
            ),
        );
        let add = match kind {
            Side::History => action_button("clear-history", IconName::Trash, "Clear history")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.confirm(
                        "Delete the whole history?".into(),
                        "Delete",
                        window,
                        cx,
                        |a, _, _| {
                            a.send(Command::ClearHistory);
                        },
                    );
                })),
            _ => action_button("add", IconName::Plus, "Create").on_click(cx.listener(
                move |this, _, window, cx| {
                    let title = if kind == Side::Collections {
                        "New collection"
                    } else {
                        "New environment"
                    };
                    this.ask_name(title, "", window, cx, move |a, name, _| {
                        a.send(match kind {
                            Side::Collections => Command::AddCollection(name),
                            _ => Command::AddEnvironment(name),
                        });
                    });
                },
            )),
        };
        let theme = cx.theme();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.sidebar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_1()
                    .h(px(34.))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(side(
                        "side-collections",
                        "Collections",
                        Side::Collections,
                        cx,
                    ))
                    .child(side(
                        "side-environments",
                        "Environments",
                        Side::Environments,
                        cx,
                    ))
                    .child(side("side-history", "History", Side::History, cx))
                    .child(div().flex_1())
                    .child(add),
            )
            .when(count == 0, |d| {
                d.child(
                    div()
                        .p_3()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(empty),
                )
            })
            .child(list.track_scroll(&self.side_scroll).flex_1())
            .into_any_element()
    }
}
