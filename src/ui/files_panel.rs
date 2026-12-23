//! The Files tab: a lazily expanded tree of the project folder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use nsh_core::prelude::*;

use super::changes_panel::file_menu_items;
use super::icons::Icon;
use super::kit::{
    Clickable as _, Entry, ROW, Size, Tone, btn, c, empty_state, icon_button, item, line, list_row,
    row_icon, tok, with_menu,
};
use super::state::Ws;
use crate::app::{Repo, Shown};
use crate::git::status::ChangeKind;
use crate::tree::TreeRow;

pub fn panel(ws: Ws) -> AnyElement {
    let rows = computed(move || {
        let root = ws.tree_root();
        ws.tree.with(|tree| {
            root.as_deref()
                .map(|root| tree.rows(root))
                .unwrap_or_default()
        })
    });
    // What changed under each folder, and how: kept up to date as the
    // repositories' status changes, whether a folder is open or not.
    let marks = computed(move || {
        let root = ws.tree_root();
        let machine = ws.active_machine_info();
        if machine.is_some() {
            let repo = ws.active();
            let list: Vec<Repo> = repo.into_iter().collect();
            root.as_deref()
                .map(|root| change_marks(root, &list, machine.as_ref()))
                .unwrap_or_default()
        } else {
            ws.repos.with(|repos| {
                root.as_deref()
                    .map(|root| change_marks(root, repos, None))
                    .unwrap_or_default()
            })
        }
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
        if ws.is_remote() && ws.active().is_none() {
            let name = ws
                .active_machine_info()
                .map(|m| m.name)
                .unwrap_or_else(|| "remote machine".into());
            if ws.remote_loading.get() {
                return empty_state(Icon::LoaderCircle, format!("Connecting to {name}…"), None)
                    .into_element();
            }
            return empty_state(
                Icon::Folder,
                if ws.home().is_some() {
                    format!("Can't show {name}'s files")
                } else {
                    format!("No copy on {name}")
                },
                Some(if ws.home().is_some() {
                    "Try again from the banner above, or choose another machine from the top bar."
                        .into()
                } else {
                    "Switch back to This Machine or choose another machine from the top bar.".into()
                }),
            )
            .into_element();
        }
        if rows.with(Vec::is_empty) {
            let loading_root = ws
                .tree_root()
                .is_some_and(|root| ws.tree.with(|tree| tree.is_loading(&root)));
            if loading_root {
                return empty_state(Icon::LoaderCircle, "Loading files…", None).into_element();
            }
            return empty_state(Icon::Folder, "This folder is empty", None).into_element();
        }
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(dynamic(move || pick_bar(ws)))
            .child(
                list(
                    move || rows.with(Vec::len),
                    move |at| {
                        let row = computed(move || rows.with(|rows| rows.get(at.index()).cloned()));
                        dynamic(move || row.get().map(|row| tree_row(ws, row, marks)))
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
                Some(
                    if ws.is_remote() {
                        "Delete"
                    } else {
                        "Move to Trash"
                    }
                    .into(),
                ),
                move || ws.move_to_trash(paths.clone()),
            ))
            .child(icon_button(Icon::X, "Clear Selection (Esc)", move || {
                ws.clear_extra_picks()
            })),
    )
}

fn tree_row(ws: Ws, row: TreeRow, marks: Memo<HashMap<PathBuf, u8>>) -> AnyElement {
    let open_path = row.path.clone();
    let open =
        computed(move || matches!(ws.shown.get(), Some(Shown::File(path)) if path == open_path));
    let open = move || open.get();
    let picked_path = row.path.clone();
    let selected =
        computed(move || open() || ws.tree_picked.with(|picked| picked.contains(&picked_path)));
    let selected = move || selected.get();
    let rel = untracked(|| {
        ws.tree_root()
            .and_then(|root| ws.relative_in(&root, &row.path))
    })
    .unwrap_or_default();
    // A changed file takes its change's color, as in the Changes tab; a
    // folder keeps its own and shows a dot for each kind of change below it.
    let mark_path = row.path.clone();
    let mark = computed(move || marks.with(|marks| marks.get(&mark_path).copied().unwrap_or(0)));
    let file_color = move || {
        if row.is_dir {
            None
        } else {
            MARK_COLORS
                .iter()
                .find(|(bit, _)| mark.get() & bit != 0)
                .map(|(_, color)| *color)
        }
    };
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
                if row.loading {
                    Icon::LoaderCircle
                } else if row.expanded {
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
                .text_color(move || file_color().map(tok).unwrap_or_else(|| tok("foreground"))),
        )
        .child(dynamic(move || change_dots(mark.get())))
        .child(
            view()
                .flex_none()
                .opacity(move || if selected() { 1.0_f32 } else { 0.0 })
                .group_hover(|s| s.opacity(1.0))
                .child(icon_button(
                    Icon::Trash,
                    if ws.is_remote_untracked() {
                        "Delete"
                    } else {
                        "Move to Trash"
                    },
                    move || ws.move_to_trash(vec![trash_path.clone()]),
                )),
        );
    let menu_path = row.path.clone();
    with_menu(view_row, move || {
        tree_menu(ws, menu_path.clone(), rel.clone())
    })
    .into_element()
}

/// A change's kind, as a bit of a tree row's mark.
const ADDED: u8 = 1;
const MODIFIED: u8 = 2;
const DELETED: u8 = 4;

/// Each kind's color, in the order its dots show.
const MARK_COLORS: [(u8, &str); 3] = [(ADDED, "green"), (MODIFIED, "yellow"), (DELETED, "red")];

/// The dots at a row's end: one per kind of change it has, or has below it.
fn change_dots(mark: u8) -> Option<View> {
    (mark != 0).then(|| {
        view()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(3.0))
            .test_id("change-dots")
            .children(
                MARK_COLORS
                    .iter()
                    .filter(|(bit, _)| mark & bit != 0)
                    .map(|(_, color)| {
                        view()
                            .flex_none()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(c(color))
                            .test_id(&format!("change-dot-{color}"))
                    }),
            )
    })
}

/// Each changed file's kind of change, and for each folder between it and
/// `project` the kinds changed below it. Conflicted files are left to the
/// Changes tab, as the tree's colors have always done.
fn change_marks(
    project: &Path,
    repos: &[Repo],
    machine: Option<&crate::machine::Machine>,
) -> HashMap<PathBuf, u8> {
    let mut marks: HashMap<PathBuf, u8> = HashMap::new();
    let project_s = project.to_string_lossy();
    let project_trimmed = project_s.trim_end_matches(['/', '\\']);
    for repo in repos {
        for entry in repo
            .status
            .entries
            .iter()
            .filter(|entry| !entry.conflicted())
        {
            let Some(kind) = entry.unstaged.or(entry.staged) else {
                continue;
            };
            let bit = match kind {
                ChangeKind::Added | ChangeKind::Untracked => ADDED,
                ChangeKind::Deleted => DELETED,
                _ => MODIFIED,
            };
            if let Some(machine) = machine {
                let mut cur = machine.join_path(&repo.path.to_string_lossy(), &entry.path);
                while cur.len() > project_trimmed.len() && cur.starts_with(project_trimmed) {
                    let key = PathBuf::from(&cur);
                    let mark = marks.entry(key).or_default();
                    if *mark & bit != 0 {
                        break;
                    }
                    *mark |= bit;
                    let Some(sep) = cur.rfind(['/', '\\']) else {
                        break;
                    };
                    cur.truncate(sep);
                }
            } else {
                let file = repo.path.join(&entry.path);
                let mut at = Some(file.as_path());
                while let Some(path) =
                    at.filter(|path| *path != project && path.starts_with(project))
                {
                    let mark = marks.entry(path.to_path_buf()).or_default();
                    if *mark & bit != 0 {
                        // Its folders above have it already.
                        break;
                    }
                    *mark |= bit;
                    at = path.parent();
                }
            }
        }
    }
    marks
}

/// The right-click menu of a file or folder in the tree.
fn tree_menu(ws: Ws, path: std::path::PathBuf, rel: String) -> Vec<Entry> {
    let paths = ws.tree_acted_on(&path);
    let label = if ws.is_remote_untracked() {
        match paths.len() {
            1 => "Delete…".to_string(),
            n => format!("Delete {n} Items…"),
        }
    } else {
        match paths.len() {
            1 => "Move to Trash…".to_string(),
            n => format!("Move {n} Items to Trash…"),
        }
    };
    let mut entries = file_menu_items(ws, path, Some(rel));
    entries.push(Entry::Separator);
    entries.push(item(label, move || ws.move_to_trash(paths.clone())).icon(Icon::Trash));
    entries
}
