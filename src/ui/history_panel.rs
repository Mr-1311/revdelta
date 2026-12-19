//! The History tab, plus the title-bar and main-pane controls that act on a
//! repository as a whole: branches, going back to a commit, and syncing.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{
    Clip, Entry, ROW, ROW_BAR, Size, Tone, btn, c, checkbox_row, chip, empty_state, field, icon,
    item, line, list_row, mono, shrinking_chip, status_badge, sub, tip, tok, with_menu,
};
use super::short;
use super::shortcuts::Command;
use super::state::{BranchPromptKind, SyncKind, Ws};
use super::workspace::filter_menu_button;
use crate::app::{Shown, full_date, relative_time};
use crate::git;
use crate::git::branch::ResetMode;
use crate::git::log::{Commit, CommitFile};
use crate::git::status::ChangeKind;

/// How a decoration from `git log` reads: its name, and the color that
/// says what it is.
fn ref_style(name: &str) -> (String, &'static str) {
    if let Some(branch) = name.strip_prefix("HEAD -> ") {
        (branch.to_string(), "row-active-border")
    } else if name == "HEAD" {
        ("HEAD".to_string(), "row-active-border")
    } else if let Some(tag) = name.strip_prefix("tag: ") {
        (tag.to_string(), "yellow")
    } else if name.contains('/') {
        (name.to_string(), "muted-foreground")
    } else {
        (name.to_string(), "cyan")
    }
}

/// "6m ago" for `timestamp`, with the full date and time in its hint.
fn age(timestamp: i64, now: i64) -> Text {
    tip(
        text(relative_time(timestamp, now))
            .flex_none()
            .text_xs()
            .text_color(c("muted-foreground")),
        full_date(timestamp),
    )
}

/// A commit's author and how long ago it was made, on one line: the name
/// gives way first.
fn author_age(author: String, timestamp: i64, now: i64) -> View {
    view()
        .flex_row()
        .items_center()
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .gap(px(4.0))
        .child(line(author).text_xs().text_color(c("muted-foreground")))
        .child(
            text("·")
                .flex_none()
                .text_xs()
                .text_color(c("muted-foreground")),
        )
        .child(age(timestamp, now))
}

