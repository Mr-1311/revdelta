//! The Changes tab: the project's repositories, the active one's staged and
//! unstaged files, and the commit box.

use std::path::PathBuf;

use nsh_base::input;
use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{
    Clickable as _, Clip, Entry, ROW, Size, Tone, btn, c, checkbox_row, count_pill, empty_state,
    field, icon, icon_button, item, line, list_row, row_icon, status_badge, tip, tok, with_menu,
};
use super::state::Ws;
use super::workspace::{open_externally, reveal, reveal_label};
use crate::app::{Repo, Selection, Shown};
use crate::git;
use crate::git::status::{ChangeKind, FileEntry};

/// One line of the Changes list. `repo` is the repository's path.
///
/// A row carries what it shows, not where to find it: the list redraws a
/// row only when its value changes, so a row that named its file by index
/// would go on showing the file that was there before the status changed
/// (one file twice, another missing).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChangeRow {
    Error {
        message: String,
    },
    Section {
        repo: PathBuf,
        staged: bool,
        count: usize,
    },
    /// The files a merge left conflicted, above the staged ones.
    Conflicts {
        count: usize,
    },
    File {
        repo: PathBuf,
        entry: FileEntry,
        staged: bool,
    },
}

/// The rows of the Changes list: the `active` repository's files alone
/// (the bar picks the repository).
fn change_rows(repo: Option<&Repo>) -> Vec<ChangeRow> {
    let mut rows = Vec::new();
    let Some(repo) = repo else {
        return rows;
    };
    if let Some(message) = &repo.error {
        rows.push(ChangeRow::Error {
            message: message.clone(),
        });
        return rows;
    }
    let conflicts: Vec<&FileEntry> = repo
        .status
        .entries
        .iter()
        .filter(|entry| entry.conflicted())
        .collect();
    if !conflicts.is_empty() {
        rows.push(ChangeRow::Conflicts {
            count: conflicts.len(),
        });
        rows.extend(conflicts.into_iter().map(|entry| ChangeRow::File {
            repo: repo.path.clone(),
            entry: entry.clone(),
            staged: false,
        }));
    }
    for staged in [true, false] {
        let files: Vec<&FileEntry> = repo
            .status
            .entries
            .iter()
            .filter(|entry| {
                if entry.conflicted() {
                    false
                } else if staged {
                    entry.staged.is_some()
                } else {
                    entry.unstaged.is_some()
                }
            })
            .collect();
        if files.is_empty() {
            continue;
        }
        rows.push(ChangeRow::Section {
            repo: repo.path.clone(),
            staged,
            count: files.len(),
        });
        rows.extend(files.into_iter().map(|entry| ChangeRow::File {
            repo: repo.path.clone(),
            entry: entry.clone(),
            staged,
        }));
    }
    rows
}

/// What the Changes tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Showing {
    NoProject,
    Loading,
    RemoteLoading(String),
    NoRepos,
    /// The selected repository has no changes; its name in a project of
    /// several.
    Clean(Option<String>),
    /// No changes left, with a merge (or the like) waiting to be committed.
    Resolved(git::merge::Operation),
    List,
}

