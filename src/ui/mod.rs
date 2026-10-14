pub mod actions;
mod changes_panel;
#[cfg(debug_assertions)]
mod demo;
mod files_panel;
mod history_panel;
pub mod icons;
pub(crate) mod media_panel;
mod pdf_view;
mod player_view;
mod preview;
pub(crate) mod remote_dialogs;
mod search_panel;
pub mod terminal_view;
pub mod theme;
pub mod workspace;

use std::path::Path;

use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use icons::Icons;

/// Marks picked and open rows: a tint plus an accent bar on the left.
fn selected_row<E: Styled + FluentBuilder>(row: E, selected: bool, cx: &App) -> E {
    let theme = cx.theme();
    row.border_l(px(2.))
        .border_color(if selected {
            theme.list_active_border
        } else {
            transparent_black()
        })
        .when(selected, |row| row.bg(theme.list_active))
}

/// A quiet, centered placeholder: an icon, a line and an optional detail.
fn empty_state(
    icon: impl Into<Icon>,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    cx: &App,
) -> AnyElement {
    v_flex()
        .flex_1()
        .min_h_0()
        .justify_center()
        .child(empty_block(icon, title, detail, cx))
        .into_any_element()
}

/// The icon, line and detail of `empty_state`, without filling the space.
fn empty_block(
    icon: impl Into<Icon>,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    v_flex()
        .p_6()
        .gap_2()
        .items_center()
        .justify_center()
        .text_center()
        .child(
            div()
                .p_2p5()
                .mb_1()
                .rounded_full()
                .bg(theme.muted)
                .child(Icon::new(icon).size_5().text_color(theme.muted_foreground)),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(title.into()),
        )
        .when_some(detail, |this, detail| {
            this.child(
                div()
                    .max_w(px(280.))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(detail),
            )
        })
}

