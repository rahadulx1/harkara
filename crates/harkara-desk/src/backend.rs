//! Owns the database and sends requests, so the window never waits for either.

use crate::connection::{self, ChannelCommand, ChannelData, ChannelEvent, MethodInfo, Setup};
use crate::document::{pretty_json, Document};
use crate::folders::{self, Link, Side};
use crate::graphql::{Schema, INTROSPECTION};
use crate::tools::{self, Requests};
pub use crate::tools::{Tool, ToolEvent};
use futures_channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
pub use harkara_engine::Execution;
use harkara_engine::{
    items, oauth2, run, send_item, Item, Packages, Registries, RunEvent, RunOptions, Sandbox,
    Session,
};
use harkara_formats::{
    docs, encode_component, export_v21, import, is_disabled, parse_data, v3, Report,
};
use harkara_http::{Client, ClientCert, CookieJar, Response};
use harkara_mock::Mock;
use harkara_model::{Auth, Collection, Fields, Node};
use harkara_protocols::Channel;
use harkara_store::{
    empty_environment, HistoryEntry, KeySource, Place, SearchHit, Store, TreeRow, Vault,
};
use harkara_vars::{Scope, ScopeKind, Variables};
use notify::Watcher;
use serde_json::{json, Value};
use std::{
    cell::Cell,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::JoinHandle,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::oneshot;

/// History is limited to this many entries and this age.
const HISTORY_ENTRIES: usize = 2000;
const HISTORY_SECONDS: i64 = 90 * 24 * 3600;
/// Sessions kept for the collections used last.
const IDLE_SESSIONS: usize = 4;
const HISTORY_SHOWN: usize = 500;
/// How long a login page may stay open.
const LOGIN_LIMIT: Duration = Duration::from_secs(600);
/// How long to wait for more changes in a folder.
const FOLDER_PAUSE: Duration = Duration::from_millis(250);
const SEARCH_RESULTS: usize = 100;

/// Text that must not appear in debug output.
#[derive(Clone)]
pub struct Hidden(String);

impl From<&str> for Hidden {
    fn from(s: &str) -> Self {
        Self(s.into())
    }
}

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(MASK)
    }
}

const MASK: &str = "••••";

/// Secrets to keep out of the console.
#[derive(Clone, Default)]
struct Secrets(Arc<Vec<String>>);

impl Secrets {
    fn new(values: impl Iterator<Item = String>) -> Self {
        // Hiding very short ones would make every message unreadable.
        let mut all: Vec<_> = values.filter(|v| v.chars().count() >= 4).collect();
        let encoded: Vec<_> = all.iter().map(|v| encode_component(v)).collect();
        all.extend(encoded);
        // Longer ones first, because one may contain another.
        all.sort_by_key(|v| std::cmp::Reverse(v.len()));
        all.dedup();
        Self(Arc::new(all))
    }

    fn mask(&self, text: String) -> String {
        let hide = |t: String, s: &String| match t.contains(s.as_str()) {
            true => t.replace(s.as_str(), MASK),
            false => t,
        };
        self.0.iter().fold(text, hide)
    }
}

/// Where a request or folder goes, with the id of its new neighbor or place.
#[derive(Debug, Clone, PartialEq)]
pub enum MoveTo {
    Before(String),
    After(String),
    /// To its end.
    Folder(String),
    Collection(String),
}

#[derive(Debug, Clone)]
pub enum Command {
    /// Text of a file in any supported format.
    Import(String),
    /// Opens the collections of a folder of YAML files and keeps both in step.
    OpenFolder(PathBuf),
    /// Writes a collection to a new folder and keeps both in step.
    SaveToFolder {
        collection: String,
        path: PathBuf,
    },
    /// Stops keeping them in step. The files and the collection stay.
    CloseFolder(String),
    /// Answers [`Event::Conflict`].
    SettleConflict {
        collection: String,
        side: Side,
    },
    Export {
        collection: String,
        path: PathBuf,
    },
    ExportEnvironment {
        id: String,
        path: PathBuf,
    },
    Open(String),
    Save {
        item_id: String,
        item: Value,
    },
    /// Adds a request or folder. Without `folder` it goes to the end of the collection.
    Add {
        collection: String,
        folder: Option<String>,
        item: Value,
        tab: Option<u64>,
    },
    AddCollection(String),
    Rename {
        id: String,
        name: String,
    },
    Duplicate(String),
    Delete(String),
    Move {
        id: String,
        to: MoveTo,
    },
    RenameCollection {
        id: String,
        name: String,
    },
    DeleteCollection(String),
    Search(String),
    Send {
        tab: u64,
        item_id: Option<String>,
        item: Value,
        environment: Option<String>,
    },
    /// Opens the connection of a tab, replacing the one it has.
    Connect {
        tab: u64,
        setup: Setup,
        environment: Option<String>,
    },
    /// Uses the open connection of a tab. Variables in messages are resolved.
    Tell(u64, ChannelCommand),
    /// Asks for the gRPC methods that a tab can call.
    Methods {
        tab: u64,
        setup: Setup,
        environment: Option<String>,
    },
    /// Stops a request, a run or a connection.
    Cancel(u64),
    /// Gets an OAuth 2.0 token for these auth settings, replacing a login that still waits.
    GetToken {
        tab: u64,
        item_id: Option<String>,
        auth: Value,
        environment: Option<String>,
    },
    CancelToken(u64),
    ForgetToken {
        tab: u64,
        item_id: Option<String>,
        auth: Value,
        environment: Option<String>,
    },
    /// Opens the settings that a collection or folder shares with its requests.
    /// Runs until it ends or `Cancel` stops it.
    StartTool {
        tab: u64,
        tool: Tool,
    },
    /// Writes HTML when the file is called so, and Markdown otherwise.
    ExportDocs {
        collection: String,
        path: PathBuf,
    },
    /// Asks a GraphQL server for its schema, with the auth and scripts of this request.
    GetSchema {
        tab: u64,
        item_id: Option<String>,
        item: Value,
        environment: Option<String>,
    },
    OpenParent {
        collection: String,
        folder: Option<String>,
    },
    SaveParent {
        collection: String,
        folder: Option<String>,
        /// `event` and `request.auth`, in the shape of a request.
        item: Value,
        /// Only used for collections, because folders have none.
        variables: Vec<EnvironmentRow>,
        /// The variables before these edits.
        loaded: Vec<EnvironmentRow>,
    },
    /// Runs a collection, or one folder or request of it.
    Run {
        tab: u64,
        collection: String,
        item: Option<String>,
        environment: Option<String>,
        options: RunSettings,
    },
    /// Asks for the variables a tab can use.
    Variables {
        tab: u64,
        item_id: Option<String>,
        /// Used when there is no item.
        collection: Option<String>,
        environment: Option<String>,
    },
    /// Replaces the saved tabs.
    SaveTabs(Vec<Value>),
    AddEnvironment(String),
    OpenEnvironment(String),
    SaveEnvironment {
        id: String,
        name: String,
        rows: Vec<EnvironmentRow>,
        /// The rows before these edits. Whatever else changed since is kept.
        loaded: Vec<EnvironmentRow>,
    },
    DeleteEnvironment(String),
    ClearHistory,
    /// Answered with [`Event::Cookies`], as are the other commands about cookies.
    ListCookies,
    /// Stores the text of a `Set-Cookie` header.
    SetCookie {
        domain: String,
        cookie: String,
    },
    RemoveCookie {
        domain: String,
        path: String,
        name: String,
    },
    ClearCookies,
    /// Window settings, stored as given. Known keys also configure requests.
    SaveSettings(Value),
    /// Stores a secret in the vault, or removes it.
    SetSecret {
        name: String,
        secret: Option<Hidden>,
    },
}

