//! RevDelta: a git diff viewer and client, drawn with NSH (Native Shell) on
//! each desktop's own UI: AppKit on macOS, GTK 4 on Linux, Win32 on
//! Windows.
//!
//! Everything below `ui` is plain Rust with no UI types: git, the project's
//! files, search, the terminal's shell, media decoding.

pub mod app;
pub mod discover;
pub mod disk;
pub mod ffmpeg;
#[allow(dead_code)]
pub mod git;
pub mod github;
pub mod machine;
pub mod media;
pub mod pdf;
pub mod project;
pub mod search;
pub mod store;
pub mod terminal;
pub mod tree;
pub mod ui;
pub mod watcher;

use nsh_core::prelude::*;

pub use ui::workspace::{App, AppProps};

/// RevDelta's UI set (`nsh.json` `"rust"`): what `nsh run`, `nsh test` and
/// `nsh package` build the app's runners with.
#[native_module("revdelta/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

/// The theme every part of the app is drawn with (`assets/theme.json`).
pub const THEME: &str = include_str!("../assets/theme.json");

/// The app's id: its window, its data and its caches go by it.
pub const APP_ID: &str = "dev.revdelta.RevDelta";