pub fn panel(ws: Ws) -> AnyElement {
    let showing = computed(move || {
        if ws.project.with(Option::is_none) {
            return Showing::NoProject;
        }
        if ws.loading.get() {
            return Showing::Loading;
        }
        if ws.is_remote() && ws.remote_loading.get() && ws.active().is_none() {
            let name = ws
                .active_machine_info()
                .map(|m| m.name)
                .unwrap_or_else(|| "machine".into());
            return Showing::RemoteLoading(name);
        }
        let several = !ws.is_remote() && ws.repos.with(|repos| repos.len() > 1);
        match ws.active() {
            None => Showing::NoRepos,
            Some(repo) if repo.error.is_none() && repo.status.entries.is_empty() => {
                match repo.operation {
                    Some(operation) => Showing::Resolved(operation),
                    None => Showing::Clean(several.then_some(repo.name)),
                }
            }
            Some(_) => Showing::List,
        }
    });
    // A merge stopped on conflicts brings the message git prepared into an
    // empty box, and turns amend off: the commit that ends it cannot amend.
    let pending = computed(move || {
        ws.active()
            .and_then(|repo| Some((repo.path, repo.operation?, repo.prepared_message)))
    });
    effect(move || {
        let Some((_, _, message)) = pending.get() else {
            return;
        };
        ws.amend.set(false);
        if let Some(message) = message
            && ws.commit_message.get_untracked().trim().is_empty()
        {
            ws.commit_message.set(message);
        }
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(dynamic(move || operation_card(ws)))
        .child(dynamic(move || match showing.get() {
            Showing::NoProject => {
                empty_state(Icon::FolderOpen, "No project open", None).into_element()
            }
            Showing::Loading => {
                empty_state(Icon::LoaderCircle, "Looking for repositories…", None).into_element()
            }
            Showing::RemoteLoading(name) => {
                empty_state(Icon::LoaderCircle, format!("Connecting to {name}…"), None)
                    .into_element()
            }
            Showing::NoRepos => {
                if ws.is_remote() {
                    empty_state(
                        Icon::Laptop,
                        "Not available on this machine",
                        Some(if ws.home().is_some() {
                            "Use the banner above to try again.".into()
                        } else {
                            "Use the banner above to retry or return to This Machine.".into()
                        }),
                    )
                    .into_element()
                } else {
                    empty_state(
                        Icon::FolderGit2,
                        "No git repositories here",
                        Some("Files are still browsable from the Files tab.".into()),
                    )
                    .into_element()
                }
            }
            Showing::Clean(None) => empty_state(
                Icon::CircleCheck,
                "Working tree clean",
                Some("Nothing to commit. Changes show up here as you make them.".into()),
            )
            .into_element(),
            Showing::Clean(Some(name)) => empty_state(
                Icon::CircleCheck,
                format!("No changes in {name}"),
                Some("Nothing to commit here. Changes show up as you make them.".into()),
            )
            .into_element(),
            Showing::Resolved(operation) => empty_state(
                Icon::CircleCheck,
                "All conflicts resolved",
                Some(match operation {
                    git::merge::Operation::Rebase => {
                        "Continue the rebase in the terminal.".to_string()
                    }
                    operation => {
                        format!("Ready to commit the {}.", operation.noun().to_lowercase())
                    }
                }),
            )
            .into_element(),
            Showing::List => list(ws).into_element(),
        }))
        .child(dynamic(move || also_changed(ws)))
        .into_element()
}

/// Over the list while the active repository is in the middle of a merge
/// (or a cherry-pick, revert or rebase begun elsewhere): what is being
/// merged, the conflicts left, and Abort.
fn operation_card(ws: Ws) -> Option<View> {
    use git::merge::Operation;
    let repo = ws.active()?;
    let operation = repo.operation?;
    let conflicts = repo.conflicts();
    let branch = repo.status.branch.clone().unwrap_or_else(|| "HEAD".into());
    let (title, hint) = match (operation, repo.merge_source()) {
        (Operation::Merge, Some(source)) => (
            format!("Merging {source}"),
            format!("Merging {source} into {branch}"),
        ),
        (operation, _) => {
            let title = format!("{} in progress", operation.noun());
            (title.clone(), title)
        }
    };
    let (status, color) = match (conflicts, operation) {
        (0, Operation::Rebase) => (
            "Continue it in the terminal".to_string(),
            "muted-foreground",
        ),
        (0, _) => ("Ready to commit".to_string(), "green"),
        (1, _) => ("1 conflict".to_string(), "danger"),
        (n, _) => (format!("{n} conflicts"), "danger"),
    };
    let tint = if conflicts > 0 { "danger" } else { "primary" };
    let path = repo.path.clone();
    let clip = Clip::new();
    Some(
        view()
            .flex_none()
            .mx_2()
            .mt_2()
            .mb_1()
            .px_2p5()
            .py_2()
            .gap_1()
            .rounded(px(7.0))
            .bg(move || tok(tint).opacity(0.08))
            .border_1()
            .border_color(move || tok(tint).opacity(0.3))
            .test_id("operation-card")
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .min_w(px(0.0))
                    .gap_1p5()
                    .child(row_icon(Icon::GitMerge, c(tint)))
                    .child(
                        clip.tip(
                            view().flex_1().min_w(px(0.0)).child(
                                clip.line(title)
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c("foreground")),
                            ),
                            hint,
                            None,
                        ),
                    ),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        line(status)
                            .flex_1()
                            .text_xs()
                            .text_color(c(color))
                            .test_id("operation-status"),
                    )
                    .child(tip(
                        btn(
                            Tone::DangerOutline,
                            Size::Tiny,
                            None,
                            Some("Abort".into()),
                            move || ws.abort_operation(path.clone()),
                        )
                        .test_id("abort-operation"),
                        format!("Abort {}", operation.noun()),
                    )),
            ),
    )
}