/// "5m ago" for a time of the system's clock.
pub fn ago(at: SystemTime) -> String {
    let at = at
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    relative_time(at, now())
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Height of one commit in the history list.
const COMMIT_ROW: f32 = 48.0;
/// The least of a commit's subject that shows beside its ref chips: they
/// shrink first.
const SUBJECT_MIN: f32 = 96.0;

/// Where the line through the commits runs, from the list's edge.
const RAIL_X: f32 = 19.0;

/// A stretch of that line, plain enough to show on a selected row too.
fn rail() -> View {
    view()
        .absolute()
        .w(px(2.0))
        .bg(move || tok("muted-foreground").opacity(0.4))
        .pointer_events(PointerEvents::None)
}

pub fn panel(ws: Ws) -> AnyElement {
    dynamic(move || {
        let Some(repo) = ws.active() else {
            return empty_state(
                Icon::GitCommitVertical,
                "No history to show",
                Some("Open a folder that holds a git repository.".into()),
            )
            .into_element();
        };
        let repo_path = repo.path.clone();
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(dynamic(move || file_banner(ws)))
            .child(dynamic(move || {
                if ws.history.with(Vec::is_empty) {
                    if ws.history_file.with(Option::is_some) {
                        let (title, detail) = match ws.history_lines.get() {
                            Some(lines) if lines.head.is_none() => (
                                "Selected lines aren't committed yet",
                                "Their history starts with the commit that adds them.",
                            ),
                            Some(_) => (
                                "No commits of these lines",
                                "Their history shows up here once a commit changes them.",
                            ),
                            None => (
                                "No commits of this file",
                                "Its history shows up here once a commit changes it.",
                            ),
                        };
                        return empty_state(Icon::History, title, Some(detail.into()))
                            .into_element();
                    }
                    return empty_state(
                        Icon::GitCommitVertical,
                        "No commits yet",
                        Some("Commits show up here once you make the first one.".into()),
                    )
                    .into_element();
                }
                list(ws, repo_path.clone()).into_element()
            }))
            .child(when(
                move || ws.history_more.get(),
                move || {
                    view()
                        .flex_row()
                        .flex_none()
                        .p_2()
                        .border_t_1()
                        .border_color(c("sidebar-border"))
                        .justify_center()
                        .child(btn(
                            Tone::Ghost,
                            Size::Small,
                            Some(Icon::ChevronDown),
                            Some("Load Older Commits".into()),
                            move || ws.load_history(true),
                        ))
                },
            ))
            .into_element()
    })
}

/// Over a file's history: which file, and the way back to every commit.
fn file_banner(ws: Ws) -> Option<View> {
    let (repo, path) = ws.history_file.get()?;
    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
    let file = ws.join_repo_file(&repo, &path);
    // "stats.rs · L42–50": the lines stay whole, the name gives way.
    let lines = ws.history_lines.get().map(|lines| match lines.shown {
        (a, b) if a == b => format!("L{a}"),
        (a, b) => format!("L{a}–{b}"),
    });
    let hint = match &lines {
        Some(lines) => format!("{path}, lines {}", &lines[1..]),
        None => path.clone(),
    };
    Some(
        view()
            .flex_row()
            .flex_none()
            .items_center()
            .mx_2()
            .mt_1()
            .mb_1()
            .h(px(36.0))
            .pl_2p5()
            .pr_1()
            .gap_2()
            .rounded(px(7.0))
            .bg(c("row-active"))
            .border_1()
            .border_color(move || tok("row-active-border").opacity(0.45))
            .test_id("file-history-banner")
            .child(icon(Icon::History, 14.0, c("row-active-border")))
            .child(tip(
                view()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap_1()
                    // Lines leave the name the room: the icon says history.
                    .child(lines.is_none().then(|| {
                        text("History of")
                            .flex_none()
                            .text_sm()
                            .text_color(c("muted-foreground"))
                    }))
                    .child(
                        line(name)
                            .flex_shrink(1.0)
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(lines.map(|lines| {
                        text(format!("· {lines}"))
                            .flex_none()
                            .text_sm()
                            .text_color(c("muted-foreground"))
                            .test_id("line-history-range")
                    })),
                hint,
            ))
            .child((ws.is_remote() || file.is_file()).then(|| {
                super::kit::icon_button(Icon::Pencil, "Open the File", move || {
                    ws.open(Shown::File(file.clone()))
                })
            }))
            .child(super::kit::icon_button(
                Icon::X,
                "Show Every Commit",
                move || ws.clear_file_history(),
            )),
    )
}

fn list(ws: Ws, repo: PathBuf) -> View {
    let now = now();
    let count = computed(move || ws.history.with(Vec::len));
    view().flex_1().min_h(px(0.0)).child(
        nsh_core::element::list(
            move || count.get(),
            move |at| {
                let repo = repo.clone();
                let commit =
                    computed(move || ws.history.with(|history| history.get(at.index()).cloned()));
                dynamic(move || {
                    let commit = commit.get()?;
                    let ix = at.index();
                    let last =
                        ix + 1 == ws.history.with_untracked(Vec::len) && !ws.history_more.get();
                    let hash = commit.hash.clone();
                    Some(
                        view()
                            .child(commit_row(ws, repo.clone(), ix, commit, last, now))
                            .child(commit_files(ws, repo.clone(), hash, last)),
                    )
                })
            },
        )
        .estimated_item_size(px(COMMIT_ROW))
        .flex_1()
        .test_id("history-list"),
    )
}

fn commit_row(
    ws: Ws,
    repo: PathBuf,
    ix: usize,
    commit: Commit,
    last: bool,
    now: i64,
) -> AnyElement {
    let (shown_repo, hash) = (repo.clone(), commit.hash.clone());
    let selected = computed(move || {
        matches!(
            ws.shown.get(),
            Some(Shown::Commit { repo: r, hash: h, .. }) if h == hash && r == shown_repo
        )
    });
    let selected = move || selected.get();
    // In a file's history: what the commit did to the file, which it opens
    // to; its other files are a press on the stepper away.
    let change = ws
        .history_changes
        .with_untracked(|changes| changes.get(&commit.hash).cloned());
    let file_mode = change.is_some();
    // Its files show under it, unless folded away.
    let expanded = move || selected() && !ws.commit_files_folded.get();
    let target = (repo.clone(), commit.hash.clone(), commit.subject.clone());
    let opened = change.clone();
    let counts = change.as_ref().and_then(|change| {
        let (added, deleted) = change.added.zip(change.deleted)?;
        Some(
            view()
                .flex_row()
                .flex_none()
                .gap_1()
                .child(
                    (added > 0).then(|| text(format!("+{added}")).text_xs().text_color(c("green"))),
                )
                .child(
                    (deleted > 0)
                        .then(|| text(format!("−{deleted}")).text_xs().text_color(c("red"))),
                ),
        )
    });
    let head = commit
        .refs
        .iter()
        .any(|name| name == "HEAD" || name.starts_with("HEAD -> "));
    // The line through every dot, broken off past the first and last.
    let rail = rail()
        // A row's own children start past its selection bar.
        .left(px(RAIL_X - ROW_BAR))
        .top(px(if ix == 0 { COMMIT_ROW / 2.0 } else { 0.0 }))
        // Half a row at either end of the history; none for a lone commit.
        .h(px(match (ix == 0, last) {
            (true, true) => 0.0,
            (true, false) | (false, true) => COMMIT_ROW / 2.0,
            (false, false) => COMMIT_ROW,
        }));
    let dot = view()
        .absolute()
        .left(px(RAIL_X - ROW_BAR - 4.0))
        .top(px(COMMIT_ROW / 2.0 - 5.0))
        .size(px(10.0))
        .rounded_full()
        .border_2()
        .border_color(c(if head {
            "row-active-border"
        } else {
            "muted-foreground"
        }))
        .bg(c(if head { "row-active-border" } else { "sidebar" }));
    // One chip (a branch or a tag before a remote's branch), the others
    // counted beside it and named in its hint: the sidebar is narrow, and
    // the subject keeps its room. Short of it, the chip shrinks first.
    let shown_ref = commit.refs.first().map(|name| {
        let (name, color) = ref_style(name);
        shrinking_chip(name, color)
    });
    let more_refs = (commit.refs.len() > 1).then(|| {
        let names: Vec<String> = commit.refs[1..]
            .iter()
            .map(|name| ref_style(name).0)
            .collect();
        tip(
            chip(format!("+{}", names.len()), "muted-foreground")
                .test_id(&format!("more-refs-{ix}")),
            names.join("\n"),
        )
    });
    let row = list_row(selected)
        .relative()
        .h(px(COMMIT_ROW))
        .pl(px(32.0))
        .pr_3()
        .test_id(&format!("commit-{ix}"))
        .label(commit.subject.clone())
        .on_press(move || {
            let (repo, hash, subject) = target.clone();
            match &opened {
                Some(change) => {
                    let from = ws.history_file.get_untracked().map(|(repo, path)| {
                        let line = ws
                            .history_lines
                            .get_untracked()
                            .map(|lines| lines.shown.0.saturating_sub(1) as usize);
                        (repo.join(path), line)
                    });
                    ws.open_file_commit(repo, hash, subject, change.path.clone(), from)
                }
                None => ws.press_commit(repo, hash, subject),
            }
        })
        .child(rail)
        .child(dot)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            line(commit.subject.clone())
                                .flex_1()
                                // A few words, before any chip.
                                .min_w(px(SUBJECT_MIN))
                                .text_sm()
                                .font_weight(FontWeight::NORMAL)
                                .style_when(
                                    move || selected() || head,
                                    |s| s.font_weight(FontWeight::MEDIUM),
                                ),
                        )
                        .child(shown_ref)
                        .child(more_refs),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(
                            text(commit.short_hash.clone())
                                .text_xs()
                                .font_family(mono())
                                .text_color(c("muted-foreground")),
                        )
                        .child(author_age(commit.author.clone(), commit.timestamp, now))
                        .child(view().flex_1())
                        .child(counts),
                ),
        )
        // Whether its files are out; a press on the row folds them.
        .child(dynamic(move || {
            if file_mode {
                return None;
            }
            Some(
                icon(
                    if expanded() {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    },
                    12.0,
                    c("muted-foreground"),
                )
                .ml_1()
                .opacity(0.8)
                .test_id(&format!(
                    "commit-chevron-{ix}-{}",
                    if expanded() { "open" } else { "closed" }
                )),
            )
        }));
    with_menu(row, move || commit_menu(ws, repo.clone(), commit.clone())).into_element()
}

