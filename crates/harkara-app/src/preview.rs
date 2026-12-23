//! The web view of the response pane. It only exists while a preview is on the screen.

use gpui_kit::{
    canvas, component::WindowExt, prelude::*, AnyElement, App, Bounds, Global, Pixels, Window,
};
use harkara_desk::preview::Page;
use std::sync::Arc;

#[cfg(any(target_os = "macos", windows))]
type View = wry::WebView;
#[cfg(not(any(target_os = "macos", windows)))]
type View = ();

/// Whether this system can show pages inside the window.
pub(crate) const SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

#[derive(Default)]
struct Shown {
    /// The page on the screen and its view. `None` if the view could not be created.
    current: Option<(Arc<Page>, Option<View>)>,
    /// Set when the latest frame drew the preview.
    drawn: bool,
}

impl Global for Shown {}

/// Closes the web view after a frame that did not draw it, for example of another tab.
pub(crate) fn begin_frame(window: &mut Window, cx: &mut App) {
    if cx.try_global::<Shown>().is_none_or(|s| s.current.is_none()) {
        return;
    }
    // The view lies above everything that the window draws itself.
    let covered = window.has_active_dialog(cx) || window.has_active_sheet(cx);
    let shown = cx.global_mut::<Shown>();
    shown.drawn = false;
    #[cfg(any(target_os = "macos", windows))]
    if let Some((_, Some(view))) = &shown.current {
        let _ = view.set_visible(!covered);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = covered;
    window.on_next_frame(|_, cx| {
        let shown = cx.global_mut::<Shown>();
        if !shown.drawn {
            shown.current = None;
        }
    });
}

/// Fills its place with the page.
pub(crate) fn preview(page: Arc<Page>) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| place(&page, bounds, window, cx),
    )
    .size_full()
    .into_any_element()
}

fn place(page: &Arc<Page>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    if !cx.has_global::<Shown>() {
        cx.set_global(Shown::default());
    }
    let known = cx.global::<Shown>().current.as_ref();
    if !known.is_some_and(|(p, _)| Arc::ptr_eq(p, page)) {
        // The old view goes first, so there are never two.
        cx.global_mut::<Shown>().current = None;
        let view = open(page, bounds, window);
        cx.global_mut::<Shown>().current = Some((page.clone(), view));
    }
    let shown = cx.global_mut::<Shown>();
    shown.drawn = true;
    #[cfg(any(target_os = "macos", windows))]
    if let Some((_, Some(view))) = &shown.current {
        let _ = view.set_bounds(rect(bounds));
    }
}

#[cfg(any(target_os = "macos", windows))]
fn rect(b: Bounds<Pixels>) -> wry::Rect {
    use wry::dpi::{LogicalPosition, LogicalSize};
    let n = |p: Pixels| f64::from(f32::from(p));
    wry::Rect {
        position: LogicalPosition::new(n(b.origin.x), n(b.origin.y)).into(),
        size: LogicalSize::new(n(b.size.width), n(b.size.height)).into(),
    }
}

#[cfg(any(target_os = "macos", windows))]
fn open(page: &Arc<Page>, bounds: Bounds<Pixels>, window: &Window) -> Option<View> {
    view(page.clone())
        .with_bounds(rect(bounds))
        .build_as_child(window)
        .ok()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn open(_: &Arc<Page>, _: Bounds<Pixels>, _: &Window) -> Option<View> {
    None
}

/// A view that can load this page and nothing else as its main page.
#[cfg(any(target_os = "macos", windows))]
pub fn view(page: Arc<Page>) -> wry::WebViewBuilder<'static> {
    let own = |url: &str| url.starts_with("harkara:") || url.starts_with("http://harkara.");
    let scripts = page.scripts;
    let builder = wry::WebViewBuilder::new()
        .with_custom_protocol("harkara".into(), move |_, request| {
            let found = request.uri().path() == "/";
            let body = if found { page.body.clone() } else { vec![] };
            wry::http::Response::builder()
                .status(if found { 200 } else { 404 })
                .header("content-type", &page.content_type)
                .header("content-security-policy", page.policy())
                .body(body.into())
                .unwrap_or_default()
        })
        .with_url("harkara://preview/")
        .with_navigation_handler(move |url| own(&url))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .with_incognito(true)
        .with_devtools(false)
        .with_focused(false);
    match scripts {
        true => builder,
        false => builder.with_javascript_disabled(),
    }
}
