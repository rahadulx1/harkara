//! Drives the real window with clicks and keys against a real server.

use echo_server::{start, Log};
use gpui_kit::{
    base::Root,
    px, size,
    test::{TestEventExt, TestQueryExt, TestWindowExt},
    App, AppContext, Entity, MouseButton, TestAppContext, Window, WindowHandle,
};
use harkara_app::{Harkara, Launch};
use serde_json::json;
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn shortcut(keys: &str) -> String {
    let key = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    keys.replace("secondary", key)
}

struct Ui<'a> {
    cx: &'a mut TestAppContext,
    window: WindowHandle<Root>,
    app: Entity<Harkara>,
}

impl<'a> Ui<'a> {
    fn open(cx: &'a mut TestAppContext, dir: &Path) -> Self {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            harkara_app::init(cx);
        });
        let mut app = None;
        let launch = Launch {
            database: dir.join("h.db"),
            keys: Box::new(harkara_store::MemoryKey::default()),
        };
        let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
            let view = cx.new(|cx| Harkara::new(launch, window, cx));
            app = Some(view.clone());
            Root::new(view, window, cx)
        });
        let mut ui = Self {
            cx,
            window,
            app: app.unwrap(),
        };
        ui.until("the window is ready", |w, _| w.try_find("send").is_some());
        ui
    }

    fn act<R>(&mut self, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let out = self.cx.update_window(self.window.into(), |_, w, cx| {
            w.render_frame(cx);
            let out = f(w, cx);
            w.render_frame(cx);
            out
        });
        self.cx.run_until_parked();
        out.unwrap()
    }

    /// The backend runs in real time, so this waits in real time too.
    fn until(&mut self, what: &str, mut ready: impl FnMut(&mut Window, &mut App) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !self.act(&mut ready) {
            assert!(Instant::now() < end, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn click(&mut self, id: &'static str) {
        self.act(|w, cx| w.click(id, cx));
    }

    fn mouse(&mut self, label: &str, button: MouseButton) {
        self.act(|w, cx| {
            let at = w.find_by_label(label).bounds().center();
            w.pointer_move(at, None, cx);
            w.pointer_down(at, button, cx);
            w.pointer_up(at, button, cx);
        });
    }

    fn drag(&mut self, from: &str, to: &str) {
        let held = Some(MouseButton::Left);
        let at = |w: &Window, label: &str| w.find_by_label(label).bounds().center();
        self.act(|w, cx| {
            let from = at(w, from);
            w.pointer_move(from, None, cx);
            w.pointer_down(from, MouseButton::Left, cx);
            w.pointer_move(from + gpui_kit::point(px(6.), px(6.)), held, cx);
        });
        self.act(|w, cx| {
            let to = at(w, to);
            w.pointer_move(to, held, cx);
            w.pointer_up(to, MouseButton::Left, cx);
        });
    }

    fn click_label(&mut self, label: &str) {
        self.mouse(label, MouseButton::Left);
    }

    fn press(&mut self, key: &str) {
        self.act(|w, cx| w.press(&shortcut(key), cx));
    }

    /// Replaces the text of an input.
    fn fill(&mut self, id: &'static str, text: &str) {
        self.act(|w, cx| {
            w.click(id, cx);
            w.press(&shortcut("secondary-a"), cx);
            w.press("backspace", cx);
            w.input(text, cx);
        });
    }

    fn value(&mut self, id: &'static str) -> String {
        self.act(|w, _| w.find(id).value().unwrap_or_default().to_owned())
    }

    fn has(&mut self, label: &str) -> bool {
        self.act(|w, _| !w.find_all_by_label(label).is_empty())
    }

    fn wait_for(&mut self, label: &str) {
        self.until(label, |w, _| !w.find_all_by_label(label).is_empty());
    }

    fn send(&mut self) {
        self.click("send");
        self.until("the response arrives", |w, _| {
            w.try_find("status").is_some()
        });
    }

    fn import(&mut self, value: serde_json::Value) {
        let app = self.app.clone();
        self.act(|_, cx| app.update(cx, |a, _| a.import(value.to_string())));
    }
}

fn server() -> (tokio::runtime::Runtime, String, Log) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (host, log) = runtime.block_on(start());
    (runtime, host, log)
}

fn collection(host: &str) -> serde_json::Value {
    json!({"info": {"name": "Shop", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
        "variable": [{"key": "base", "value": format!("http://{host}")}],
        "item": [
            {"name": "Users", "item": [{"name": "List users", "request": {"method": "GET", "url": "{{base}}/users?page=1"},
                "event": [{"listen": "test", "script": {"exec": ["pm.test('is ok', () => pm.response.to.have.status(200)); pm.test('is bad', () => pm.expect(1).to.eql(2)); console.log('from script')"]}}]}]},
            {"name": "Create order", "request": {"method": "POST", "url": "{{base}}/orders"}}]})
}

#[gpui_kit::test]
fn a_typed_request_is_sent_and_its_response_shown(cx: &mut TestAppContext) {
    let (_rt, host, log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.fill("url", &format!("http://{host}/hello?a=1"));
    ui.press("enter");
    ui.until("the response arrives", |w, _| {
        w.try_find("status").is_some()
    });
    ui.act(|w, _| assert_eq!(w.find("status").label(), Some("Status 200 OK")));
    assert_eq!(log.lock().unwrap()[0].path, "/hello?a=1");
    let body = ui.act(|w, _| w.find_by_label("Response body").value().map(str::to_owned));
    assert!(body.unwrap().contains("\"path\": \"/hello?a=1\""));
    ui.click("response-headers");
    ui.wait_for("Content-Type: application/json");
    ui.click("side-history");
    ui.wait_for(&format!("GET http://{host}/hello?a=1"));
}

#[gpui_kit::test]
fn url_and_params_follow_each_other(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.fill("url", "http://h/?a=1&b=2");
    let params = |ui: &mut Ui| {
        ui.act(|w, _| {
            let text = |l: &str| {
                w.find_all_by_label(l)
                    .iter()
                    .map(|e| e.value().unwrap_or_default().to_owned())
                    .collect::<Vec<_>>()
            };
            (text("Key"), text("Value"))
        })
    };
    assert_eq!(
        params(&mut ui),
        (
            vec!["a".into(), "b".into(), String::new()],
            vec!["1".into(), "2".into(), String::new()]
        )
    );
    ui.act(|w, cx| {
        let at = w.find_all_by_label("Key")[2].bounds().center();
        w.pointer_down(at, MouseButton::Left, cx);
        w.pointer_up(at, MouseButton::Left, cx);
        w.input("c", cx);
    });
    assert_eq!(ui.value("url"), "http://h/?a=1&b=2&c=");
    // Typing into the last line adds a new empty one.
    assert_eq!(params(&mut ui).0.len(), 4);
}

#[gpui_kit::test]
fn a_collection_request_runs_its_scripts(cx: &mut TestAppContext) {
    let (_rt, host, log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(collection(&host));
    ui.wait_for("Collection Shop");
    assert!(!ui.has("GET List users"), "folders start closed");
    ui.click_label("Folder Users");
    ui.click_label("GET List users");
    ui.until("the tab opens", |w, _| {
        w.find("url").value() == Some("{{base}}/users?page=1")
    });
    ui.send();
    assert_eq!(log.lock().unwrap()[0].path, "/users?page=1");
    ui.click("response-tests");
    ui.wait_for("Passed: is ok");
    assert!(ui.has("Failed: is bad"));
    ui.press("secondary-alt-c");
    ui.wait_for("log from script");
}

#[gpui_kit::test]
fn edits_are_saved_to_the_collection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(collection("h"));
    ui.wait_for("POST Create order");
    ui.click_label("POST Create order");
    ui.until("the tab opens", |w, _| {
        w.find("url").value() == Some("{{base}}/orders")
    });
    ui.fill("url", "{{base}}/orders/v2");
    ui.wait_for("Create order, unsaved");
    ui.press("secondary-s");
    ui.until("saved", |w, _| {
        w.find_all_by_label("Create order, unsaved").is_empty()
    });
    let store = harkara_store::Store::open(&dir.path().join("h.db")).unwrap();
    ui.until("stored", |_, _| {
        store.search("orders/v2", 5).unwrap().len() == 1
    });
}

#[gpui_kit::test]
fn a_new_request_is_saved_into_a_chosen_collection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(collection("h"));
    ui.wait_for("Collection Shop");
    ui.fill("url", "http://h/new");
    ui.press("secondary-s");
    ui.wait_for("Save request");
    ui.fill("save-name", "Brand new");
    ui.click_label("Save in Shop");
    ui.wait_for("GET Brand new");
    ui.until("the tab is linked", |w, _| {
        !w.find_all_by_label("Brand new").is_empty()
    });
}

#[gpui_kit::test]
fn tabs_open_close_and_come_back_with_unsaved_edits(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.fill("url", "http://one");
    ui.press("secondary-t");
    assert_eq!(ui.value("url"), "");
    ui.fill("url", "http://two");
    ui.press("secondary-t");
    ui.fill("url", "http://three");
    ui.press("secondary-w");
    ui.click_label("Discard changes");
    assert_eq!(ui.value("url"), "http://two");
    let app = ui.app.clone();
    ui.act(|_, cx| app.update(cx, |a, cx| a.save_tabs(cx)));
    // A crash would leave exactly this: the database without a clean exit.
    let store = harkara_store::Store::open(&dir.path().join("h.db")).unwrap();
    let workspace = store.workspaces().unwrap()[0].id.clone();
    ui.until("autosave", |_, _| {
        store.tabs(&workspace).unwrap().len() == 2
    });
    let copy = tempfile::tempdir().unwrap();
    for name in ["h.db", "h.db-wal"] {
        let _ = std::fs::copy(dir.path().join(name), copy.path().join(name));
    }
    let mut ui = Ui::open(ui.cx, copy.path());
    assert_eq!(ui.value("url"), "http://two");
    ui.press("ctrl-shift-tab");
    assert_eq!(ui.value("url"), "http://one");
}

#[gpui_kit::test]
fn the_chosen_environment_is_used_and_suggested(cx: &mut TestAppContext) {
    let (_rt, host, log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(
        json!({"name": "Local", "values": [{"key": "server", "value": format!("http://{host}")}]}),
    );
    ui.click("side-environments");
    ui.wait_for("Environment Local");
    ui.click("environment");
    ui.click_label("Local");
    ui.fill("url", "{{ser");
    ui.wait_for("Variable server");
    ui.press("enter");
    assert_eq!(ui.value("url"), "{{server}}");
    ui.act(|w, cx| w.input("/env", cx));
    ui.wait_for(&format!("server = http://{host}"));
    ui.send();
    assert_eq!(log.lock().unwrap()[0].path, "/env");
}

#[gpui_kit::test]
fn an_environment_can_be_edited(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(json!({"name": "Local", "values": [{"key": "a", "value": "1"}]}));
    ui.click("side-environments");
    ui.wait_for("Environment Local");
    ui.click_label("Environment Local");
    ui.wait_for("Shared value");
    ui.act(|w, cx| {
        let at = w.find_all_by_label("Local value")[0].bounds().center();
        w.pointer_down(at, MouseButton::Left, cx);
        w.pointer_up(at, MouseButton::Left, cx);
        w.input("mine", cx);
    });
    let store = harkara_store::Store::open(&dir.path().join("h.db")).unwrap();
    let workspace = store.workspaces().unwrap()[0].id.clone();
    let id = store.environments(&workspace).unwrap()[0].id.clone();
    ui.until("stored", |_, _| {
        store.environment_local(&id).unwrap().get("a") == Some(&json!("mine"))
    });
    assert_eq!(
        store.environment(&id).unwrap().to_value()["values"][0]["value"],
        "1"
    );
}

#[gpui_kit::test]
fn a_curl_command_can_be_pasted_and_copied(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.act(|w, cx| {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
            "curl -X PUT http://h/x -H 'X-A: 1' -d body".into(),
        ));
        w.click("url", cx);
        w.press(&shortcut("secondary-v"), cx);
    });
    assert_eq!(ui.value("url"), "http://h/x");
    ui.act(|w, _| assert_eq!(w.find("method").label(), Some("Method PUT")));
    ui.press("secondary-alt-shift-c");
    let text = ui
        .act(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
        .unwrap();
    assert!(
        text.starts_with("curl") && text.contains("http://h/x") && text.contains("X-A: 1"),
        "{text}"
    );
}

#[gpui_kit::test]
fn search_opens_a_request(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(collection("h"));
    ui.wait_for("Collection Shop");
    ui.press("secondary-k");
    ui.wait_for("Search requests");
    ui.act(|w, cx| w.input("list us", cx));
    ui.wait_for("Result List users");
    ui.press("enter");
    ui.until("the tab opens", |w, _| {
        w.find("url").value() == Some("{{base}}/users?page=1")
    });
}

#[gpui_kit::test]
fn a_failed_request_explains_itself_and_can_be_cancelled(cx: &mut TestAppContext) {
    let (_rt, host, _) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.fill("url", &format!("http://{host}/delay/60000"));
    ui.click("send");
    ui.until("cancel is offered", |w, _| {
        w.find("send").label() == Some("Cancel")
    });
    ui.click("send");
    ui.wait_for("Could not send the request: cancelled");
    ui.act(|w, _| assert_eq!(w.find("send").label(), Some("Send")));
}

#[gpui_kit::test]
fn ten_thousand_requests_only_draw_the_visible_rows(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    let items: Vec<_> = (0..10_000)
        .map(|i| json!({"name": format!("r{i}"), "request": "http://h"}))
        .collect();
    ui.import(json!({"info": {"name": "Big", "schema": "v2.1.0"}, "item": items}));
    ui.wait_for("GET r0");
    let rows = ui.act(|w, _| {
        w.elements()
            .iter()
            .filter(|e| e.label().is_some_and(|l| l.starts_with("GET r")))
            .count()
    });
    assert!(rows > 5 && rows < 100, "{rows} rows were drawn");
}

#[gpui_kit::test]
fn turning_off_certificate_checks_shows_a_warning(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    assert!(!ui.has("Certificate checks are off"));
    ui.click("settings");
    ui.click("verify-tls");
    ui.wait_for("Certificate checks are off");
}

#[gpui_kit::test]
fn client_certificates_can_be_added(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.click("settings");
    ui.fill("cert-host", "127.0.0.1:1");
    ui.fill("cert-file", "/none/c.pem");
    ui.click("cert-add");
    ui.wait_for("Remove 127.0.0.1:1");
    ui.press("escape");
    ui.fill("url", "https://127.0.0.1:1/");
    ui.click("send");
    let text = std::fs::read_to_string("/none/c.pem").unwrap_err();
    ui.wait_for(&format!(
        "Could not send the request: certificate problem: could not read /none/c.pem: {text}"
    ));
}

#[gpui_kit::test]
fn opening_a_request_replaces_an_untouched_tab(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(collection("h"));
    ui.wait_for("POST Create order");
    ui.click_label("POST Create order");
    ui.until("the tab opens", |w, _| {
        w.find("url").value() == Some("{{base}}/orders")
    });
    assert!(!ui.has("New request") && !ui.has("New request, unsaved"));
}

#[gpui_kit::test]
fn notifications_do_not_cover_the_send_button(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(collection("h"));
    ui.wait_for("Collection Shop");
    // Lets the notification finish sliding in.
    for _ in 0..20 {
        ui.cx.executor().advance_clock(Duration::from_millis(50));
        ui.act(|_, _| ());
    }
    ui.act(|w, _| {
        let notes = w.find_all_by_role(gpui_kit::Role::Alert);
        assert_eq!(notes.len(), 1);
        assert!(!notes[0].bounds().intersects(&w.find("send").bounds()));
    });
}

#[gpui_kit::test]
fn a_collection_can_be_run(cx: &mut TestAppContext) {
    let (_rt, host, log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(collection(&host));
    ui.wait_for("Collection Shop");
    ui.mouse("Collection Shop", MouseButton::Right);
    ui.click_label("Run");
    ui.wait_for("Run Shop");
    ui.fill("iterations", "2");
    ui.click("run");
    ui.wait_for("Finished: 4 requests, 2 passed, 2 failed");
    assert_eq!(log.lock().unwrap().len(), 4);
    assert!(ui.has("Iteration 2: List users, failed"));
    assert!(ui.has("Iteration 2: Create order, passed"));
}

#[gpui_kit::test]
fn an_oauth_token_can_be_fetched_from_the_auth_tab(cx: &mut TestAppContext) {
    let (_rt, host, log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.fill("url", &format!("http://{host}/api"));
    ui.click("section-auth");
    ui.click("auth-kind");
    ui.click_label("OAuth 2.0");
    ui.click("grant");
    ui.click_label("Client credentials");
    ui.fill("auth-accessTokenUrl", &format!("http://{host}/oauth/token"));
    ui.fill("auth-clientId", "id");
    ui.click("get-token");
    ui.until("the token arrives", |w, _| {
        w.find("token-status")
            .label()
            .is_some_and(|l| l.contains("Token received"))
    });
    ui.click("send");
    ui.until("the request arrives", |_, _| log.lock().unwrap().len() == 2);
    let log = log.lock().unwrap();
    assert_eq!(
        log[1].header("authorization"),
        Some("Bearer at-client_credentials")
    );
}

#[gpui_kit::test]
fn a_request_can_be_shown_as_code(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.fill("url", "http://h.test/x");
    ui.click("show-code");
    ui.click("code-language");
    ui.click_label("Python (requests)");
    ui.click("copy-code");
    let text = ui
        .act(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
        .unwrap();
    assert!(
        text.contains("requests.request(\"GET\", \"http://h.test/x\")"),
        "{text}"
    );
}

#[gpui_kit::test]
fn the_active_tab_stays_in_view(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    for i in 0..15 {
        ui.press("secondary-t");
        ui.fill("url", &format!("http://long-host-name.test/{i}"));
    }
    ui.act(|_, _| ());
    ui.act(|w, _| {
        let tabs = w.find_all_by_role(gpui_kit::Role::Tab);
        let mut hosts = tabs
            .iter()
            .filter(|t| t.label().is_some_and(|l| l.contains("long-host")));
        let last = hosts.next_back().unwrap();
        assert!(last.label().unwrap().contains("/14"), "{:?}", last.label());
        assert!(last.bounds().right() <= w.find("new-tab").bounds().left() + gpui_kit::px(8.));
    });
}

#[gpui_kit::test]
fn a_collection_has_its_own_auth_and_variables(cx: &mut TestAppContext) {
    let (_rt, host, log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(collection(&host));
    ui.wait_for("Collection Shop");
    ui.mouse("Collection Shop", MouseButton::Right);
    ui.click_label("Edit");
    ui.wait_for("Shop settings");
    ui.click("section-auth");
    ui.click("auth-kind");
    ui.click_label("Bearer token");
    ui.fill("auth-token", "all");
    ui.click_label("POST Create order");
    ui.until("the tab opens", |w, _| {
        w.find("url").value() == Some("{{base}}/orders")
    });
    ui.click("send");
    ui.until("the request arrives", |_, _| {
        !log.lock().unwrap().is_empty()
    });
    assert_eq!(
        log.lock().unwrap()[0].header("authorization"),
        Some("Bearer all")
    );
}

#[gpui_kit::test]
fn secrets_can_be_added_to_the_vault(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.click("vault");
    ui.fill("vault-name", "key");
    ui.fill("vault-secret", "hidden");
    ui.click("vault-add");
    ui.wait_for("Remove key");
    assert!(!ui.has("hidden"));
    ui.press("escape");
    ui.fill("url", "http://h/{{vault:key}}");
    ui.wait_for("vault:key is in the vault");
    ui.click("show-code");
    ui.click("copy-code");
    let text = ui
        .act(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
        .unwrap();
    assert!(
        text.contains("vault:key") && !text.contains("hidden"),
        "{text}"
    );
}

#[gpui_kit::test]
fn an_imported_request_asks_before_it_sends_a_file(cx: &mut TestAppContext) {
    let (_rt, host, log) = server();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f.txt").display().to_string();
    std::fs::write(&file, "content").unwrap();
    let mut ui = Ui::open(cx, dir.path());
    let request = json!({"method": "POST", "url": format!("http://{host}/up"), "body": {"mode": "file", "file": {"src": file}}});
    ui.import(json!({"info": {"name": "C", "schema": "v2.1.0"}, "item": [{"name": "Up", "request": request}]}));
    ui.wait_for("POST Up");
    ui.click_label("POST Up");
    ui.until("the tab opens", |w, _| {
        w.find("url").value().is_some_and(|u| u.ends_with("/up"))
    });
    ui.click("send");
    ui.wait_for(&format!("Allow this collection to use and send {file}?"));
    assert!(log.lock().unwrap().is_empty());
    ui.click_label("Allow");
    ui.click("send");
    ui.until("the file arrives", |_, _| {
        log.lock()
            .unwrap()
            .first()
            .is_some_and(|r| r.body == b"content")
    });
}

#[gpui_kit::test]
fn closing_an_unsaved_request_asks_first(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.fill("url", "http://h/typed");
    let close = shortcut("secondary-w");
    ui.press(&close);
    ui.wait_for("Close “http://h/typed” without saving your changes?");
    ui.click_label("Cancel");
    assert_eq!(
        ui.act(|w, _| w.find("url").value().map(str::to_owned))
            .as_deref(),
        Some("http://h/typed")
    );
}

#[gpui_kit::test]
fn a_deleted_request_stays_open_as_unsaved(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(collection("h"));
    ui.wait_for("POST Create order");
    ui.click_label("POST Create order");
    ui.wait_for("Create order");
    ui.mouse("POST Create order", MouseButton::Right);
    ui.click_label("Delete");
    ui.click("dialog-ok");
    ui.wait_for("Create order, unsaved");
}

#[gpui_kit::test]
fn an_inherited_missing_certificate_check_is_shown(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    let mut c = collection("h");
    c["protocolProfileBehavior"] = json!({"strictSSL": false});
    ui.import(c);
    ui.wait_for("POST Create order");
    ui.click_label("POST Create order");
    ui.wait_for("A folder or the collection turned off the check of the server certificate");
}

#[gpui_kit::test]
fn an_open_environment_shows_what_scripts_changed(cx: &mut TestAppContext) {
    let (_rt, host, _log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    let script = json!([{"listen": "test", "script": {"exec": ["pm.collectionVariables.set('made', 'by script')"]}}]);
    ui.import(json!({"info": {"name": "C", "schema": "v2.1.0"}, "variable": [{"key": "a", "value": "1"}], "item": [{"name": "Up", "event": script, "request": format!("http://{host}/up")}]}));
    ui.wait_for("Collection C");
    ui.mouse("Collection C", MouseButton::Right);
    ui.click_label("Edit");
    ui.wait_for("C settings");
    ui.click_label("GET Up");
    ui.until("the tab opens", |w, _| {
        w.find("url").value().is_some_and(|u| u.ends_with("/up"))
    });
    ui.send();
    ui.click_label("C settings");
    ui.until("the new variable shows", |w, _| {
        w.find_all_by_label("Local value")
            .iter()
            .any(|e| e.value() == Some("by script"))
    });
}

/// A WebSocket server that repeats what it gets.
async fn repeating_server() -> String {
    use futures_util::{SinkExt, StreamExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
                while let Some(Ok(m)) = ws.next().await {
                    if let Ok(t) = m.to_text().map(|t| format!("again {t}")) {
                        if m.is_text() {
                            let _ = ws.send(t.into()).await;
                        }
                    }
                }
            });
        }
    });
    address
}

#[gpui_kit::test]
fn a_websocket_tab_talks_and_comes_back(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let address = runtime.block_on(repeating_server());
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.click("new-connection");
    ui.fill("connection-url", &format!("ws://{address}/"));
    ui.click("connect");
    ui.wait_for("Connected");
    ui.click_label("Message");
    ui.act(|w, cx| w.input("hello", cx));
    ui.click("send-message");
    ui.wait_for("Sent: hello");
    ui.wait_for("Received: again hello");
    ui.click("connect");
    ui.wait_for("Not connected");
    let app = ui.app.clone();
    ui.act(|_, cx| app.update(cx, |a, cx| a.save_tabs(cx)));
    let store = harkara_store::Store::open(&dir.path().join("h.db")).unwrap();
    let workspace = store.workspaces().unwrap()[0].id.clone();
    ui.until("autosave", |_, _| {
        store
            .tabs(&workspace)
            .unwrap()
            .iter()
            .any(|t| t["connection"]["message"] == "hello")
    });
}

// Linux has no preview: see docs/decisions.md.
#[cfg(any(target_os = "macos", windows))]
#[gpui_kit::test]
fn a_visualizer_opens_by_itself(cx: &mut TestAppContext) {
    let (_runtime, host, _log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    let script = json!([{"listen": "test", "script": {"exec": ["pm.visualizer.set('<b>{{n}}</b>', {n: 1})"]}}]);
    ui.import(json!({"info": {"name": "V", "schema": "v2.1.0"}, "item": [{"name": "Chart", "event": script, "request": format!("http://{host}/")}]}));
    ui.wait_for("GET Chart");
    ui.click_label("GET Chart");
    ui.wait_for("Chart");
    ui.send();
    ui.wait_for("Page");
    ui.click("pretty");
    ui.until("the page is gone", |w, _| {
        w.find_all_by_label("Page").is_empty()
    });
}

#[gpui_kit::test]
fn cookies_can_be_added_and_removed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.click("cookies");
    ui.fill("cookie-domain", "a.test");
    ui.fill("cookie-text", "x=1; Path=/");
    ui.click("cookie-add");
    ui.wait_for("a.test/ x=1");
    ui.click_label("Remove x of a.test");
    ui.until("the cookie is gone", |w, _| {
        w.find_all_by_label("a.test/ x=1").is_empty()
    });
}

#[gpui_kit::test]
fn a_folder_stays_in_step_with_open_tabs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Shop");
    std::fs::create_dir(&folder).unwrap();
    let file = folder.join("One.request.yaml");
    let text = "$kind: http-request\nurl: http://one\nmethod: GET\n";
    std::fs::write(&file, text).unwrap();
    let mut ui = Ui::open(cx, dir.path());
    let app = ui.app.clone();
    ui.act(|_, cx| app.update(cx, |a, _| a.open_folder(folder.clone())));
    ui.wait_for("GET One");
    ui.click_label("GET One");
    ui.until("the request is open", |w, _| {
        w.find("url").value() == Some("http://one")
    });

    // A clean tab follows the file.
    std::fs::write(&file, text.replace("one", "two")).unwrap();
    ui.until("the tab follows", |w, _| {
        w.find("url").value() == Some("http://two")
    });

    // An edited one keeps its text, and saving asks because both changed.
    ui.fill("url", "http://mine");
    std::fs::write(&file, text.replace("one", "three")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert_eq!(ui.value("url"), "http://mine");
    ui.press("secondary-s");
    ui.wait_for("“One” also changed in its folder. Replace that version?");
    ui.click("dialog-ok");
    ui.until("the file is written", |_, _| {
        std::fs::read_to_string(&file).is_ok_and(|t| t.contains("http://mine"))
    });
}

#[gpui_kit::test]
fn a_graphql_schema_helps_to_write_a_query(cx: &mut TestAppContext) {
    let (_runtime, host, log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    let url = format!("http://{}/graphql", host);
    ui.import(json!({"info": {"name": "C", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
        "item": [{"name": "G", "request": {"method": "POST", "url": url,
            "body": {"mode": "graphql", "graphql": {"query": "", "variables": ""}}}}]}));
    ui.wait_for("POST G");
    ui.click_label("POST G");
    ui.until("the request is open", |w, _| {
        w.try_find("section-body").is_some()
    });
    ui.click("section-body");
    ui.click("load-schema");
    ui.wait_for("Query");
    ui.click_label("Query");
    ui.wait_for("user");
    ui.click_label("Use");
    ui.click("send");
    ui.until("the request arrives", |_, _| {
        let log = log.lock().unwrap();
        log.last().is_some_and(|r| {
            let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap_or_default();
            body["query"]
                .as_str()
                .is_some_and(|q| q.contains("user(id: $id)"))
                && body["variables"] == json!({"id": ""})
        })
    });
}

#[gpui_kit::test]
fn a_mock_server_and_a_load_test_run_in_tabs(cx: &mut TestAppContext) {
    let (_runtime, host, _log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    let request = json!({"method": "GET", "url": format!("http://{host}/a")});
    ui.import(json!({"info": {"name": "C", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
        "item": [{"name": "A", "request": request, "response": [{"name": "ok", "originalRequest": request, "code": 200}]}]}));
    ui.wait_for("Collection C");
    ui.mouse("Collection C", MouseButton::Right);
    ui.wait_for("Mock server");
    ui.click_label("Mock server");
    ui.wait_for("Mock C");
    ui.fill("tool-port", "x");
    ui.click("tool-run");
    ui.wait_for("Port is not a valid number");
    ui.fill("tool-port", "0");
    ui.click("tool-run");
    let status = |w: &Window| w.find("tool-status").label().unwrap_or_default().to_owned();
    ui.until("it listens", |w, _| {
        status(w).contains("answers with 1 examples")
    });
    ui.click("tool-run");
    ui.wait_for("Stopped");

    ui.mouse("Collection C", MouseButton::Right);
    ui.wait_for("Load test");
    ui.click_label("Load test");
    ui.wait_for("Load test C");
    ui.fill("tool-seconds", "1");
    ui.click("tool-run");
    ui.until("it ends", |w, _| status(w).contains("requests/s"));
}

#[gpui_kit::test]
fn the_http_version_is_chosen_in_the_settings(cx: &mut TestAppContext) {
    let (_runtime, host, log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.fill("url", &format!("http://{host}/x"));
    ui.click("section-settings");
    ui.click("http3");
    ui.click("send");
    // The test server only speaks plain HTTP, so the choice shows in the message.
    ui.wait_for("Could not send the request: HTTP/3 error: it needs an https address");
    assert!(log.lock().unwrap().is_empty());
}

#[gpui_kit::test]
fn requests_and_tabs_are_dragged(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    let request = |n: &str| json!({"name": n, "request": {"method": "GET", "url": n}});
    ui.import(json!({"info": {"name": "C", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
        "item": [request("A"), request("B"), request("D"), {"name": "F", "item": [request("E")]}]}));
    ui.wait_for("GET D");
    let top = |w: &Window, label: &str| w.try_find_by_label(label).map(|f| f.bounds().origin);
    let above = move |w: &Window, a: &str, b: &str| match (top(w, a), top(w, b)) {
        (Some(a), Some(b)) => a.y < b.y,
        _ => false,
    };
    // Down goes below the target, and up goes above it.
    ui.drag("GET A", "GET B");
    ui.until("A is below B", |w, _| above(w, "GET B", "GET A"));
    ui.drag("GET D", "GET B");
    ui.until("D is above B", |w, _| above(w, "GET D", "GET B"));
    // Into the closed folder, and out again.
    ui.drag("GET A", "Folder F");
    ui.until("A is hidden", |w, _| w.try_find_by_label("GET A").is_none());
    ui.click_label("Folder F");
    ui.wait_for("GET A");
    ui.drag("GET A", "Collection C");
    ui.until("A is last", |w, _| above(w, "GET E", "GET A"));

    ui.click_label("GET D");
    ui.click_label("GET B");
    let left = move |w: &Window, a: &str, b: &str| match (top(w, a), top(w, b)) {
        (Some(a), Some(b)) => a.x < b.x,
        _ => false,
    };
    ui.until("both are open", |w, _| left(w, "D", "B"));
    ui.drag("B", "D");
    ui.until("the tabs changed places", |w, _| left(w, "B", "D"));
}

#[gpui_kit::test]
fn the_response_can_be_beside_the_request(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    let hint = "Send the request to see the response";
    let place = |ui: &mut Ui| ui.act(|w, _| w.find("response").bounds().origin);
    ui.wait_for(hint);
    let before = place(&mut ui);
    ui.click("settings");
    ui.wait_for("Response beside the request");
    ui.click("side-by-side");
    ui.press("escape");
    let mut after = before;
    ui.until("it moves", |w, _| {
        after = w.find("response").bounds().origin;
        after.x > before.x && after.y < before.y
    });
}

#[gpui_kit::test]
fn a_response_shows_its_cookies_and_connection(cx: &mut TestAppContext) {
    let (_runtime, host, _log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.fill("url", &format!("http://{host}/cookies/set?sid=abc"));
    ui.send();
    ui.click("response-cookies");
    ui.wait_for("Cookie sid=abc");
    ui.click("network");
    ui.wait_for(&format!("Remote address: {host}"));
    ui.wait_for("TLS: not used");
    ui.press("escape");
    ui.click("load-test");
    ui.until("it asks to save first", |w, _| {
        !w.find_all_by_role(gpui_kit::Role::Alert).is_empty()
    });
    assert!(ui.act(|w, _| w.try_find("tool-run").is_none()));
}

#[gpui_kit::test]
fn a_saved_request_opens_a_load_test_from_its_response(cx: &mut TestAppContext) {
    let (_runtime, host, _log) = server();
    let dir = tempfile::tempdir().unwrap();
    let mut ui = Ui::open(cx, dir.path());
    ui.import(json!({"info": {"name": "C", "schema": "v2.1.0"}, "item": [{"name": "A", "request": format!("http://{host}/a")}]}));
    ui.wait_for("GET A");
    ui.click_label("GET A");
    ui.wait_for("A");
    ui.send();
    ui.click("load-test");
    ui.wait_for("Load test A");
    ui.click_label("A");
    ui.click("request-cookies");
    ui.until("the cookies open", |w, _| {
        w.try_find("cookie-domain").is_some()
    });
}