/// The files the open commit changed, under its row: pressing one shows
/// its changes.
fn commit_files(ws: Ws, repo: PathBuf, hash: String, last: bool) -> AnyElement {
    let (open_repo, open_hash) = (repo.clone(), hash.clone());
    let open = computed(move || {
        matches!(
            ws.shown.get(),
            Some(Shown::Commit { repo: r, hash: h, .. }) if h == open_hash && r == open_repo
        )
    });
    dynamic(move || {
        // A file's history opens each commit at the file.
        if !open.get() || ws.commit_files_folded.get() || ws.history_file.with(Option::is_some) {
            return None;
        }
        let files = ws.commit_files.with(|files| {
            files
                .as_ref()
                .filter(|files| files.repo == repo && files.hash == hash)
                .map(|files| files.files.clone())
        })?;
        // The rail runs on past the files to the next commit, over their
        // rows' tint.
        let rail = (!last).then(|| rail().left(px(RAIL_X)).top(px(0.0)).bottom(px(0.0)));
        let rows = files.into_iter().map(|file| commit_file_row(ws, file));
        let empty = (rows.len() == 0).then(|| {
            view().h(px(ROW)).pl(px(34.0)).justify_center().child(
                text("No file changes")
                    .text_xs()
                    .text_color(c("muted-foreground")),
            )
        });
        Some(
            view()
                .relative()
                .pb_1()
                .test_id("commit-files")
                .children(rows)
                .child(empty)
                .child(rail),
        )
    })
    .into_element()
}

fn commit_file_row(ws: Ws, file: CommitFile) -> View {
    let path = file.path.clone();
    let shown_path = path.clone();
    let selected = computed(
        move || matches!(ws.shown.get(), Some(Shown::Commit { file: Some(f), .. }) if f == shown_path),
    );
    let selected = move || selected.get();
    let (letter, color) = match file.kind {
        kind @ ChangeKind::Added => (kind.letter(), "green"),
        kind @ ChangeKind::Deleted => (kind.letter(), "red"),
        kind => (kind.letter(), "yellow"),
    };
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) => (Some(dir.to_string()), name.to_string()),
        None => (None, path.clone()),
    };
    let deleted = file.kind == ChangeKind::Deleted;
    let counts = file.added.zip(file.deleted).map(|(added, deleted)| {
        view()
            .flex_row()
            .flex_none()
            .gap_1()
            .child((added > 0).then(|| text(format!("+{added}")).text_xs().text_color(c("green"))))
            .child(
                (deleted > 0).then(|| text(format!("−{deleted}")).text_xs().text_color(c("red"))),
            )
    });
    let pressed = path.clone();
    // The name or its folder cut short: the hint shows the whole path.
    let clip = Clip::new();
    list_row(selected)
        .h(px(26.0))
        .pl(px(32.0))
        .pr_3()
        .gap_2()
        .test_id(&format!("commit-file-{path}"))
        .label(path.clone())
        .on_press(move || {
            if let Some(Shown::Commit {
                repo,
                hash,
                subject,
                ..
            }) = ws.shown.get_untracked()
            {
                ws.open(Shown::Commit {
                    repo,
                    hash,
                    subject,
                    file: Some(pressed.clone()),
                });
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
                            .style_when(selected, |s| s.font_weight(FontWeight::MEDIUM))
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
                path,
                None,
            ),
        )
        .child(counts)
}

