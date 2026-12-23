//! Dialogs: names, confirmations, import, saving, settings and search.

use crate::{
    action_button,
    app::{Content, Harkara},
    method_color,
    request::RequestTab,
    NextVariable, PreviousVariable,
};
use gpui_kit::{
    assets::IconName,
    base::TestSupportExt,
    component::{
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState},
        menu::{DropdownMenu, PopupMenuItem},
        ActiveTheme, Disableable, Selectable, Sizable, WindowExt,
    },
    div,
    prelude::*,
    px, uniform_list, App, ClipboardItem, Context, Entity, EventEmitter, Focusable,
    PathPromptOptions, SharedString, Subscription, Window,
};
use harkara_desk::{backend::Command, draft::Draft, folders::Side};
use harkara_formats::{
    code::{generate, Language},
    Report,
};
use harkara_model::Request;
use harkara_store::{Kind, SearchHit};
use serde_json::{json, Value};
use std::{cell::Cell, path::PathBuf, rc::Rc};

/// A dialog title that screen readers and tests can find.
fn title(text: impl Into<SharedString>) -> impl IntoElement {
    let text = text.into();
    div()
        .id("dialog-title")
        .test_support()
        .aria_label(text.clone())
        .child(text)
}

/// Focuses an input the first time a dialog is drawn.
fn focus_once(input: &Entity<InputState>, first: &Cell<bool>, window: &mut Window, cx: &mut App) {
    if first.replace(false) {
        input.focus_handle(cx).focus(window, cx);
    }
}

