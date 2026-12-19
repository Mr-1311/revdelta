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

    // Started by ssh to answer its password prompt, when the user sets up
    // a machine with its password: no window.
    if let Some(code) = revdelta::machine::access::answer_askpass() {
        std::process::exit(code);
    }

    // Warnings and errors (or what RUST_LOG asks for) to stderr and to a
    // rolling file in the app's data folder, which keeps a crash's panic.
    let mut logging = nsh_engine::logging::LogOptions::default();
    logging.directory = nsh_engine::logging::log_dir(revdelta::APP_ID);
    logging.output = Some(Box::new(|record| {
        eprintln!(
            "{:>5} {}: {}",
            record.level(),
            record.target(),
            record.args()
        );
    }));
    nsh_engine::logging::install(logging);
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
            // Where the updater finds nsh-updater.json in a release build
            // (script/updater-files.sh); a cargo run has none and checks
            // for nothing.
            asset_base: updater_assets().map(platform::AssetBase::Directory),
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

/// The installed app's `nsh/assets`: `RevDelta.app/Contents/Resources/nsh`
/// on macOS, `nsh` beside the executable elsewhere. `None` when it is not
/// there.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn updater_assets() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let nsh = if cfg!(target_os = "macos") {
        dir.parent()?.join("Resources/nsh")
    } else {
        dir.join("nsh")
    };
    let assets = nsh.join("assets");
    assets.join("nsh-updater.json").is_file().then_some(assets)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!("RevDelta runs on macOS, Windows and Linux.");