#[derive(Debug, Clone)]
pub enum Event {
    /// News of a mock server, a capture or a load test.
    Tool {
        tab: u64,
        event: ToolEvent,
    },
    /// The answer to `GetSchema`.
    Schema {
        tab: u64,
        result: Result<Arc<Schema>, String>,
    },
    Ready(Ready),
    Collections(Vec<CollectionTree>),
    Environments(Vec<harkara_store::Named>),
    History(Vec<HistoryEntry>),
    Imported {
        name: String,
        report: Report,
    },
    /// A collection was written to a folder. The report names what did not fit.
    Written {
        name: String,
        report: Report,
    },
    Opened {
        item_id: String,
        item: Value,
    },
    /// The request of a tab was stored as a new item.
    Added {
        tab: u64,
        item_id: String,
    },
    Found {
        text: String,
        hits: Vec<SearchHit>,
    },
    Log {
        tab: u64,
        level: String,
        text: String,
    },
    Sent {
        tab: u64,
        outcome: Arc<Outcome>,
    },
    Variables {
        tab: u64,
        variables: Vec<Variable>,
        inherited: Inherited,
    },
    /// Scripts changed the variables of an environment or a collection.
    RowsChanged {
        owner: String,
        rows: Vec<EnvironmentRow>,
    },
    Saved {
        item_id: String,
        item: Value,
    },
    /// The folder of a collection brought a new version of an item.
    Changed {
        item_id: String,
        item: Value,
    },
    /// These files changed here and in the folder. Nothing happens to them until the user decides.
    Conflict {
        collection: String,
        name: String,
        files: Vec<String>,
    },
    /// A request wants to send files that the user has not approved for this owner.
    AskFiles {
        owner: String,
        files: Vec<String>,
    },
    Cookies(Vec<harkara_http::Cookie>),
    /// Names of the secrets in the vault.
    Vault(Vec<String>),
    ParentOpened {
        collection: String,
        folder: Option<String>,
        item: Value,
        variables: Vec<EnvironmentRow>,
    },
    /// A login page to show in the browser. Always http or https.
    OpenUrl(String),
    /// What happened to a token, for people to read.
    Token {
        tab: u64,
        result: Result<String, String>,
    },
    /// What happened on a connection, oldest first.
    Channel {
        tab: u64,
        events: Vec<ChannelEvent>,
    },
    Methods {
        tab: u64,
        result: Result<Vec<MethodInfo>, String>,
    },
    RunStep {
        tab: u64,
        step: Arc<Execution>,
    },
    RunDone {
        tab: u64,
        error: Option<String>,
    },
    EnvironmentOpened {
        id: String,
        name: String,
        rows: Vec<EnvironmentRow>,
    },
    Notice {
        error: bool,
        text: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct Ready {
    pub secrets: Vec<String>,
    pub collections: Vec<CollectionTree>,
    pub environments: Vec<harkara_store::Named>,
    pub history: Vec<HistoryEntry>,
    pub tabs: Vec<Value>,
    pub settings: Value,
}

#[derive(Debug, Clone)]
pub struct CollectionTree {
    pub id: String,
    pub name: String,
    pub rows: Arc<[TreeRow]>,
    /// Where the collection lives as files, if it does.
    pub folder: Option<PathBuf>,
}

/// What the user chose for a run.
#[derive(Debug, Clone, Default)]
pub struct RunSettings {
    /// Defaults to the number of data rows.
    pub iterations: Option<usize>,
    pub delay_ms: u64,
    pub stop_on_failure: bool,
    /// Text of a JSON or CSV file. Empty means no data.
    pub data: String,
}

/// A variable and the value it has for a request.
#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub scope: &'static str,
    pub secret: bool,
}

/// What a request gets from its folders and collection.
#[derive(Debug, Clone, Default)]
pub struct Inherited {
    pub auth: Option<Auth>,
    pub behavior: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnvironmentRow {
    pub key: String,
    /// Exported with the environment.
    pub shared: Value,
    /// Only on this machine; wins over `shared`.
    pub local: Option<Value>,
    pub secret: bool,
    pub enabled: bool,
}

#[derive(Debug)]
pub struct Outcome {
    pub execution: Execution,
    pub response: Option<Arc<Response>>,
    /// Indented JSON.
    pub pretty: Option<Arc<Document>>,
    pub raw: Option<Arc<Document>>,
}

enum Message {
    User(Box<Command>),
    Done(Box<Finished>),
    Token(Box<Login>),
    /// Something happened in the folder of a collection.
    Folder(String),
    /// A tool ended, with what it captured.
    Tool {
        tab: u64,
        result: Result<String, String>,
        captured: Requests,
    },
    Quit,
}

/// A collection with a folder.
struct OpenFolder {
    link: Link,
    /// Watches until it is dropped.
    _watcher: Option<notify::RecommendedWatcher>,
    /// The last thing the user was told, so that nothing is said twice.
    told: Option<String>,
}

struct Finished {
    tab: u64,
    collection: Option<String>,
    environment: Option<String>,
    /// Scopes as they were before the request, to find out what scripts changed.
    before: [Scope; 3],
    /// As it was given to the scripts.
    vault: Option<Fields>,
    session: Session,
    result: Done,
}

/// Names a login, so the end of a replaced one is ignored.
struct Login {
    owner: String,
    tab: u64,
    auth: Auth,
    result: Result<oauth2::Token, String>,
}

enum Done {
    Sent(Box<HistoryEntry>, Box<Outcome>),
    Ran(Option<String>),
}

const SCOPES: [ScopeKind; 3] = [
    ScopeKind::Environment,
    ScopeKind::Collection,
    ScopeKind::Global,
];

/// Dropping it saves everything and stops the thread.
pub struct Backend {
    messages: mpsc::Sender<Message>,
    thread: Option<JoinHandle<()>>,
}

impl Backend {
    pub fn start(
        database: PathBuf,
        keys: Box<dyn KeySource + Send>,
    ) -> (Self, UnboundedReceiver<Event>) {
        let (events, receiver) = unbounded();
        let (messages, inbox) = mpsc::channel();
        let own = messages.clone();
        let thread =
            std::thread::spawn(
                move || match Worker::new(&database, keys, own, events.clone()) {
                    Ok(worker) => worker.run(inbox),
                    Err(e) => {
                        let text = format!("could not open {}: {e}", database.display());
                        let _ = events.unbounded_send(Event::Notice { error: true, text });
                    }
                },
            );
        let backend = Self {
            messages,
            thread: Some(thread),
        };
        (backend, receiver)
    }