/// The small tinted square that says how a file changed.
fn status_badge(letter: &'static str, color: Hsla) -> Div {
    div()
        .flex_none()
        .size(px(16.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .bg(color.opacity(0.16))
        .text_color(color)
        .text_size(px(10.))
        .font_weight(FontWeight::BOLD)
        .child(letter)
}

/// A rounded label, such as a branch or tag name.
fn chip(text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex_none()
        .px_1p5()
        .py(px(1.))
        .rounded(px(4.))
        .bg(color.opacity(0.14))
        .text_color(color)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

/// A thin upright line between groups of toolbar buttons.
fn divider(cx: &App) -> Div {
    div()
        .flex_none()
        .w_px()
        .h(px(16.))
        .mx_1()
        .bg(cx.theme().border)
}

/// The strip of controls above the main pane's content.
fn toolbar(cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .flex_none()
        .h(px(36.))
        .pl_3()
        .pr_2()
        .gap_1()
        .border_b_1()
        .border_color(theme.border)
        .bg(theme.background)
        .text_sm()
}

/// An icon that says what kind of file `path` is.
fn file_icon(path: &Path, is_dir: bool, expanded: bool) -> Icons {
    if is_dir {
        return if expanded {
            Icons::FolderOpen
        } else {
            Icons::Folder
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
        | "exs" | "hs" | "scala" | "sql" => Icons::FileCode,
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" => Icons::FileTerminal,
        "json" | "jsonc" | "json5" => Icons::FileBraces,
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "env" | "lock" | "plist" | "xml" => {
            Icons::FileCog
        }
        "md" | "markdown" | "txt" | "rst" | "adoc" => Icons::FileText,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "tif" | "tiff" | "ico"
        | "icns" => Icons::FileImage,
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "opus" => Icons::FileMusic,
        "mp4" | "mov" | "webm" | "mkv" | "avi" => Icons::FileVideoCamera,
        "pdf" => Icons::FileType,
        "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "rar" => Icons::FileArchive,
        _ => match path.file_name().and_then(|name| name.to_str()) {
            Some("LICENSE" | "README" | "CHANGELOG" | "AUTHORS") => Icons::FileText,
            Some(name) if name.starts_with('.') => Icons::FileCog,
            _ => Icons::File,
        },
    }
}

/// Copies `text` to the clipboard.
fn copy_text(text: impl Into<String>, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.into()));
}

/// The size used for the small icons inside list rows.
const ROW_ICON: gpui_kit::component::Size = gpui_kit::component::Size::Small;

/// An icon sized and tinted for a list row.
fn row_icon(icon: impl Into<Icon>, color: Hsla) -> Icon {
    Icon::new(icon).with_size(ROW_ICON).text_color(color)
}

/// What a click on a list row did to that list's multi-selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picked {
    /// A plain click: the row alone is picked and should be opened.
    One,
    /// Shift or ⌘ extended or trimmed the selection; nothing opens.
    Changed,
}

/// Applies a click on `clicked` to a multi-selection. `order` is every row
/// the selection may hold, in list order: shift picks the range from the
/// anchor to `clicked`, ⌘ (ctrl elsewhere) toggles one row, and anything
/// that does not fit `order` falls back to a plain click.
fn pick<T: Clone + PartialEq>(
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
    if modifiers.secondary() && position(&clicked).is_some() {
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Picked, file_icon, pick};
    use crate::ui::icons::Icons;
    use gpui_kit::Modifiers;

    #[test]
    fn files_get_an_icon_for_their_kind() {
        let icon = |name: &str| file_icon(Path::new(name), false, false);
        assert_eq!(icon("src/main.rs"), Icons::FileCode);
        assert_eq!(icon("Cargo.TOML"), Icons::FileCog);
        assert_eq!(icon("logo.png"), Icons::FileImage);
        assert_eq!(icon("LICENSE"), Icons::FileText);
        assert_eq!(icon(".gitignore"), Icons::FileCog);
        assert_eq!(icon("data.bin"), Icons::File);
        assert_eq!(file_icon(Path::new("src"), true, true), Icons::FolderOpen);
    }

    #[test]
    fn plain_shift_and_secondary_clicks() {
        let order = [1, 2, 3, 4, 5];
        let (mut picked, mut anchor) = (Vec::new(), None);
        let shift = Modifiers::shift();
        let toggle = Modifiers::secondary_key();

        assert_eq!(
            pick(&mut picked, &mut anchor, &order, 2, Modifiers::none()),
            Picked::One
        );
        assert_eq!(
            pick(&mut picked, &mut anchor, &order, 4, shift),
            Picked::Changed
        );
        assert_eq!(picked, [2, 3, 4]);
        // Shift ranges are measured from the anchor, in either direction.
        pick(&mut picked, &mut anchor, &order, 1, shift);
        assert_eq!(picked, [1, 2]);

        pick(&mut picked, &mut anchor, &order, 5, toggle);
        assert_eq!(picked, [1, 2, 5]);
        pick(&mut picked, &mut anchor, &order, 1, toggle);
        assert_eq!(picked, [2, 5]);
        // The toggled row became the anchor.
        pick(&mut picked, &mut anchor, &order, 3, shift);
        assert_eq!(picked, [1, 2, 3]);
    }

    #[test]
    fn rows_outside_the_order_start_over() {
        let (mut picked, mut anchor) = (vec![7], Some(7));
        // The anchor belongs to another section: shift acts like a plain click.
        let result = pick(&mut picked, &mut anchor, &[1, 2, 3], 2, Modifiers::shift());
        assert_eq!(result, Picked::One);
        assert_eq!(picked, [2]);
        // ⌘ drops rows of other sections before adding.
        let (mut picked, mut anchor) = (vec![7], Some(7));
        pick(
            &mut picked,
            &mut anchor,
            &[1, 2, 3],
            3,
            Modifiers::secondary_key(),
        );
        assert_eq!(picked, [3]);
    }
}