/// The right-click menu of a commit in the history.
fn commit_menu(ws: Ws, repo: PathBuf, commit: Commit) -> Vec<Entry> {
    let act = |f: fn(Ws, PathBuf, String)| {
        let (repo, hash) = (repo.clone(), commit.hash.clone());
        move || f(ws, repo.clone(), hash.clone())
    };
    let tags = |f: fn(Ws, PathBuf, String)| -> Vec<Entry> {
        commit
            .refs
            .iter()
            .filter_map(|name| name.strip_prefix("tag: "))
            .map(|name| {
                let (repo, name) = (repo.clone(), name.to_string());
                item(name.clone(), move || f(ws, repo.clone(), name.clone()))
            })
            .collect()
    };
    let push_tags = tags(|ws, repo, name| ws.push_tag(repo, name));
    let delete_tags = tags(|ws, repo, name| {
        let target = ws.target_for(&repo);
        ws.run_git(move || git::tag::delete(&target, &name));
    });
    let (hash, subject) = (commit.hash.clone(), commit.subject.clone());
    let mut entries = vec![
        item(
            "Check Out",
            act(|ws, repo, hash| ws.checkout_commit(repo, hash)),
        )
        .icon(Icon::GitCommitHorizontal),
        item(
            "New Branch from Here…",
            act(|ws, repo, hash| ws.branch_from_commit(repo, hash)),
        )
        .icon(Icon::GitBranchPlus),
        item(
            "New Worktree from Here…",
            act(|ws, _repo, hash| super::worktrees::new_worktree(ws, Some(hash))),
        )
        .icon(Icon::GitFork),
        item(
            "New Tag Here…",
            act(|ws, repo, hash| ws.tag_commit(repo, hash)),
        )
        .icon(Icon::Tag),
    ];
    if !push_tags.is_empty() {
        if !ws.active_remote_names().is_empty() {
            entries.push(sub("Push Tag", push_tags).icon(Icon::ArrowUpFromLine));
        }
        entries.push(sub("Delete Local Tag", delete_tags).icon(Icon::Trash));
    }
    entries.extend([
        Entry::Separator,
        item(
            "Soft Reset to Here",
            act(|ws, repo, hash| ws.reset_to(repo, hash, ResetMode::Soft)),
        )
        .icon(Icon::Undo2),
        item(
            "Hard Reset to Here…",
            act(|ws, repo, hash| ws.reset_to(repo, hash, ResetMode::Hard)),
        )
        .icon(Icon::TriangleAlert),
        Entry::Separator,
        item("Copy Hash", move || {
            drop(set_clipboard_text(hash.clone()));
        })
        .icon(Icon::Copy),
        item("Copy Message", move || {
            drop(set_clipboard_text(subject.clone()));
        }),
    ]);
    entries
}

/// How many files the open commit changed and the lines it added and
/// removed in all, once its files are in. Binary files count as files but
/// have no lines.
fn commit_totals(ws: Ws, repo: &Path, hash: &str) -> Option<View> {
    let (files, added, deleted) = ws.commit_files.with(|files| {
        let files = files
            .as_ref()
            .filter(|files| files.repo == repo && files.hash == hash)?;
        Some(
            files
                .files
                .iter()
                .fold((0usize, 0u64, 0u64), |(count, added, deleted), file| {
                    (
                        count + 1,
                        added + u64::from(file.added.unwrap_or(0)),
                        deleted + u64::from(file.deleted.unwrap_or(0)),
                    )
                }),
        )
    })?;
    if files == 0 {
        return None;
    }
    Some(
        view()
            .flex_row()
            .flex_none()
            .items_center()
            .gap_1()
            .test_id("commit-totals")
            .child(
                text("·")
                    .flex_none()
                    .text_xs()
                    .text_color(c("muted-foreground")),
            )
            .child(
                text(format!(
                    "{files} {}",
                    if files == 1 { "file" } else { "files" }
                ))
                .text_xs()
                .text_color(c("muted-foreground")),
            )
            .child((added > 0).then(|| {
                text(format!("+{added}"))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c("green"))
            }))
            .child((deleted > 0).then(|| {
                text(format!("−{deleted}"))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c("red"))
            })),
    )
}

