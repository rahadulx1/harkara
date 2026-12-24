//! The desktop window. All work happens in `harkara-desk`; this crate only draws and listens.

mod app;
mod connection;
mod dialogs;
mod explorer;
#[doc(hidden)]
pub mod preview;
mod request;
mod response;
mod runner;
mod sidebar;
mod table;
mod theme;
mod tool;

pub use app::{Harkara, Launch};

use gpui_kit::{
    actions,
    assets::IconName,
    component::{
        button::{Button, ButtonVariants},
        ActiveTheme, Selectable, Sizable,
    },
    div,
    prelude::*,
    px, App, Div, ElementId, Hsla, KeyBinding, Role, SharedString,
};
use harkara_desk::assist::Color;
use std::path::PathBuf;

actions!(
    harkara,
    [
        SendRequest,
        SaveRequest,
        NewTab,
        CloseTab,
        NextTab,
        PreviousTab,
        Search,
        ToggleConsole,
        CopyAsCurl,
        ShowCode,
        ManageCookies,
        LoadTest,
        Import,
        AcceptVariable,
        CloseVariables,
        NextVariable,
        PreviousVariable,
    ]
);

/// A shortcut with Cmd on macOS and Ctrl elsewhere.
macro_rules! key {
    ($rest:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd", $rest)
        } else {
            concat!("ctrl", $rest)
        }
    };
}

pub fn init(cx: &mut App) {
    let menu = Some("VariableMenu > Input");
    cx.bind_keys([
        KeyBinding::new(key!("-enter"), SendRequest, None),
        KeyBinding::new(key!("-enter"), SendRequest, Some("Input")),
        KeyBinding::new(key!("-s"), SaveRequest, None),
        KeyBinding::new(key!("-t"), NewTab, None),
        KeyBinding::new(key!("-n"), NewTab, None),
        KeyBinding::new(key!("-w"), CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new(key!("-k"), Search, None),
        KeyBinding::new(key!("-k"), Search, Some("Input")),
        KeyBinding::new(key!("-o"), Import, None),
        KeyBinding::new(key!("-alt-c"), ToggleConsole, None),
        KeyBinding::new(key!("-alt-shift-c"), CopyAsCurl, None),
        KeyBinding::new("enter", AcceptVariable, menu),
        KeyBinding::new("tab", AcceptVariable, menu),
        KeyBinding::new("escape", CloseVariables, menu),
        KeyBinding::new("down", NextVariable, menu),
        KeyBinding::new("up", PreviousVariable, menu),
    ]);
}

/// The database in the user's data folder. `HARKARA_DATA` replaces the folder.
pub fn database_path() -> PathBuf {
    let var = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let home = || var("HOME").unwrap_or_default();
    let folder = var("HARKARA_DATA").unwrap_or_else(|| match std::env::consts::OS {
        "macos" => home().join("Library/Application Support/Harkara"),
        "windows" => var("APPDATA").unwrap_or_default().join("Harkara"),
        _ => var("XDG_DATA_HOME")
            .unwrap_or_else(|| home().join(".local/share"))
            .join("harkara"),
    });
    folder.join("harkara.db")
}

/// Whether responses are beside their requests instead of below.
pub(crate) struct SideBySide(pub bool);

impl gpui_kit::Global for SideBySide {}

pub(crate) fn method_color(method: &str, cx: &App) -> Hsla {
    let theme = cx.theme();
    match method {
        "GET" | "HEAD" => theme.green,
        "POST" => theme.yellow,
        "PUT" => theme.blue,
        "PATCH" => theme.magenta,
        "DELETE" => theme.red,
        _ => theme.muted_foreground,
    }
}

pub(crate) fn colors(cx: &App) -> impl Fn(Color) -> Hsla {
    let theme = cx.theme();
    let (key, text, number, word) = (theme.blue, theme.green, theme.yellow, theme.magenta);
    move |c| match c {
        Color::Key => key,
        Color::Text => text,
        Color::Number => number,
        Color::Word => word,
    }
}

pub(crate) fn tab_button(id: &'static str, label: impl Into<SharedString>, on: bool) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .role(Role::Tab)
        .label(label)
        .selected(on)
        .aria_selected(on)
}

/// Marks a tab that has something set.
pub(crate) fn dot(cx: &App) -> Div {
    div()
        .size(px(6.))
        .flex_none()
        .rounded_full()
        .bg(cx.theme().success)
}

/// One cell of a table with visible lines. The first cell of a row has no line before it.
pub(crate) fn cell(first: bool, cx: &App) -> Div {
    div()
        .h_full()
        .min_w_0()
        .flex()
        .items_center()
        .when(!first, |d| d.border_l_1().border_color(cx.theme().border))
}

pub(crate) fn action_button(
    id: impl Into<ElementId>,
    icon: IconName,
    name: impl Into<SharedString>,
) -> Button {
    let name = name.into();
    Button::new(id)
        .small()
        .ghost()
        .icon(icon)
        .accessibility_label(name.clone())
        .tooltip(name)
}