/// The other repositories that have changes, under the list: "Also
/// changed: beta 3 · gamma 1", each name selecting its repository.
fn also_changed(ws: Ws) -> Option<View> {
    if ws.is_remote() {
        return None;
    }
    let others: Vec<(String, PathBuf, usize)> = {
        let chosen = ws.active().map(|repo| repo.path);
        ws.repos.with(|repos| {
            repos
                .iter()
                .filter(|repo| Some(&repo.path) != chosen.as_ref())
                .filter(|repo| !repo.status.entries.is_empty())
                .map(|repo| {
                    (
                        repo.name.clone(),
                        repo.path.clone(),
                        repo.status.entries.len(),
                    )
                })
                .collect()
        })
    };
    if others.is_empty() {
        return None;
    }
    let quiet = |label: &'static str| {
        text(label)
            .flex_none()
            .text_xs()
            .text_color(c("muted-foreground"))
    };
    let mut strip = view()
        .flex_row()
        .flex_wrap()
        .flex_none()
        .items_center()
        .gap_0p5()
        .px_2()
        .py_1p5()
        .border_t_1()
        .border_color(c("sidebar-border"))
        .test_id("also-changed")
        .child(quiet("Also changed:").pl_1().pr_0p5());
    let last = others.len() - 1;
    for (ix, (name, path, count)) in others.into_iter().enumerate() {
        strip = strip
            .child(tip(
                view()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(c("hover")))
                    .cursor(Cursor::Pointer)
                    .role(AccessibilityRole::Button)
                    .label(name.clone())
                    .test_id(&format!("also-{name}"))
                    .on_press(move || ws.set_active_repo(path.clone()))
                    .child(
                        text(name.clone())
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c("foreground")),
                    )
                    .child(
                        text(count.to_string())
                            .text_xs()
                            .text_color(c("muted-foreground")),
                    ),
                format!("Show {name}'s changes"),
            ))
            .child((ix < last).then(|| quiet("·")));
    }
    Some(strip)
}

fn list(ws: Ws) -> View {
    let rows = computed(move || change_rows(ws.active().as_ref()));
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(dynamic(move || pick_bar(ws)))
        .child(
            nsh_core::element::list(
                move || rows.with(Vec::len),
                move |at| {
                    let row = computed(move || rows.with(|rows| rows.get(at.index()).cloned()));
                    dynamic(move || row.get().and_then(|row| render_row(ws, row)))
                },
            )
            .estimated_item_size(px(ROW))
            .content_padding(px(4.0))
            .flex_1()
            .test_id("changes-list"),
        )
}