/// The shown commit's message and actions, above its diff.
pub fn commit_bar(ws: Ws) -> Option<View> {
    let Some(Shown::Commit {
        repo,
        hash,
        subject,
        ..
    }) = ws.shown.get()
    else {
        return None;
    };
    let listed = ws.history.with_untracked(|history| {
        history
            .iter()
            .find(|commit| commit.hash == hash)
            .map(|commit| (commit.author.clone(), commit.timestamp))
    });
    // A commit the history has not listed (opened from the blame bar, or
    // further back than it has read) is asked of git.
    let details = signal(listed.clone());
    if listed.is_none() {
        let (target, hash) = (ws.target_for(&repo), hash.clone());
        ws.task(async move {
            let found = blocking(move || git::log::commit(&target, &hash)).await;
            if let Ok(Ok(Some(commit))) = found {
                details.try_set(Some((commit.author, commit.timestamp)));
            }
        });
    }
    let checkout = (repo.clone(), hash.clone());
    let branch_from = (repo.clone(), hash.clone());
    let tag = (repo.clone(), hash.clone());
    let soft = (repo.clone(), hash.clone());
    let (totals_repo, totals_hash) = (repo.clone(), hash.clone());
    let hard = (repo, hash.clone());
    let copied = hash.clone();
    Some(
        view()
            .flex_row()
            .flex_wrap()
            .flex_none()
            .items_center()
            .px_3()
            .py_2()
            .gap_3()
            .border_b_1()
            .border_color(c("border"))
            .bg(c("sidebar"))
            // The message keeps this much width: past it, the actions take a
            // line of their own.
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .flex_1()
                    .min_w(px(240.0))
                    .child(
                        view()
                            .flex_none()
                            .p_1p5()
                            .rounded(px(6.0))
                            .bg(c("row-active"))
                            .child(icon(
                                Icon::GitCommitHorizontal,
                                15.0,
                                c("row-active-border"),
                            )),
                    )
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap_0p5()
                            .child(
                                line(subject)
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .selectable(true),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .child(tip(
                                        btn(
                                            Tone::Ghost,
                                            Size::Tiny,
                                            Some(Icon::Copy),
                                            Some(short(&hash).to_string().into()),
                                            move || {
                                                drop(set_clipboard_text(copied.clone()));
                                            },
                                        ),
                                        "Copy Full Hash",
                                    ))
                                    .child(dynamic(move || {
                                        details.get().map(|(author, timestamp)| {
                                            author_age(author, timestamp, now())
                                        })
                                    }))
                                    .child(dynamic(move || {
                                        commit_totals(ws, &totals_repo, &totals_hash)
                                    })),
                            ),
                    ),
            )
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .child(tip(
                        btn(
                            Tone::Outline,
                            Size::Small,
                            None,
                            Some("Check Out".into()),
                            move || {
                                let (repo, hash) = checkout.clone();
                                ws.checkout_commit(repo, hash);
                            },
                        ),
                        "Put the files back to this commit, on no branch",
                    ))
                    .child(tip(
                        btn(
                            Tone::Outline,
                            Size::Small,
                            Some(Icon::GitBranchPlus),
                            Some("New Branch…".into()),
                            move || {
                                let (repo, hash) = branch_from.clone();
                                ws.branch_from_commit(repo, hash);
                            },
                        ),
                        "Start a branch at this commit",
                    ))
                    .child(tip(
                        btn(
                            Tone::Outline,
                            Size::Small,
                            Some(Icon::Tag),
                            Some("New Tag…".into()),
                            move || {
                                let (repo, hash) = tag.clone();
                                ws.tag_commit(repo, hash);
                            },
                        ),
                        "Tag this commit",
                    ))
                    .child(tip(
                        btn(
                            Tone::Ghost,
                            Size::Small,
                            None,
                            Some("Soft Reset".into()),
                            move || {
                                let (repo, hash) = soft.clone();
                                ws.reset_to(repo, hash, ResetMode::Soft);
                            },
                        ),
                        "Move the branch here and keep later changes staged",
                    ))
                    .child(tip(
                        btn(
                            Tone::DangerOutline,
                            Size::Small,
                            None,
                            Some("Hard Reset".into()),
                            move || {
                                let (repo, hash) = hard.clone();
                                ws.reset_to(repo, hash, ResetMode::Hard);
                            },
                        ),
                        "Move the branch here and discard all later changes",
                    )),
            ),
    )
}