impl Harkara {
    pub(crate) fn ask_name(
        &mut self,
        heading: &'static str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl Fn(&mut Self, String, &mut Context<Self>) + 'static,
    ) {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Name")
                .default_value(value.to_owned())
        });
        let (app, first, done) = (cx.entity().downgrade(), Cell::new(true), Rc::new(done));
        window.open_dialog(cx, move |dialog, window, cx| {
            focus_once(&input, &first, window, cx);
            let (app, name_input, done) = (app.clone(), input.clone(), done.clone());
            let accept = Rc::new(move |window: &mut Window, cx: &mut App| {
                let name = name_input.read(cx).value().trim().to_owned();
                if !name.is_empty() {
                    let _ = app.update(cx, |a, cx| done(a, name, cx));
                    window.close_dialog(cx);
                }
            });
            let ok = accept.clone();
            dialog
                .title(title(heading))
                .w(px(420.))
                .child(Input::new(&input).id("dialog-name").aria_label("Name"))
                .on_ok(move |_, window, cx| {
                    accept(window, cx);
                    false
                })
                .footer(
                    div().flex().justify_end().child(
                        Button::new("dialog-ok")
                            .primary()
                            .label("OK")
                            .on_click(move |_, window, cx| ok(window, cx)),
                    ),
                )
        });
    }

    pub(crate) fn confirm(
        &mut self,
        question: String,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (app, done) = (cx.entity().downgrade(), Rc::new(done));
        window.open_dialog(cx, move |dialog, _, _| {
            let (app, done) = (app.clone(), done.clone());
            dialog.title(title(question.clone())).w(px(440.)).footer(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("dialog-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(Button::new("dialog-ok").danger().label(action).on_click(
                        move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = app.update(cx, |a, cx| done(a, window, cx));
                        },
                    )),
            )
        });
    }

    pub(crate) fn confirm_close(
        &mut self,
        tab: u64,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let question = format!("Close “{name}” without saving your changes?");
        self.confirm(
            question,
            "Discard changes",
            window,
            cx,
            move |a, window, cx| a.close_by_id(tab, window, cx),
        );
    }

    pub(crate) fn ask_path(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, PathBuf) + 'static,
    ) {
        let folder = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let name = name.replace(['/', '\\', ':'], "-");
        let path = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = path.await {
                let _ = this.update(cx, |this, _| done(this, path));
            }
        })
        .detach();
    }

    /// Keeps an open tab in step with a rename in the sidebar.
    pub(crate) fn renamed(&mut self, id: &str, name: &str, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            if let Content::Request(request) = &tab.content {
                request.update(cx, |t, cx| {
                    if t.item_id.as_deref() == Some(id) {
                        t.draft.rename_saved(name);
                        cx.notify();
                    }
                });
            }
        }
    }

    pub(crate) fn ask_where_to_save(
        &mut self,
        tab: u64,
        request: Entity<RequestTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.collections.is_empty() {
            window.push_notification("Create a collection first, with + in the sidebar", cx);
            return;
        }
        let name = request.read(cx).title();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Name")
                .default_value(name)
        });
        let mut places: Vec<(String, Option<String>, String)> = vec![];
        for tree in &self.collections {
            places.push((tree.id.clone(), None, tree.name.clone()));
            let mut path = vec![tree.name.clone()];
            for row in tree.rows.iter().filter(|r| r.kind == Kind::Folder) {
                path.truncate(row.depth + 1);
                path.push(row.name.clone());
                places.push((tree.id.clone(), Some(row.id.clone()), path.join(" / ")));
            }
        }
        let (app, first, places) = (cx.entity().downgrade(), Cell::new(true), Rc::new(places));
        window.open_dialog(cx, move |dialog, window, cx| {
            focus_once(&input, &first, window, cx);
            let (app, places, request, name) =
                (app.clone(), places.clone(), request.clone(), input.clone());
            let hover = cx.theme().list_hover;
            let list = uniform_list("places", places.len(), move |range, _, _| {
                range
                    .map(|i| {
                        let (collection, folder, path) = places[i].clone();
                        let (app, request, name) = (app.clone(), request.clone(), name.clone());
                        div()
                            .id(("place", i))
                            .test_support()
                            .role(gpui_kit::Role::Button)
                            .aria_label(SharedString::from(format!("Save in {path}")))
                            .px_2()
                            .h(px(28.))
                            .flex()
                            .items_center()
                            .hover(move |d| d.bg(hover))
                            .child(path)
                            .on_click(move |_, window, cx| {
                                let name = name.read(cx).value().trim().to_owned();
                                let item = request.update(cx, |t, cx| {
                                    t.draft.name = name;
                                    cx.notify();
                                    t.draft.to_item()
                                });
                                let command = Command::Add {
                                    collection: collection.clone(),
                                    folder: folder.clone(),
                                    item,
                                    tab: Some(tab),
                                };
                                let _ = app.update(cx, |a, _| a.send(command));
                                window.close_dialog(cx);
                            })
                    })
                    .collect()
            });
            dialog
                .title(title("Save request"))
                .w(px(480.))
                .child(
                    Input::new(&input)
                        .id("save-name")
                        .aria_label("Request name"),
                )
                .child(div().pt_2().text_xs().child("Choose where to save it"))
                .child(div().h(px(240.)).child(list.size_full()))
        });
    }

    pub(crate) fn ask_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Paste a collection, an environment or a cURL command")
        });
        let app = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let (files, pasted, input) = (app.clone(), app.clone(), text.clone());
            let folder = app.clone();
            dialog
                .title(title("Import"))
                .w(px(560.))
                .child(
                    Textarea::new(&text)
                        .aria_label("Text to import")
                        .h(px(200.)),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("import-folder")
                                .label("Open a folder")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = folder.update(cx, |a, cx| a.import_folder(window, cx));
                                }),
                        )
                        .child(Button::new("import-files").label("Choose files").on_click(
                            move |_, window, cx| {
                                window.close_dialog(cx);
                                let _ = files.update(cx, |a, cx| a.import_files(window, cx));
                            },
                        ))
                        .child(
                            Button::new("import-text")
                                .primary()
                                .label("Import text")
                                .on_click(move |_, window, cx| {
                                    let text = input.read(cx).value().to_string();
                                    window.close_dialog(cx);
                                    let _ =
                                        pasted.update(cx, |a, cx| a.import_text(text, window, cx));
                                }),
                        ),
                )
        });
    }

    fn import_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let mut draft = Draft::from_item(&Value::Null);
        if draft.paste(&text) {
            self.open_request(None, draft, window, cx);
        } else {
            self.import(text);
        }
    }

    /// Asks whose version to keep of files that changed on both sides.
    pub(crate) fn ask_side(
        &mut self,
        collection: String,
        name: String,
        files: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let app = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let choice = |id: &'static str, label: &'static str, side: Side| {
                let (app, collection) = (app.clone(), collection.clone());
                Button::new(id).label(label).on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let collection = collection.clone();
                    let command = Command::SettleConflict { collection, side };
                    let _ = app.update(cx, |a, _| a.send(command));
                })
            };
            let muted = cx.theme().muted_foreground;
            let list = files.iter().map(|f| div().truncate().child(f.clone()));
            dialog
                .title(title(format!("“{name}” changed here and in its folder")))
                .w(px(560.))
                .child("Which version of these files do you want to keep?")
                .child(
                    div()
                        .id("conflict-files")
                        .py_2()
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .text_sm()
                        .text_color(muted)
                        .children(list),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(choice(
                            "keep-folder",
                            "Use the folder's version",
                            Side::Folder,
                        ))
                        .child(choice("keep-mine", "Keep mine", Side::Mine)),
                )
        });
    }

    fn import_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let _ = this.update(cx, |this, _| {
                    paths.into_iter().for_each(|p| this.open_folder(p));
                });
            }
        })
        .detach();
    }

    fn import_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Import".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            for path in paths {
                let name = path.display().to_string();
                let text = cx
                    .background_spawn(async move { std::fs::read_to_string(path) })
                    .await;
                let _ = this.update_in(cx, |this, window, cx| match text {
                    Ok(text) => this.import(text),
                    Err(e) => window.push_notification(format!("Could not read {name}: {e}"), cx),
                });
            }
        })
        .detach();
    }

    pub(crate) fn show_report(
        &mut self,
        heading: String,
        summary: String,
        report: Report,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let report = Rc::new(report);
        window.open_dialog(cx, move |dialog, _, cx| {
            let muted = cx.theme().muted_foreground;
            let lines = report.clone();
            let list = uniform_list("warnings", report.warnings.len(), move |range, _, _| {
                range
                    .map(|i| {
                        let w = &lines.warnings[i];
                        div()
                            .h(px(40.))
                            .child(div().truncate().child(w.message.clone()))
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(w.path.clone()),
                            )
                    })
                    .collect()
            });
            dialog
                .title(title(heading.clone()))
                .w(px(560.))
                .child(summary.clone())
                .child(div().h(px(280.)).child(list.size_full()))
        });
    }

    /// Shows a request as source code in a language of choice.
    pub(crate) fn open_code(
        &mut self,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = Rc::new(Cell::new(self.language));
        let editor = cx.new(|cx| EditorState::new(window, cx).line_number(true));
        let request = Rc::new(request);
        let app = cx.entity();
        let show = {
            let (editor, language) = (editor.clone(), language.clone());
            Rc::new(move |new: Language, window: &mut Window, cx: &mut App| {
                language.set(new);
                app.update(cx, |app, _| app.language = new);
                let code = generate(new, &request);
                editor.update(cx, |e, cx| {
                    e.set_highlighter(new.highlighter(), cx);
                    e.set_value(code, window, cx);
                });
            })
        };
        let first = show.clone();
        let start = self.language;
        window.defer(cx, move |window, cx| first(start, window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            let current = language.get();
            let label = Language::ALL.iter().find(|(l, _)| *l == current);
            let show = show.clone();
            let menu = Button::new("code-language")
                .small()
                .label(label.map_or("", |(_, name)| name))
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    for (language, name) in Language::ALL {
                        let show = show.clone();
                        menu = menu.item(
                            PopupMenuItem::new(name)
                                .on_click(move |_, window, cx| show(language, window, cx)),
                        );
                    }
                    menu
                });
            let text = editor.clone();
            let copy =
                Button::new("copy-code")
                    .small()
                    .label("Copy")
                    .on_click(move |_, window, cx| {
                        let code = text.read(cx).value().to_string();
                        cx.write_to_clipboard(ClipboardItem::new_string(code));
                        window.push_notification("Copied", cx);
                    });
            dialog
                .title(title("Request as code"))
                .w(px(760.))
                .child(div().flex().justify_between().child(menu).child(copy))
                .child(
                    div()
                        .h(px(380.))
                        .child(Editor::new(&editor).disabled(true).h_full()),
                )
        });
    }

    pub(crate) fn open_cookies(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send(Command::ListCookies);
        let app = cx.entity();
        let domain = cx.new(|cx| InputState::new(window, cx).placeholder("api.example.com"));
        let text = cx.new(|cx| InputState::new(window, cx).placeholder("name=value; Path=/"));
        window.open_dialog(cx, move |dialog, _, cx| {
            let muted = cx.theme().muted_foreground;
            let cookies = app.read(cx).cookies.clone();
            let none = cookies.is_empty();
            let rows = cookies.into_iter().enumerate().map(|(i, c)| {
                let app = app.clone();
                let label = format!("Remove {} of {}", c.name, c.domain);
                let line =
                    SharedString::from(format!("{}{} {}={}", c.domain, c.path, c.name, c.value));
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id(("cookie", i))
                            .test_support()
                            .aria_label(line.clone())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(line),
                    )
                    .child(
                        action_button(("cookie-remove", i), IconName::Trash, label).on_click(
                            move |_, _, cx| {
                                app.read(cx).send(Command::RemoveCookie {
                                    domain: c.domain.clone(),
                                    path: c.path.clone(),
                                    name: c.name.clone(),
                                });
                            },
                        ),
                    )
            });
            let (adding, clearing) = (app.clone(), app.clone());
            let (domain_input, text_input) = (domain.clone(), text.clone());
            let add =
                Button::new("cookie-add")
                    .primary()
                    .label("Save")
                    .on_click(move |_, window, cx| {
                        let domain = domain_input.read(cx).value().trim().to_owned();
                        let cookie = text_input.read(cx).value().trim().to_owned();
                        if domain.is_empty() || cookie.is_empty() {
                            return;
                        }
                        adding.read(cx).send(Command::SetCookie { domain, cookie });
                        text_input.update(cx, |s, cx| s.set_value("", window, cx));
                    });
            let clear = Button::new("clear-cookies")
                .label("Remove all")
                .disabled(none)
                .on_click(move |_, _, cx| clearing.read(cx).send(Command::ClearCookies));
            dialog.title(title("Cookies")).w(px(620.)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().w(px(200.)).child(
                                Input::new(&domain).id("cookie-domain").aria_label("Domain"),
                            ))
                            .child(
                                div().flex_1().child(
                                    Input::new(&text).id("cookie-text").aria_label("Cookie"),
                                ),
                            )
                            .child(add),
                    )
                    .when(none, |d| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .child("There are no cookies."),
                        )
                    })
                    .child(
                        div()
                            .id("cookie-list")
                            .max_h(px(320.))
                            .overflow_y_scroll()
                            .children(rows),
                    )
                    .child(div().flex().justify_end().child(clear)),
            )
        });
    }

    pub(crate) fn open_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let app = cx.entity();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let secret = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Secret")
                .masked(true)
        });
        window.open_dialog(cx, move |dialog, _, cx| {
            let this = app.read(cx);
            let muted = cx.theme().muted_foreground;
            let secrets = this.secrets.iter().enumerate().map(|(i, name)| {
                let (app, removed) = (app.clone(), name.clone());
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().truncate().child(name.clone()))
                    .child(
                        action_button(("vault-remove", i), IconName::Trash, format!("Remove {name}"))
                            .on_click(move |_, _, cx| {
                                let name = removed.clone();
                                app.read(cx).send(Command::SetSecret { name, secret: None });
                            }),
                    )
            });
            let allowed = this.settings["vaultCollections"].clone();
            let collections = this.collections.iter().enumerate().map(|(i, c)| {
                let (app, id) = (app.clone(), json!(c.id));
                let list = allowed.as_array().cloned().unwrap_or_default();
                Checkbox::new(("vault-collection", i))
                    .label(c.name.clone())
                    .checked(list.contains(&id))
                    .on_click(move |on: &bool, _, cx| {
                        let mut list = list.clone();
                        list.retain(|c| *c != id);
                        if *on {
                            list.push(id.clone());
                        }
                        app.update(cx, |a, cx| a.change_setting("vaultCollections", json!(list), cx));
                    })
            });
            let (app, name_input, secret_input) = (app.clone(), name.clone(), secret.clone());
            let add = Button::new("vault-add").primary().label("Save").on_click(
                move |_, window, cx| {
                    let name = name_input.read(cx).value().trim().to_owned();
                    let secret = secret_input.read(cx).value().to_string();
                    if name.is_empty() || secret.is_empty() {
                        return;
                    }
                    let secret = Some(secret.as_str().into());
                    app.read(cx).send(Command::SetSecret { name, secret });
                    for input in [&name_input, &secret_input] {
                        input.update(cx, |s, cx| s.set_value("", window, cx));
                    }
                },
            );
            let field = |input: &Entity<InputState>, id: &'static str, label: &'static str| {
                div().flex_1().child(Input::new(input).id(id).aria_label(label))
            };
            dialog
                .title(title("Vault"))
                .w(px(560.))
                .child(div().flex().flex_col().gap_3()
                .child(
                    div().text_sm().text_color(muted).child(
                        "Secrets are encrypted, stay on this computer and are never exported. Use one with {{vault:name}}.",
                    ),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(field(&name, "vault-name", "Name"))
                        .child(field(&secret, "vault-secret", "Secret"))
                        .child(add),
                )
                .child(
                    div()
                        .id("vault-list")
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .children(secrets),
                )
                .child(div().font_weight(gpui_kit::FontWeight::SEMIBOLD).child("Collections that may use the vault"))
                .child(
                    div()
                        .id("vault-collections")
                        .flex()
                        .flex_col()
                        .gap_1()
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .children(collections),
                ))
        });
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let app = cx.entity();
        let timeout = self.settings["timeoutMs"].as_u64().filter(|n| *n > 0);
        let input = cx.new(|cx| {
            let state = InputState::new(window, cx).placeholder("No limit");
            state.default_value(timeout.map(|n| n.to_string()).unwrap_or_default())
        });
        let changes = Rc::new(cx.subscribe(&input, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let ms: u64 = input.read(cx).value().trim().parse().unwrap_or(0);
                this.change_setting("timeoutMs", json!(ms), cx);
            }
        }));
        let field = |hint: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint))
        };
        let certificate = [
            ("cert-host", "Host", field("api.example.com", window, cx)),
            (
                "cert-file",
                "Certificate file",
                field("/path/client.pem or .pfx", window, cx),
            ),
            ("cert-key", "Key file", field("/path/key.pem", window, cx)),
        ];
        let ca = self.settings["extraCa"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let ca = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("/path/ca.pem")
                .default_value(ca)
        });
        let ca_changes = Rc::new(cx.subscribe(&ca, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let path = input.read(cx).value().trim().to_owned();
                this.change_setting("extraCa", path.into(), cx);
            }
        }));
        let domains = self.settings["cookieDomains"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let domains = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("example.com, api.test")
                .default_value(domains)
        });
        let domain_changes = Rc::new(cx.subscribe(&domains, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let list = input.read(cx).value().to_string();
                this.change_setting("cookieDomains", list.into(), cx);
            }
        }));
        window.open_dialog(cx, move |dialog, _, cx| {
            let _ = (&ca_changes, &domain_changes);
            // The subscription lives as long as the dialog.
            let _ = &changes;
            let settings = app.read(cx).settings.clone();
            let toggle = |id: &'static str, key: &'static str, label: &'static str| {
                let app = app.clone();
                Checkbox::new(id)
                    .label(label)
                    .checked(settings[key] != false)
                    .on_click(move |on: &bool, _, cx| {
                        let on = *on;
                        app.update(cx, |a, cx| a.change_setting(key, on.into(), cx));
                    })
            };
            let layout = {
                let app = app.clone();
                Checkbox::new("side-by-side")
                    .label("Response beside the request")
                    .checked(settings["sideBySide"] == true)
                    .on_click(move |on: &bool, window, cx| {
                        let on = *on;
                        app.update(cx, |a, cx| {
                            a.change_setting("sideBySide", on.into(), cx);
                            a.apply_theme(window, cx);
                        });
                    })
            };
            let theme = settings["theme"].as_str().unwrap_or("system").to_owned();
            let themes = [("system", "System"), ("light", "Light"), ("dark", "Dark")].map(
                |(value, label)| {
                    let app = app.clone();
                    Button::new(value)
                        .small()
                        .label(label)
                        .selected(theme == value)
                        .on_click(move |_, window, cx| {
                            app.update(cx, |a, cx| {
                                a.change_setting("theme", value.into(), cx);
                                a.apply_theme(window, cx);
                            });
                        })
                },
            );
            let known = settings["clientCertificates"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let certificates = known.iter().enumerate().map(|(i, c)| {
                let (app, host) = (app.clone(), c["host"].as_str().unwrap_or_default());
                let mut rest = known.clone();
                rest.remove(i);
                let file = c["cert"].as_str().unwrap_or_default();
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().truncate().child(format!("{host}: {file}")))
                    .child(
                        action_button(
                            ("cert-remove", i),
                            IconName::Trash,
                            format!("Remove {host}"),
                        )
                        .on_click(move |_, _, cx| {
                            let rest = json!(rest);
                            app.update(cx, |a, cx| {
                                a.change_setting("clientCertificates", rest, cx)
                            });
                        }),
                    )
            });
            let certificates: Vec<_> = certificates.collect();
            let inputs = certificate.iter().map(|(id, label, input)| {
                div()
                    .flex_1()
                    .child(Input::new(input).small().id(*id).aria_label(*label))
            });
            let inputs: Vec<_> = inputs.collect();
            let (adder, typed) = (app.clone(), certificate.clone());
            let add =
                Button::new("cert-add")
                    .small()
                    .label("Add")
                    .on_click(move |_, window, cx| {
                        let [host, cert, key] =
                            [0, 1, 2].map(|i: usize| typed[i].2.read(cx).value().trim().to_owned());
                        if host.is_empty() || cert.is_empty() {
                            return;
                        }
                        let mut all = known.clone();
                        all.push(json!({"host": host, "cert": cert, "key": key}));
                        adder.update(cx, |a, cx| {
                            a.change_setting("clientCertificates", json!(all), cx)
                        });
                        for (.., input) in &typed {
                            input.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                    });
            dialog.title(title("Settings")).w(px(640.)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(toggle(
                        "verify-tls",
                        "verifyTls",
                        "Verify server certificates",
                    ))
                    .child(toggle(
                        "follow-redirects",
                        "followRedirects",
                        "Follow redirects",
                    ))
                    .child(layout)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child("Request timeout in milliseconds")
                            .child(
                                div().w(px(140.)).child(
                                    Input::new(&input).small().aria_label("Request timeout"),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child("Extra CA certificates")
                            .child(
                                div().flex_1().child(
                                    Input::new(&ca)
                                        .small()
                                        .id("extra-ca")
                                        .aria_label("Extra CA certificates"),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child("Cookie domains for scripts")
                            .child(
                                div().flex_1().child(
                                    Input::new(&domains)
                                        .small()
                                        .id("cookie-domains")
                                        .aria_label("Cookie domains for scripts"),
                                ),
                            ),
                    )
                    .child("Client certificates")
                    .children(certificates)
                    .child(div().flex().gap_2().children(inputs).child(add))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child("Theme")
                            .children(themes),
                    ),
            )
        });
    }

    pub(crate) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            return;
        }
        let palette = cx.new(|cx| Palette::new(window, cx));
        cx.subscribe_in(&palette, window, |this, _, event, window, cx| match event {
            PaletteEvent::Query(text) => this.send(Command::Search(text.clone())),
            PaletteEvent::Open(hit) => {
                window.close_dialog(cx);
                this.palette = None;
                match hit.kind {
                    Kind::Request => this.send(Command::Open(hit.id.clone())),
                    Kind::Folder => this.reveal(hit, cx),
                }
            }
        })
        .detach();
        self.palette = Some(palette.clone());
        let (first, app) = (Cell::new(true), cx.entity().downgrade());
        window.open_dialog(cx, move |dialog, window, cx| {
            let input = palette.read(cx).input.clone();
            focus_once(&input, &first, window, cx);
            let app = app.clone();
            dialog
                .title(title("Search"))
                .w(px(620.))
                .child(palette.clone())
                .on_close(move |_, _, cx| {
                    let _ = app.update(cx, |a, _| a.palette = None);
                })
        });
    }

    /// Opens every folder around a found folder.
    fn reveal(&mut self, hit: &SearchHit, cx: &mut Context<Self>) {
        self.side = crate::app::Side::Collections;
        self.closed.remove(&hit.collection);
        if let Some(tree) = self.collections.iter().find(|t| t.id == hit.collection) {
            let mut next = Some(hit.id.clone());
            while let Some(id) = next {
                next = tree
                    .rows
                    .iter()
                    .find(|r| r.id == id)
                    .and_then(|r| r.parent.clone());
                self.open.insert(id);
            }
        }
        cx.notify();
    }
}

