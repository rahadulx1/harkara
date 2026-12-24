//! The main window: top bar, sidebar, tabs and console.

use crate::{
    action_button,
    connection::{ConnectionEvent, ConnectionTab},
    method_color,
    request::{Parent, RequestEvent, RequestTab},
    runner::{RunnerEvent, RunnerTab},
    sidebar::DragLabel,
    table::{Table, TableEvent, TableKind},
    tool::{ToolKind, ToolTab, ToolTabEvent},
    CloseTab, CopyAsCurl, Import, LoadTest, ManageCookies, NewTab, NextTab, PreviousTab,
    SaveRequest, Search, SendRequest, ShowCode, SideBySide, ToggleConsole,
};
use futures_util::StreamExt;
use gpui_kit::{
    assets::IconName,
    base::TestSupportExt,
    component::{
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        resizable::{h_resizable, resizable_panel, v_resizable},
        ActiveTheme, Sizable, Theme, ThemeMode, WindowExt,
    },
    div,
    prelude::*,
    px, uniform_list, Anchor, AnyElement, ClipboardItem, Context, Entity, FocusHandle, Role,
    ScrollHandle, ScrollStrategy, SharedString, Subscription, Task, UniformListScrollHandle,
    Window,
};
use harkara_desk::{
    backend::{combine, Backend, CollectionTree, Command, EnvironmentRow, Event, Ready},
    connection::Setup,
    draft::{Draft, Row},
};
use harkara_store::{HistoryEntry, KeySource, Named};
use serde_json::{json, Value};
use std::{collections::HashSet, path::PathBuf, time::Duration};

/// Unsaved work is stored this long after the last change.
const AUTOSAVE: Duration = Duration::from_millis(400);
/// Older console lines are dropped.
const CONSOLE_LINES: usize = 5000;

