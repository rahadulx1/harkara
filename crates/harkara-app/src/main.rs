#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gpui_kit::{prelude::*, px, size, TitlebarOptions, WindowBounds, WindowOptions};
use harkara_app::{Harkara, Launch};

fn main() {
    harkara_desk::crash::install(harkara_app::database_path().with_file_name("crashes"));
    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    app.run(|cx| {
        gpui_kit::init(cx);
        harkara_app::init(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(1280.), px(820.)), cx)),
            window_min_size: Some(size(px(800.), px(500.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Harkara".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let launch = Launch {
            database: harkara_app::database_path(),
            keys: Box::new(harkara_store::KeychainKey),
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| Harkara::new(launch, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