/// The name field shown while a branch is being created or renamed, or a
/// tag created.
pub fn branch_prompt_bar(ws: Ws) -> Option<View> {
    let prompt = ws.branch_prompt.get()?;
    let (title, confirm) = match &prompt.kind {
        BranchPromptKind::Create { start: Some(hash) } => {
            (format!("New branch at {}", short(hash)), "Create Branch")
        }
        BranchPromptKind::Create { start: None } => ("New branch".to_string(), "Create Branch"),
        BranchPromptKind::Rename { old } => (format!("Rename “{old}” to"), "Rename Branch"),
        BranchPromptKind::Tag { start: Some(hash) } => {
            (format!("New tag at {}", short(hash)), "Create Tag")
        }
        BranchPromptKind::Tag { start: None } => {
            ("New tag on the last commit".into(), "Create Tag")
        }
    };
    let is_tag = matches!(prompt.kind, BranchPromptKind::Tag { .. });
    let which = match prompt.kind {
        BranchPromptKind::Create { .. } => Icon::GitBranchPlus,
        BranchPromptKind::Rename { .. } => Icon::Pencil,
        BranchPromptKind::Tag { .. } => Icon::Tag,
    };
    let (id, label, placeholder) = if is_tag {
        ("tag-name", "Tag name", "v1.2.3")
    } else {
        ("branch-name", "Branch name", "Branch name")
    };
    // The remote the tag would go to, for a repository that has one.
    let remote = ws
        .repos
        .get_untracked()
        .iter()
        .find(|repo| repo.path == prompt.repo)
        .and_then(|repo| repo.push_remote())
        .map(|remote| remote.name.clone())
        .filter(|_| is_tag);
    let name = element_ref();
    // The field takes the keyboard as it shows.
    set_timeout(std::time::Duration::from_millis(50), move || name.focus());
    Some(
        view()
            .flex_row()
            .flex_wrap()
            .flex_none()
            .items_center()
            .m_2()
            .mb_0()
            .pl_3()
            .pr_1p5()
            .py_1p5()
            .gap_2()
            .rounded(px(7.0))
            .bg(c("row-active"))
            .border_1()
            .border_color(move || tok("row-active-border").opacity(0.45))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .flex_1()
                    .min_w(px(240.0))
                    .child(icon(which, 15.0, c("row-active-border")))
                    .child(line(title).text_sm().font_weight(FontWeight::MEDIUM))
                    .child(
                        field(ws.branch_name, placeholder)
                            .element_ref(&name)
                            .test_id(id)
                            .label(label)
                            .on_submit(move |_: &str| ws.submit_branch_prompt())
                            .flex_1()
                            .min_w(px(90.0))
                            .h(px(26.0)),
                    ),
            )
            .child(
                view()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .child(remote.map(|remote| {
                        tip(
                            view().flex_none().child(checkbox_row(
                                "Push",
                                move || ws.tag_push.get(),
                                || false,
                                move |push| ws.tag_push.set(push),
                            )),
                            format!(
                                "Push the tag to {remote}, which starts any release build it has"
                            ),
                        )
                    }))
                    .child(btn(
                        Tone::Ghost,
                        Size::Small,
                        None,
                        Some("Cancel".into()),
                        move || ws.branch_prompt.set(None),
                    ))
                    .child(btn(
                        Tone::Primary,
                        Size::Small,
                        None,
                        Some(confirm.into()),
                        move || ws.submit_branch_prompt(),
                    )),
            ),
    )
}

/// What the branch button says for `repo`.
fn branch_label(repo: &crate::app::Repo) -> String {
    match (&repo.status.branch, &repo.status.head) {
        (Some(branch), _) => branch.clone(),
        (None, Some(head)) => format!("detached {}", short(head)),
        (None, None) => "no commits".to_string(),
    }
}

/// The selected repository's branch, opening the list of its branches
/// (with a filter once there are many). Made once: it follows the
/// selection and the repository's branches as they change.
pub fn branch_menu(ws: Ws) -> AnyElement {
    let label = computed(move || {
        ws.active()
            .map(|repo| branch_label(&repo))
            .unwrap_or_default()
    });
    let items = move || {
        let Some(repo) = ws.active() else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        if !repo.branches.is_empty() {
            entries.push(Entry::Label("Branches".into()));
        }
        for branch in &repo.branches {
            let (path, name) = (repo.path.clone(), branch.name.clone());
            // A branch another worktree has checked out cannot be checked
            // out here too: picking it shows that worktree.
            if let Some(worktree) = repo.worktree_with(&branch.name) {
                let (folder, tag) = (worktree.path.clone(), worktree.name());
                // A worktree whose folder is gone has nothing to open.
                let gone = worktree.prunable.is_some();
                let tag = if gone {
                    format!("{tag} (missing)")
                } else {
                    tag
                };
                entries.push(
                    item(branch.name.clone(), move || {
                        if ws.is_remote_untracked() {
                            ws.set_remote_copy(folder.to_string_lossy().into_owned());
                        } else {
                            super::worktrees::open(ws, folder.clone());
                        }
                    })
                    .disabled(gone)
                    .id(format!("branch-item-{}", branch.name))
                    .keywords(tag.clone())
                    .detail(move || {
                        view()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .gap_1()
                            .pl_3()
                            .child(icon(Icon::GitFork, 11.0, c("magenta")))
                            .child(chip(tag.clone(), "magenta"))
                            .into_element()
                    }),
                );
                continue;
            }
            entries.push(
                item(branch.name.clone(), move || {
                    let (target, name) = (ws.target_for(&path), name.clone());
                    ws.run_git(move || git::branch::switch(&target, &name))
                })
                .checked(branch.current)
                .id(format!("branch-item-{}", branch.name)),
            );
        }
        entries
    };
    let footer = move || {
        let Some(repo) = ws.active() else {
            return Vec::new();
        };
        let branches = repo.branches.clone();
        let mut entries = vec![
            item("New Branch…", move || {
                ws.begin_branch_prompt(BranchPromptKind::Create { start: None })
            })
            .icon(Icon::GitBranchPlus)
            .keys(Command::NewBranch.key_label()),
            item("New Worktree…", move || {
                super::worktrees::new_worktree(ws, None)
            })
            .icon(Icon::GitFork)
            .id("branch-new-worktree"),
        ];
        if let Some(current) = branches.iter().find(|branch| branch.current) {
            let old = current.name.clone();
            entries.push(
                item("Rename Current Branch…", move || {
                    ws.begin_branch_prompt(BranchPromptKind::Rename { old: old.clone() })
                })
                .icon(Icon::Pencil),
            );
        }
        if let Some(merge) = merge_menu(ws, &repo) {
            entries.push(merge);
        }
        // The checked-out branch cannot be deleted, nor one another
        // worktree has: they are not offered.
        let others: Vec<Entry> = branches
            .iter()
            .filter(|branch| !branch.current && repo.worktree_with(&branch.name).is_none())
            .map(|branch| {
                let (repo, name) = (repo.path.clone(), branch.name.clone());
                item(branch.name.clone(), move || {
                    let (target, name) = (ws.target_for(&repo), name.clone());
                    ws.run_git(move || git::branch::delete(&target, &name))
                })
            })
            .collect();
        if !others.is_empty() {
            entries.push(sub("Delete Branch", others).icon(Icon::Trash));
        }
        entries
    };
    filter_menu_button(
        Icon::GitBranch,
        move || SharedString::from(label.get()),
        Command::SwitchBranch.hint("Switch Branch"),
        "branch-button",
        ws.branch_menu,
        "Filter branches",
        items,
        footer,
    )
}

