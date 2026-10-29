//! The Files tab: a lazily expanded tree of the project folder.

use nsh_core::prelude::*;

use super::changes_panel::file_menu_items;
use super::icons::Icon;
use super::kit::{
    Clickable as _, Entry, ROW, Size, Tone, btn, c, empty_state, icon_button, item, line, list_row,
    row_icon, tok, with_menu,
};
use super::state::Ws;
use crate::app::Shown;
use crate::git::status::ChangeKind;
use crate::tree::TreeRow;

pub fn panel(ws: Ws) -> AnyElement {
    let rows = computed(move || {
        let project = ws.project.get();
        ws.tree.with(|tree| {
            project
                .as_deref()
                .map(|project| tree.rows(project))
                .unwrap_or_default()
        })
    });
    dynamic(move || {
        if ws.project.with(Option::is_none) {
            return empty_state(
                Icon::FolderOpen,
                "No project open",
                Some("Add a folder to browse and edit its files.".into()),
            )
            .into_element();
        }
        if rows.with(Vec::is_empty) {
            return empty_state(Icon::Folder, "This folder is empty", None).into_element();
        }
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(dynamic(move || pick_bar(ws)))
            .child(
                virtual_list(
                    move || rows.with(Vec::len),
                    move |at| {
                        let row = computed(move || rows.with(|rows| rows.get(at.index()).cloned()));
                        dynamic(move || row.get().map(|row| tree_row(ws, row)))
                    },
                )
                .estimated_item_size(px(ROW))
                .content_padding(px(2.0))
                .flex_1()
                .test_id("file-tree"),
            )
            .into_element()
    })
}

/// The actions for several picked tree rows, above the tree.
fn pick_bar(ws: Ws) -> Option<View> {
    let paths = ws.tree_picked.get();
    if paths.len() < 2 {
        return None;
    }
    let count = paths.len();
    Some(
        view()
            .flex_row()
            .flex_none()
            .items_center()
            .mx_2()
            .mt_1()
            .mb_1()
            .h(px(36.0))
            .pl_3()
            .pr_1()
            .gap_1()
            .rounded(px(7.0))
            .bg(c("row-active"))
            .border_1()
            .border_color(move || tok("row-active-border").opacity(0.45))
            .child(
                text(format!("{count} selected"))
                    .flex_1()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(btn(
                Tone::Danger,
                Size::Small,
                Some(Icon::Trash),
                Some("Move to Trash".into()),
                move || ws.move_to_trash(paths.clone()),
            ))
            .child(icon_button(Icon::X, "Clear Selection (Esc)", move || {
                ws.clear_extra_picks()
            })),
    )
}

fn tree_row(ws: Ws, row: TreeRow) -> AnyElement {
    let open_path = row.path.clone();
    let open =
        computed(move || matches!(ws.shown.get(), Some(Shown::File(path)) if path == open_path));
    let open = move || open.get();
    let picked_path = row.path.clone();
    let selected =
        computed(move || open() || ws.tree_picked.with(|picked| picked.contains(&picked_path)));
    let selected = move || selected.get();
    let rel = ws
        .project
        .with_untracked(|project| {
            project
                .as_deref()
                .and_then(|project| row.path.strip_prefix(project).ok())
                .map(|rel| rel.display().to_string())
        })
        .unwrap_or_default();
    // Changed files take their change's color, as in the Changes tab.
    let changed: Option<&'static str> = (!row.is_dir)
        .then(|| untracked(|| ws.change_for(&row.path)))
        .flatten()
        .and_then(|selection| {
            ws.repos.with_untracked(|repos| {
                repos
                    .iter()
                    .find(|repo| repo.path == selection.repo)?
                    .status
                    .entries
                    .iter()
                    .find(|entry| entry.path == selection.path)
                    .map(|entry| match entry.unstaged.or(entry.staged) {
                        Some(ChangeKind::Added | ChangeKind::Untracked) => "green",
                        Some(ChangeKind::Deleted) => "red",
                        _ => "yellow",
                    })
            })
        });
    let (path, trash_path, is_dir) = (row.path.clone(), row.path.clone(), row.is_dir);
    let which = super::file_icon(&row.path, row.is_dir, row.expanded);
    let view_row = list_row(selected)
        .group()
        .pl(px(6.0 + 14.0 * row.depth as f32))
        .pr_1p5()
        .gap_1()
        .test_id(&format!("tree-{rel}"))
        .label(rel.clone())
        .on_click(move |press: &PressEvent| ws.click_tree(path.clone(), is_dir, press.modifiers))
        .child(view().w(px(16.0)).flex_none().child(row.is_dir.then(|| {
            row_icon(
                if row.expanded {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                c("muted-foreground"),
            )
        })))
        .child(row_icon(which, move || {
            if is_dir {
                tok("row-active-border").opacity(0.85)
            } else {
                tok("muted-foreground")
            }
        }))
        .child(
            line(row.name.clone())
                .flex_1()
                .ml_0p5()
                .text_sm()
                .font_weight(FontWeight::NORMAL)
                .style_when(open, |s| s.font_weight(FontWeight::MEDIUM))
                .text_color(move || changed.map(tok).unwrap_or_else(|| tok("foreground"))),
        )
        .child(changed.map(|color| view().flex_none().size(px(6.0)).rounded_full().bg(c(color))))
        .child(
            view()
                .flex_none()
                .opacity(move || if selected() { 1.0_f32 } else { 0.0 })
                .group_hover(|s| s.opacity(1.0))
                .child(icon_button(Icon::Trash, "Move to Trash", move || {
                    ws.move_to_trash(vec![trash_path.clone()])
                })),
        );
    let menu_path = row.path.clone();
    with_menu(view_row, move || {
        tree_menu(ws, menu_path.clone(), rel.clone())
    })
    .into_element()
}

/// The right-click menu of a file or folder in the tree.
fn tree_menu(ws: Ws, path: std::path::PathBuf, rel: String) -> Vec<Entry> {
    let paths = ws.tree_acted_on(&path);
    let label = match paths.len() {
        1 => "Move to Trash…".to_string(),
        n => format!("Move {n} Items to Trash…"),
    };
    let mut entries = file_menu_items(ws, path, Some(rel));
    entries.push(Entry::Separator);
    entries.push(item(label, move || ws.move_to_trash(paths.clone())).icon(Icon::Trash));
    entries
}
