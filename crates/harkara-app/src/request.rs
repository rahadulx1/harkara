//! A request tab: the builder on top and the response below.

use crate::{
    action_button, dot,
    explorer::{Explorer, Insert},
    method_color,
    response::ResponsePane,
    tab_button,
    table::{Table, TableEvent, TableKind},
    AcceptVariable, CloseVariables, ManageCookies, NextVariable, PreviousVariable, SaveRequest,
    ShowCode, SideBySide,
};
use gpui_kit::{
    anchored,
    assets::IconName,
    base::TestSupportExt,
    component::{
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{
            CompletionProvider, Editor, EditorState, Input, InputEvent, InputState, Rope, RopeExt,
        },
        menu::{DropdownMenu, PopupMenuItem},
        radio::Radio,
        resizable::{h_resizable, resizable_panel, v_resizable},
        ActiveTheme, Disableable, Selectable, Sizable, WindowExt,
    },
    deferred, div, point,
    prelude::*,
    px, AnyElement, App, Context, Entity, EventEmitter, Result, SharedString, Subscription, Task,
    Window,
};
use harkara_desk::{
    assist::{open_variable, script_words, used_variables, SNIPPETS},
    backend::{Inherited, Outcome, Variable},
    document::pretty_json,
    draft::{BodyKind, Draft, Row},
    graphql::{Schema, Word},
};
use harkara_model::Request;
use harkara_vars::{Scope, ScopeKind, Variables};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, Range, TextEdit,
};
use serde_json::{json, Value};
use std::{cell::RefCell, rc::Rc, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RequestEvent {
    GetToken,
    CancelToken,
    ForgetToken,
    Changed,
    Send,
    Cancel,
    /// Load the GraphQL schema of the server.
    GetSchema,
}

/// OAuth 2.0 grant types as Postman stores them.
const GRANTS: &[(&str, &str)] = &[
    ("authorization_code", "Authorization code"),
    (
        "authorization_code_with_pkce",
        "Authorization code with PKCE",
    ),
    ("client_credentials", "Client credentials"),
    ("password_credentials", "Password"),
    ("implicit", "Implicit"),
];

/// Whether a grant type uses an auth field.
fn grant_uses(grant: &str, field: &str) -> bool {
    let browser = !matches!(grant, "client_credentials" | "password_credentials");
    match field {
        "authUrl" | "redirect_uri" | "state" => browser,
        "username" | "password" => grant == "password_credentials",
        "accessTokenUrl" | "clientSecret" | "client_authentication" => grant != "implicit",
        _ => true,
    }
}

pub struct Parent {
    pub collection: String,
    pub folder: Option<String>,
    /// Collections have variables, folders do not.
    pub variables: Option<Entity<Table>>,
}

/// What the token buttons last did.
enum TokenState {
    Waiting,
    Done(Result<String, String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Variables,
    Params,
    Auth,
    Headers,
    Body,
    Scripts,
    Settings,
}

const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
const LANGUAGES: [(&str, &str); 5] = [
    ("text", "Text"),
    ("json", "JSON"),
    ("xml", "XML"),
    ("html", "HTML"),
    ("javascript", "JavaScript"),
];

struct AuthKind {
    kind: &'static str,
    label: &'static str,
    /// Key, label, and whether the value is a secret.
    fields: &'static [(&'static str, &'static str, bool)],
}

const AUTH: &[AuthKind] = &[
    AuthKind {
        kind: "inherit",
        label: "Inherit from parent",
        fields: &[],
    },
    AuthKind {
        kind: "noauth",
        label: "No auth",
        fields: &[],
    },
    AuthKind {
        kind: "basic",
        label: "Basic auth",
        fields: &[
            ("username", "Username", false),
            ("password", "Password", true),
        ],
    },
    AuthKind {
        kind: "bearer",
        label: "Bearer token",
        fields: &[("token", "Token", true)],
    },
    AuthKind {
        kind: "apikey",
        label: "API key",
        fields: &[
            ("key", "Key", false),
            ("value", "Value", true),
            ("in", "Add to (header or query)", false),
        ],
    },
    AuthKind {
        kind: "digest",
        label: "Digest auth",
        fields: &[
            ("username", "Username", false),
            ("password", "Password", true),
        ],
    },
    AuthKind {
        kind: "oauth1",
        label: "OAuth 1.0",
        fields: &[
            ("signatureMethod", "Signature method", false),
            ("consumerKey", "Consumer key", false),
            ("consumerSecret", "Consumer secret", true),
            ("token", "Access token", false),
            ("tokenSecret", "Token secret", true),
            ("privateKey", "Private key", true),
            ("realm", "Realm", false),
        ],
    },
    AuthKind {
        kind: "oauth2",
        label: "OAuth 2.0",
        fields: &[
            (
                "accessToken",
                "Access token (empty uses the fetched one)",
                true,
            ),
            ("authUrl", "Auth URL", false),
            ("accessTokenUrl", "Access token URL", false),
            ("clientId", "Client ID", false),
            ("clientSecret", "Client secret", true),
            ("username", "Username", false),
            ("password", "Password", true),
            ("scope", "Scope", false),
            ("state", "State", false),
            (
                "client_authentication",
                "Send client as (header or body)",
                false,
            ),
        ],
    },
    AuthKind {
        kind: "awsv4",
        label: "AWS Signature",
        fields: &[
            ("accessKey", "Access key", false),
            ("secretKey", "Secret key", true),
            ("region", "Region", false),
            ("service", "Service", false),
            ("sessionToken", "Session token", true),
        ],
    },
    AuthKind {
        kind: "jwt",
        label: "JWT bearer",
        fields: &[
            ("algorithm", "Algorithm", false),
            ("secret", "Secret", true),
            ("privateKey", "Private key", true),
            ("payload", "Payload", false),
            ("header", "Header", false),
            ("headerPrefix", "Header prefix", false),
        ],
    },
    AuthKind {
        kind: "hawk",
        label: "Hawk",
        fields: &[
            ("authId", "Auth ID", false),
            ("authKey", "Auth key", true),
            ("algorithm", "Algorithm", false),
        ],
    },
    AuthKind {
        kind: "ntlm",
        label: "NTLM",
        fields: &[
            ("username", "Username", false),
            ("password", "Password", true),
            ("domain", "Domain", false),
            ("workstation", "Workstation", false),
        ],
    },
    AuthKind {
        kind: "edgegrid",
        label: "Akamai EdgeGrid",
        fields: &[
            ("accessToken", "Access token", true),
            ("clientToken", "Client token", true),
            ("clientSecret", "Client secret", true),
        ],
    },
    AuthKind {
        kind: "asap",
        label: "ASAP",
        fields: &[
            ("alg", "Algorithm", false),
            ("iss", "Issuer", false),
            ("aud", "Audience", false),
            ("kid", "Key ID", false),
            ("privateKey", "Private key", true),
        ],
    },
];

/// Key, label, value when not set.
/// Values of `protocolVersion`. Postman does not know the last one.
const VERSIONS: [(&str, &str); 4] = [
    ("http1", "HTTP/1.1"),
    ("http2", "HTTP/2"),
    ("auto", "Automatic"),
    ("http3", "HTTP/3"),
];

const SETTINGS: [(&str, &str, bool); 7] = [
    ("strictSSL", "Verify the server certificate", true),
    ("followRedirects", "Follow redirects", true),
    (
        "followOriginalHttpMethod",
        "Keep the method when redirected",
        false,
    ),
    (
        "followAuthorizationHeader",
        "Keep the Authorization header when redirected",
        false,
    ),
    (
        "removeRefererHeaderOnRedirect",
        "Leave out the Referer header when redirected",
        false,
    ),
    ("disableUrlEncoding", "Send the URL exactly as typed", false),
    ("disableCookies", "Do not send or store cookies", false),
];

/// Suggests variables, and the `pm` API in scripts.
struct Suggest {
    variables: Rc<RefCell<Vec<Variable>>>,
    kind: Code,
}

#[derive(Clone)]
enum Code {
    Text,
    Script,
    GraphQl(SharedSchema),
}

type SharedSchema = Rc<RefCell<Option<Arc<Schema>>>>;

enum SchemaState {
    Missing,
    Loading,
    Ready {
        explorer: Entity<Explorer>,
        _inserts: Subscription,
    },
}

impl CompletionProvider for Suggest {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        // Only the text near the cursor matters, which keeps typing in large bodies fast.
        let line = text.offset_to_position(offset).line;
        let line_start = text.position_to_offset(&lsp_types::Position::new(line, 0));
        let before = text.slice(line_start..offset).to_string();
        let mut found = vec![];
        if let Code::GraphQl(schema) = &self.kind {
            let schema = schema.borrow();
            let in_variable = open_variable(&before, before.len()).is_some();
            if let Some(schema) = schema.as_ref().filter(|_| !in_variable) {
                let all = text.to_string();
                let (start, words) = schema.complete(&all, offset);
                let range = Range::new(
                    text.offset_to_position(start),
                    text.offset_to_position(offset),
                );
                let item = |w: Word| CompletionItem {
                    filter_text: Some(w.text.clone()),
                    label: w.text.clone(),
                    detail: Some(w.detail).filter(|d| !d.is_empty()),
                    text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                        range,
                        new_text: w.text,
                    })),
                    ..Default::default()
                };
                let items = words.into_iter().map(item).collect();
                return Task::ready(Ok(CompletionResponse::Array(items)));
            }
        }
        let start = if matches!(self.kind, Code::Script) {
            let (start, words) = script_words(&before, before.len());
            found.extend(
                words
                    .iter()
                    .map(|w| (w.label.to_owned(), w.text.to_owned())),
            );
            start
        } else if let Some(start) = open_variable(&before, before.len()) {
            let typed = &before[start + 2..];
            let variables = self.variables.borrow();
            let fits = variables.iter().filter(|v| v.name.starts_with(typed));
            found.extend(fits.map(|v| (v.name.clone(), format!("{{{{{}}}}}", v.name))));
            start
        } else {
            0
        };
        let range = Range::new(
            text.offset_to_position(line_start + start),
            text.offset_to_position(offset),
        );
        let item = |(label, new_text): (String, String)| CompletionItem {
            filter_text: Some(label.clone()),
            label,
            text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text })),
            ..Default::default()
        };
        let items = found.into_iter().map(item).collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text.chars().count() == 1 && !new_text.starts_with(char::is_whitespace)
    }
}