/// The actions for several picked changes, above the list.
fn pick_bar(ws: Ws) -> Option<View> {
    let rows = ws.picked.get();
    if rows.len() < 2 {
        return None;
    }
    let staged = rows[0].staged;
    let count = rows.len();
    let bar = view()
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
        );
    let bar = if staged {
        let unstaged = rows.clone();
        bar.child(btn(
            Tone::Secondary,
            Size::Small,
            Some(Icon::Minus),
            Some("Unstage".into()),
            move || ws.set_staged(unstaged.clone(), false),
        ))
    } else {
        let (discarded, staged_rows) = (rows.clone(), rows.clone());
        bar.child(icon_button(Icon::Undo2, "Discard Changes", move || {
            ws.discard_rows(discarded.clone())
        }))
        .child(btn(
            Tone::Primary,
            Size::Small,
            Some(Icon::Plus),
            Some("Stage".into()),
            move || ws.set_staged(staged_rows.clone(), true),
        ))
    };
    Some(
        bar.child(icon_button(Icon::X, "Clear Selection (Esc)", move || {
            ws.clear_extra_picks()
        })),
    )
}

fn render_row(ws: Ws, row: ChangeRow) -> Option<AnyElement> {
    let note = |which: Icon, message: String, color: &'static str| {
        view()
            .flex_row()
            .items_center()
            .h(px(ROW))
            .w_full()
            .px_3()
            .gap_2()
            .child(row_icon(which, c(color)))
            .child(line(message).text_xs().text_color(c(color)))
            .into_element()
    };
    Some(match row {
        ChangeRow::Error { message } => note(Icon::CircleAlert, message, "danger"),
        ChangeRow::Section {
            repo,
            staged,
            count,
        } => section_header(ws, repo, staged, count)?,
        ChangeRow::Conflicts { count } => view()
            .flex_row()
            .items_center()
            .h(px(ROW))
            .w_full()
            .pl_3()
            .pr_1p5()
            .gap_1p5()
            .test_id("conflicts-section")
            .child(
                text("Conflicts")
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c("danger")),
            )
            .child(count_pill(count.to_string()))
            .into_element(),
        ChangeRow::File {
            repo,
            entry,
            staged,
        } => file_row(ws, repo, entry, staged)?,
    })
}

fn section_header(ws: Ws, path: PathBuf, staged: bool, count: usize) -> Option<AnyElement> {
    let (title, button) = if staged {
        (
            "Staged",
            btn(
                Tone::Ghost,
                Size::Tiny,
                Some(Icon::Minus),
                Some("Unstage All".into()),
                move || {
                    let target = ws.target_for(&path);
                    ws.picked.set(Vec::new());
                    ws.run_git(move || git::commit::unstage_all(&target));
                },
            ),
        )
    } else {
        (
            "Changes",
            btn(
                Tone::Ghost,
                Size::Tiny,
                Some(Icon::Plus),
                Some("Stage All".into()),
                move || {
                    let target = ws.target_for(&path);
                    ws.picked.set(Vec::new());
                    // Staging a conflicted file would mark it resolved,
                    // markers and all: those wait for their own rows.
                    let unresolved = ws.find_repo(&path).and_then(|repo| {
                        let entries = &repo.status.entries;
                        entries.iter().any(|e| e.conflicted()).then(|| {
                            entries
                                .iter()
                                .filter(|e| !e.conflicted() && e.unstaged.is_some())
                                .map(|e| e.path.clone())
                                .collect::<Vec<_>>()
                        })
                    });
                    match unresolved {
                        Some(paths) => ws.run_git(move || git::commit::stage(&target, &paths)),
                        None => ws.run_git(move || git::commit::stage_all(&target)),
                    }
                },
            ),
        )
    };
    Some(
        view()
            .flex_row()
            .items_center()
            .h(px(ROW))
            .w_full()
            .pl_3()
            .pr_1p5()
            .gap_1p5()
            .child(
                text(title)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c("muted-foreground")),
            )
            .child(count_pill(count.to_string()))
            .child(view().flex_1())
            .child(button)
            .into_element(),
    )
}