    pub fn send(&self, command: Command) {
        let _ = self.messages.send(Message::User(Box::new(command)));
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.messages.send(Message::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

struct Worker {
    folders: HashMap<String, OpenFolder>,
    /// Set when a collection may have changed, so that its folder is brought up to date.
    touched: Cell<bool>,
    store: Store,
    workspace: String,
    events: UnboundedSender<Event>,
    messages: mpsc::Sender<Message>,
    runtime: tokio::runtime::Runtime,
    client: Client,
    /// Asked only when the vault is used, because the system may ask the user in turn.
    keys: Box<dyn KeySource + Send>,
    cookies: Arc<CookieJar>,
    tokens: Arc<oauth2::Tokens>,
    /// Logins that wait for the browser.
    logins: HashMap<u64, oneshot::Sender<()>>,
    settings: harkara_engine::Settings,
    /// Sessions that wait for the next request, because a script sandbox is slow to start.
    idle: Vec<Session>,
    /// Starting one takes a moment, so the next one is always ready.
    spare: Sandbox,
    /// The folder of the database.
    data: PathBuf,
    packages: Packages,
    running: HashMap<u64, oneshot::Sender<()>>,
    channels: HashMap<
        u64,
        (
            tokio::sync::mpsc::UnboundedSender<ChannelCommand>,
            Variables,
        ),
    >,
}

struct PreparedRun {
    collection: Collection,
    /// The variables before scripts change them.
    before: [Scope; 3],
    session: Session,
    secrets: Secrets,
}

struct Prepared {
    request: Item,
    /// The collection.
    owner: Option<String>,
    /// The variables before scripts change them.
    before: [Scope; 3],
    session: Session,
    secrets: Secrets,
}

impl Worker {
    fn new(
        path: &std::path::Path,
        keys: Box<dyn KeySource + Send>,
        messages: mpsc::Sender<Message>,
        events: UnboundedSender<Event>,
    ) -> Result<Self, Failure> {
        let mut store = Store::open(path)?;
        let workspace = store.workspaces()?.remove(0).id;
        store.prune_history(HISTORY_ENTRIES, now() - HISTORY_SECONDS)?;
        let cookies = store
            .setting("cookies")?
            .and_then(|c| CookieJar::from_json(&c))
            .unwrap_or_default();
        let tokens = store.setting("tokens")?.unwrap_or_default();
        let app = store.setting("app")?.unwrap_or_else(|| json!({}));
        let mut worker = Self {
            folders: HashMap::new(),
            touched: Cell::new(false),
            settings: engine_settings(&app),
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?,
            client: Client::new(),
            keys,
            cookies: Arc::new(cookies),
            tokens: Arc::new(oauth2::Tokens::from_json(&tokens)),
            logins: HashMap::new(),
            idle: vec![],
            spare: Session::warm_sandbox(),
            data: path.parent().unwrap_or(Path::new("")).to_owned(),
            packages: Packages::new(&path.with_file_name("packages"), Registries::from_env()),
            running: HashMap::new(),
            channels: HashMap::new(),
            store,
            workspace,
            messages,
            events,
        };
        for c in worker.store.collections(&worker.workspace)? {
            let link = worker.store.setting(&folder_key(&c.id))?;
            if let Some(link) = link.as_ref().and_then(Link::from_value) {
                worker.watch(c.id, link);
            }
        }
        worker.emit(Event::Ready(Ready {
            collections: worker.trees()?,
            environments: worker.store.environments(&worker.workspace)?,
            history: worker.store.history(&worker.workspace, HISTORY_SHOWN)?,
            tabs: worker.store.tabs(&worker.workspace)?,
            settings: app,
            secrets: worker.store.secret_names()?,
        }));
        worker.sync_folders();
        Ok(worker)
    }

    fn emit(&self, event: Event) {
        let _ = self.events.unbounded_send(event);
    }

    fn notice(&self, error: bool, text: impl Into<String>) {
        self.emit(Event::Notice {
            error,
            text: text.into(),
        });
    }

    fn run(mut self, inbox: mpsc::Receiver<Message>) {
        while let Ok(message) = inbox.recv() {
            let result = match message {
                Message::User(command) => self.command(*command),
                Message::Done(finished) => self.finish(*finished),
                Message::Token(login) => self.finish_token(*login),
                Message::Tool {
                    tab,
                    result,
                    captured,
                } => {
                    self.running.remove(&tab);
                    let stored = self.keep_captured(&captured);
                    let event = ToolEvent::Done(result);
                    self.emit(Event::Tool { tab, event });
                    stored
                }
                Message::Folder(id) => {
                    self.sync_folder(&id, None);
                    Ok(())
                }
                Message::Quit => break,
            };
            if let Err(e) = result {
                self.notice(true, e.to_string());
            }
            if self.touched.take() {
                self.sync_folders();
            }
        }
        self.runtime.shutdown_background();
    }

    fn trees(&self) -> Result<Vec<CollectionTree>, Failure> {
        let collections = self.store.collections(&self.workspace)?;
        let tree = |c: harkara_store::Named| {
            Ok(CollectionTree {
                rows: self.store.tree(&c.id)?.into(),
                folder: self.folders.get(&c.id).map(|f| f.link.path.clone()),
                id: c.id,
                name: c.name,
            })
        };
        collections.into_iter().map(tree).collect()
    }

    fn show_collections(&self) -> Result<(), Failure> {
        self.touched.set(true);
        self.emit(Event::Collections(self.trees()?));
        Ok(())
    }

    fn watch(&mut self, id: String, link: Link) {
        let handle = self.runtime.handle().clone();
        let (messages, collection) = (self.messages.clone(), id.clone());
        let waiting = Arc::new(AtomicBool::new(false));
        let heard = move |event: notify::Result<notify::Event>| {
            if event.is_ok_and(|e| e.kind.is_access()) || waiting.swap(true, Ordering::Relaxed) {
                return;
            }
            // Several files usually change together.
            let (messages, collection) = (messages.clone(), collection.clone());
            let waiting = waiting.clone();
            handle.spawn(async move {
                tokio::time::sleep(FOLDER_PAUSE).await;
                waiting.store(false, Ordering::Relaxed);
                let _ = messages.send(Message::Folder(collection));
            });
        };
        let watcher = notify::recommended_watcher(heard).and_then(|mut w| {
            w.watch(&link.path, notify::RecursiveMode::Recursive)?;
            Ok(w)
        });
        let folder = OpenFolder {
            link,
            _watcher: watcher.ok(),
            told: None,
        };
        self.folders.insert(id, folder);
    }

    fn sync_folders(&mut self) {
        let mut ids: Vec<_> = self.folders.keys().cloned().collect();
        ids.sort();
        for id in ids {
            self.sync_folder(&id, None);
        }
    }

    fn sync_folder(&mut self, id: &str, decision: Option<Side>) {
        let Some(mut folder) = self.folders.remove(id) else {
            return;
        };
        if folders::is_busy(&folder.link.path) {
            let (messages, id) = (self.messages.clone(), id.to_owned());
            self.runtime.spawn(async move {
                tokio::time::sleep(FOLDER_PAUSE).await;
                let _ = messages.send(Message::Folder(id));
            });
        } else {
            match self.exchange(id, &mut folder, decision) {
                Ok(()) => {}
                // The collection is gone. Its files stay.
                Err(_) if self.store.collection_fields(id).is_err() => {
                    let _ = self.store.set_setting(&folder_key(id), &Value::Null);
                    return;
                }
                Err(e) => {
                    let text = e.to_string();
                    if folder.told.as_ref() != Some(&text) {
                        self.notice(true, text.clone());
                        folder.told = Some(text);
                    }
                }
            }
        }
        self.folders.insert(id.to_owned(), folder);
    }

    fn exchange(
        &mut self,
        id: &str,
        folder: &mut OpenFolder,
        decision: Option<Side>,
    ) -> Result<(), Failure> {
        let before = folder.link.clone();
        let done = folder.link.sync(&mut self.store, id, decision)?;
        if folder.link != before {
            self.store
                .set_setting(&folder_key(id), &folder.link.to_value())?;
        }
        for item_id in done.changed {
            let item = self.store.item(&item_id)?;
            self.emit(Event::Changed { item_id, item });
        }
        if done.fields_changed {
            let fields = self.store.collection_fields(id)?;
            let rows = variable_rows(&fields["variable"], self.store.collection_local(id)?);
            self.emit(Event::RowsChanged {
                owner: id.into(),
                rows,
            });
        }
        let name = self.store.collection_fields(id)?["info"]["name"].clone();
        let name = name.as_str().unwrap_or_default().to_owned();
        let told = match done.conflicts.is_empty() {
            true => None,
            false => Some(done.conflicts.join("\n")),
        };
        if told.is_some() && told != folder.told {
            self.emit(Event::Conflict {
                collection: id.into(),
                name,
                files: done.conflicts,
            });
        }
        folder.told = told;
        if done.reloaded || done.written > 0 {
            // The folder may bring back what `trees` leaves out while it is being synced.
            let mut trees = self.trees()?;
            if let Some(tree) = trees.iter_mut().find(|t| t.id == id) {
                tree.folder = Some(folder.link.path.clone());
            }
            self.emit(Event::Collections(trees));
        }
        Ok(())
    }

    fn open_folder(&mut self, path: &Path) -> Result<(), Failure> {
        let found = folders::find_collections(path);
        if found.is_empty() {
            return Err(format!("{} holds no collection in the v3 format", path.display()).into());
        }
        for path in found {
            if self.folders.values().any(|f| f.link.path == path) {
                self.notice(false, format!("{} is open already", path.display()));
                continue;
            }
            let (id, link, report) = Link::open(&mut self.store, &self.workspace, &path)?;
            self.store.set_setting(&folder_key(&id), &link.to_value())?;
            self.watch(id.clone(), link);
            let name = self.store.collection_fields(&id)?["info"]["name"].clone();
            self.emit(Event::Imported {
                name: name.as_str().unwrap_or_default().into(),
                report,
            });
        }
        let environments = std::fs::read_dir(path.join("postman/environments"));
        let mut files: Vec<_> = environments.into_iter().flatten().flatten().collect();
        files.sort_by_key(std::fs::DirEntry::file_name);
        for file in files {
            let name = file.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".environment.yaml") else {
                continue;
            };
            let text = std::fs::read_to_string(file.path()).map_err(Failure::from);
            match text.and_then(|t| Ok(v3::read_environment(stem, &t)?)) {
                Ok(e) => _ = self.store.add_environment(&self.workspace, &e)?,
                Err(e) => self.notice(true, e.to_string()),
            }
        }
        self.show_environments()?;
        self.show_collections()
    }

    fn show_environments(&self) -> Result<(), Failure> {
        let list = self.store.environments(&self.workspace)?;
        self.emit(Event::Environments(list));
        Ok(())
    }

    fn command(&mut self, command: Command) -> Result<(), Failure> {
        match command {
            Command::Import(text) => {
                self.import(&text)
                    .map_err(|e| format!("could not import: {e}"))?;
            }
            Command::OpenFolder(path) => self.open_folder(&path)?,
            Command::SaveToFolder { collection, path } => {
                let (link, report) = Link::create(&mut self.store, &collection, &path)?;
                self.store
                    .set_setting(&folder_key(&collection), &link.to_value())?;
                self.watch(collection.clone(), link);
                let name = self.store.collection_fields(&collection)?["info"]["name"].clone();
                self.emit(Event::Written {
                    name: name.as_str().unwrap_or_default().into(),
                    report,
                });
                self.show_collections()?;
            }
            Command::CloseFolder(id) => {
                self.folders.remove(&id);
                self.store.set_setting(&folder_key(&id), &Value::Null)?;
                self.show_collections()?;
            }
            Command::SettleConflict { collection, side } => {
                self.sync_folder(&collection, Some(side));
            }
            Command::Export { collection, path } => {
                let value = export_v21(&self.store.collection(&collection)?);
                self.write(&path, &value)?;
            }
            Command::ExportEnvironment { id, path } => {
                let environment = self.store.environment(&id)?;
                self.write(&path, &environment.to_value())?;
                let secrets = environment.secret_keys();
                if !secrets.is_empty() {
                    let text = format!(
                        "The file contains the shared values of secret variables: {}",
                        secrets.join(", ")
                    );
                    self.notice(true, text);
                }
            }
            Command::Open(item_id) => {
                let item = self.store.item(&item_id)?;
                self.emit(Event::Opened { item_id, item });
            }
            Command::Save { item_id, item } => {
                self.store.set_item(&item_id, &item)?;
                self.show_collections()?;
                self.emit(Event::Saved { item_id, item });
            }
            Command::Add {
                collection,
                folder,
                item,
                tab,
            } => {
                let place = match &folder {
                    Some(f) => Place::EndOfFolder(f),
                    None => Place::EndOfCollection(&collection),
                };
                let item_id = self.store.add_item(place, &item)?;
                self.show_collections()?;
                match tab {
                    Some(tab) => self.emit(Event::Added { tab, item_id }),
                    None if item["item"].is_null() => self.emit(Event::Opened { item_id, item }),
                    None => {}
                }
            }
            Command::AddCollection(name) => {
                self.store
                    .add_collection(&self.workspace, &Collection::new(&name))?;
                self.show_collections()?;
            }
            Command::Rename { id, name } => {
                let mut item = self.store.item(&id)?;
                item["name"] = name.into();
                self.store.set_item(&id, &item)?;
                self.show_collections()?;
            }
            Command::Duplicate(id) => {
                self.store.duplicate_item(&id)?;
                self.show_collections()?;
            }
            Command::Delete(id) => {
                self.store.delete_item(&id)?;
                self.show_collections()?;
            }
            Command::Move { id, to } => {
                let place = match &to {
                    MoveTo::Before(other) => Place::Before(other),
                    MoveTo::After(other) => Place::After(other),
                    MoveTo::Folder(folder) => Place::EndOfFolder(folder),
                    MoveTo::Collection(collection) => Place::EndOfCollection(collection),
                };
                self.store.move_item(&id, place)?;
                self.show_collections()?;
            }
            Command::RenameCollection { id, name } => {
                let mut fields = self.store.collection_fields(&id)?;
                if let Some(info) = fields.get_mut("info") {
                    info["name"] = name.into();
                }
                self.store.set_collection_fields(&id, &fields)?;
                self.show_collections()?;
            }
            Command::DeleteCollection(id) => {
                self.store.delete_collection(&id)?;
                self.show_collections()?;
            }
            Command::Search(text) => {
                let hits = self.store.search(&text, SEARCH_RESULTS)?;
                self.emit(Event::Found { text, hits });
            }
            Command::Send {
                tab,
                item_id,
                item,
                environment,
            } => {
                if let Err(e) = self.start(tab, item_id, item, environment) {
                    // The tab waits for an answer, so it needs one here too.
                    self.emit(Event::Sent {
                        tab,
                        outcome: Arc::new(failure(e.to_string())),
                    });
                }
            }
            Command::StartTool { tab, tool } => {
                if let Err(e) = self.start_tool(tab, tool) {
                    let event = ToolEvent::Done(Err(e.to_string()));
                    self.emit(Event::Tool { tab, event });
                }
            }
            Command::ExportDocs { collection, path } => {
                let collection = self.store.collection(&collection)?;
                let is_html = path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("html"));
                let text = match is_html {
                    true => docs::html(&collection),
                    false => docs::markdown(&collection),
                };
                self.write_file(&path, text.as_bytes())?;
            }
            Command::GetSchema {
                tab,
                item_id,
                item,
                environment,
            } => {
                if let Err(e) = self.get_schema(tab, item_id, item, environment) {
                    self.emit(Event::Schema {
                        tab,
                        result: Err(e.to_string()),
                    });
                }
            }
            Command::OpenParent { collection, folder } => {
                let fields = self.parent(&collection, folder.as_deref())?;
                let name = match &folder {
                    Some(_) => &fields["name"],
                    None => &fields["info"]["name"],
                };
                let mut item = json!({"name": name, "request": {}});
                for (from, to) in [("event", "/event"), ("auth", "/request/auth")] {
                    if !fields[from].is_null() {
                        put(&mut item, to, fields[from].clone());
                    }
                }
                let variables = match &folder {
                    Some(_) => vec![],
                    None => {
                        let local = self.store.collection_local(&collection)?;
                        variable_rows(&fields["variable"], local)
                    }
                };
                self.emit(Event::ParentOpened {
                    collection,
                    folder,
                    item,
                    variables,
                });
            }
            Command::SaveParent {
                collection,
                folder,
                item,
                variables,
                loaded,
            } => self.save_parent(&collection, folder.as_deref(), &item, &variables, &loaded)?,
            Command::GetToken {
                tab,
                item_id,
                auth,
                environment,
            } => match self
                .resolved_auth(&auth, item_id.as_deref(), environment.as_deref())
                .and_then(|a| {
                    let owner = self.owner_of(item_id.as_deref())?.unwrap_or_default();
                    Ok((a, owner, self.request_settings()?))
                }) {
                Ok((auth, owner, settings)) => self.get_token(tab, auth, owner, settings),
                Err(e) => self.emit(Event::Token {
                    tab,
                    result: Err(e.to_string()),
                }),
            },
            Command::CancelToken(tab) => {
                if let Some(cancel) = self.logins.remove(&tab) {
                    let _ = cancel.send(());
                }
            }
            Command::ForgetToken {
                tab,
                item_id,
                auth,
                environment,
            } => {
                let auth = self.resolved_auth(&auth, item_id.as_deref(), environment.as_deref())?;
                let owner = self.owner_of(item_id.as_deref())?.unwrap_or_default();
                self.tokens.remove(&owner, &auth);
                self.save_tokens()?;
                let result = Ok("Token removed".into());
                self.emit(Event::Token { tab, result });
            }
            Command::Run {
                tab,
                collection,
                item,
                environment,
                options,
            } => {
                if let Err(e) = self.start_run(tab, collection, item, environment, options) {
                    let error = Some(e.to_string());
                    self.emit(Event::RunDone { tab, error });
                }
            }
            Command::Connect {
                tab,
                setup,
                environment,
            } => {
                if let Err(e) = self.connect(tab, setup, environment.as_deref()) {
                    let events = vec![ChannelEvent::Closed {
                        reason: e.to_string(),
                        error: true,
                    }];
                    self.emit(Event::Channel { tab, events });
                }
            }
            Command::Tell(tab, command) => {
                if let Some((sender, variables)) = self.channels.get(&tab) {
                    let command = match command {
                        ChannelCommand::Message {
                            name,
                            data: ChannelData::Text(t),
                        } => ChannelCommand::Message {
                            name: name.map(|n| variables.resolve(&n)),
                            data: ChannelData::Text(variables.resolve(&t)),
                        },
                        ChannelCommand::Subscribe(t) => {
                            ChannelCommand::Subscribe(variables.resolve(&t))
                        }
                        other => other,
                    };
                    let _ = sender.send(command);
                }
            }
            Command::Methods {
                tab,
                setup,
                environment,
            } => {
                let variables = self.connection_variables(environment.as_deref())?;
                let setup = setup.resolved(&variables);
                let mut settings = self.request_settings()?.connection();
                // The user typed this address.
                settings.unix_sockets = None;
                let (client, events) = (self.client.clone(), self.events.clone());
                self.runtime.spawn(async move {
                    let result = setup.schema(&client, &settings).await;
                    let result = result.map(|s| connection::methods(&s));
                    let _ = events.unbounded_send(Event::Methods { tab, result });
                });
            }
            Command::Cancel(tab) => {
                self.channels.remove(&tab);
                if let Some(cancel) = self.running.remove(&tab) {
                    let _ = cancel.send(());
                }
            }
            Command::Variables {
                tab,
                item_id,
                collection,
                environment,
            } => {
                let owner = match &item_id {
                    Some(id) => Some(self.store.collection_of(id)?),
                    None => collection,
                };
                let scopes = self.scopes(owner.as_deref(), environment.as_deref())?;
                let mut variables: Vec<Variable> = vec![];
                let hidden = self.secret_keys(environment.as_deref())?;
                for (scope, name) in scopes.iter().zip(["environment", "collection", "globals"]) {
                    for (key, value) in scope.iter() {
                        if !variables.iter().any(|v| v.name == *key) {
                            variables.push(Variable {
                                name: key.clone(),
                                secret: name == "environment" && hidden.contains(key),
                                value: plain(value),
                                scope: name,
                            });
                        }
                    }
                }
                for name in self.store.secret_names()? {
                    variables.push(Variable {
                        name: format!("vault:{name}"),
                        value: String::new(),
                        scope: "vault",
                        secret: true,
                    });
                }
                // What an empty request in this place would get.
                let inherited = match &item_id {
                    Some(id) => {
                        let empty = json!({"name": "", "request": {}});
                        items(&self.store.context_of(id, &empty)?, &[])?.pop()
                    }
                    None => None,
                };
                let inherited = inherited.map(|i| Inherited {
                    auth: i.auth,
                    behavior: i.behavior,
                });
                self.emit(Event::Variables {
                    tab,
                    variables,
                    inherited: inherited.unwrap_or_default(),
                });
            }
            Command::SaveTabs(tabs) => self.store.save_tabs(&self.workspace, &tabs)?,
            Command::AddEnvironment(name) => {
                self.store
                    .add_environment(&self.workspace, &empty_environment(&name))?;
                self.show_environments()?;
            }
            Command::OpenEnvironment(id) => {
                let file = self.store.environment(&id)?.to_value();
                let local = self.store.environment_local(&id)?;
                self.emit(Event::EnvironmentOpened {
                    name: plain(&file["name"]),
                    rows: variable_rows(&file["values"], local),
                    id,
                });
            }
            Command::SaveEnvironment {
                id,
                name,
                rows,
                loaded,
            } => {
                self.save_environment(&id, &name, &rows, &loaded)?;
                self.show_environments()?;
            }
            Command::DeleteEnvironment(id) => {
                self.store.delete_environment(&id)?;
                self.show_environments()?;
            }
            Command::ClearHistory => {
                self.store.prune_history(0, i64::MAX)?;
                self.emit(Event::History(vec![]));
            }
            Command::ClearCookies => {
                self.cookies.clear();
                self.cookies_changed()?;
            }
            Command::ListCookies => self.show_cookies(),
            Command::SetCookie { domain, cookie } => {
                // `https`, so that cookies with `Secure` are accepted too.
                self.cookies.set(&cookie, &format!("https://{domain}/"))?;
                self.cookies_changed()?;
            }
            Command::RemoveCookie { domain, path, name } => {
                self.cookies.remove(&domain, &path, &name);
                self.cookies_changed()?;
            }
            Command::SetSecret { name, secret } => {
                match secret {
                    Some(Hidden(secret)) => {
                        Vault::open(&mut self.store, &*self.keys)?.set(&name, &secret)?;
                    }
                    None => self.store.remove_secret(&name)?,
                }
                self.emit(Event::Vault(self.store.secret_names()?));
            }
            Command::SaveSettings(app) => {
                self.settings = engine_settings(&app);
                self.store.set_setting("app", &app)?;
            }
        }
        Ok(())
    }

    fn write(&self, path: &std::path::Path, value: &Value) -> Result<(), Failure> {
        self.write_file(path, &serde_json::to_vec_pretty(value)?)
    }

    fn write_file(&self, path: &std::path::Path, content: &[u8]) -> Result<(), Failure> {
        std::fs::write(path, content)
            .map_err(|e| format!("could not write {}: {e}", path.display()))?;
        self.notice(false, format!("Exported to {}", path.display()));
        Ok(())
    }

    fn import(&mut self, text: &str) -> Result<(), Failure> {
        let found = import(text)?;
        for environment in &found.environments {
            self.store
                .add_environment(&self.workspace, &environment.to_value())?;
            self.emit(Event::Imported {
                name: environment.name().into(),
                report: Report::default(),
            });
        }
        if !found.environments.is_empty() {
            self.show_environments()?;
        }
        for (collection, report) in found.collections {
            self.store.add_collection(&self.workspace, &collection)?;
            self.emit(Event::Imported {
                name: collection.name().into(),
                report,
            });
        }
        self.show_collections()
    }

    fn save_environment(
        &mut self,
        id: &str,
        name: &str,
        rows: &[EnvironmentRow],
        loaded: &[EnvironmentRow],
    ) -> Result<(), Failure> {
        let mut file = self.store.environment(id)?.to_value();
        let old = file["values"].take();
        file["name"] = name.into();
        let current = variable_rows(&old, self.store.environment_local(id)?);
        let (values, local) = merge_rows(&old, &combine(&current, loaded, rows), false);
        file["values"] = values.into();
        self.store.set_environment(id, &file)?;
        self.store.set_local_values(id, &Value::Object(local))?;
        Ok(())
    }

    /// The fields of a collection or folder.
    fn parent(&self, collection: &str, folder: Option<&str>) -> Result<Value, Failure> {
        Ok(match folder {
            Some(id) => self.store.item(id)?,
            None => self.store.collection_fields(collection)?.into(),
        })
    }

    fn save_parent(
        &mut self,
        collection: &str,
        folder: Option<&str>,
        item: &Value,
        variables: &[EnvironmentRow],
        loaded: &[EnvironmentRow],
    ) -> Result<(), Failure> {
        let Value::Object(mut fields) = self.parent(collection, folder)? else {
            return Err("the collection is damaged".into());
        };
        for (key, value) in [
            ("event", &item["event"]),
            ("auth", &item["request"]["auth"]),
        ] {
            match value {
                Value::Null => fields.shift_remove(key),
                v => fields.insert(key.into(), v.clone()),
            };
        }
        if let Some(id) = folder {
            self.touched.set(true);
            return Ok(self.store.set_item(id, &fields.into())?);
        }
        let old = fields.get("variable").cloned().unwrap_or_default();
        let current = variable_rows(&old, self.store.collection_local(collection)?);
        let (values, local) = merge_rows(&old, &combine(&current, loaded, variables), true);
        if values.is_empty() {
            fields.shift_remove("variable");
        } else {
            fields.insert("variable".into(), values.into());
        }
        self.store.set_collection_fields(collection, &fields)?;
        self.store.set_collection_local(collection, &local)?;
        self.touched.set(true);
        Ok(())
    }

    /// Environment, collection and global variables, in the order of [`SCOPES`].
    fn scopes(
        &self,
        collection: Option<&str>,
        environment: Option<&str>,
    ) -> Result<[Scope; 3], Failure> {
        let environment = match environment {
            Some(id) => self.store.environment(id)?.scope(),
            None => Scope::default(),
        };
        let collection = match collection {
            Some(id) => {
                let fields = self.store.collection_fields(id)?;
                let values = fields.get("variable").cloned().unwrap_or_default();
                let mut scope = Scope::from_values(&values);
                let mut local = self.store.collection_local(id)?;
                local.retain(|k, _| !is_disabled(&values, k));
                apply_local(&mut scope, local);
                scope
            }
            None => Scope::default(),
        };
        let globals = self.store.setting("globals")?.unwrap_or_default();
        let globals = globals.as_object().cloned().unwrap_or_default();
        Ok([environment, collection, Scope::from_object(globals)])
    }

    fn get_schema(
        &mut self,
        tab: u64,
        item_id: Option<String>,
        mut item: Value,
        environment: Option<String>,
    ) -> Result<(), Failure> {
        item["request"]["method"] = "POST".into();
        item["request"]["body"] =
            json!({"mode": "graphql", "graphql": {"query": INTROSPECTION, "variables": ""}});
        let mut ready = self.prepare(item_id.as_deref(), &item, environment.as_deref())?;
        // Tests are written for the real answer.
        ready.request.after.clear();
        let limit = &mut ready.session.settings.request_timeout;
        *limit = limit.or(Some(Duration::from_secs(60)));
        let (events, secrets) = (self.events.clone(), ready.secrets);
        self.runtime.spawn(async move {
            let mut response = None;
            let mut emit = |event: RunEvent| match event {
                RunEvent::Console { level, args } => log(&events, tab, level, &args, &secrets),
                RunEvent::Response(r) => response = Some(r),
                _ => {}
            };
            let done = send_item(&mut ready.session, ready.request, &mut emit).await;
            let result = match response {
                Some(r) => tokio::task::spawn_blocking(move || Schema::from_response(&r.body))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string())),
                None => Err(done
                    .request_error
                    .unwrap_or_else(|| "there was no answer".into())),
            };
            let result = result.map(Arc::new);
            let _ = events.unbounded_send(Event::Schema { tab, result });
        });
        Ok(())
    }