/// The open list of variables under an input.
struct Choice {
    input: Entity<InputState>,
    start: usize,
    found: Vec<Variable>,
    selected: usize,
}

pub struct RequestTab {
    pub item_id: Option<String>,
    pub draft: Draft,
    section: Section,
    url: Entity<InputState>,
    params: Entity<Table>,
    path: Entity<Table>,
    headers: Entity<Table>,
    form: Entity<Table>,
    url_encoded: Entity<Table>,
    file: Entity<InputState>,
    raw: Entity<EditorState>,
    query: Entity<EditorState>,
    query_variables: Entity<EditorState>,
    schema: SharedSchema,
    schema_state: SchemaState,
    before: Entity<EditorState>,
    after: Entity<EditorState>,
    editing_after: bool,
    auth: Vec<(&'static str, Entity<InputState>, Subscription)>,
    token: Option<TokenState>,
    /// Set when this edits what a collection or folder shares with its requests.
    pub parent: Option<Parent>,
    inherited: Inherited,
    variables: Rc<RefCell<Vec<Variable>>>,
    choice: Option<Choice>,
    pub response: Entity<ResponsePane>,
    changed: bool,
    /// The saved request changed in its folder after these edits began.
    pub outdated: bool,
    _changes: Vec<Subscription>,
}

impl EventEmitter<RequestEvent> for RequestTab {}

impl RequestTab {
    pub fn new(
        item_id: Option<String>,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let variables = Rc::new(RefCell::new(vec![]));
        let schema = SharedSchema::default();
        let editor = |language: &str, kind: Code, window: &mut Window, cx: &mut Context<Self>| {
            let provider = Rc::new(Suggest {
                variables: variables.clone(),
                kind,
            });
            cx.new(|cx| {
                let mut state = EditorState::new(window, cx)
                    .language(language.to_owned())
                    .line_number(true);
                state.lsp_mut().completion_provider = Some(provider);
                state
            })
        };
        let table = |kind, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| Table::new(kind, &[], window, cx))
        };
        let mut tab = Self {
            section: Section::Params,
            url: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Enter a URL or paste a cURL command")
            }),
            params: table(TableKind::Params, window, cx),
            path: table(TableKind::PathVariables, window, cx),
            headers: table(TableKind::Headers, window, cx),
            form: table(TableKind::Form, window, cx),
            url_encoded: table(TableKind::UrlEncoded, window, cx),
            file: cx.new(|cx| InputState::new(window, cx).placeholder("Path of the file to send")),
            raw: editor("text", Code::Text, window, cx),
            query: editor("text", Code::GraphQl(schema.clone()), window, cx),
            query_variables: editor("json", Code::Text, window, cx),
            before: editor("javascript", Code::Script, window, cx),
            after: editor("javascript", Code::Script, window, cx),
            schema,
            schema_state: SchemaState::Missing,
            editing_after: true,
            auth: vec![],
            token: None,
            parent: None,
            inherited: Inherited::default(),
            choice: None,
            response: cx.new(|cx| ResponsePane::new(window, cx)),
            changed: draft.is_changed() || item_id.is_none(),
            outdated: false,
            variables,
            item_id,
            draft,
            _changes: vec![],
        };
        tab.listen(window, cx);
        tab.fill(window, cx);
        tab
    }

    fn listen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut all =
            vec![cx.subscribe_in(
                &self.url,
                window,
                |this, input, event, window, cx| match event {
                    InputEvent::Change => {
                        let text = input.read(cx).value();
                        if this.draft.paste(&text) {
                            this.fill(window, cx);
                        } else {
                            this.draft.set_url(&text);
                            this.fill_url_tables(window, cx);
                        }
                        this.suggest(input, cx);
                        this.edited(cx);
                    }
                    InputEvent::PressEnter { .. } => this.send(cx),
                    InputEvent::Blur => {
                        this.choice = None;
                        cx.notify();
                    }
                    _ => {}
                },
            )];
        type Pick = fn(&mut Draft) -> &mut Vec<Row>;
        let tables: [(&Entity<Table>, Pick); 5] = [
            (&self.params, |d| &mut d.params),
            (&self.path, |d| &mut d.path_variables),
            (&self.headers, |d| &mut d.headers),
            (&self.form, |d| &mut d.form),
            (&self.url_encoded, |d| &mut d.url_encoded),
        ];
        for (index, (table, pick)) in tables.into_iter().enumerate() {
            all.push(
                cx.subscribe_in(
                    table,
                    window,
                    move |this, table, event, window, cx| match event {
                        TableEvent::Changed => {
                            *pick(&mut this.draft) = table.read(cx).rows();
                            if index == 0 {
                                this.draft.params_changed();
                                let url = this.draft.url.clone();
                                this.url.update(cx, |s, cx| s.set_value(url, window, cx));
                            }
                            this.edited(cx);
                        }
                        TableEvent::Typing(input) => this.suggest(input, cx),
                    },
                ),
            );
        }
        type Text = fn(&mut Draft) -> &mut String;
        let editors: [(&Entity<EditorState>, Text); 5] = [
            (&self.raw, |d| &mut d.raw),
            (&self.query, |d| &mut d.query),
            (&self.query_variables, |d| &mut d.query_variables),
            (&self.before, |d| &mut d.before),
            (&self.after, |d| &mut d.after),
        ];
        for (editor, pick) in editors {
            all.push(cx.subscribe(editor, move |this, editor, event, cx| {
                if matches!(event, InputEvent::Change) {
                    *pick(&mut this.draft) = editor.read(cx).value().into();
                    this.edited(cx);
                }
            }));
        }
        all.push(cx.subscribe(&self.file, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.draft.file = input.read(cx).value().into();
                this.edited(cx);
            }
        }));
        self._changes = all;
    }

    /// Copies the draft into every input.
    pub fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let d = &self.draft;
        for (input, text) in [(&self.url, &d.url), (&self.file, &d.file)] {
            if input.read(cx).value() != *text {
                input.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
            }
        }
        for (editor, text) in [
            (&self.raw, &d.raw),
            (&self.query, &d.query),
            (&self.query_variables, &d.query_variables),
            (&self.before, &d.before),
            (&self.after, &d.after),
        ] {
            editor.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
        }
        for (table, rows) in [
            (&self.headers, &d.headers),
            (&self.form, &d.form),
            (&self.url_encoded, &d.url_encoded),
        ] {
            table.update(cx, |t, cx| t.set_rows(rows, window, cx));
        }
        self.show_language(cx);
        self.fill_url_tables(window, cx);
        self.fill_auth(window, cx);
        cx.notify();
    }

    fn fill_url_tables(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (params, path) = (&self.draft.params, &self.draft.path_variables);
        self.params
            .update(cx, |t, cx| t.set_rows(params, window, cx));
        self.path.update(cx, |t, cx| t.set_rows(path, window, cx));
    }

    fn show_language(&self, cx: &mut Context<Self>) {
        let language = match self.draft.language.as_str() {
            // There is no XML grammar, and the HTML one is close.
            "xml" | "html" => "html",
            "json" => "json",
            "javascript" => "javascript",
            _ => "text",
        };
        self.raw.update(cx, |s, cx| s.set_highlighter(language, cx));
    }

    fn fill_auth(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.draft.auth_kind();
        let fields = AUTH
            .iter()
            .find(|a| a.kind == kind)
            .map_or(&[][..], |a| a.fields);
        self.auth = fields
            .iter()
            .map(|(key, label, secret)| {
                let value = self.draft.auth_field(key);
                let input = cx.new(|cx| {
                    let state = InputState::new(window, cx)
                        .placeholder(*label)
                        .default_value(value);
                    state.masked(*secret)
                });
                let changes = cx.subscribe(&input, |this: &mut Self, input, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        let text = input.read(cx).value();
                        this.draft.set_auth_field(key, &text);
                        this.suggest(&input, cx);
                        this.edited(cx);
                    }
                });
                (*key, input, changes)
            })
            .collect();
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.changed = self.item_id.is_none() || self.draft.is_changed();
        cx.emit(RequestEvent::Changed);
        cx.notify();
    }

    pub fn saved(&mut self, item_id: String, cx: &mut Context<Self>) {
        self.item_id = Some(item_id);
        self.draft.mark_saved();
        self.changed = false;
        self.outdated = false;
        cx.notify();
    }

    /// The saved request has a new version. Edits are kept.
    pub fn refresh(
        &mut self,
        item: &serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.changed {
            self.outdated = true;
            return;
        }
        self.draft = Draft::from_item(item);
        self.fill(window, cx);
        cx.emit(RequestEvent::Changed);
        cx.notify();
    }

    /// The saved request is gone, so this is a new one now.
    pub fn detach(&mut self, cx: &mut Context<Self>) {
        self.item_id = None;
        self.changed = true;
        cx.notify();
    }

    pub fn is_changed(&self) -> bool {
        self.changed
    }

    /// Nothing was typed into this tab yet.
    pub fn is_empty(&self) -> bool {
        self.item_id.is_none() && self.draft.url.is_empty() && !self.draft.is_changed()
    }

    pub fn title(&self) -> String {
        match (self.draft.name.as_str(), self.draft.url.as_str()) {
            ("", "") => "New request".into(),
            ("", url) => url.into(),
            (name, _) => name.into(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.url.update(cx, |s, cx| s.focus(window, cx));
    }

    pub fn send(&mut self, cx: &mut Context<Self>) {
        self.choice = None;
        let sending = self.response.read(cx).sending;
        if !sending && !self.draft.url.trim().is_empty() {
            self.response.update(cx, |r, cx| {
                r.sending = true;
                cx.notify();
            });
            cx.emit(RequestEvent::Send);
            cx.notify();
        }
    }

    pub fn show(&mut self, outcome: Arc<Outcome>, window: &mut Window, cx: &mut Context<Self>) {
        self.response
            .update(cx, |r, cx| r.show(outcome, window, cx));
        cx.notify();
    }

    pub fn set_variables(
        &mut self,
        variables: Vec<Variable>,
        inherited: Inherited,
        cx: &mut Context<Self>,
    ) {
        self.inherited = inherited;
        *self.variables.borrow_mut() = variables;
        cx.notify();
    }

    /// The request as a cURL command with variables filled in.
    pub fn to_curl(&self) -> String {
        harkara_formats::curl::to_curl(&self.resolved())
    }

    /// The request with variables filled in.
    pub fn resolved(&self) -> Request {
        let mut values = Variables::default();
        let scope = self.variables.borrow();
        let scope = scope
            .iter()
            .filter(|v| v.scope != "vault")
            .map(|v| (v.name.clone(), json!(v.value)))
            .collect();
        *values.scope_mut(ScopeKind::Environment) = Scope::from_object(scope);
        let item = self.draft.to_item();
        let mut request = Request::from_value(&item["request"]);
        // A request without its own auth uses the one of its folder or collection.
        request.auth = request.auth.or_else(|| self.inherited.auth.clone());
        let mut auth = request.auth.take();
        for (_, value) in auth.iter_mut().flat_map(|a| a.params.iter_mut()) {
            *value = values.resolve_value(value);
        }
        let mut request = Request::from_value(&values.resolve_value(&item["request"]));
        request.auth = auth;
        request
    }

    fn suggest(&mut self, input: &Entity<InputState>, cx: &mut Context<Self>) {
        let state = input.read(cx);
        let text = state.value();
        self.choice = open_variable(&text, state.cursor()).and_then(|start| {
            let typed = &text[start + 2..state.cursor()];
            let variables = self.variables.borrow();
            let fits = |v: &&Variable| v.name.to_lowercase().contains(&typed.to_lowercase());
            let found: Vec<_> = variables.iter().filter(fits).take(12).cloned().collect();
            (!found.is_empty()).then(|| Choice {
                input: input.clone(),
                start,
                found,
                selected: 0,
            })
        });
        cx.notify();
    }

    fn accept(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = self.choice.take() else {
            return;
        };
        let Some(variable) = choice.found.get(index) else {
            return;
        };
        let state = choice.input.read(cx);
        let (text, cursor) = (state.value(), state.cursor());
        let rest = text[cursor..].strip_prefix("}}").unwrap_or(&text[cursor..]);
        let new = format!("{}{{{{{}}}}}{rest}", &text[..choice.start], variable.name);
        let end = new.len() - rest.len();
        choice.input.update(cx, |s, cx| {
            // Unlike `set_value` this can be undone and reports the change.
            s.replace_all(new, window, cx);
            let position = s.text().offset_to_position(end);
            s.set_cursor_position(position, window, cx);
        });
        self.choice = None;
        cx.notify();
    }

    fn move_choice(&mut self, by: isize, cx: &mut Context<Self>) {
        if let Some(c) = &mut self.choice {
            c.selected = (c.selected as isize + by).rem_euclid(c.found.len() as isize) as usize;
            cx.notify();
        }
    }

    fn render_choice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let choice = self.choice.as_ref()?;
        let state = choice.input.read(cx);
        let bounds = state.range_to_bounds(&(choice.start..choice.start + 1));
        let at = bounds.map(|b| b.origin + point(px(0.), b.size.height + px(6.)))?;
        let theme = cx.theme();
        let rows = choice.found.iter().enumerate().map(|(i, v)| {
            div()
                .id(("variable", i))
                .test_support()
                .aria_label(SharedString::from(format!("Variable {}", v.name)))
                .flex()
                .gap_3()
                .px_2()
                .py_1()
                .when(i == choice.selected, |d| d.bg(theme.accent))
                .hover(|d| d.bg(theme.accent))
                .child(div().child(v.name.clone()))
                .child(
                    div()
                        .flex_1()
                        .max_w(px(260.))
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(v.value.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(v.scope),
                )
                .on_mouse_down(
                    gpui_kit::MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.accept(i, window, cx);
                    }),
                )
        });
        let list = div()
            .min_w(px(280.))
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow_md()
            .text_sm()
            .occlude()
            .children(rows);
        Some(
            deferred(anchored().position(at).child(list))
                .with_priority(1)
                .into_any_element(),
        )
    }

    /// Shows what the variables in the URL stand for.
    fn render_used_variables(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let used = used_variables(&self.draft.url);
        if used.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let variables = self.variables.borrow();
        let items: Vec<_> = used
            .into_iter()
            .map(|name| {
                let found = variables.iter().find(|v| v.name == name);
                let (text, color) = match found {
                    Some(v) if v.scope == "vault" => {
                        (format!("{name} is in the vault"), theme.muted_foreground)
                    }
                    Some(v) if v.secret => (format!("{name} = ••••"), theme.muted_foreground),
                    Some(v) => (format!("{name} = {}", v.value), theme.muted_foreground),
                    None if name.starts_with('$') => {
                        (format!("{name} is generated"), theme.muted_foreground)
                    }
                    None => (format!("{name} is not set"), theme.danger),
                };
                let text = SharedString::from(text);
                div()
                    .id(SharedString::from(format!("used-{name}")))
                    .test_support()
                    .aria_label(text.clone())
                    .max_w(px(360.))
                    .truncate()
                    .text_color(color)
                    .child(text)
            })
            .collect();
        Some(
            div()
                .flex()
                .gap_4()
                .px_3()
                .pb_2()
                .text_xs()
                .overflow_hidden()
                .children(items),
        )
    }

    /// Turns this into the settings of a collection or folder.
    pub fn set_parent(&mut self, parent: Parent, cx: &mut Context<Self>) {
        self.section = match parent.variables {
            Some(_) => Section::Variables,
            None => Section::Auth,
        };
        if let Some(table) = &parent.variables {
            let changes = cx.subscribe(table, |this, _, event, cx| {
                if matches!(event, TableEvent::Changed) {
                    this.edited(cx);
                }
            });
            self._changes.push(changes);
        }
        self.parent = Some(parent);
    }

    fn render_url_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let sending = self.response.read(cx).sending;
        let method = self.draft.method.clone();
        let tab = cx.entity().downgrade();
        let button = Button::new("method")
            .label(method.clone())
            .accessibility_label(format!("Method {method}"))
            .text_color(method_color(&method, cx))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for name in METHODS {
                    let tab = tab.clone();
                    menu = menu.item(PopupMenuItem::new(name).on_click(move |_, _, cx| {
                        let _ = tab.update(cx, |t, cx| {
                            t.draft.method = name.into();
                            t.edited(cx);
                        });
                    }));
                }
                menu
            });
        let send = Button::new("send").w(px(84.));
        let send = match sending {
            true => send
                .label("Cancel")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(RequestEvent::Cancel))),
            false => send
                .primary()
                .label("Send")
                .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
        };
        div()
            .flex()
            .gap_2()
            .items_center()
            .p_3()
            .child(button)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.url).id("url").aria_label("Request URL")),
            )
            .child(send)
            .child(
                action_button("save-request", IconName::Save, "Save the request")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(SaveRequest), cx)),
            )
            .child(
                action_button("show-code", IconName::CodeXml, "Show as code")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowCode), cx)),
            )
    }

    fn render_auth(&self, cx: &mut Context<Self>) -> AnyElement {
        let kind = self.draft.auth_kind();
        let label = AUTH
            .iter()
            .find(|a| a.kind == kind)
            .map_or(kind.as_str(), |a| a.label);
        let tab = cx.entity().downgrade();
        let menu = Button::new("auth-kind")
            .small()
            .label(label.to_owned())
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for a in AUTH {
                    let tab = tab.clone();
                    menu = menu.item(PopupMenuItem::new(a.label).on_click(move |_, window, cx| {
                        let _ = tab.update(cx, |t, cx| {
                            t.draft.set_auth(a.kind);
                            t.fill_auth(window, cx);
                            t.edited(cx);
                        });
                    }));
                }
                menu
            });
        let fields = AUTH
            .iter()
            .find(|a| a.kind == kind)
            .map_or(&[][..], |a| a.fields);
        let grant = self.draft.auth_field("grant_type");
        let rows = self
            .auth
            .iter()
            .zip(fields)
            .filter(|(_, (key, ..))| kind != "oauth2" || grant_uses(&grant, key))
            .map(|((_, input, _), (key, label, secret))| {
                let id = SharedString::from(format!("auth-{key}"));
                let field = Input::new(input).id(id).small().aria_label(*label);
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().w(px(220.)).text_sm().child(*label))
                    .child(div().w(px(420.)).child(if *secret {
                        field.mask_toggle()
                    } else {
                        field
                    }))
            });
        div()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().flex().child(menu))
            .when(kind == "oauth2", |d| {
                d.child(self.render_grant(&grant, cx))
                    .child(self.render_token(cx))
            })
            .children(rows)
            .into_any_element()
    }

    fn render_grant(&self, grant: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let current = GRANTS
            .iter()
            .find(|(k, _)| *k == grant)
            .unwrap_or(&GRANTS[0]);
        let tab = cx.entity().downgrade();
        let menu = Button::new("grant")
            .small()
            .label(current.1)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (key, label) in GRANTS {
                    let tab = tab.clone();
                    menu = menu.item(PopupMenuItem::new(*label).on_click(move |_, _, cx| {
                        let _ = tab.update(cx, |t, cx| {
                            t.draft.set_auth_field("grant_type", key);
                            t.edited(cx);
                        });
                    }));
                }
                menu
            });
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().w(px(220.)).text_sm().child("Grant type"))
            .child(menu)
    }

    fn render_token(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (text, color) = match &self.token {
            None => (String::new(), theme.muted_foreground),
            Some(TokenState::Waiting) => ("Waiting for the token".into(), theme.muted_foreground),
            Some(TokenState::Done(Ok(text))) => (text.clone(), theme.success),
            Some(TokenState::Done(Err(e))) => (format!("No token: {e}"), theme.danger),
        };
        let text = SharedString::from(text);
        let waiting = matches!(self.token, Some(TokenState::Waiting));
        let get = Button::new("get-token").small();
        let get = match waiting {
            true => get.label("Cancel").on_click(cx.listener(|_, _, _, cx| {
                cx.emit(RequestEvent::CancelToken);
            })),
            false => get
                .primary()
                .label("Get new access token")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.token = Some(TokenState::Waiting);
                    cx.emit(RequestEvent::GetToken);
                    cx.notify();
                })),
        };
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(get)
            .child(
                Button::new("forget-token")
                    .small()
                    .ghost()
                    .label("Remove token")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(RequestEvent::ForgetToken))),
            )
            .child(
                div()
                    .id("token-status")
                    .test_support()
                    .aria_label(text.clone())
                    .flex_1()
                    .text_sm()
                    .text_color(color)
                    .child(text),
            )
    }

    pub fn set_token_result(&mut self, result: Result<String, String>, cx: &mut Context<Self>) {
        self.token = Some(TokenState::Done(result));
        cx.notify();
    }

    pub fn set_schema(
        &mut self,
        result: Result<Arc<Schema>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.schema_state = SchemaState::Missing;
        match result {
            Ok(schema) => {
                *self.schema.borrow_mut() = Some(schema.clone());
                let explorer = cx.new(|cx| Explorer::new(schema, window, cx));
                let inserts = cx.subscribe_in(&explorer, window, Self::insert_operation);
                self.schema_state = SchemaState::Ready {
                    explorer,
                    _inserts: inserts,
                };
            }
            Err(e) => window.push_notification(format!("Could not load the schema: {e}"), cx),
        }
        cx.notify();
    }

    /// Adds an operation to the query. Its variables are only added when there are none.
    fn insert_operation(
        &mut self,
        _: &Entity<Explorer>,
        Insert(query, variables): &Insert,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old = self.draft.query.trim_end();
        let query = match old.is_empty() {
            true => query.clone(),
            false => format!("{old}\n\n{query}"),
        };
        self.query
            .update(cx, |s, cx| s.replace_all(query, window, cx));
        let is_free = matches!(self.draft.query_variables.trim(), "" | "{}");
        if is_free && variables.as_object().is_some_and(|v| !v.is_empty()) {
            let text = serde_json::to_string_pretty(variables).unwrap_or_default();
            self.query_variables
                .update(cx, |s, cx| s.replace_all(text, window, cx));
        }
    }

    pub fn auth_value(&self) -> serde_json::Value {
        self.draft.to_item()["request"]["auth"].clone()
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let kinds = BodyKind::EDITABLE
            .into_iter()
            .enumerate()
            .map(|(i, (kind, label))| {
                Radio::new(("body-kind", i))
                    .small()
                    .label(label)
                    .checked(self.draft.body == kind)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.draft.set_body(kind);
                        this.edited(cx);
                    }))
            });
        let kinds: Vec<_> = kinds.collect();
        let mut bar = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_x_4()
            .gap_y_1()
            .px_3()
            .py_1()
            .min_h(px(36.))
            .children(kinds);
        if self.draft.body == BodyKind::Raw {
            let current = LANGUAGES.iter().find(|(l, _)| *l == self.draft.language);
            let tab = cx.entity().downgrade();
            bar = bar
                .child(div().flex_1())
                .child(
                    Button::new("language")
                        .xsmall()
                        .label(current.map_or("Text", |(_, label)| label))
                        .dropdown_caret(true)
                        .dropdown_menu(move |mut menu, _, _| {
                            for (language, label) in LANGUAGES {
                                let tab = tab.clone();
                                menu = menu.item(PopupMenuItem::new(label).on_click(
                                    move |_, _, cx| {
                                        let _ = tab.update(cx, |t, cx| {
                                            t.draft.language = language.into();
                                            t.show_language(cx);
                                            t.edited(cx);
                                        });
                                    },
                                ));
                            }
                            menu
                        }),
                )
                .child(
                    Button::new("beautify")
                        .xsmall()
                        .ghost()
                        .label("Beautify")
                        .on_click(cx.listener(|this, _, window, cx| {
                            match pretty_json(this.draft.raw.as_bytes()) {
                                Some(text) => {
                                    let text = String::from_utf8_lossy(&text).into_owned();
                                    this.raw.update(cx, |s, cx| s.replace_all(text, window, cx));
                                }
                                None => window.push_notification("The body is not valid JSON", cx),
                            }
                        })),
                );
        }
        if self.draft.body == BodyKind::GraphQl {
            let is_loading = matches!(self.schema_state, SchemaState::Loading);
            let label = match &self.schema_state {
                SchemaState::Missing => "Load schema",
                SchemaState::Loading => "Loading the schema…",
                SchemaState::Ready { .. } => "Reload schema",
            };
            bar = bar.child(div().flex_1()).child(
                Button::new("load-schema")
                    .xsmall()
                    .ghost()
                    .label(label)
                    .disabled(is_loading)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.schema_state = SchemaState::Loading;
                        cx.emit(RequestEvent::GetSchema);
                        cx.notify();
                    })),
            );
        }
        let editor = |state: &Entity<EditorState>, label: &'static str| {
            Editor::new(state)
                .aria_label(label)
                .appearance(false)
                .h_full()
        };
        let muted = cx.theme().muted_foreground;
        let content = match self.draft.body {
            BodyKind::None => div()
                .p_4()
                .text_color(muted)
                .child("This request has no body")
                .into_any_element(),
            BodyKind::Unknown => div()
                .p_4()
                .text_color(muted)
                .child("This version cannot edit this kind of body. It is kept as it is.")
                .into_any_element(),
            BodyKind::Raw => editor(&self.raw, "Request body").into_any_element(),
            BodyKind::Form => self.form.clone().into_any_element(),
            BodyKind::UrlEncoded => self.url_encoded.clone().into_any_element(),
            BodyKind::Binary => div()
                .p_3()
                .max_w(px(560.))
                .child(Input::new(&self.file).small().aria_label("File path"))
                .into_any_element(),
            BodyKind::GraphQl => div()
                .size_full()
                .flex()
                .children(match &self.schema_state {
                    SchemaState::Ready { explorer, .. } => Some(
                        div()
                            .w(px(260.))
                            .h_full()
                            .flex_none()
                            .child(explorer.clone()),
                    ),
                    _ => None,
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(editor(&self.query, "GraphQL query")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(editor(&self.query_variables, "GraphQL variables")),
                )
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(
                div()
                    .id("body-content")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(content),
            )
            .into_any_element()
    }

    fn render_scripts(&self, cx: &mut Context<Self>) -> AnyElement {
        let choose =
            |id: &'static str, label: &'static str, after: bool, cx: &mut Context<Self>| {
                Button::new(id)
                    .xsmall()
                    .ghost()
                    .label(label)
                    .selected(self.editing_after == after)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.editing_after = after;
                        cx.notify();
                    }))
            };
        let state = if self.editing_after {
            &self.after
        } else {
            &self.before
        };
        let target = state.clone();
        let snippets = Button::new("snippets")
            .xsmall()
            .label("Snippets")
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for snippet in SNIPPETS {
                    let target = target.clone();
                    menu = menu.item(PopupMenuItem::new(snippet.label).on_click(
                        move |_, window, cx| {
                            target.update(cx, |s, cx| {
                                s.insert(format!("{}\n", snippet.text), window, cx)
                            });
                        },
                    ));
                }
                menu
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .h(px(34.))
                    .child(choose("script-before", "Pre-request", false, cx))
                    .child(choose("script-after", "Post-response", true, cx))
                    .child(div().flex_1())
                    .child(snippets),
            )
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(state)
                        .aria_label("Script")
                        .appearance(false)
                        .h_full(),
                ),
            )
            .into_any_element()
    }

    /// A setting of this request, or the one its folders and collection give it.
    fn behavior(&self, key: &str, default: bool) -> bool {
        let own = self.draft.behavior.get(key).and_then(Value::as_bool);
        own.or(self.inherited.behavior[key].as_bool())
            .unwrap_or(default)
    }

    fn render_insecure(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.behavior("strictSSL", true) {
            return None;
        }
        let theme = cx.theme();
        let text = match self.draft.behavior.get("strictSSL") {
            Some(_) => "This request does not check the server certificate",
            None => "A folder or the collection turned off the check of the server certificate",
        };
        Some(
            div()
                .id("insecure-request")
                .test_support()
                .aria_label(text)
                .px_3()
                .pb_2()
                .text_xs()
                .text_color(theme.danger)
                .child(text),
        )
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = SETTINGS.into_iter().map(|(key, label, default)| {
            let on = self.behavior(key, default);
            Checkbox::new(key)
                .label(label)
                .checked(on)
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    this.draft.behavior.insert(key.into(), (*on).into());
                    this.edited(cx);
                }))
        });
        let rows: Vec<_> = rows.collect();
        let current = self.draft.behavior.get("protocolVersion");
        let current = current.and_then(Value::as_str).unwrap_or("http1");
        let versions = VERSIONS.into_iter().map(|(value, label)| {
            Button::new(value)
                .xsmall()
                .ghost()
                .label(label)
                .selected(current == value)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let behavior = &mut this.draft.behavior;
                    behavior.insert("protocolVersion".into(), value.into());
                    this.edited(cx);
                }))
        });
        let versions: Vec<_> = versions.collect();
        div()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child("HTTP version")
                    .children(versions),
            )
            .children(rows)
            .into_any_element()
    }
}