fn file_row(ws: Ws, repo: PathBuf, entry: FileEntry, staged: bool) -> Option<AnyElement> {
    let selection = Selection {
        repo,
        path: entry.path.clone(),
        staged,
    };
    let open_selection = selection.clone();
    let open = computed(move || match ws.shown.get() {
        Some(Shown::Change(shown)) => shown == open_selection,
        // The file open in the editor stays marked among its changes.
        Some(Shown::File(path)) => {
            !open_selection.staged
                && ws.join_repo_file(&open_selection.repo, &open_selection.path) == path
        }
        _ => false,
    });
    let open = move || open.get();
    let picked_selection = selection.clone();
    let selected =
        computed(move || open() || ws.picked.with(|picked| picked.contains(&picked_selection)));
    let selected = move || selected.get();
    let kind = if staged { entry.staged } else { entry.unstaged };
    let (letter, color) = match kind {
        _ if entry.conflicted() => ("!", "danger"),
        Some(kind @ (ChangeKind::Added | ChangeKind::Untracked)) => (kind.letter(), "green"),
        Some(kind @ ChangeKind::Deleted) => (kind.letter(), "red"),
        Some(kind) => (kind.letter(), "yellow"),
        None => ("", "muted-foreground"),
    };
    let (dir, name) = match entry.path.rsplit_once('/') {
        Some((dir, name)) => (Some(dir.to_string()), name.to_string()),
        None => (None, entry.path.clone()),
    };
    let untracked_file = kind == Some(ChangeKind::Untracked);
    let deleted = kind == Some(ChangeKind::Deleted);
    let conflicted = entry.conflicted();
    let actions = if conflicted {
        let (repo, path) = (selection.repo.clone(), selection.path.clone());
        view()
            .flex_row()
            .child(icon_button(Icon::Check, "Mark Resolved", move || {
                ws.mark_resolved(repo.clone(), path.clone())
            }))
    } else if staged {
        let unstaged = selection.clone();
        view()
            .flex_row()
            .child(icon_button(Icon::Minus, "Unstage", move || {
                ws.set_staged(vec![unstaged.clone()], false)
            }))
    } else {
        let (discarded, stagee) = (selection.clone(), selection.clone());
        view()
            .flex_row()
            .child(icon_button(
                if untracked_file {
                    Icon::Trash
                } else {
                    Icon::Undo2
                },
                if untracked_file {
                    "Delete File"
                } else {
                    "Discard Changes"
                },
                move || ws.discard_rows(vec![discarded.clone()]),
            ))
            .child(icon_button(Icon::Plus, "Stage", move || {
                ws.set_staged(vec![stagee.clone()], true)
            }))
    };
    let clicked = selection.clone();
    // The name or its folder cut short: the hint shows the whole path.
    let (clip, full_path) = (Clip::new(), entry.path.clone());
    let row = list_row(selected)
        .group()
        .pl(px(10.0))
        .pr_1p5()
        .gap_2()
        .test_id(&format!(
            "change-{}-{}",
            match (conflicted, staged) {
                (true, _) => "c",
                (false, true) => "s",
                (false, false) => "u",
            },
            entry.path
        ))
        .label(entry.path.clone())
        .on_click(move |press: &PressEvent| {
            // A conflicted file opens as itself, to be resolved there.
            if conflicted {
                let file = ws.join_repo_file(&clicked.repo, &clicked.path);
                if ws.is_remote_untracked() || file.is_file() {
                    ws.open(Shown::File(file));
                }
            } else {
                ws.click_change(clicked.clone(), press.modifiers)
            }
        })
        .child(status_badge(letter, color))
        .child(
            clip.tip(
                view()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap_1p5()
                    .overflow_hidden()
                    .child(
                        clip.line(name)
                            .text_sm()
                            .font_weight(FontWeight::NORMAL)
                            .style_when(open, |s| s.font_weight(FontWeight::MEDIUM))
                            .text_color(if deleted {
                                c("muted-foreground")
                            } else {
                                c("foreground")
                            })
                            .style_when(move || deleted, |s| s.line_through()),
                    )
                    .child(
                        dir.map(|dir| clip.line(dir).text_xs().text_color(c("muted-foreground"))),
                    ),
                full_path,
                None,
            ),
        )
        // Row buttons show on hover and on picked rows, leaving the rest
        // of the width to long names.
        .child(
            actions
                .flex_none()
                .gap_0p5()
                .opacity(move || if selected() { 1.0_f32 } else { 0.0 })
                .group_hover(|s| s.opacity(1.0)),
        );
    let menu_selection = selection.clone();
    Some(
        with_menu(row, move || {
            if conflicted {
                conflict_menu(ws, &menu_selection)
            } else {
                change_menu(ws, menu_selection.clone(), untracked_file)
            }
        })
        .into_element(),
    )
}