/// "Merge into <current> ▸": the upstream first while it has commits the
/// branch lacks, then the other local branches. None on a detached or
/// unborn HEAD, mid-merge, or with nothing to merge.
fn merge_menu(ws: Ws, repo: &crate::app::Repo) -> Option<Entry> {
    let status = &repo.status;
    let current = status.branch.clone()?;
    if status.head.is_none() || repo.operation.is_some() {
        return None;
    }
    let merge = |name: String| {
        let (path, source) = (repo.path.clone(), name.clone());
        item(name.clone(), move || {
            ws.merge_into_current(path.clone(), source.clone())
        })
        .id(format!("merge-item-{name}"))
    };
    let mut entries = Vec::new();
    if let Some(upstream) = status.upstream.clone()
        && !status.upstream_gone
        && status.behind > 0
    {
        let behind = format!("↓{}", status.behind);
        entries.push(merge(upstream).detail(move || {
            text(behind.clone())
                .flex_none()
                .pl_3()
                .text_size(px(12.0))
                .text_color(c("muted-foreground"))
                .into_element()
        }));
    }
    let locals: Vec<Entry> = repo
        .branches
        .iter()
        .filter(|branch| !branch.current)
        .map(|branch| merge(branch.name.clone()))
        .collect();
    if !entries.is_empty() && !locals.is_empty() {
        entries.push(Entry::Separator);
    }
    entries.extend(locals);
    (!entries.is_empty())
        .then(|| sub(format!("Merge into {current}"), entries).icon(Icon::GitMerge))
}