    /// Everything that sending a request needs.
    fn prepare(
        &mut self,
        item_id: Option<&str>,
        item: &Value,
        environment: Option<&str>,
    ) -> Result<Prepared, Failure> {
        let collection = match item_id {
            Some(id) => self.store.context_of(id, item)?,
            None => {
                let mut c = Collection::new("");
                c.items = vec![Node::from_value(item.clone())];
                c
            }
        };
        let request = items(&collection, &[])?
            .pop()
            .ok_or("there is no request to send")?;
        let owner = item_id.map(|id| self.store.collection_of(id));
        let owner = owner.transpose()?;
        let before = self.scopes(owner.as_deref(), environment)?;
        let mut session = self.session(owner.as_deref(), &before)?;
        let text = collection.to_value().to_string();
        let secrets = self.prepare_secrets(&mut session, owner.as_deref(), environment, &text)?;
        self.limit_access(
            &mut session,
            owner.as_deref(),
            std::slice::from_ref(&request),
        )?;
        Ok(Prepared {
            request,
            owner,
            before,
            session,
            secrets,
        })
    }

    fn start(
        &mut self,
        tab: u64,
        item_id: Option<String>,
        item: Value,
        environment: Option<String>,
    ) -> Result<(), Failure> {
        let Prepared {
            request,
            owner,
            before,
            mut session,
            secrets,
        } = self.prepare(item_id.as_deref(), &item, environment.as_deref())?;
        let vault = session.variables.vault.clone();
        let (cancel, cancelled) = oneshot::channel();
        self.running.insert(tab, cancel);

        let (events, messages, client) = (
            self.events.clone(),
            self.messages.clone(),
            self.client.clone(),
        );
        let cookies = self.cookies.clone();
        self.runtime.spawn(async move {
            let typed = harkara_model::Request::from_value(&item["request"]);
            let mut history = HistoryEntry {
                at: now(),
                method: typed.method.clone(),
                url: typed.url.to_string(),
                request: item,
                ..Default::default()
            };
            session.settings.on_event = Some(harkara_http::EventSink::new({
                let (events, secrets) = (events.clone(), secrets.clone());
                move |e| {
                    let text = format!("{}: {}", e.event, e.data);
                    log(&events, tab, "event".into(), &[text.into()], &secrets);
                }
            }));
            let started = std::time::Instant::now();
            let mut response = None;
            let mut emit = |event: RunEvent| match event {
                RunEvent::Console { level, args } => log(&events, tab, level, &args, &secrets),
                RunEvent::Response(r) => response = Some(r),
                _ => {}
            };
            let result = tokio::select! {
                execution = send_item(&mut session, request, &mut emit) => Some(execution),
                Ok(()) = cancelled => None,
            };
            let outcome = match result {
                None => {
                    // The sandbox may still be busy with a script, so the session is not reused.
                    session = Session::sharing(client, cookies);
                    for (kind, scope) in SCOPES.into_iter().zip(&before) {
                        *session.variables.scope_mut(kind) = scope.clone();
                    }
                    failure("cancelled".into())
                }
                Some(execution) => {
                    if let Some(first) = execution.exchanges.first() {
                        history.url = first.url.clone();
                    }
                    history.status = execution.exchanges.last().map(|x| x.status);
                    let show = move || show(execution, response);
                    match tokio::task::spawn_blocking(show).await {
                        Ok(outcome) => outcome,
                        Err(e) => failure(e.to_string()),
                    }
                }
            };
            for x in &outcome.execution.exchanges {
                let ms = x.timing.total.as_millis();
                let text = format!("{} {} → {} ({ms} ms)", x.method, x.url, x.status);
                log(&events, tab, "request".into(), &[text.into()], &secrets);
            }
            history.duration_ms = started.elapsed().as_millis() as u64;
            if let Some(response) = &outcome.response {
                history.duration_ms = response.total_time().as_millis() as u64;
            }
            let _ = messages.send(Message::Done(Box::new(Finished {
                tab,
                collection: owner,
                environment,
                before,
                vault,
                session,
                result: Done::Sent(Box::new(history), Box::new(outcome)),
            })));
        });
        Ok(())
    }

