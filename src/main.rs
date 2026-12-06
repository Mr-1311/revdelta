//! Opens RevDelta's window on this desktop's own backend.
//!
//! `revdelta <folder>` opens that folder as the project; without one the
//! last project opens again.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> impl std::process::Termination {
    use revdelta::store::{Appearance, Store};

    env_logger::init();
    let open = std::env::args_os()
        .nth(1)
        .and_then(|path| std::fs::canonicalize(path).ok())
        .map(revdelta::app::plain_path);
    // A store of its own (screenshots, trying things out) instead of the
    // user's.
    let store_path = std::env::var_os("REVDELTA_STORE")
        .map(std::path::PathBuf::from)
        .or_else(Store::default_path);
    let appearance = store_path
        .as_deref()
        .map(Store::load)
        .unwrap_or_default()
        .appearance;
    let theme = nsh_base::Theme::from_json(revdelta::THEME).expect("assets/theme.json is valid");
    platform::set_ui_sets(vec![nsh_base::registry(), revdelta::registry()]);
    let project = open.map(|path| path.display().to_string());
    let store = store_path.map(|path| path.display().to_string());
    let root = platform::Root::new::<revdelta::App>(move || revdelta::AppProps {
        project: project.clone().map(Into::into).into(),
        store: store.clone().map(Into::into).into(),
        ..Default::default()
    })
    .tokens(theme.into_tokens())
    .app_id(revdelta::APP_ID);
    let root = match appearance {
        Appearance::System => root,
        Appearance::Light => root.appearance(platform::Appearance::Light),
        Appearance::Dark => root.appearance(platform::Appearance::Dark),
    };
    platform::run_app(
        platform::AppSource::Rust(root),
        platform::AppOptions {
            title: "RevDelta".to_owned(),
            app_id: revdelta::APP_ID.to_owned(),
            size: (1280, 800),
            appearance: match appearance {
                Appearance::System => platform::Appearance::System,
                Appearance::Light => platform::Appearance::Light,
                Appearance::Dark => platform::Appearance::Dark,
            },
            ..Default::default()
        },
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!("RevDelta runs on macOS, Windows and Linux.");