/// The right-click menu of a change row. It acts on every picked row when the
/// clicked one is among them.
fn change_menu(ws: Ws, selection: Selection, untracked_file: bool) -> Vec<Entry> {
    let rows = ws.acted_on(&selection);
    let count = rows.len();
    let many = |verb: &str| match count {
        1 => verb.to_string(),
        n => format!("{verb} {n} Files"),
    };
    let mut entries = Vec::new();
    if selection.staged {
        let rows = rows.clone();
        entries.push(
            item(many("Unstage"), move || ws.set_staged(rows.clone(), false)).icon(Icon::Minus),
        );
    } else {
        let discard = if count == 1 && untracked_file {
            "Delete File…".to_string()
        } else {
            many("Discard Changes") + "…"
        };
        let staged_rows = rows.clone();
        entries.push(
            item(many("Stage"), move || {
                ws.set_staged(staged_rows.clone(), true)
            })
            .icon(Icon::Plus),
        );
        let discarded = rows.clone();
        entries.push(
            item(discard, move || ws.discard_rows(discarded.clone())).icon(
                if count == 1 && untracked_file {
                    Icon::Trash
                } else {
                    Icon::Undo2
                },
            ),
        );
    }
    entries.push(Entry::Separator);
    let file = ws.join_repo_file(&selection.repo, &selection.path);
    entries.extend(file_menu_items(ws, file, Some(selection.path.clone())));
    entries
}

/// The right-click menu of a conflicted file: resolve it as it is, or with
/// one side's whole file.
fn conflict_menu(ws: Ws, selection: &Selection) -> Vec<Entry> {
    let (repo, path) = (selection.repo.clone(), selection.path.clone());
    let file = ws.join_repo_file(&repo, &path);
    let mut entries = Vec::new();
    if ws.is_remote_untracked() || file.is_file() {
        let opened = file.clone();
        entries.push(
            item("Open in Editor", move || {
                ws.open(Shown::File(opened.clone()))
            })
            .icon(Icon::Pencil),
        );
    }
    let (r, p) = (repo.clone(), path.clone());
    entries.push(
        item("Mark Resolved", move || {
            ws.mark_resolved(r.clone(), p.clone())
        })
        .icon(Icon::Check),
    );
    entries.push(Entry::Separator);
    entries.extend(resolve_items(ws, repo, path));
    entries.push(Entry::Separator);
    entries.extend(
        file_menu_items(ws, file, Some(selection.path.clone()))
            .into_iter()
            .filter(
                // Opening it is offered above already.
                |entry| !matches!(entry, Entry::Item { label, .. } if label == "Open in Editor"),
            ),
    );
    entries
}

