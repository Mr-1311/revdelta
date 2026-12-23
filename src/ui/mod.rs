//! The window, drawn with NSH: elements that run once and bind signals to
//! what they show. `workspace` lays out the window; `shell` holds its tabs,
//! each with the state of its project in `state`; each tab of the sidebar
//! and each viewer of the main pane has a module of its own, and `kit`
//! holds the pieces they share (buttons, menus, dialogs, rows).

pub mod blame_bar;
pub mod changes_panel;
pub mod copy_chooser;
#[cfg(debug_assertions)]
mod demo;
pub mod dialogs;
pub mod diff_ruler;
pub mod files_panel;
pub mod find_bar;
pub mod history_panel;
pub mod icons;
pub mod kit;
pub mod machine_access;
pub mod machines;
pub mod machines_page;
pub mod markdown_view;
pub mod media_view;
mod menu_bar;
pub mod new_tab;
pub mod pdf_view;
pub mod preview;
pub mod remote_repos;
pub mod repos;
pub mod search_panel;
pub mod shell;
pub mod shortcuts;
pub mod state;
pub mod stats_charts;
pub mod stats_panel;
pub mod tab_strip;
pub mod terminal_view;
mod updates;
pub mod workspace;
pub mod worktrees;

#[cfg(test)]
mod ui_tests;

use std::path::Path;

use nsh_core::keymap::Modifiers;

use icons::Icon;

/// An icon that says what kind of file `path` is.
pub fn file_icon(path: &Path, is_dir: bool, expanded: bool) -> Icon {
    if is_dir {
        return if expanded {
            Icon::FolderOpen
        } else {
            Icon::Folder
        };
    }
    let ext = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "rs" | "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "go" | "java" | "kt" | "kts" | "js"
        | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "py" | "rb" | "php" | "swift" | "m" | "mm"
        | "css" | "scss" | "html" | "htm" | "vue" | "svelte" | "lua" | "zig" | "dart" | "ex"
        | "exs" | "hs" | "scala" | "sql" => Icon::FileCode,
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" => Icon::FileTerminal,
        "json" | "jsonc" | "json5" => Icon::FileBraces,
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "env" | "lock" | "plist" | "xml" => {
            Icon::FileCog
        }
        "md" | "markdown" | "txt" | "rst" | "adoc" => Icon::FileText,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "tif" | "tiff" | "ico"
        | "icns" => Icon::FileImage,
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "opus" => Icon::FileMusic,
        "mp4" | "mov" | "webm" | "mkv" | "avi" => Icon::FileVideoCamera,
        "pdf" => Icon::FileType,
        "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "rar" => Icon::FileArchive,
        _ => match path.file_name().and_then(|name| name.to_str()) {
            Some("LICENSE" | "README" | "CHANGELOG" | "AUTHORS") => Icon::FileText,
            Some(name) if name.starts_with('.') => Icon::FileCog,
            _ => Icon::File,
        },
    }
}

/// What a click on a list row did to that list's multi-selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picked {
    /// A plain click: the row alone is picked and should be opened.
    One,
    /// Shift or ⌘ extended or trimmed the selection; nothing opens.
    Changed,
}

/// ⌘ on a Mac, Ctrl elsewhere: the key that adds a row to a selection.
fn secondary(modifiers: Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.cmd
    } else {
        modifiers.ctrl
    }
}

/// Applies a click on `clicked` to a multi-selection. `order` is every row
/// the selection may hold, in list order: shift picks the range from the
/// anchor to `clicked`, ⌘ (ctrl elsewhere) toggles one row, and anything
/// that does not fit `order` falls back to a plain click.
pub fn pick<T: Clone + PartialEq>(
    picked: &mut Vec<T>,
    anchor: &mut Option<T>,
    order: &[T],
    clicked: T,
    modifiers: Modifiers,
) -> Picked {
    let position = |item: &T| order.iter().position(|row| row == item);
    if modifiers.shift
        && let (Some(from), Some(to)) = (anchor.as_ref().and_then(position), position(&clicked))
    {
        *picked = order[from.min(to)..=from.max(to)].to_vec();
        return Picked::Changed;
    }
    if secondary(modifiers) && position(&clicked).is_some() {
        picked.retain(|item| position(item).is_some());
        if let Some(ix) = picked.iter().position(|item| *item == clicked) {
            picked.remove(ix);
        } else {
            picked.push(clicked.clone());
        }
        *anchor = Some(clicked);
        return Picked::Changed;
    }
    *picked = vec![clicked.clone()];
    *anchor = Some(clicked);
    Picked::One
}

/// The first seven characters of a commit hash.
pub fn short(hash: &str) -> &str {
    &hash[..hash.len().min(7)]
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nsh_core::keymap::Modifiers;

    use super::{Picked, file_icon, pick};
    use crate::ui::icons::Icon;

    fn shift() -> Modifiers {
        Modifiers {
            shift: true,
            ..Modifiers::default()
        }
    }

    fn toggle() -> Modifiers {
        if cfg!(target_os = "macos") {
            Modifiers {
                cmd: true,
                ..Modifiers::default()
            }
        } else {
            Modifiers {
                ctrl: true,
                ..Modifiers::default()
            }
        }
    }

    #[test]
    fn files_get_an_icon_for_their_kind() {
        let icon = |name: &str| file_icon(Path::new(name), false, false);
        assert_eq!(icon("src/main.rs"), Icon::FileCode);
        assert_eq!(icon("Cargo.TOML"), Icon::FileCog);
        assert_eq!(icon("logo.png"), Icon::FileImage);
        assert_eq!(icon("LICENSE"), Icon::FileText);
        assert_eq!(icon(".gitignore"), Icon::FileCog);
        assert_eq!(icon("data.bin"), Icon::File);
        assert_eq!(file_icon(Path::new("src"), true, true), Icon::FolderOpen);
    }

    #[test]
    fn plain_shift_and_secondary_clicks() {
        let order = [1, 2, 3, 4, 5];
        let (mut picked, mut anchor) = (Vec::new(), None);

        assert_eq!(
            pick(&mut picked, &mut anchor, &order, 2, Modifiers::default()),
            Picked::One
        );
        assert_eq!(
            pick(&mut picked, &mut anchor, &order, 4, shift()),
            Picked::Changed
        );
        assert_eq!(picked, [2, 3, 4]);
        // Shift ranges are measured from the anchor, in either direction.
        pick(&mut picked, &mut anchor, &order, 1, shift());
        assert_eq!(picked, [1, 2]);

        pick(&mut picked, &mut anchor, &order, 5, toggle());
        assert_eq!(picked, [1, 2, 5]);
        pick(&mut picked, &mut anchor, &order, 1, toggle());
        assert_eq!(picked, [2, 5]);
        // The toggled row became the anchor.
        pick(&mut picked, &mut anchor, &order, 3, shift());
        assert_eq!(picked, [1, 2, 3]);
    }

    #[test]
    fn rows_outside_the_order_start_over() {
        let (mut picked, mut anchor) = (vec![7], Some(7));
        // The anchor belongs to another section: shift acts like a plain click.
        let result = pick(&mut picked, &mut anchor, &[1, 2, 3], 2, shift());
        assert_eq!(result, Picked::One);
        assert_eq!(picked, [2]);
        // ⌘ drops rows of other sections before adding.
        let (mut picked, mut anchor) = (vec![7], Some(7));
        pick(&mut picked, &mut anchor, &[1, 2, 3], 3, toggle());
        assert_eq!(picked, [3]);
    }
}
