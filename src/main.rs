mod app;
#[cfg(target_os = "macos")]
mod avplayer;
mod discover;
mod ffmpeg;
#[allow(dead_code)]
mod git;
mod github;
mod media;
mod pdf;
mod search;
mod store;
mod terminal;
mod tree;
mod ui;
mod watcher;

use gpui_kit::component::TitleBar;
use gpui_kit::*;

use crate::store::Store;
use crate::ui::workspace::Workspace;

fn main() {
    // `revdelta <folder>` opens that folder as the project.
    let open = std::env::args_os()
        .nth(1)
        .and_then(|path| std::fs::canonicalize(path).ok());
    application().with_assets(ui::icons::Assets).run(move |cx| {
        init(cx);
        ui::actions::init(cx);
        ui::theme::init(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(800.)),
                cx,
            ))),
            window_min_size: Some(size(px(720.), px(420.))),
            ..TitleBar::window_options()
        };
        open_window(options, cx, |window, cx| {
            cx.new(|cx| Workspace::new(Store::default_path(), open, window, cx))
        })
        .expect("failed to open window");
        // RevDelta is a single-window app: closing the window ends it.
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.activate(true);
    });
}