    fn cookies_changed(&mut self) -> Result<(), Failure> {
        self.store.set_setting("cookies", &self.cookies.to_json())?;
        self.show_cookies();
        Ok(())
    }

    fn show_cookies(&self) {
        let mut all = self.cookies.all();
        all.sort_by(|a, b| (&a.domain, &a.path, &a.name).cmp(&(&b.domain, &b.path, &b.name)));
        self.emit(Event::Cookies(all));
    }

    fn save_tokens(&mut self) -> Result<(), Failure> {
        Ok(self.store.set_setting("tokens", &self.tokens.to_json())?)
    }

    /// The collection of an item. The settings of a collection pass its own id.
    fn owner_of(&self, item_id: Option<&str>) -> Result<Option<String>, Failure> {
        let owner = item_id.map(|id| match self.store.collection_of(id) {
            Err(_) if self.store.collection_fields(id).is_ok() => Ok(id.to_owned()),
            found => found,
        });
        Ok(owner.transpose()?)
    }

    /// Limits a session to what the user allowed this owner, and asks about files.
    fn limit_access(
        &mut self,
        session: &mut Session,
        owner: Option<&str>,
        requests: &[Item],
    ) -> Result<(), Failure> {
        let owner = owner.unwrap_or_default();
        let app = self.store.setting("app")?.unwrap_or_default();
        let domains = app["cookieDomains"].as_str().unwrap_or_default();
        let domains = domains
            .split([',', ' '])
            .map(|d| d.trim_start_matches(['*', '.']));
        let domains = domains.filter(|d| !d.is_empty()).map(str::to_lowercase);
        session.cookie_domains = Some(domains.collect());
        session.token_owner = owner.into();
        let wanted = |i: &Item| {
            let (request, _) = harkara_engine::resolve(&i.request, None, &session.variables);
            harkara_engine::local_files(&request)
        };
        let mut wanted: Vec<_> = requests.iter().flat_map(wanted).collect();
        wanted.sort();
        wanted.dedup();
        let approved = app["approvedFiles"][owner].as_array();
        let is_approved = |f: &String| approved.is_some_and(|a| a.iter().any(|a| a == f));
        let (approved, missing) = wanted.into_iter().partition(is_approved);
        session.settings.approved_files = Some(approved);
        let missing: Vec<String> = missing;
        if missing.is_empty() {
            return Ok(());
        }
        let text = format!("it needs your approval to use {}", missing.join(", "));
        self.emit(Event::AskFiles {
            owner: owner.into(),
            files: missing,
        });
        Err(text.into())
    }