impl Render for RequestTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let counted = |name: &str, n: usize| match n {
            0 => name.to_owned(),
            n => format!("{name} {n}"),
        };
        let params = self.params.read(cx).count() + self.path.read(cx).count();
        let headers = self.headers.read(cx).count();
        let has_script = !self.draft.before.is_empty() || !self.draft.after.is_empty();
        let sections = [
            (
                "section-params",
                counted("Params", params),
                params > 0,
                Section::Params,
            ),
            (
                "section-auth",
                "Auth".to_owned(),
                self.draft.auth_kind() != "inherit",
                Section::Auth,
            ),
            (
                "section-headers",
                counted("Headers", headers),
                headers > 0,
                Section::Headers,
            ),
            (
                "section-body",
                "Body".to_owned(),
                self.draft.body != BodyKind::None,
                Section::Body,
            ),
            (
                "section-scripts",
                "Scripts".to_owned(),
                has_script,
                Section::Scripts,
            ),
            (
                "section-settings",
                "Settings".to_owned(),
                !self.draft.behavior.is_empty(),
                Section::Settings,
            ),
        ];
        let variables = self.parent.as_ref().and_then(|p| p.variables.clone());
        let extra = variables.is_some().then(|| {
            (
                "section-variables",
                "Variables".to_owned(),
                false,
                Section::Variables,
            )
        });
        let is_parent = self.parent.is_some();
        let tabs: Vec<_> = extra
            .into_iter()
            .chain(sections)
            .filter(|(.., section)| {
                let shared = [Section::Variables, Section::Auth, Section::Scripts];
                !is_parent || shared.contains(section)
            })
            .map(|(id, label, on, section)| {
                tab_button(id, label, self.section == section)
                    .when(on, |b| b.child(dot(cx)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = section;
                        cx.notify();
                    }))
            })
            .collect();
        let content = match self.section {
            Section::Variables => div().children(variables).into_any_element(),
            Section::Params => div()
                .child(self.params.clone())
                .when(!self.draft.path_variables.is_empty(), |d| {
                    d.child(self.path.clone())
                })
                .into_any_element(),
            Section::Headers => self.headers.clone().into_any_element(),
            Section::Auth => self.render_auth(cx),
            Section::Body => self.render_body(cx),
            Section::Scripts => self.render_scripts(cx),
            Section::Settings => self.render_settings(cx),
        };
        let fills = matches!(self.section, Section::Body | Section::Scripts);
        let builder = div()
            .size_full()
            .flex()
            .flex_col()
            .when(!is_parent, |d| {
                d.child(self.render_url_bar(cx))
                    .children(self.render_used_variables(cx))
                    .children(self.render_insecure(cx))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .h(px(36.))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .children(tabs)
                    .child(div().flex_1())
                    .when(!is_parent, |d| {
                        d.child(
                            Button::new("request-cookies")
                                .small()
                                .link()
                                .label("Cookies")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(ManageCookies), cx)
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .id("section")
                    .flex_1()
                    .min_h_0()
                    .when(!fills, |d| d.overflow_y_scroll())
                    .child(content),
            );
        div()
            .size_full()
            .when(self.choice.is_some(), |d| d.key_context("VariableMenu"))
            .on_action(cx.listener(|this, _: &AcceptVariable, window, cx| {
                let index = this.choice.as_ref().map_or(0, |c| c.selected);
                this.accept(index, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextVariable, _, cx| this.move_choice(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousVariable, _, cx| this.move_choice(-1, cx)))
            .on_action(cx.listener(|this, _: &CloseVariables, _, cx| {
                this.choice = None;
                cx.notify();
            }))
            .map(|d| match is_parent {
                true => d.child(builder),
                false => {
                    let response = div()
                        .id("response")
                        .test_support()
                        .size_full()
                        .child(self.response.clone());
                    let (split, size) = match cx.try_global::<SideBySide>() {
                        Some(SideBySide(true)) => (h_resizable("request-split-side"), px(560.)),
                        _ => (v_resizable("request-split"), px(340.)),
                    };
                    d.child(
                        split
                            .child(resizable_panel().size(size).child(builder))
                            .child(resizable_panel().child(response)),
                    )
                }
            })
            .children(self.render_choice(cx))
    }
}
