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
use super::state::{Ws, active_index};
use super::workspace::{open_externally, reveal, reveal_label};
use crate::app::{Repo, Selection, Shown};
use crate::git;
use crate::git::status::ChangeKind;

/// One line of the Changes list. `repo` indexes `Ws::repos`; `entry`
/// indexes that repository's status entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangeRow {
    Error {
        repo: usize,
    },
    Section {
        repo: usize,
        staged: bool,
        count: usize,
    },
    File {
        repo: usize,
        entry: usize,
        staged: bool,
    },
}

/// The rows of the Changes list: the `active` repository's files alone
/// (the bar picks the repository).
fn change_rows(repos: &[Repo], active: Option<usize>) -> Vec<ChangeRow> {
    let mut rows = Vec::new();
    let Some((repo_ix, repo)) = active.and_then(|ix| Some((ix, repos.get(ix)?))) else {
        return rows;
    };
    if repo.error.is_some() {
        rows.push(ChangeRow::Error { repo: repo_ix });
        return rows;
    }
    for staged in [true, false] {
        let files: Vec<usize> = repo
            .status
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                if staged {
                    entry.staged.is_some()
                } else {
                    entry.unstaged.is_some()
                }
            })
            .map(|(ix, _)| ix)
            .collect();
        if files.is_empty() {
            continue;
        }
        rows.push(ChangeRow::Section {
            repo: repo_ix,
            staged,
            count: files.len(),
        });
        rows.extend(files.into_iter().map(|entry| ChangeRow::File {
            repo: repo_ix,
            entry,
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
    NoRepos,
    /// The selected repository has no changes; its name in a project of
    /// several.
    Clean(Option<String>),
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
        let several = ws.repos.with(|repos| repos.len() > 1);
        match ws.active() {
            None => Showing::NoRepos,
            Some(repo) if repo.error.is_none() && repo.status.entries.is_empty() => {
                Showing::Clean(several.then_some(repo.name))
            }
            Some(_) => Showing::List,
        }
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(dynamic(move || match showing.get() {
            Showing::NoProject => {
                empty_state(Icon::FolderOpen, "No project open", None).into_element()
            }
            Showing::Loading => {
                empty_state(Icon::LoaderCircle, "Looking for repositories…", None).into_element()
            }
            Showing::NoRepos => empty_state(
                Icon::FolderGit2,
                "No git repositories here",
                Some("Files are still browsable from the Files tab.".into()),
            )
            .into_element(),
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
            Showing::List => list(ws).into_element(),
        }))
        .child(dynamic(move || also_changed(ws)))
        .into_element()
}

/// The other repositories that have changes, under the list: "Also
/// changed: beta 3 · gamma 1", each name selecting its repository.
fn also_changed(ws: Ws) -> Option<View> {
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
    let rows = computed(move || {
        let chosen = ws.active_repo.get();
        ws.repos
            .with(|repos| change_rows(repos, active_index(repos, chosen.as_deref())))
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(dynamic(move || pick_bar(ws)))
        .child(
            virtual_list(
                move || rows.with(Vec::len),
                move |at| {
                    let row = computed(move || rows.with(|rows| rows.get(at.index()).copied()));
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
        ChangeRow::Error { repo } => note(
            Icon::CircleAlert,
            ws.repos
                .with_untracked(|repos| repos.get(repo)?.error.clone())?,
            "danger",
        ),
        ChangeRow::Section {
            repo,
            staged,
            count,
        } => section_header(ws, repo, staged, count)?,
        ChangeRow::File {
            repo,
            entry,
            staged,
        } => file_row(ws, repo, entry, staged)?,
    })
}

fn section_header(ws: Ws, ix: usize, staged: bool, count: usize) -> Option<AnyElement> {
    let path = ws
        .repos
        .with_untracked(|repos| repos.get(ix).map(|repo| repo.path.clone()))?;
    let (title, button) = if staged {
        (
            "Staged",
            btn(
                Tone::Ghost,
                Size::Tiny,
                Some(Icon::Minus),
                Some("Unstage All".into()),
                move || {
                    let repo = path.clone();
                    ws.picked.set(Vec::new());
                    ws.run_git(move || git::commit::unstage_all(&repo));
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
                    let repo = path.clone();
                    ws.picked.set(Vec::new());
                    ws.run_git(move || git::commit::stage_all(&repo));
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

fn file_row(ws: Ws, repo_ix: usize, entry_ix: usize, staged: bool) -> Option<AnyElement> {
    let (repo_path, entry) = ws.repos.with_untracked(|repos| {
        let repo = repos.get(repo_ix)?;
        Some((
            repo.path.clone(),
            repo.status.entries.get(entry_ix)?.clone(),
        ))
    })?;
    let selection = Selection {
        repo: repo_path,
        path: entry.path.clone(),
        staged,
    };
    let open_selection = selection.clone();
    let open = computed(move || match ws.shown.get() {
        Some(Shown::Change(shown)) => shown == open_selection,
        // The file open in the editor stays marked among its changes.
        Some(Shown::File(path)) => {
            !open_selection.staged && open_selection.repo.join(&open_selection.path) == path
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
        _ if entry.conflicted => ("!", "danger"),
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
    let actions = if staged {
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
            if staged { "s" } else { "u" },
            entry.path
        ))
        .label(entry.path.clone())
        .on_click(move |press: &PressEvent| ws.click_change(clicked.clone(), press.modifiers))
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
            change_menu(ws, menu_selection.clone(), untracked_file)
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
    let file = selection.repo.join(&selection.path);
    entries.extend(file_menu_items(ws, file, Some(selection.path.clone())));
    entries
}

/// The menu items every file offers: open it, find it, copy where it is.
/// `relative` is the path shown to the user, when there is one.
pub fn file_menu_items(ws: Ws, file: PathBuf, relative: Option<String>) -> Vec<Entry> {
    let mut entries = Vec::new();
    if file.is_file() {
        let edited = file.clone();
        entries.push(
            item("Open in Editor", move || {
                ws.open(Shown::File(edited.clone()))
            })
            .icon(Icon::Pencil),
        );
        let opened = file.clone();
        entries.push(
            item("Open with Default App", move || open_externally(&opened))
                .icon(Icon::ExternalLink),
        );
    }
    if file.exists() {
        let revealed = file.clone();
        entries.push(item(reveal_label(), move || reveal(&revealed)).icon(Icon::FolderOpen));
    }
    // A committed file of a repository: every commit that changed it.
    if let Some((repo, rel)) = ws.repo_of(&file)
        && !file.is_dir()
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
        item("Copy Path", move || {
            drop(set_clipboard(absolute.clone()));
        })
        .icon(Icon::Copy),
    );
    if let Some(relative) = relative {
        entries.push(item("Copy Relative Path", move || {
            drop(set_clipboard(relative.clone()));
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
        let label = move || -> SharedString {
            match (ws.commit_tag_on.get(), ws.amend.get(), staged) {
                (true, true, _) => "Amend and Tag".into(),
                (true, false, _) => "Commit and Tag".into(),
                (false, true, _) => "Amend Commit".into(),
                (false, false, 0) => "Commit".into(),
                (false, false, 1) => "Commit 1 File".into(),
                (false, false, n) => format!("Commit {n} Files").into(),
            }
        };
        let can_commit = move || staged > 0 || ws.amend.get();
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
                        .child(tip(
                            view().child(checkbox_row(
                                "Amend",
                                move || ws.amend.get(),
                                || false,
                                move |_| ws.toggle_amend(),
                            )),
                            "Replace the last commit instead of adding one",
                        ))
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
                            if staged > 0 {
                                "Commit (⌘↵)"
                            } else {
                                "Stage changes to commit them"
                            },
                        )),
                ),
        )
    })
}