    /// The auth settings with the variables that a request would see.
    fn resolved_auth(
        &mut self,
        auth: &Value,
        item_id: Option<&str>,
        environment: Option<&str>,
    ) -> Result<Auth, Failure> {
        let owner = self.owner_of(item_id)?;
        let scopes = self.scopes(owner.as_deref(), environment)?;
        let mut variables = harkara_vars::Variables::default();
        for (kind, scope) in SCOPES.into_iter().zip(scopes) {
            *variables.scope_mut(kind) = scope;
        }
        variables.vault = self.open_vault(owner.as_deref(), &auth.to_string())?;
        let auth = Auth::from_value(auth);
        let (_, auth) = harkara_engine::resolve(&Value::Null, auth.as_ref(), &variables);
        Ok(auth.ok_or("there are no auth settings")?)
    }

    fn get_token(
        &mut self,
        tab: u64,
        auth: Auth,
        owner: String,
        settings: harkara_engine::Settings,
    ) {
        let (cancel, cancelled) = oneshot::channel();
        // Dropping the old sender ends the login it belongs to.
        self.logins.insert(tab, cancel);
        let (events, messages) = (self.events.clone(), self.messages.clone());
        let client = self.client.clone();
        self.runtime.spawn(async move {
            let open = |url: &str| {
                let _ = events.unbounded_send(Event::OpenUrl(url.into()));
            };
            let work = oauth2::get_token(&client, &settings, &auth, &open);
            let result = tokio::select! {
                r = tokio::time::timeout(LOGIN_LIMIT, work) => {
                    r.unwrap_or_else(|_| Err("the login took too long".into()))
                }
                replaced = cancelled => match replaced {
                    Ok(()) => Err("stopped".into()),
                    Err(_) => return,
                },
            };
            let _ = messages.send(Message::Token(Box::new(Login {
                tab,
                owner,
                auth,
                result,
            })));
        });
    }

    fn finish_token(&mut self, login: Login) -> Result<(), Failure> {
        self.logins.remove(&login.tab);
        let result = match login.result {
            Ok(token) => {
                let life = token.expires_at.map(|at| (at as i64 - now()) / 60);
                self.tokens.set(&login.owner, &login.auth, token);
                self.save_tokens()?;
                Ok(match life {
                    Some(m) => format!("Token received. It expires in {m} minutes"),
                    None => "Token received".into(),
                })
            }
            Err(e) => Err(e),
        };
        self.emit(Event::Token {
            tab: login.tab,
            result,
        });
        Ok(())
    }

    /// Variables of an environment that are marked as secret.
    fn secret_keys(&self, environment: Option<&str>) -> Result<Vec<String>, Failure> {
        let Some(id) = environment else {
            return Ok(vec![]);
        };
        let environment = self.store.environment(id)?;
        Ok(environment
            .secret_keys()
            .into_iter()
            .map(str::to_owned)
            .collect())
    }

    /// Opens the vault when `text`, everything a request is made of, refers to it.
    ///
    /// A collection may come from anyone and could send secrets to any server, so it needs the
    /// user's permission. Requests outside of collections were typed or pasted here.
    fn open_vault(&mut self, owner: Option<&str>, text: &str) -> Result<Option<Fields>, Failure> {
        let in_request = text.contains("{{vault:");
        if !in_request && !text.contains("pm.vault") {
            return Ok(None);
        }
        if let Some(id) = owner {
            let app = self.store.setting("app")?.unwrap_or_default();
            let allowed = app["vaultCollections"].as_array().into_iter().flatten();
            if !allowed.into_iter().any(|a| a == id) {
                if in_request {
                    return Err("this collection has no permission to use the vault. You can give it in the Vault window".into());
                }
                return Ok(None);
            }
        }
        let names = self.store.secret_names()?;
        let vault = Vault::open(&mut self.store, &*self.keys)?;
        let mut all = Fields::new();
        for name in names {
            if let Some(secret) = vault.get(&name)? {
                all.insert(name, secret.as_str().into());
            }
        }
        Ok(Some(all))
    }

    /// Gives a session the vault if it may have it, and collects what the console must hide.
    fn prepare_secrets(
        &mut self,
        session: &mut Session,
        owner: Option<&str>,
        environment: Option<&str>,
        text: &str,
    ) -> Result<Secrets, Failure> {
        let scopes = SCOPES.map(|k| session.variables.scope(k).to_values().to_string());
        let vault = self.open_vault(owner, &(text.to_owned() + &scopes.concat()))?;
        // A request from the history has no owner, but its scripts may come from a collection.
        session.script_vault = vault.is_some() && owner.is_some();
        let hidden = self.secret_keys(environment)?;
        let environment = session.variables.scope(ScopeKind::Environment);
        let hidden = hidden.iter().filter_map(|k| environment.get(k));
        let secrets = Secrets::new(
            vault
                .iter()
                .flat_map(Fields::values)
                .chain(hidden)
                .map(plain),
        );
        session.variables.vault = vault;
        Ok(secrets)
    }