/// "Use Ours (main)" and "Use Theirs (feature)" for conflicted `path`, or
/// "Delete (Ours · main)" for a side that deleted it.
pub fn resolve_items(ws: Ws, repo: PathBuf, path: String) -> Vec<Entry> {
    use git::merge::Side;
    let Some(conflict) = ws.conflict_of(&repo, &path) else {
        return Vec::new();
    };
    let (ours, theirs, rebasing) = ws
        .find_repo(&repo)
        .map(|repo| {
            (
                repo.status.branch.clone(),
                repo.merge_source(),
                repo.operation == Some(git::merge::Operation::Rebase),
            )
        })
        .unwrap_or_default();
    // A rebase turns the sides around: "ours" is the branch it goes onto,
    // "theirs" the commit of the branch being rebased.
    let (ours, theirs) = if rebasing {
        let branch = if ws.is_remote_untracked() {
            None
        } else {
            git::merge::rebase_branch(&repo)
        };
        (
            "the new base".to_string(),
            branch.map_or_else(|| "the commit replayed".into(), |b| format!("{b}'s commit")),
        )
    } else {
        (
            ours.unwrap_or_else(|| "HEAD".into()),
            theirs.unwrap_or_else(|| "incoming".into()),
        )
    };
    [
        (Side::Ours, ours, conflict.ours_deleted, "Ours"),
        (Side::Theirs, theirs, conflict.theirs_deleted, "Theirs"),
    ]
    .into_iter()
    .map(|(side, name, deleted, word)| {
        let label = if deleted {
            format!("Delete ({word} · {name})")
        } else {
            format!("Use {word} ({name})")
        };
        let (repo, path) = (repo.clone(), path.clone());
        item(label, move || {
            ws.take_side(repo.clone(), path.clone(), side)
        })
        .id(format!("use-{}", word.to_lowercase()))
    })
    .collect()
}

/// The menu items every file offers: open it, find it, copy where it is.
/// `relative` is the path shown to the user, when there is one.
pub fn file_menu_items(ws: Ws, file: PathBuf, relative: Option<String>) -> Vec<Entry> {
    let remote = ws.is_remote_untracked();
    let mut entries = Vec::new();
    if remote || file.is_file() {
        let edited = file.clone();
        entries.push(
            item("Open in Editor", move || {
                ws.open(Shown::File(edited.clone()))
            })
            .icon(Icon::Pencil),
        );
        if !remote {
            let opened = file.clone();
            entries.push(
                item("Open with Default App", move || open_externally(&opened))
                    .icon(Icon::ExternalLink),
            );
        }
    }
    if !remote && file.exists() {
        let revealed = file.clone();
        entries.push(item(reveal_label(), move || reveal(&revealed)).icon(Icon::FolderOpen));
    }
    // A committed file of a repository: every commit that changed it.
    if let Some((repo, rel)) = ws.repo_of(&file)
        && (remote || !file.is_dir())
        && !ws.is_untracked(&repo, &rel)
    {
        let shown = file.clone();
        entries.push(
            item("File History", move || ws.show_file_history(shown.clone())).icon(Icon::History),
        );
    }
    entries.push(Entry::Separator);
    let absolute = file.display().to_string();
    entries.push(
        item(
            if remote {
                "Copy Remote Path"
            } else {
                "Copy Path"
            },
            move || {
                drop(set_clipboard_text(absolute.clone()));
            },
        )
        .icon(Icon::Copy),
    );
    if let Some(relative) = relative {
        entries.push(item("Copy Relative Path", move || {
            drop(set_clipboard_text(relative.clone()));
        }));
    }
    entries
}