pub(crate) enum PaletteEvent {
    Query(String),
    Open(SearchHit),
}

/// The Ctrl+K search.
pub(crate) struct Palette {
    input: Entity<InputState>,
    hits: Vec<SearchHit>,
    selected: usize,
    _changes: Subscription,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search names, URLs and bodies"));
        let changes = cx.subscribe(&input, |this, input, event, cx| match event {
            InputEvent::Change => cx.emit(PaletteEvent::Query(input.read(cx).value().to_string())),
            InputEvent::PressEnter { .. } => this.accept(this.selected, cx),
            _ => {}
        });
        Self {
            input,
            hits: vec![],
            selected: 0,
            _changes: changes,
        }
    }

    pub(crate) fn show(&mut self, text: &str, hits: Vec<SearchHit>, cx: &mut Context<Self>) {
        // Answers to older questions are ignored.
        if self.input.read(cx).value() == *text {
            self.hits = hits;
            self.selected = 0;
            cx.notify();
        }
    }

    fn accept(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(hit) = self.hits.get(index) {
            cx.emit(PaletteEvent::Open(hit.clone()));
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if !self.hits.is_empty() {
            self.selected =
                (self.selected as isize + by).rem_euclid(self.hits.len() as isize) as usize;
            cx.notify();
        }
    }
}

impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.hits.iter().enumerate().map(|(i, hit)| {
            div()
                .id(("hit", i))
                .test_support()
                .aria_label(SharedString::from(format!("Result {}", hit.name)))
                .flex()
                .gap_2()
                .px_2()
                .h(px(28.))
                .items_center()
                .when(i == self.selected, |d| d.bg(cx.theme().accent))
                .child(
                    div()
                        .w(px(56.))
                        .text_xs()
                        .text_color(method_color(&hit.method, cx))
                        .child(if hit.kind == Kind::Folder {
                            "Folder".into()
                        } else {
                            hit.method.clone()
                        }),
                )
                .child(div().truncate().child(hit.name.clone()))
                .on_click(cx.listener(move |this, _, _, cx| this.accept(i, cx)))
        });
        let rows: Vec<_> = rows.collect();
        let empty = rows.is_empty() && !self.input.read(cx).value().is_empty();
        div()
            .key_context("VariableMenu")
            .on_action(cx.listener(|this, _: &NextVariable, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousVariable, _, cx| this.step(-1, cx)))
            .on_action(
                cx.listener(|this, _: &crate::AcceptVariable, _, cx| {
                    this.accept(this.selected, cx)
                }),
            )
            .child(Input::new(&self.input).aria_label("Search requests"))
            .child(
                div()
                    .id("hits")
                    .h(px(320.))
                    .pt_2()
                    .overflow_y_scroll()
                    .children(rows)
                    .when(empty, |d| {
                        d.child(
                            div()
                                .p_2()
                                .text_color(cx.theme().muted_foreground)
                                .child("Nothing found"),
                        )
                    }),
            )
    }
}