    /// The settings with certificates as the files are now, because they get renewed.
    fn request_settings(&self) -> Result<harkara_engine::Settings, Failure> {
        let mut settings = self.settings.clone();
        let app = self.store.setting("app")?.unwrap_or_default();
        for c in app["clientCertificates"].as_array().into_iter().flatten() {
            let text = |k: &str| c[k].as_str().unwrap_or_default().trim();
            let key = Some(text("key")).filter(|k| !k.is_empty()).map(Path::new);
            let cert = ClientCert::from_files(text("host"), Path::new(text("cert")), key, "");
            settings.client_certs.push(cert);
        }
        let ca = app["extraCa"].as_str().unwrap_or_default().trim();
        if !ca.is_empty() {
            let read = std::fs::read_to_string(ca);
            settings.extra_ca_pem = Some(read.map_err(|e| format!("could not read {ca}: {e}"))?);
        }
        Ok(settings)
    }

    /// A session with these variables, reused when one is free.
    fn session(&mut self, owner: Option<&str>, scopes: &[Scope; 3]) -> Result<Session, Failure> {
        let settings = self.request_settings()?;
        let new = || Session::sharing(self.client.clone(), self.cookies.clone());
        let known = self
            .idle
            .iter()
            .position(|s| Some(s.token_owner.as_str()) == owner);
        let mut session = match known {
            Some(i) => self.idle.remove(i),
            None => {
                let mut session = new();
                let spare = std::mem::replace(&mut self.spare, Session::warm_sandbox());
                session.set_sandbox(spare);
                session
            }
        };
        session.settings = settings;
        session.tokens = self.tokens.clone();
        session.packages = Some(self.packages.clone());
        session.variables = Default::default();
        for (kind, scope) in SCOPES.into_iter().zip(scopes) {
            *session.variables.scope_mut(kind) = scope.clone();
        }
        Ok(session)
    }

    fn connection_variables(&self, environment: Option<&str>) -> Result<Variables, Failure> {
        let mut variables = Variables::default();
        let scopes = self.scopes(None, environment)?;
        for (kind, scope) in SCOPES.into_iter().zip(scopes) {
            *variables.scope_mut(kind) = scope;
        }
        Ok(variables)
    }

    fn connect(
        &mut self,
        tab: u64,
        setup: Setup,
        environment: Option<&str>,
    ) -> Result<(), Failure> {
        let variables = self.connection_variables(environment)?;
        let setup = setup.resolved(&variables);
        let mut settings = self.request_settings()?.connection();
        // The user typed this address.
        settings.unix_sockets = None;
        let (client, events) = (self.client.clone(), self.events.clone());
        let (cancel, mut cancelled) = oneshot::channel::<()>();
        let (sender, mut commands) = tokio::sync::mpsc::unbounded_channel();
        self.running.insert(tab, cancel);
        self.channels.insert(tab, (sender, variables));
        self.runtime.spawn(async move {
            let tell = |list: Vec<ChannelEvent>| {
                let _ = events.unbounded_send(Event::Channel { tab, events: list });
            };
            let closed = |reason: String, error| vec![ChannelEvent::Closed { reason, error }];
            let opened = tokio::select! {
                opened = setup.open(&client, &settings) => opened,
                asked = &mut cancelled => {
                    // Without a message, a newer connection of the tab took over.
                    if asked.is_ok() {
                        tell(closed("Cancelled".into(), false));
                    }
                    return;
                }
            };
            let Channel {
                commands: out,
                events: mut channel,
            } = match opened {
                Ok(c) => c,
                Err(e) => return tell(closed(e, true)),
            };
            // Commands wait here when the server is slow, without holding back what it sends.
            let write = async {
                while let Some(c) = commands.recv().await {
                    if out.send(c).await.is_err() {
                        break;
                    }
                }
                std::future::pending::<()>().await
            };
            let read = async {
                let mut list = vec![];
                while channel.recv_many(&mut list, 256).await > 0 {
                    tell(std::mem::take(&mut list));
                    // A server that sends faster than people can read has to wait.
                    tokio::time::sleep(Duration::from_millis(16)).await;
                }
            };
            tokio::select! {
                () = read => {}
                () = write => {}
                asked = &mut cancelled => if asked.is_ok() {
                    tell(closed("Connection closed".into(), false));
                },
            }
        });
        Ok(())
    }

    /// A collection, or one folder or request of it, with everything to run it.
    fn prepare_run(
        &mut self,
        collection_id: &str,
        item: Option<&str>,
        environment: Option<&str>,
    ) -> Result<PreparedRun, Failure> {
        let mut collection = match item {
            Some(id) => {
                let content = self.store.item_with_contents(id)?;
                self.store.context_of(id, &content)?
            }
            None => self.store.collection(collection_id)?,
        };
        let before = self.scopes(Some(collection_id), environment)?;
        // The run reads variables from the collection, so local values go in there.
        let values = before[1].to_values();
        collection.fields.insert("variable".into(), values);
        let mut session = self.session(Some(collection_id), &before)?;
        let text = collection.to_value().to_string();
        let secrets =
            self.prepare_secrets(&mut session, Some(collection_id), environment, &text)?;
        let requests = items(&collection, &[])?;
        self.limit_access(&mut session, Some(collection_id), &requests)?;
        Ok(PreparedRun {
            collection,
            before,
            session,
            secrets,
        })
    }

    fn start_tool(&mut self, tab: u64, tool: Tool) -> Result<(), Failure> {
        let events = self.events.clone();
        let say: tools::Say = Arc::new(move |event| {
            let _ = events.unbounded_send(Event::Tool { tab, event });
        });
        let captured = Requests::default();
        let work = match tool {
            Tool::Mock {
                collection,
                environment,
                port,
                delay_ms,
            } => {
                let scopes = self.scopes(Some(&collection), environment.as_deref())?;
                let mut collection = self.store.collection(&collection)?;
                let values = scopes[1].to_values();
                collection.fields.insert("variable".into(), values);
                let mut variables = Variables::default();
                for (kind, scope) in SCOPES.into_iter().zip(scopes) {
                    *variables.scope_mut(kind) = scope;
                }
                let delay = Duration::from_millis(delay_ms);
                tools::mock(Mock::new(&collection, variables, delay), port, say)
            }
            Tool::Capture { port } => {
                let settings = self.request_settings()?.connection();
                let folder = self.data.join("ca");
                tools::capture(folder, port, settings, captured.clone(), say)
            }
            Tool::Load {
                collection,
                item,
                environment,
                users,
                seconds,
                profile,
                delay_ms,
            } => {
                let run = self.prepare_run(&collection, item.as_deref(), environment.as_deref())?;
                let options = tools::load_options(users, seconds, profile, delay_ms);
                tools::load(run.collection, options, run.session, say)
            }
        };
        let (cancel, cancelled) = oneshot::channel();
        self.running.insert(tab, cancel);
        let messages = self.messages.clone();
        self.runtime.spawn(async move {
            let result = tokio::select! {
                result = work => result,
                Ok(()) = cancelled => Ok("Stopped".into()),
            };
            let _ = messages.send(Message::Tool {
                tab,
                result,
                captured,
            });
        });
        Ok(())
    }

    fn keep_captured(&mut self, requests: &Requests) -> Result<(), Failure> {
        let Some(value) = tools::captured(requests) else {
            return Ok(());
        };
        self.import(&value.to_string())
    }

    fn start_run(
        &mut self,
        tab: u64,
        collection_id: String,
        item: Option<String>,
        environment: Option<String>,
        settings: RunSettings,
    ) -> Result<(), Failure> {
        let options = RunOptions {
            iterations: settings.iterations,
            data: parse_data(&settings.data)?,
            delay: Duration::from_millis(settings.delay_ms),
            bail: settings.stop_on_failure,
            ..Default::default()
        };
        let PreparedRun {
            collection,
            before,
            mut session,
            secrets,
        } = self.prepare_run(&collection_id, item.as_deref(), environment.as_deref())?;
        let vault = session.variables.vault.clone();
        let (cancel, cancelled) = oneshot::channel();
        self.running.insert(tab, cancel);
        let (events, messages) = (self.events.clone(), self.messages.clone());
        let (client, cookies) = (self.client.clone(), self.cookies.clone());
        self.runtime.spawn(async move {
            let mut emit = |event: RunEvent| match event {
                RunEvent::Console { level, args } => log(&events, tab, level, &args, &secrets),
                RunEvent::ItemDone(step) => {
                    let _ = events.unbounded_send(Event::RunStep { tab, step });
                }
                _ => {}
            };
            let result = tokio::select! {
                summary = run(&mut session, &collection, &options, &mut emit) => Some(summary),
                Ok(()) = cancelled => None,
            };
            let error = match result {
                Some(summary) => summary.error,
                None => {
                    // The sandbox may still be busy with a script.
                    let variables = std::mem::take(&mut session.variables);
                    session = Session::sharing(client, cookies);
                    session.variables = variables;
                    Some("stopped".into())
                }
            };
            let _ = messages.send(Message::Done(Box::new(Finished {
                tab,
                collection: Some(collection_id),
                environment,
                before,
                vault,
                session,
                result: Done::Ran(error),
            })));
        });
        Ok(())
    }