pub struct Launch {
    pub database: PathBuf,
    /// Where the key of the vault is kept.
    pub keys: Box<dyn KeySource + Send>,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Side {
    Collections,
    Environments,
    History,
}

/// The id and title of a tab on its way to another place.
struct DraggedTab(u64, SharedString);

pub(crate) enum Content {
    Request(Entity<RequestTab>),
    Environment(EnvironmentTab),
    Runner(Entity<RunnerTab>),
    Connection(Entity<ConnectionTab>),
    Tool(Entity<ToolTab>),
    /// Settings of a collection or folder, with its variables as loaded.
    Parent(Entity<RequestTab>, Vec<EnvironmentRow>),
}

pub(crate) struct EnvironmentTab {
    pub id: String,
    name: Entity<InputState>,
    table: Entity<Table>,
    /// Values as loaded. A number stays a number unless its text changes.
    loaded: Vec<EnvironmentRow>,
}

pub(crate) struct Tab {
    pub id: u64,
    pub content: Content,
    _changes: Vec<Subscription>,
}

struct ConsoleLine {
    level: String,
    text: String,
}

pub struct Harkara {
    /// Names of the secrets in the vault.
    pub(crate) secrets: Vec<String>,
    /// As of when the cookie dialog opened or last changed them.
    pub(crate) cookies: Vec<harkara_http::Cookie>,
    /// The language chosen last in the code view.
    pub(crate) language: harkara_formats::code::Language,
    tab_scroll: ScrollHandle,
    pub(crate) backend: Option<Backend>,
    ready: bool,
    pub(crate) collections: Vec<CollectionTree>,
    /// Closed collections and open folders.
    pub(crate) closed: HashSet<String>,
    pub(crate) open: HashSet<String>,
    pub(crate) environments: Vec<Named>,
    environment: Option<String>,
    pub(crate) history: Vec<HistoryEntry>,
    pub(crate) side: Side,
    pub(crate) side_scroll: UniformListScrollHandle,
    pub(crate) tabs: Vec<Tab>,
    active: usize,
    next_tab: u64,
    console: Vec<ConsoleLine>,
    console_open: bool,
    console_scroll: UniformListScrollHandle,
    pub(crate) settings: Value,
    pub(crate) palette: Option<Entity<crate::dialogs::Palette>>,
    focus: FocusHandle,
    autosave: Option<Task<()>>,
    _tasks: Vec<Subscription>,
}

/// The text of a variable's value in the environment table.
fn shown(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The rows of a variables table. Values whose text did not change keep their type.
fn edited_rows(loaded: &[EnvironmentRow], rows: Vec<Row>) -> Vec<EnvironmentRow> {
    let keep = |old: Option<&Value>, text: &str| match old {
        Some(v) if shown(v) == text => v.clone(),
        _ => text.into(),
    };
    let row = |r: Row| {
        let old = loaded.iter().find(|o| o.key == r.key);
        let old_local = old.and_then(|o| o.local.as_ref());
        let hidden = old_local.is_some_and(Value::is_null);
        // A script unset it here. Typing a new value means that it should count again.
        let same = old.is_some_and(|o| shown(&o.shared) == r.value);
        EnvironmentRow {
            shared: keep(old.map(|o| &o.shared), &r.value),
            local: ((hidden && same) || !r.description.is_empty())
                .then(|| keep(old_local, &r.description)),
            secret: r.file,
            enabled: r.enabled,
            key: r.key,
        }
    };
    rows.into_iter().map(row).collect()
}

fn environment_table_rows(rows: &[EnvironmentRow]) -> Vec<Row> {
    let row = |r: &EnvironmentRow| {
        let mut row = Row::new(&r.key, &shown(&r.shared));
        row.description = r.local.as_ref().map(shown).unwrap_or_default();
        row.enabled = r.enabled;
        row.file = r.secret;
        row
    };
    rows.iter().map(row).collect()
}

impl Harkara {
    pub fn new(launch: Launch, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (backend, mut events) = Backend::start(launch.database, launch.keys);
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                // Handle everything that is waiting, so a burst causes one redraw.
                let mut batch = vec![event];
                while let Ok(event) = events.try_recv() {
                    batch.push(event);
                }
                let handled = this.update_in(cx, |this, window, cx| {
                    for event in batch {
                        this.event(event, window, cx);
                    }
                    cx.notify();
                });
                if handled.is_err() {
                    break;
                }
            }
        })
        .detach();
        let quit = cx.on_app_quit(|this, cx| {
            this.save_tabs(cx);
            // Waits until everything is written.
            this.backend = None;
            async {}
        });
        Self {
            secrets: vec![],
            cookies: vec![],
            tab_scroll: ScrollHandle::new(),
            language: harkara_formats::code::Language::Curl,
            backend: Some(backend),
            ready: false,
            collections: vec![],
            closed: HashSet::new(),
            open: HashSet::new(),
            environments: vec![],
            environment: None,
            history: vec![],
            side: Side::Collections,
            side_scroll: UniformListScrollHandle::new(),
            tabs: vec![],
            active: 0,
            next_tab: 1,
            console: vec![],
            console_open: false,
            console_scroll: UniformListScrollHandle::new(),
            settings: json!({}),
            palette: None,
            focus: cx.focus_handle(),
            autosave: None,
            _tasks: vec![quit],
        }
    }

    pub(crate) fn send(&self, command: Command) {
        if let Some(backend) = &self.backend {
            backend.send(command);
        }
    }

    /// Imports the text of a collection or environment file.
    pub fn import(&mut self, text: String) {
        self.send(Command::Import(text));
    }

    /// Opens a folder with collections and keeps both in step.
    pub fn open_folder(&mut self, path: std::path::PathBuf) {
        self.send(Command::OpenFolder(path));
    }

    fn event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Ready(ready) => self.start(ready, window, cx),
            Event::Collections(c) => {
                self.collections = c;
                self.detach_deleted(cx);
            }
            Event::Saved { item_id, item } => {
                for tab in &self.tabs {
                    if let Content::Request(request) = &tab.content {
                        // The user may have typed on since.
                        let tab = request.read(cx);
                        if tab.item_id.as_ref() == Some(&item_id) && tab.draft.to_item() == item {
                            request.update(cx, |t, cx| t.saved(item_id.clone(), cx));
                        }
                    }
                }
                self.changed(cx);
            }
            Event::Changed { item_id, item } => {
                for tab in &self.tabs {
                    if let Content::Request(request) = &tab.content {
                        if request.read(cx).item_id.as_ref() == Some(&item_id) {
                            request.update(cx, |t, cx| t.refresh(&item, window, cx));
                        }
                    }
                }
                self.changed(cx);
            }
            Event::Conflict {
                collection,
                name,
                files,
            } => self.ask_side(collection, name, files, window, cx),
            Event::Written { name, report } => {
                if report.warnings.is_empty() {
                    window.push_notification(format!("{name} is saved in the folder"), cx);
                } else {
                    let text = "The collection is saved in the folder and stays in step with it. \
                        The files cannot hold these parts, so they are only on this computer:";
                    self.show_report(name, text.into(), report, window, cx);
                }
            }
            Event::RowsChanged { owner, rows } => self.refresh_rows(&owner, rows, window, cx),
            Event::Environments(e) => {
                self.environments = e;
                let exists = |id: &String| self.environments.iter().any(|e| e.id == *id);
                self.environment = self.environment.take().filter(exists);
                self.ask_variables(cx);
            }
            Event::History(h) => self.history = h,
            Event::Imported { name, report } => {
                if report.warnings.is_empty() {
                    let n = report.requests;
                    let text = match n {
                        0 => format!("Imported {name}"),
                        n => format!("Imported {name} with {n} requests"),
                    };
                    window.push_notification(text, cx);
                } else {
                    let text = format!(
                        "{} requests and {} folders were imported. These parts are kept, but do not work yet:",
                        report.requests, report.folders
                    );
                    self.show_report(format!("Imported {name}"), text, report, window, cx);
                }
            }
            Event::Opened { item_id, item } => {
                self.open_request(Some(item_id), Draft::from_item(&item), window, cx);
            }
            Event::Added { tab, item_id } => {
                if let Some(request) = self.request(tab) {
                    request.update(cx, |t, cx| t.saved(item_id, cx));
                    self.changed(cx);
                    self.ask_variables(cx);
                }
            }
            Event::Found { text, hits } => {
                if let Some(palette) = &self.palette {
                    palette.update(cx, |p, cx| p.show(&text, hits, cx));
                }
            }
            Event::Log { level, text, .. } => self.log(level, text),
            Event::Sent { tab, outcome } => {
                for e in &outcome.execution.script_errors {
                    self.log(
                        "error".into(),
                        format!("{} in {}: {}", e.name, e.script, e.message),
                    );
                }
                if let Some(e) = &outcome.execution.request_error {
                    self.log("error".into(), e.clone());
                }
                if let Some(request) = self.request(tab) {
                    request.update(cx, |t, cx| t.show(outcome, window, cx));
                }
                self.ask_variables(cx);
            }
            Event::AskFiles { owner, files } => {
                let question = format!(
                    "Allow this collection to use and send {}?",
                    files.join(", ")
                );
                let question = match owner.is_empty() {
                    true => question.replace("this collection", "requests outside of collections"),
                    false => question,
                };
                self.confirm(question, "Allow", window, cx, move |this, window, cx| {
                    let mut all = this.settings["approvedFiles"].clone();
                    let mut list = all[&owner].as_array().cloned().unwrap_or_default();
                    list.extend(files.iter().map(|f| json!(f)));
                    all[&owner] = list.into();
                    this.change_setting("approvedFiles", all, cx);
                    window.push_notification("Allowed. Send it again", cx);
                });
            }
            Event::Cookies(cookies) => self.cookies = cookies,
            Event::Vault(names) => {
                self.secrets = names;
                self.ask_variables(cx);
            }
            Event::OpenUrl(url) => cx.open_url(&url),
            Event::ParentOpened {
                collection,
                folder,
                item,
                variables,
            } => self.show_parent(collection, folder, item, variables, window, cx),
            Event::Token { tab, result } => {
                let parent = self.tabs.iter().find(|t| t.id == tab);
                let parent = parent.and_then(|t| match &t.content {
                    Content::Parent(tab, _) => Some(tab.clone()),
                    _ => None,
                });
                if let Some(request) = self.request(tab).or(parent) {
                    request.update(cx, |r, cx| r.set_token_result(result, cx));
                }
            }
            Event::Schema { tab, result } => {
                if let Some(request) = self.request(tab) {
                    request.update(cx, |r, cx| r.set_schema(result, window, cx));
                }
            }
            Event::Channel { tab, events } => {
                if let Some(connection) = self.connection(tab) {
                    connection.update(cx, |c, cx| c.events(events, cx));
                }
            }
            Event::Methods { tab, result } => {
                if let Some(connection) = self.connection(tab) {
                    connection.update(cx, |c, cx| c.show_methods(result, cx));
                }
            }
            Event::Tool { tab, event } => {
                let tab = self.tabs.iter().find(|t| t.id == tab);
                if let Some(Content::Tool(tool)) = tab.map(|t| &t.content) {
                    tool.update(cx, |t, cx| t.event(event, cx));
                }
            }
            Event::RunStep { tab, step } => {
                if let Some(runner) = self.runner(tab) {
                    runner.update(cx, |r, cx| r.step(step, cx));
                }
            }
            Event::RunDone { tab, error } => {
                if let Some(runner) = self.runner(tab) {
                    runner.update(cx, |r, cx| r.done(error, cx));
                }
                self.ask_variables(cx);
            }
            Event::Variables {
                tab,
                variables,
                inherited,
            } => {
                if let Some(request) = self.request(tab) {
                    request.update(cx, |t, cx| t.set_variables(variables, inherited, cx));
                }
            }
            Event::EnvironmentOpened { id, name, rows } => {
                self.show_environment(id, name, rows, window, cx);
            }
            Event::Notice { error, text } => {
                if error {
                    self.log("error".into(), text.clone());
                }
                window.push_notification(text, cx);
            }
        }
    }

    fn log(&mut self, level: String, text: String) {
        // Each line of the list has the same height.
        for line in text.lines() {
            let text = line.to_owned();
            self.console.push(ConsoleLine {
                level: level.clone(),
                text,
            });
        }
        if self.console.len() > CONSOLE_LINES {
            self.console.drain(..self.console.len() - CONSOLE_LINES);
        }
        self.console_scroll
            .scroll_to_item(self.console.len().saturating_sub(1), ScrollStrategy::Bottom);
    }

    fn start(&mut self, ready: Ready, window: &mut Window, cx: &mut Context<Self>) {
        self.collections = ready.collections;
        self.environments = ready.environments;
        self.history = ready.history;
        self.settings = ready.settings;
        self.secrets = ready.secrets;
        self.environment = self.settings["environment"].as_str().map(str::to_owned);
        self.environment = self
            .environment
            .take()
            .filter(|id| self.environments.iter().any(|e| e.id == *id));
        self.apply_theme(window, cx);
        let mut active = 0;
        for saved in &ready.tabs {
            if saved["active"] == true {
                active = self.tabs.len();
            }
            if saved["connection"].is_object() {
                self.add_connection(Setup::from_value(&saved["connection"]), window, cx);
                continue;
            }
            let draft = Draft::restore(&saved["original"], &saved["draft"]);
            let item = saved["item"].as_str().map(str::to_owned);
            self.add_request(item, draft, window, cx);
        }
        if self.tabs.is_empty() {
            self.add_request(None, Draft::from_item(&Value::Null), window, cx);
        }
        self.ready = true;
        self.activate(active, window, cx);
    }

    pub(crate) fn apply_theme(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.settings["theme"].as_str() {
            Some("light") => Theme::change(ThemeMode::Light, Some(window), cx),
            Some("dark") => Theme::change(ThemeMode::Dark, Some(window), cx),
            _ => Theme::sync_system_appearance(Some(window), cx),
        }
        crate::theme::apply(cx);
        // The top right corner holds the Send button.
        cx.set_global(SideBySide(self.settings["sideBySide"] == true));
        Theme::update(cx, |t| t.notification.placement = Anchor::BottomRight);
    }

    pub(crate) fn change_setting(&mut self, key: &str, value: Value, cx: &mut Context<Self>) {
        self.settings[key] = value;
        self.send(Command::SaveSettings(self.settings.clone()));
        cx.notify();
    }

    fn request(&self, id: u64) -> Option<Entity<RequestTab>> {
        self.tabs
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| match &t.content {
                Content::Request(r) => Some(r.clone()),
                _ => None,
            })
    }

    fn runner(&self, id: u64) -> Option<Entity<RunnerTab>> {
        self.tabs
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| match &t.content {
                Content::Runner(r) => Some(r.clone()),
                _ => None,
            })
    }

    /// Opens a tab to run a collection or one of its folders.
    pub(crate) fn open_runner(
        &mut self,
        collection: String,
        item: Option<String>,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_tab;
        self.next_tab += 1;
        let tab = cx.new(|cx| RunnerTab::new(collection, item, name, window, cx));
        let changes = cx.subscribe(&tab, move |this, tab, event, cx| match event {
            RunnerEvent::Start(options) => {
                let tab = tab.read(cx);
                this.send(Command::Run {
                    tab: id,
                    collection: tab.collection.clone(),
                    item: tab.item.clone(),
                    environment: this.environment.clone(),
                    options: options.clone(),
                });
            }
            RunnerEvent::Stop => this.send(Command::Cancel(id)),
        });
        self.tabs.push(Tab {
            id,
            content: Content::Runner(tab),
            _changes: vec![changes],
        });
        self.activate(self.tabs.len() - 1, window, cx);
    }

    /// Opens a tab for a mock server, a capture or a load test.
    pub(crate) fn open_tool(
        &mut self,
        kind: ToolKind,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_tab;
        self.next_tab += 1;
        let tab = cx.new(|cx| ToolTab::new(kind, name, window, cx));
        let changes = cx.subscribe(&tab, move |this, tab, event, cx| match event {
            ToolTabEvent::Start => {
                let environment = this.environment.clone();
                if let Some(tool) = tab.update(cx, |t, cx| t.start(environment, cx)) {
                    this.send(Command::StartTool { tab: id, tool });
                }
            }
            ToolTabEvent::Stop => this.send(Command::Cancel(id)),
        });
        self.tabs.push(Tab {
            id,
            content: Content::Tool(tab),
            _changes: vec![changes],
        });
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn connection(&self, id: u64) -> Option<Entity<ConnectionTab>> {
        let tab = self.tabs.iter().find(|t| t.id == id)?;
        match &tab.content {
            Content::Connection(c) => Some(c.clone()),
            _ => None,
        }
    }

    fn add_connection(&mut self, setup: Setup, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_tab;
        self.next_tab += 1;
        let tab = cx.new(|cx| ConnectionTab::new(setup, window, cx));
        let changes = cx.subscribe(&tab, move |this, tab, event, cx| {
            let environment = this.environment.clone();
            let setup = || tab.read(cx).setup().clone();
            match event {
                ConnectionEvent::Changed => this.changed(cx),
                ConnectionEvent::Connect => this.send(Command::Connect {
                    tab: id,
                    setup: setup(),
                    environment,
                }),
                ConnectionEvent::LoadMethods => this.send(Command::Methods {
                    tab: id,
                    setup: setup(),
                    environment,
                }),
                ConnectionEvent::Cancel => this.send(Command::Cancel(id)),
                ConnectionEvent::Tell(command) => this.send(Command::Tell(id, command.clone())),
            }
        });
        self.tabs.push(Tab {
            id,
            content: Content::Connection(tab),
            _changes: vec![changes],
        });
    }

    pub(crate) fn active_request(&self) -> Option<(u64, Entity<RequestTab>)> {
        let id = self.tabs.get(self.active)?.id;
        self.request(id).map(|r| (id, r))
    }

    fn add_request(
        &mut self,
        item_id: Option<String>,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_tab;
        self.next_tab += 1;
        let tab = cx.new(|cx| RequestTab::new(item_id, draft, window, cx));
        let changes = cx.subscribe(&tab, move |this, tab, event, cx| match event {
            RequestEvent::Changed => {
                // The title follows the URL, so the tab may have grown.
                this.tab_scroll.scroll_to_item(this.active);
                this.changed(cx);
            }
            RequestEvent::Send => {
                let tab = tab.read(cx);
                this.send(Command::Send {
                    tab: id,
                    item_id: tab.item_id.clone(),
                    item: tab.draft.to_item(),
                    environment: this.environment.clone(),
                });
            }
            RequestEvent::Cancel => this.send(Command::Cancel(id)),
            RequestEvent::GetSchema => {
                let tab = tab.read(cx);
                this.send(Command::GetSchema {
                    tab: id,
                    item_id: tab.item_id.clone(),
                    item: tab.draft.to_item(),
                    environment: this.environment.clone(),
                });
            }
            event => this.token_event(id, &tab, event, cx),
        });
        self.tabs.push(Tab {
            id,
            content: Content::Request(tab),
            _changes: vec![changes],
        });
    }

    pub(crate) fn open_request(
        &mut self,
        item_id: Option<String>,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same = |t: &Tab| match &t.content {
            Content::Request(r) => item_id.is_some() && r.read(cx).item_id == item_id,
            _ => false,
        };
        if let Some(index) = self.tabs.iter().position(same) {
            self.activate(index, window, cx);
            return;
        }
        // An untouched new tab is replaced.
        if let Some((_, r)) = self.active_request() {
            if r.read(cx).is_empty() {
                self.tabs.remove(self.active);
            }
        }
        self.add_request(item_id, draft, window, cx);
        self.activate(self.tabs.len() - 1, window, cx);
        self.changed(cx);
    }

    fn show_environment(
        &mut self,
        id: String,
        name: String,
        rows: Vec<EnvironmentRow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same = |t: &Tab| matches!(&t.content, Content::Environment(e) if e.id == id);
        if let Some(index) = self.tabs.iter().position(same) {
            self.tabs.remove(index);
            if self.active > index {
                self.active -= 1;
            }
        }
        let tab_id = self.next_tab;
        self.next_tab += 1;
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Name")
                .default_value(name)
        });
        let table_rows = environment_table_rows(&rows);
        let table = cx.new(|cx| Table::new(TableKind::Environment, &table_rows, window, cx));
        let changes = vec![
            cx.subscribe(&title, move |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.save_environment(tab_id, cx);
                }
            }),
            cx.subscribe(&table, move |this, _, event, cx| {
                if matches!(event, TableEvent::Changed) {
                    this.save_environment(tab_id, cx);
                }
            }),
        ];
        self.tabs.push(Tab {
            id: tab_id,
            content: Content::Environment(EnvironmentTab {
                id,
                name: title,
                table,
                loaded: rows,
            }),
            _changes: changes,
        });
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn show_parent(
        &mut self,
        collection: String,
        folder: Option<String>,
        item: Value,
        variables: Vec<EnvironmentRow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_same = |t: &Tab| match &t.content {
            Content::Parent(tab, _) => tab
                .read(cx)
                .parent
                .as_ref()
                .is_some_and(|p| p.collection == collection && p.folder == folder),
            _ => false,
        };
        if let Some(index) = self.tabs.iter().position(is_same) {
            self.activate(index, window, cx);
            return;
        }
        let id = self.next_tab;
        self.next_tab += 1;
        let owner = folder.clone().unwrap_or_else(|| collection.clone());
        let table = folder.is_none().then(|| {
            let rows = environment_table_rows(&variables);
            cx.new(|cx| Table::new(TableKind::Environment, &rows, window, cx))
        });
        let tab = cx.new(|cx| {
            // The id lets variables and tokens find the collection.
            let mut tab = RequestTab::new(Some(owner), Draft::from_item(&item), window, cx);
            let parent = Parent {
                collection,
                folder,
                variables: table,
            };
            tab.set_parent(parent, cx);
            tab
        });
        let changes = cx.subscribe(&tab, move |this, tab, event, cx| match event {
            RequestEvent::Changed => this.save_parent(id, cx),
            RequestEvent::Send | RequestEvent::Cancel | RequestEvent::GetSchema => {}
            event => this.token_event(id, &tab, event, cx),
        });
        self.tabs.push(Tab {
            id,
            content: Content::Parent(tab, variables),
            _changes: vec![changes],
        });
        self.activate(self.tabs.len() - 1, window, cx);
    }

    /// Requests that were deleted stay open as new ones.
    fn detach_deleted(&mut self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            let Content::Request(request) = &tab.content else {
                continue;
            };
            let exists = |id: &String| {
                let mut rows = self.collections.iter().flat_map(|c| c.rows.iter());
                rows.any(|r| r.id == *id)
            };
            if request
                .read(cx)
                .item_id
                .as_ref()
                .is_some_and(|id| !exists(id))
            {
                request.update(cx, |t, cx| t.detach(cx));
            }
        }
    }

    /// Shows what scripts changed in an open editor, without losing edits.
    fn refresh_rows(
        &mut self,
        owner: &str,
        rows: Vec<EnvironmentRow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for tab in &mut self.tabs {
            let (table, loaded) = match &mut tab.content {
                Content::Environment(e) if e.id == owner => (e.table.clone(), &mut e.loaded),
                Content::Parent(tab, loaded) => {
                    let parent = tab.read(cx).parent.as_ref();
                    let parent = parent.filter(|p| p.collection == owner);
                    let Some(table) = parent.and_then(|p| p.variables.clone()) else {
                        continue;
                    };
                    (table, loaded)
                }
                _ => continue,
            };
            let edited = edited_rows(loaded, table.read(cx).rows());
            let merged = environment_table_rows(&combine(&rows, loaded, &edited));
            table.update(cx, |t, cx| t.set_rows(&merged, window, cx));
            *loaded = rows.clone();
        }
    }

    fn save_parent(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        let Content::Parent(tab, loaded) = &mut tab.content else {
            return;
        };
        let tab = tab.read(cx);
        let Some(parent) = &tab.parent else {
            return;
        };
        let rows = parent.variables.as_ref().map(|t| t.read(cx).rows());
        let variables = edited_rows(loaded, rows.unwrap_or_default());
        let command = Command::SaveParent {
            collection: parent.collection.clone(),
            folder: parent.folder.clone(),
            item: tab.draft.to_item(),
            loaded: std::mem::replace(loaded, variables.clone()),
            variables,
        };
        self.send(command);
        cx.notify();
    }

    fn token_event(
        &mut self,
        id: u64,
        tab: &Entity<RequestTab>,
        event: &RequestEvent,
        cx: &mut Context<Self>,
    ) {
        let tab = tab.read(cx);
        let (item_id, auth) = (tab.item_id.clone(), tab.auth_value());
        let environment = self.environment.clone();
        match event {
            RequestEvent::CancelToken => self.send(Command::CancelToken(id)),
            RequestEvent::GetToken => self.send(Command::GetToken {
                tab: id,
                item_id,
                auth,
                environment,
            }),
            RequestEvent::ForgetToken => self.send(Command::ForgetToken {
                tab: id,
                item_id,
                auth,
                environment,
            }),
            _ => {}
        }
    }

    fn save_environment(&mut self, tab: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab) else {
            return;
        };
        let Content::Environment(e) = &mut tab.content else {
            return;
        };
        let rows = edited_rows(&e.loaded, e.table.read(cx).rows());
        let name = e.name.read(cx).value().to_string();
        let command = Command::SaveEnvironment {
            id: e.id.clone(),
            name,
            loaded: std::mem::replace(&mut e.loaded, rows.clone()),
            rows,
        };
        self.send(command);
    }

    pub(crate) fn set_environment(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.environment = id;
        self.change_setting("environment", json!(self.environment), cx);
        self.ask_variables(cx);
    }

    /// Refreshes the variables the active request can use.
    fn ask_variables(&self, cx: &mut Context<Self>) {
        if let Some((tab, request)) = self.active_request() {
            self.send(Command::Variables {
                tab,
                item_id: request.read(cx).item_id.clone(),
                collection: None,
                environment: self.environment.clone(),
            });
        }
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = index.min(self.tabs.len().saturating_sub(1));
        self.tab_scroll.scroll_to_item(self.active);
        match self.active_request() {
            Some((_, request)) => request.update(cx, |t, cx| t.focus(window, cx)),
            None => self.focus.focus(window, cx),
        }
        self.ask_variables(cx);
        self.changed(cx);
    }

    fn close(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if let Content::Request(request) = &tab.content {
            let request = request.read(cx);
            if request.is_changed() && !request.is_empty() {
                let title = request.title();
                self.confirm_close(tab.id, title, window, cx);
                return;
            }
        }
        self.remove_tab(index, window, cx);
    }

    pub(crate) fn close_by_id(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tabs.iter().position(|t| t.id == id) {
            self.remove_tab(index, window, cx);
        }
    }

    fn remove_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tabs.remove(index);
        self.send(Command::Cancel(tab.id));
        if self.tabs.is_empty() {
            self.add_request(None, Draft::from_item(&Value::Null), window, cx);
        }
        let active = if self.active > index || self.active == self.tabs.len() {
            self.active.saturating_sub(1)
        } else {
            self.active
        };
        self.activate(active, window, cx);
    }

    /// Stores the tabs soon.
    fn changed(&mut self, cx: &mut Context<Self>) {
        if self.ready {
            self.autosave = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(AUTOSAVE).await;
                let _ = this.update(cx, |this, cx| this.save_tabs(cx));
            }));
        }
        cx.notify();
    }

    /// Stores the open requests with their unsaved edits now.
    pub fn save_tabs(&mut self, cx: &mut Context<Self>) {
        if !self.ready {
            return;
        }
        let mut out = vec![];
        for (i, tab) in self.tabs.iter().enumerate() {
            if let Content::Connection(c) = &tab.content {
                let setup = c.read(cx).setup().to_value();
                out.push(json!({"connection": setup, "active": i == self.active}));
            }
            if let Content::Request(request) = &tab.content {
                let request = request.read(cx);
                out.push(json!({
                    "item": request.item_id,
                    "original": request.draft.original(),
                    "draft": request.draft.to_item(),
                    "active": i == self.active,
                }));
            }
        }
        self.send(Command::SaveTabs(out));
    }

    pub(crate) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, request)) = self.active_request() else {
            return;
        };
        let item_id = request.read(cx).item_id.clone();
        match item_id {
            Some(item_id) => {
                let item = request.read(cx).draft.to_item();
                if request.read(cx).outdated {
                    let name = request.read(cx).title();
                    let question =
                        format!("“{name}” also changed in its folder. Replace that version?");
                    let done = move |a: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                        let (item_id, item) = (item_id.clone(), item.clone());
                        a.send(Command::Save { item_id, item });
                    };
                    self.confirm(question, "Replace", window, cx, done);
                    return;
                }
                self.send(Command::Save { item_id, item });
            }
            None => self.ask_where_to_save(id, request, window, cx),
        }
    }

    fn show_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, request)) = self.active_request() {
            let request = request.read(cx).resolved();
            self.open_code(request, window, cx);
        }
    }

    fn copy_as_curl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, request)) = self.active_request() {
            let text = request.read(cx).to_curl();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            window.push_notification("Copied as cURL", cx);
        }
    }

    /// Opens a load test of the saved request.
    fn load_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, request)) = self.active_request() else {
            return;
        };
        let (item, name, changed) = {
            let r = request.read(cx);
            (r.item_id.clone(), r.title(), r.is_changed())
        };
        let owner = self
            .collections
            .iter()
            .find(|c| c.rows.iter().any(|r| Some(&r.id) == item.as_ref()));
        let Some(collection) = owner.map(|c| c.id.clone()).filter(|_| !changed) else {
            window.push_notification(
                "Save the request first. A load test sends the saved one.",
                cx,
            );
            return;
        };
        self.open_tool(ToolKind::Load { collection, item }, &name, window, cx);
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self
            .environments
            .iter()
            .find(|e| Some(&e.id) == self.environment.as_ref());
        let label = current.map_or("No environment".into(), |e| e.name.clone());
        let app = cx.entity().downgrade();
        let environments = self.environments.clone();
        let environment = Button::new("environment")
            .small()
            .label(label.clone())
            .accessibility_label(format!("Environment: {label}"))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                let choices = std::iter::once((None, "No environment".to_owned()));
                let named = environments
                    .iter()
                    .map(|e| (Some(e.id.clone()), e.name.clone()));
                for (id, name) in choices.chain(named) {
                    let app = app.clone();
                    menu = menu.item(PopupMenuItem::new(name).on_click(move |_, _, cx| {
                        let _ = app.update(cx, |a, cx| a.set_environment(id.clone(), cx));
                    }));
                }
                menu
            });
        let insecure = self.settings["verifyTls"] == false;
        let theme = cx.theme();
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .h(px(40.))
            .border_b_1()
            .border_color(theme.border)
            .child(div().child("Harkara"))
            .child(
                Button::new("import")
                    .small()
                    .icon(IconName::Import)
                    .label("Import")
                    .on_click(cx.listener(|this, _, window, cx| this.ask_import(window, cx))),
            )
            .child(div().flex_1())
            .when(insecure, |d| {
                d.child(
                    div()
                        .id("insecure")
                        .test_support()
                        .aria_label("Certificate checks are off")
                        .px_2()
                        .rounded(theme.radius)
                        .bg(theme.danger)
                        .text_color(theme.danger_foreground)
                        .text_xs()
                        .child("Certificate checks are off"),
                )
            })
            .child(
                Button::new("search")
                    .small()
                    .icon(IconName::Search)
                    .label("Search")
                    .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx))),
            )
            .child(environment)
            .child(
                action_button("settings", IconName::Settings, "Settings")
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            )
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let over = theme.drop_target;
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let (title, method, changed) = match &tab.content {
                    Content::Parent(p, _) => {
                        let title = format!("{} settings", p.read(cx).draft.name);
                        (title, String::new(), false)
                    }
                    Content::Connection(c) => (c.read(cx).title(), String::new(), false),
                    Content::Tool(t) => (t.read(cx).title().to_owned(), String::new(), false),
                    Content::Runner(r) => {
                        (format!("Run {}", r.read(cx).name), String::new(), false)
                    }
                    Content::Request(r) => {
                        let r = r.read(cx);
                        (
                            r.title(),
                            r.draft.method.clone(),
                            r.is_changed() && !r.is_empty(),
                        )
                    }
                    Content::Environment(e) => {
                        (e.name.read(cx).value().to_string(), String::new(), false)
                    }
                };
                let label = if changed {
                    format!("{title}, unsaved")
                } else {
                    title.clone()
                };
                let active = index == self.active;
                div()
                    .id(("tab", tab.id))
                    .test_support()
                    .role(Role::Tab)
                    .aria_label(SharedString::from(label))
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl_3()
                    .pr_1()
                    .h_full()
                    .max_w(px(220.))
                    .flex_none()
                    .border_r_1()
                    .border_color(theme.border)
                    .text_sm()
                    .bg(if active {
                        theme.background
                    } else {
                        theme.tab_bar
                    })
                    .text_color(if active {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(method_color(&method, cx))
                            .child(method),
                    )
                    .child(div().truncate().child(title.clone()))
                    .when(changed, |d| {
                        d.child(
                            div()
                                .size(px(6.))
                                .flex_none()
                                .rounded_full()
                                .bg(theme.warning),
                        )
                    })
                    .child(
                        Button::new(("close", tab.id))
                            .xsmall()
                            .ghost()
                            .icon(IconName::X)
                            .accessibility_label("Close tab")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close(index, window, cx);
                            })),
                    )
                    .on_drag(DraggedTab(tab.id, title.into()), |tab, _, _, cx| {
                        let title = tab.1.clone();
                        cx.new(|_| DragLabel(title))
                    })
                    .drag_over::<DraggedTab>(move |s, _, _, _| s.bg(over))
                    .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                        if let Some(from) = this.tabs.iter().position(|t| t.id == dragged.0) {
                            let tab = this.tabs.remove(from);
                            this.tabs.insert(index, tab);
                            this.activate(index, window, cx);
                            this.changed(cx);
                        }
                    }))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.activate(index, window, cx)),
                    )
            })
            .collect();
        div()
            .flex()
            .h(px(34.))
            .bg(theme.tab_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("tabs")
                    .flex()
                    .h_full()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .children(tabs),
            )
            .child(
                div()
                    .px_1()
                    .flex()
                    .items_center()
                    .child(
                        action_button("new-tab", IconName::Plus, "New tab")
                            .on_click(cx.listener(|this, _, window, cx| this.new_tab(window, cx))),
                    )
                    .child(
                        action_button(
                            "new-connection",
                            IconName::Plug,
                            "New WebSocket, Socket.IO, MQTT or gRPC connection",
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_connection(Setup::default(), window, cx);
                            this.activate(this.tabs.len() - 1, window, cx);
                        })),
                    ),
            )
    }

    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_request(None, Draft::from_item(&Value::Null), window, cx);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn render_content(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.tabs.get(self.active).map(|t| &t.content) {
            Some(Content::Request(request)) => request.clone().into_any_element(),
            Some(Content::Environment(e)) => div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .p_3()
                        .child(div().w(px(320.)).child(Input::new(&e.name).aria_label("Environment name")))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Shared values are exported. Local values stay on this computer and win."),
                        ),
                )
                .child(div().id("environment-table").flex_1().min_h_0().overflow_y_scroll().child(e.table.clone()))
                .into_any_element(),
            Some(Content::Connection(c)) => c.clone().into_any_element(),
            Some(Content::Tool(tool)) => tool.clone().into_any_element(),
            Some(Content::Runner(runner)) => runner.clone().into_any_element(),
            Some(Content::Parent(tab, _)) => tab.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn render_console(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let app = cx.entity();
        let (error, warning, muted) = (theme.danger, theme.warning, theme.muted_foreground);
        let lines = uniform_list("console-lines", self.console.len(), move |range, _, cx| {
            let console = &app.read(cx).console;
            range
                .filter_map(|i| console.get(i).map(|l| (i, l)))
                .map(|(i, line)| {
                    let color = match line.level.as_str() {
                        "error" => error,
                        "warn" => warning,
                        _ => muted,
                    };
                    div()
                        .id(("log", i))
                        .test_support()
                        .aria_label(SharedString::from(format!("{} {}", line.level, line.text)))
                        .flex()
                        .gap_3()
                        .px_3()
                        .h(px(20.))
                        .whitespace_nowrap()
                        .child(
                            div()
                                .w(px(52.))
                                .flex_none()
                                .text_color(color)
                                .child(line.level.clone()),
                        )
                        .child(line.text.clone())
                })
                .collect()
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .h(px(28.))
                    .text_xs()
                    .child("Console")
                    .child(
                        Button::new("clear-console")
                            .xsmall()
                            .ghost()
                            .label("Clear")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.console.clear();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                lines
                    .track_scroll(&self.console_scroll)
                    .flex_1()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(12.)),
            )
    }

    fn render_bottom_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .h(px(28.))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.status_bar)
            .child(
                Button::new("console")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Terminal)
                    .label("Console")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_console(cx))),
            )
            .child(
                Button::new("vault")
                    .xsmall()
                    .ghost()
                    .icon(IconName::KeyRound)
                    .label("Vault")
                    .on_click(cx.listener(|this, _, window, cx| this.open_vault(window, cx))),
            )
            .child(
                Button::new("cookies")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Cookie)
                    .label("Cookies")
                    .on_click(cx.listener(|this, _, window, cx| this.open_cookies(window, cx))),
            )
            .child(
                Button::new("capture")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Radio)
                    .label("Capture")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_tool(ToolKind::Capture, "", window, cx);
                    })),
            )
    }

    fn toggle_console(&mut self, cx: &mut Context<Self>) {
        self.console_open = !self.console_open;
        cx.notify();
    }

    fn step_tab(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let index = (self.active as isize + by).rem_euclid(self.tabs.len().max(1) as isize);
        self.activate(index as usize, window, cx);
    }
}