/// The message box and Commit button under the Changes list.
pub fn commit_box(ws: Ws) -> AnyElement {
    dynamic(move || {
        let repo = ws.active()?;
        let staged = repo
            .status
            .entries
            .iter()
            .filter(|entry| entry.staged.is_some())
            .count();
        let branch = repo
            .status
            .branch
            .clone()
            .unwrap_or_else(|| "detached HEAD".into());
        let several = ws.repos.with(|repos| repos.len() > 1);
        let name = repo.name.clone();
        // Mid-merge the commit finishes it: it can be made once no
        // conflicts are left, staged files or not, and cannot amend.
        let operation = repo.operation;
        let conflicts = repo.conflicts();
        let label = move || -> SharedString {
            if let Some(operation) = operation {
                return format!("Commit {}", operation.noun()).into();
            }
            match (ws.commit_tag_on.get(), ws.amend.get(), staged) {
                (true, true, _) => "Amend and Tag".into(),
                (true, false, _) => "Commit and Tag".into(),
                (false, true, _) => "Amend Commit".into(),
                (false, false, 0) => "Commit".into(),
                (false, false, 1) => "Commit 1 File".into(),
                (false, false, n) => format!("Commit {n} Files").into(),
            }
        };
        let can_commit = move || match operation {
            Some(git::merge::Operation::Rebase) => false,
            Some(_) => conflicts == 0,
            None => staged > 0 || ws.amend.get(),
        };
        let commit_hint = match operation {
            Some(git::merge::Operation::Rebase) => {
                "Finish or abort the rebase in the terminal".to_string()
            }
            Some(_) if conflicts == 1 => "Resolve 1 conflict to commit".to_string(),
            Some(_) if conflicts > 1 => format!("Resolve {conflicts} conflicts to commit"),
            None if staged == 0 => "Stage changes to commit them".to_string(),
            _ => "Commit (⌘↵)".to_string(),
        };
        let remote = repo.push_remote().map(|remote| remote.name.clone());
        let tag_field = element_ref();
        Some(
            view()
                .flex_none()
                .p_2()
                .gap_2()
                .border_t_1()
                .border_color(c("sidebar-border"))
                // With several repositories, say which one is committed to.
                .child(several.then(|| {
                    view()
                        .flex_row()
                        .items_center()
                        .px_1()
                        .gap_1p5()
                        .child(icon(Icon::GitBranch, 12.0, c("muted-foreground")))
                        .child(
                            line(format!("{name} · {branch}"))
                                .text_xs()
                                .text_color(c("muted-foreground")),
                        )
                }))
                .child(
                    input()
                        .multiline(true)
                        .value(move || ws.commit_message.get())
                        .on_change(move |text_: &str| ws.commit_message.set(text_.to_owned()))
                        .placeholder("Commit message")
                        .label("Commit message")
                        .test_id("commit-message")
                        .text_size(px(13.0))
                        .text_color(c("foreground"))
                        .placeholder_color(move || color(tok("muted-foreground")))
                        .h(px(76.0))
                        .px_2p5()
                        .py_2()
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(c("input"))
                        .bg(c("background"))
                        .focus(|s| s.border_color(c("ring"))),
                )
                // The new commit's tag, between the message and its options
                // so that the options stay where they were pressed.
                .child(when(
                    move || ws.commit_tag_on.get(),
                    move || {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                field(ws.commit_tag, "v1.2.3")
                                    .element_ref(&tag_field)
                                    .test_id("commit-tag")
                                    .label("Tag name")
                                    .flex_1()
                                    .h(px(28.0)),
                            )
                            .child(remote.clone().map(|remote| {
                                tip(
                                    view().child(checkbox_row(
                                        "Push",
                                        move || ws.tag_push.get(),
                                        || false,
                                        move |push| ws.tag_push.set(push),
                                    )),
                                    format!("Push the new commit and its tag to {remote}"),
                                )
                            }))
                    },
                ))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .pl_1()
                        .child(operation.is_none().then(|| {
                            tip(
                                view().child(checkbox_row(
                                    "Amend",
                                    move || ws.amend.get(),
                                    || false,
                                    move |_| ws.toggle_amend(),
                                )),
                                "Replace the last commit instead of adding one",
                            )
                        }))
                        .child(checkbox_row(
                            "Tag",
                            move || ws.commit_tag_on.get(),
                            || false,
                            move |on| {
                                ws.commit_tag_on.set(on);
                                if on {
                                    // The field takes the keyboard as it shows.
                                    set_timeout(std::time::Duration::from_millis(50), move || {
                                        tag_field.focus()
                                    });
                                }
                            },
                        ))
                        .child(view().flex_1())
                        .child(tip(
                            btn(
                                Tone::Primary,
                                Size::Small,
                                Some(Icon::Check),
                                None,
                                move || ws.commit(),
                            )
                            .disabled(move || !can_commit())
                            .label(label)
                            .child(
                                text(label)
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c("primary-foreground")),
                            )
                            .px(px(10.0))
                            .w(auto()),
                            commit_hint,
                        )),
                ),
        )
    })
}