    fn finish(&mut self, done: Finished) -> Result<(), Failure> {
        self.running.remove(&done.tab);
        let saved = self.save_results(&done);
        let tab = done.tab;
        self.emit(match done.result {
            Done::Sent(_, outcome) => Event::Sent {
                tab,
                outcome: Arc::from(outcome),
            },
            Done::Ran(error) => Event::RunDone { tab, error },
        });
        // Scripts of a collection may leave something behind for the next ones, so only the same
        // collection gets this session again.
        if !done.session.token_owner.is_empty() {
            if self.idle.len() == IDLE_SESSIONS {
                self.idle.remove(0);
            }
            let mut session = done.session;
            session.variables = Default::default();
            session.settings.on_event = None;
            self.idle.push(session);
        }
        saved?;
        let history = self.store.history(&self.workspace, HISTORY_SHOWN)?;
        self.emit(Event::History(history));
        Ok(())
    }

    /// Stores variables that scripts changed, cookies and the history entry.
    fn save_results(&mut self, done: &Finished) -> Result<(), Failure> {
        let change = |i: usize| changes(&done.before[i], done.session.variables.scope(SCOPES[i]));
        let environment = change(0);
        if let Some(id) = done
            .environment
            .as_ref()
            .filter(|_| !environment.is_empty())
        {
            let mut local = self.store.environment_local(id)?;
            local.extend(environment);
            self.store
                .set_local_values(id, &Value::Object(local.clone()))?;
            let file = self.store.environment(id)?.to_value();
            self.emit(Event::RowsChanged {
                owner: id.clone(),
                rows: variable_rows(&file["values"], local),
            });
        }
        let collection = change(1);
        if let Some(id) = done.collection.as_ref().filter(|_| !collection.is_empty()) {
            let mut local = self.store.collection_local(id)?;
            local.extend(collection);
            self.store.set_collection_local(id, &local)?;
            let fields = self.store.collection_fields(id)?;
            let shared = fields.get("variable").cloned().unwrap_or_default();
            self.emit(Event::RowsChanged {
                owner: id.clone(),
                rows: variable_rows(&shared, local),
            });
        }
        let globals = change(2);
        if !globals.is_empty() {
            let stored = self.store.setting("globals")?.unwrap_or_default();
            let mut scope = Scope::from_object(stored.as_object().cloned().unwrap_or_default());
            apply_local(&mut scope, globals);
            self.store
                .set_setting("globals", &json!(scope.as_object()))?;
        }
        if let (Some(old), Some(new)) = (&done.vault, &done.session.variables.vault) {
            for name in old.keys().filter(|k| !new.contains_key(*k)) {
                self.store.remove_secret(name)?;
            }
            let mut vault = Vault::open(&mut self.store, &*self.keys)?;
            for (name, value) in new.iter().filter(|(k, v)| old.get(*k) != Some(v)) {
                vault.set(name, &plain(value))?;
            }
        }
        self.store.set_setting("cookies", &self.cookies.to_json())?;
        // Sending may have refreshed a token.
        self.save_tokens()?;
        if let Done::Sent(history, _) = &done.result {
            self.store.add_history(&self.workspace, history)?;
        }
        Ok(())
    }
}

fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs() as i64)
}

/// Passes on a console message of a script.
fn log(
    events: &UnboundedSender<Event>,
    tab: u64,
    level: String,
    args: &[Value],
    secrets: &Secrets,
) {
    let args: Vec<_> = args.iter().map(plain).collect();
    let text = secrets.mask(args.join(" "));
    let _ = events.unbounded_send(Event::Log { tab, level, text });
}

/// Text for people: strings without quotes, other values as JSON.
fn plain(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn apply_local(scope: &mut Scope, local: Fields) {
    for (key, value) in local {
        match value {
            Value::Null => scope.unset(&key),
            value => scope.set(&key, value),
        }
    }
}

/// New and changed values. Removed ones become null.
fn changes(before: &Scope, after: &Scope) -> Fields {
    let mut out = Fields::new();
    for (key, value) in after.iter() {
        if before.get(key) != Some(value) {
            out.insert(key.clone(), value.clone());
        }
    }
    for (key, _) in before.iter() {
        if after.get(key).is_none() {
            out.insert(key.clone(), Value::Null);
        }
    }
    out
}

/// Sets a value inside an object, one or two levels deep.
fn put(target: &mut Value, pointer: &str, value: Value) {
    let mut at = target;
    for key in pointer.split('/').skip(1) {
        at = &mut at[key];
    }
    *at = value;
}

/// Writes edited rows over the old variables, and returns the local values apart.
/// Collections mark unused variables as `disabled`, environments as not `enabled`.
fn merge_rows(old: &Value, rows: &[EnvironmentRow], collection: bool) -> (Vec<Value>, Fields) {
    let (mut values, mut local) = (vec![], Fields::new());
    for row in rows {
        if let Some(value) = &row.local {
            local.insert(row.key.clone(), value.clone());
        }
        // Keep fields this app does not show, such as descriptions.
        let mut all = old.as_array().into_iter().flatten();
        let known = all.find(|v| v["key"] == row.key);
        let mut v = known.cloned().unwrap_or_else(|| json!({"key": row.key}));
        v["value"] = row.shared.clone();
        if !collection {
            v["enabled"] = row.enabled.into();
        } else if !row.enabled {
            v["disabled"] = true.into();
        } else if let Some(v) = v.as_object_mut() {
            v.shift_remove("disabled");
        }
        if row.secret {
            v["type"] = "secret".into();
        } else if v["type"] == "secret" || (!collection && v["type"].is_null()) {
            v["type"] = "default".into();
        }
        values.push(v);
    }
    (values, local)
}

/// Applies the edits that led from `loaded` to `edited` to the rows as they are now. Scripts may
/// have changed them while an editor was open.
pub fn combine(
    current: &[EnvironmentRow],
    loaded: &[EnvironmentRow],
    edited: &[EnvironmentRow],
) -> Vec<EnvironmentRow> {
    // A key may be there twice, so the first one belongs to the first one, and so on.
    let ids = |rows: &[EnvironmentRow]| {
        let mut seen: HashMap<String, usize> = HashMap::new();
        let id = |r: &EnvironmentRow| {
            let n = seen.entry(r.key.clone()).or_default();
            *n += 1;
            (r.key.clone(), *n)
        };
        rows.iter().map(id).collect::<Vec<_>>()
    };
    let (now, before, after) = (ids(current), ids(loaded), ids(edited));
    type Id = (String, usize);
    let find = |list: &[Id], id: &Id| list.iter().position(|i| i == id);
    let mut out = vec![];
    for (row, id) in edited.iter().zip(&after) {
        let old = find(&before, id).map(|i| &loaded[i]);
        let new = find(&now, id).map(|i| &current[i]);
        let mut row = row.clone();
        match (old, new) {
            (Some(old), Some(new)) => {
                if row.shared == old.shared {
                    row.shared = new.shared.clone();
                }
                if row.local == old.local {
                    row.local = new.local.clone();
                }
                if row.secret == old.secret {
                    row.secret = new.secret;
                }
                if row.enabled == old.enabled {
                    row.enabled = new.enabled;
                }
            }
            (Some(old), None) if *old == row => continue,
            (None, Some(new)) => row.local = row.local.or(new.local.clone()),
            _ => {}
        }
        out.push(row);
    }
    let created = now.iter().zip(current);
    let created =
        created.filter(|(id, _)| find(&before, id).is_none() && find(&after, id).is_none());
    out.extend(created.map(|(_, row)| row.clone()));
    out
}

fn variable_rows(list: &Value, mut local: Fields) -> Vec<EnvironmentRow> {
    let shared = list.as_array().into_iter().flatten();
    let mut rows: Vec<_> = shared
        .map(|v| {
            let key = plain(&v["key"]);
            EnvironmentRow {
                shared: v["value"].clone(),
                local: local.shift_remove(&key),
                secret: v["type"] == "secret",
                enabled: v["enabled"] != false && v["disabled"] != true,
                key,
            }
        })
        .collect();
    // Variables that scripts created here.
    rows.extend(local.into_iter().map(|(key, value)| EnvironmentRow {
        key,
        shared: "".into(),
        local: Some(value),
        secret: false,
        enabled: true,
    }));
    rows
}

fn folder_key(collection: &str) -> String {
    format!("folder:{collection}")
}

fn engine_settings(app: &Value) -> harkara_engine::Settings {
    let mut settings = harkara_engine::Settings {
        verify_tls: app["verifyTls"] != false,
        follow_redirects: app["followRedirects"] != false,
        // Sending a request adds what the user approved.
        approved_files: Some(vec![]),
        ..Default::default()
    };
    let timeout = app["timeoutMs"].as_u64().filter(|ms| *ms > 0);
    settings.request_timeout = timeout.map(Duration::from_millis);
    settings
}

fn failure(message: String) -> Outcome {
    Outcome {
        execution: Execution {
            request_error: Some(message),
            ..Default::default()
        },
        response: None,
        pretty: None,
        raw: None,
    }
}

/// Prepares a response for display.
fn show(execution: Execution, response: Option<Arc<Response>>) -> Outcome {
    let pretty = response.as_ref().and_then(|r| pretty_json(&r.body));
    Outcome {
        execution,
        pretty: pretty.map(|p| Arc::new(Document::new(p))),
        raw: response.clone().map(|r| Arc::new(Document::of_response(r))),
        response,
    }
}