impl Render for Harkara {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::preview::begin_frame(window, cx);
        // Without a focused element, shortcuts would not reach this view.
        if window.focused(cx).is_none() {
            self.focus.focus(window, cx);
        }
        let theme = cx.theme();
        let frame = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_sm()
            .track_focus(&self.focus);
        if !self.ready {
            return frame;
        }
        let main = div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_tabs(cx))
            .child(div().flex_1().min_h_0().child(self.render_content(cx)));
        let work = h_resizable("main-split")
            .child(
                resizable_panel()
                    .size(px(280.))
                    .size_range(px(180.)..px(560.))
                    .child(self.render_sidebar(cx)),
            )
            .child(resizable_panel().child(main));
        let middle = match self.console_open {
            true => v_resizable("console-split")
                .child(resizable_panel().child(work))
                .child(
                    resizable_panel()
                        .size(px(180.))
                        .child(self.render_console(cx)),
                )
                .into_any_element(),
            false => work.into_any_element(),
        };
        frame
            .on_action(cx.listener(|this, _: &SendRequest, _, cx| {
                if let Some((_, request)) = this.active_request() {
                    request.update(cx, |t, cx| t.send(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SaveRequest, window, cx| this.save(window, cx)))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| this.new_tab(window, cx)))
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| this.close(this.active, window, cx)),
            )
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.step_tab(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousTab, window, cx| this.step_tab(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &Search, window, cx| this.open_palette(window, cx)))
            .on_action(cx.listener(|this, _: &Import, window, cx| this.ask_import(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleConsole, _, cx| this.toggle_console(cx)))
            .on_action(
                cx.listener(|this, _: &CopyAsCurl, window, cx| this.copy_as_curl(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowCode, window, cx| this.show_code(window, cx)))
            .on_action(cx.listener(|this, _: &LoadTest, window, cx| this.load_test(window, cx)))
            .on_action(
                cx.listener(|this, _: &ManageCookies, window, cx| this.open_cookies(window, cx)),
            )
            .child(self.render_top_bar(cx))
            .child(div().flex_1().min_h_0().child(middle))
            .child(self.render_bottom_bar(cx))
    }
}