/// Fetch, Pull and Push for the selected repository; none without a
/// remote. Pull and Push stand out when there is something to move. A
/// branch without an upstream offers to publish instead of pushing; one
/// whose upstream is gone, or a detached HEAD, says so instead of 0/0.
pub fn sync_buttons(ws: Ws) -> Option<View> {
    let repo = ws.active()?;
    if repo.remotes.is_empty() {
        // Pulling from another machine needs no remote, and says so here.
        let path = repo.path.clone();
        return Some(
            view()
                .flex_row()
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .child(dynamic(move || sync_status(ws, &path))),
        );
    }
    let status = repo.status.clone();
    let branch = status.branch.clone().unwrap_or_default();
    let upstream = status.upstream.clone().unwrap_or_default();
    let remote = repo
        .push_remote()
        .map(|remote| remote.name.clone())
        .unwrap_or_default();
    // What each button reads, says over it, and whether it can be pressed.
    let pull: (Option<SharedString>, String, bool, bool) = if status.detached {
        (
            Some("Pull".into()),
            "HEAD is detached: check out a branch to pull".into(),
            false,
            false,
        )
    } else if status.needs_publish() {
        (
            Some("Pull".into()),
            format!("{branch} has no upstream branch yet: publish it first"),
            false,
            false,
        )
    } else if status.upstream_gone {
        (
            Some("Pull".into()),
            format!("{upstream} is gone from the remote"),
            false,
            false,
        )
    } else if let Some(operation) = repo.operation {
        (
            Some("Pull".into()),
            format!(
                "Finish or abort the {} before pulling",
                operation.noun().to_lowercase()
            ),
            false,
            false,
        )
    } else if status.ahead > 0 && status.behind > 0 {
        // A fast-forward cannot take it: pulling would only fail.
        (
            Some(format!("Pull {}", status.behind).into()),
            format!(
                "Diverged from {upstream} (↑{} ↓{}). Use Branch → Merge into {branch} to merge it.",
                status.ahead, status.behind
            ),
            true,
            false,
        )
    } else {
        (
            Some(match status.behind {
                0 => "Pull".into(),
                n => format!("Pull {n}").into(),
            }),
            Command::Pull.hint("Pull, fast-forward only"),
            true,
            status.behind > 0,
        )
    };
    let push: (Option<SharedString>, String, bool, bool) = if status.detached {
        (
            Some("Push".into()),
            "HEAD is detached: check out a branch to push".into(),
            false,
            false,
        )
    } else if status.needs_publish() {
        (
            Some(match status.unpublished {
                0 => "Publish Branch".into(),
                n => format!("Publish {n}").into(),
            }),
            Command::Push.hint(&format!("Publish {branch} to {remote}")),
            true,
            true,
        )
    } else if status.upstream_gone {
        (
            Some("Push".into()),
            Command::Push.hint(&format!(
                "{upstream} is gone from the remote: pushing makes it again"
            )),
            true,
            false,
        )
    } else {
        (
            Some(match status.ahead {
                0 => "Push".into(),
                n => format!("Push {n}").into(),
            }),
            Command::Push.hint("Push the current branch"),
            true,
            status.ahead > 0,
        )
    };
    let fetched = match ws.last_fetched(&repo.path) {
        Some(at) => format!("Fetched {}", ago(at)),
        None => "Never fetched".to_string(),
    };
    let fetch = (
        None,
        format!(
            "{}\n{fetched}",
            Command::Fetch.hint("Fetch from the remote")
        ),
        true,
        false,
    );
    let path = repo.path.clone();
    let button = move |kind: SyncKind,
                       which: Icon,
                       (label, hint, enabled, stands_out): (
        Option<SharedString>,
        String,
        bool,
        bool,
    )| {
        let tone = if stands_out {
            Tone::Primary
        } else {
            Tone::Ghost
        };
        let (busy_path, idle_path) = (path.clone(), path.clone());
        let busy = move || ws.sync_state(&busy_path) == Some(kind);
        tip(
            btn(tone, Size::Small, Some(which), label, move || ws.sync(kind))
                .disabled(move || !enabled || ws.sync_state(&idle_path).is_some())
                .label(match kind {
                    SyncKind::Fetch => "Fetch",
                    SyncKind::Pull => "Pull",
                    SyncKind::Push => "Push",
                })
                .style_when(busy, |s| s.opacity(0.6)),
            hint,
        )
    };
    let warning = status.upstream_gone.then(|| {
        tip(
            view()
                .px_1()
                .child(icon(Icon::TriangleAlert, 14.0, c("yellow"))),
            format!("{upstream} is gone from the remote"),
        )
    });
    let status_path = repo.path.clone();
    Some(
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .min_w(px(0.0))
            .flex_shrink(1.0)
            .child(dynamic(move || sync_status(ws, &status_path)))
            .child(
                view()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap_0p5()
                    .p(px(2.0))
                    .rounded(px(7.0))
                    .bg(move || tok("secondary").opacity(0.6))
                    .child(warning)
                    .child(button(SyncKind::Fetch, Icon::RefreshCw, fetch))
                    .child(button(SyncKind::Pull, Icon::ArrowDownToLine, pull))
                    .child(button(SyncKind::Push, Icon::ArrowUpFromLine, push)),
            ),
    )
}

/// What a fetch, pull or push is up to, while it runs: "Pushing…" and,
/// once git says, the step it is on, how far it has got, how much it has
/// sent and how fast, over a bar of that step. Before git says anything it
/// is reaching the remote (signing in, connecting).
pub fn sync_status(ws: Ws, repo: &std::path::Path) -> Option<View> {
    let kind = ws.sync_state(repo)?;
    let step = ws.sync_step(repo);
    let verb: SharedString = ws.sync_verb(repo).unwrap_or_else(|| {
        match kind {
            SyncKind::Fetch => "Fetching…",
            SyncKind::Pull => "Pulling…",
            SyncKind::Push => "Pushing…",
        }
        .into()
    });
    let (doing, detail, share) = match &step {
        None => ("Connecting".to_string(), None, None),
        Some(step) => (
            match step.percent {
                Some(percent) => format!("{} {percent}%", step.phase),
                None => step.phase.clone(),
            },
            step.detail.clone(),
            step.percent,
        ),
    };
    let hint = match &detail {
        Some(detail) => format!(
            "{verb} {doing}
{detail}"
        ),
        None => format!("{verb} {doing}"),
    };
    let bar = view()
        .absolute()
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .h(px(2.0))
        .bg(move || tok("muted-foreground").opacity(0.18))
        .child(match share {
            Some(share) => view()
                .h_full()
                .w(relative(f32::from(share) / 100.0))
                .bg(c("row-active-border")),
            // How far is unknown: the whole bar breathes.
            None => view()
                .h_full()
                .w_full()
                .bg(c("row-active-border"))
                .opacity(0.5)
                .animate_pulse(),
        });
    Some(tip(
        view()
            .relative()
            .flex_row()
            .items_center()
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .gap_1p5()
            .h(px(26.0))
            .px_2()
            .rounded(px(6.0))
            .overflow_hidden()
            .bg(move || tok("secondary").opacity(0.6))
            .test_id("sync-status")
            .label(hint.clone())
            .child(icon(Icon::LoaderCircle, 13.0, c("row-active-border")).animate_spin())
            .child(
                text(verb)
                    .flex_none()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(
                line(doing)
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .text_xs()
                    .text_color(c("muted-foreground")),
            )
            .child(detail.map(|detail| {
                line(detail)
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .text_xs()
                    .text_color(c("muted-foreground"))
            }))
            .child(bar),
        hint,
    ))
}
