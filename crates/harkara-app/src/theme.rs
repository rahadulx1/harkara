//! The colors of the window. The default dark theme is nearly black, with outlines that are hard to
//! see, so surfaces are lifted and every outline stands out from them.

use gpui_kit::{
    component::{scroll::ScrollbarMode, Theme},
    rgb, App, Hsla,
};
use std::sync::Arc;

pub fn apply(cx: &mut App) {
    Theme::update(cx, |t| {
        let c = |hex: u32| -> Hsla { rgb(hex).into() };
        let dark = t.is_dark();
        let pick = |on_dark: u32, on_light: u32| c(if dark { on_dark } else { on_light });
        let background = pick(0x202226, 0xffffff);
        let raised = pick(0x282b30, 0xf6f7f9);
        let hover = pick(0x33373e, 0xeceef2);
        let selected = pick(0x3b4049, 0xe1e5ec);
        let border = pick(0x474c56, 0xd3d7de);
        let outline = pick(0x676e7b, 0xaab1bd);
        let blue = pick(0x3574e2, 0x2563d8);

        t.background = background;
        t.colors.list = background;
        t.table = background;
        t.tab_active = background;
        t.accordion = background;
        t.group_box = background;

        t.sidebar = raised;
        t.tab_bar = raised;
        t.tab_bar_segmented = raised;
        t.title_bar = raised;
        t.status_bar = raised;
        t.popover = raised;
        t.table_head = raised;
        t.list_head = raised;

        t.accent = selected;
        t.secondary = hover;
        t.secondary_hover = selected;
        t.secondary_active = selected;
        t.muted = hover;
        t.list_hover = hover;
        t.table_hover = hover;
        t.sidebar_accent = selected;

        t.border = border;
        t.sidebar_border = border;
        t.table_row_border = border;
        t.title_bar_border = border;
        t.status_bar_border = border;
        t.window_border = border;
        t.input = outline;

        t.foreground = pick(0xeceef1, 0x1d2026);
        t.muted_foreground = pick(0xa9b0bc, 0x5b6370);
        t.table_head_foreground = t.muted_foreground;

        // Hidden scrollbars make long lines look cut off.
        t.scrollbar_mode = ScrollbarMode::Always;

        t.ring = pick(0x6b9cf2, 0x2563d8);
        t.primary = blue;
        t.primary_hover = pick(0x4582ec, 0x1f56be);
        t.primary_active = pick(0x2b63c6, 0x1a49a3);
        t.primary_foreground = c(0xffffff);
        t.button_primary = t.primary;
        t.button_primary_hover = t.primary_hover;
        t.button_primary_active = t.primary_active;
        t.button_primary_foreground = t.primary_foreground;

        let editor = &mut Arc::make_mut(&mut t.highlight_theme).style;
        editor.editor_background = Some(background);
        editor.editor_active_line = Some(raised);
    });
}
