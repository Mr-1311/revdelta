//! The strip under the open file: who last changed the caret's line and
//! when (git blame, of the text the editor holds), and when the file
//! itself last changed. Pressing either opens that commit's changes to the
//! file, with Back to File to return.
//!
//! The blame is read when a file opens and again when HEAD moves, and a
//! moment after typing stops: `git blame --contents -` blames the
//! editor's text, so edited lines read as not committed yet and the line
//! numbers are the editor's own, saved or not.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use nsh_core::prelude::*;

use super::history_panel::now;
use super::icons::Icon;
use super::kit::{c, line as one_line, tip};
use super::state::{Look, Ws};
use crate::app::{full_date, relative_time};
use crate::git;
use crate::git::blame::{Blame, BlameCommit};
use crate::git::log::FileCommit;

/// How long typing rests before the blame is read again.
const SETTLE: Duration = Duration::from_millis(500);

/// What is known of the open file's lines.
#[derive(Debug, Clone, PartialEq)]
pub enum Lines {
    /// Being read, for the first time.
    Reading,
    Read(Arc<Blame>),
    /// The file has no commit yet (untracked, or ignored).
    New,
    /// Git could not blame it.
    Failed(SharedString),
}

/// The blame of one file.
#[derive(Debug, Clone, PartialEq)]
pub struct Blamed {
    pub path: PathBuf,
    pub repo: PathBuf,
    /// Its path in the repository.
    pub rel: String,
    /// The HEAD it was read at.
    head: Option<String>,
    pub lines: Lines,
    /// The commit that last changed the file, once read; `None` inside for
    /// a file with none.
    pub last: Option<Option<FileCommit>>,
}

/// The open file's blame, part of a project's [`Ws`].
#[derive(Clone, Copy)]
pub struct BlameState {
    pub blamed: Signal<Option<Blamed>>,
    /// The caret's line, from 0.
    pub caret: Signal<u32>,
    /// The lines the primary selection covers, from 0, both counted (the
    /// caret's alone without a selection).
    pub selected: Signal<(u32, u32)>,
    reads: Stored<u64>,
    edits: Stored<u64>,
}

impl BlameState {
    pub fn new() -> Self {
        Self {
            blamed: signal(None),
            caret: signal(0),
            selected: signal((0, 0)),
            reads: stored(0),
            edits: stored(0),
        }
    }

    /// Reads the blame of `path` at `head`, of the editor's text when
    /// `lines` (the code editor shows it), and when it last changed. A
    /// file already blamed keeps what it shows until the new read is in.
    fn read(self, ws: Ws, path: PathBuf, head: Option<String>, lines: bool) {
        let generation = self.reads.with(|n| {
            *n += 1;
            *n
        });
        let Some((repo, rel)) = ws.repo_of(&path) else {
            self.blamed.set(None);
            return;
        };
        let same = self
            .blamed
            .with_untracked(|b| b.as_ref().filter(|b| b.path == path).cloned());
        let new_file = ws.is_untracked(&repo, &rel);
        if new_file {
            self.blamed.set(Some(Blamed {
                path,
                repo,
                rel,
                head,
                lines: Lines::New,
                last: Some(None),
            }));
            return;
        }
        // The last change is read again only for another HEAD.
        let last = same
            .as_ref()
            .filter(|b| b.head == head)
            .and_then(|b| b.last.clone());
        match &same {
            Some(_) => {}
            None => {
                self.caret.set(0);
                self.selected.set((0, 0));
                self.blamed.set(Some(Blamed {
                    path: path.clone(),
                    repo: repo.clone(),
                    rel: rel.clone(),
                    head: head.clone(),
                    lines: if lines { Lines::Reading } else { Lines::New },
                    last: None,
                }));
            }
        }
        let text = lines.then(|| ws.editor_value().to_string());
        let target = ws.target_for(&repo);
        ws.task(async move {
            let (read_rel, known_last) = (rel.clone(), last.clone());
            let (blame, last) = blocking(move || {
                let last = known_last.unwrap_or_else(|| {
                    git::log::file_log(&target, &read_rel, 0, 1)
                        .ok()
                        .and_then(|mut commits| (!commits.is_empty()).then(|| commits.remove(0)))
                });
                let blame = text.map(|text| git::blame::blame(&target, &read_rel, Some(&text)));
                (blame, last)
            })
            .await
            .expect("background work panicked");
            if self.reads.with(|n| *n) != generation {
                return;
            }
            let lines = match blame {
                None => Lines::New,
                Some(Ok(blame)) => Lines::Read(Arc::new(blame)),
                // Git knows nothing of the file: it has no commit yet.
                Some(Err(_)) if last.is_none() => Lines::New,
                Some(Err(err)) => Lines::Failed(err.message.into()),
            };
            self.blamed.set(Some(Blamed {
                path,
                repo,
                rel,
                head,
                lines,
                last: Some(last),
            }));
        });
    }

    /// Follows an edit in the code editor: the blame is read again once
    /// typing rests.
    pub fn edited(self, ws: Ws) {
        let edit = self.edits.with(|n| {
            *n += 1;
            *n
        });
        // A task of the tab: closed meanwhile, there is nothing to read.
        ws.task(async move {
            timer(SETTLE).await;
            if self.edits.with(|n| *n) != edit {
                return;
            }
            let Some(blamed) = self.blamed.get_untracked() else {
                return;
            };
            let text_shown = ws.editing.with_untracked(|e| {
                e.as_ref()
                    .is_some_and(|e| e.path == blamed.path && e.look == Look::Text)
            });
            if text_shown && !matches!(blamed.lines, Lines::New) {
                self.read(ws, blamed.path, blamed.head, true);
            }
        });
    }
}

impl Default for BlameState {
    fn default() -> Self {
        Self::new()
    }
}

/// Keeps the blame in step with the open file, how it shows and its
/// repository's HEAD.
fn follow(ws: Ws) {
    let blame = ws.blame;
    let key = computed(move || {
        let (path, look) = ws
            .editing
            .with(|e| e.as_ref().map(|e| (e.path.clone(), e.look)))?;
        let head = ws.repos.with(|repos| {
            repos
                .iter()
                .filter(|repo| path.starts_with(&repo.path))
                .max_by_key(|repo| repo.path.components().count())
                .map(|repo| (repo.path.clone(), repo.status.head.clone()))
        })?;
        Some((path, look, head.1))
    });
    effect(move || {
        let key = key.get();
        untracked(|| match key {
            Some((path, look, head)) => blame.read(ws, path, head, look == Look::Text),
            None => blame.blamed.set(None),
        });
    });
}

/// The strip under the open file, while it is in a repository.
pub fn bar(ws: Ws) -> AnyElement {
    follow(ws);
    let blame = ws.blame;
    dynamic(move || {
        let blamed = blame.blamed.get()?;
        let look = ws.editing.with(|e| e.as_ref().map(|e| e.look))?;
        let now = now();
        let left: Option<AnyElement> = (look == Look::Text).then(|| {
            let blamed = blamed.clone();
            dynamic(move || {
                caret_blame(
                    ws,
                    &blamed,
                    blame.caret.get() as usize,
                    blame.selected.get(),
                    now,
                )
            })
            .into_element()
        });
        Some(
            view()
                .flex_row()
                .flex_none()
                .items_center()
                .h(px(26.0))
                .px_3()
                .gap_3()
                .border_t_1()
                .border_color(c("border"))
                .bg(c("sidebar"))
                .test_id("blame-bar")
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_1p5()
                        .child(left),
                )
                .child(file_change(ws, &blamed, now))
                .into_element(),
        )
    })
    .into_element()
}

/// Who last changed the caret's line, and when.
fn caret_blame(
    ws: Ws,
    blamed: &Blamed,
    line: usize,
    (first, last): (u32, u32),
    now: i64,
) -> AnyElement {
    let number = text(if first == last {
        format!("Ln {}", line + 1)
    } else {
        format!("Ln {}–{}", first + 1, last + 1)
    })
    .flex_none()
    .text_xs()
    .font_family(super::kit::mono())
    .text_color(c("muted-foreground"))
    .test_id("blame-lines");
    let quiet = |words: SharedString| {
        one_line(words)
            .flex_shrink(1.0)
            .text_xs()
            .text_color(c("muted-foreground"))
    };
    let about: AnyElement = match &blamed.lines {
        Lines::Reading => quiet("Reading blame…".into()).into_element(),
        Lines::New => quiet("Not committed yet".into()).into_element(),
        Lines::Failed(error) => {
            tip(quiet("Blame unavailable".into()), error.clone()).into_element()
        }
        Lines::Read(blame) => match blame.at(line) {
            // A line typed since the blame was read.
            None => quiet("Not committed yet".into()).into_element(),
            Some(commit) if commit.uncommitted() => quiet("Not committed yet".into())
                .test_id("blame-line")
                .into_element(),
            Some(commit) => commit_link(ws, blamed, commit, Some(line), now)
                .test_id("blame-line")
                .into_element(),
        },
    };
    view()
        .flex_row()
        .items_center()
        .flex_1()
        .min_w(px(0.0))
        .gap_2()
        .child(number)
        .child(line_history(ws, blamed, (first + 1, last + 1)))
        .child(about)
        .into_element()
}

/// The history of the selected lines (the caret's): the commits that
/// changed them. Lines git does not know yet, or edits not saved (git
/// reads the file on disk), have none to show.
fn line_history(ws: Ws, blamed: &Blamed, lines: (u32, u32)) -> View {
    let dirty = ws.is_dirty();
    let new = matches!(blamed.lines, Lines::New);
    let path = blamed.path.clone();
    let hint = if new {
        "No commit history yet"
    } else if dirty {
        "Save the file first"
    } else if lines.0 == lines.1 {
        "History of This Line"
    } else {
        "History of the Selected Lines"
    };
    tip(
        super::kit::btn(
            super::kit::Tone::Ghost,
            super::kit::Size::Tiny,
            Some(Icon::History),
            None,
            move || ws.show_line_history(path.clone(), lines),
        )
        .h(px(20.0))
        .w(px(20.0))
        .disabled(new || dirty)
        .label(hint)
        .test_id("line-history"),
        hint,
    )
}

/// The open file's gutter marks, one per line, by how long ago the line
/// last changed: five set steps (the same age reads the same in every
/// file), and lines not committed yet in the "changed" color. Static: the
/// caret moving changes nothing.
pub fn age_marks(ws: Ws) -> Vec<nsh_base::EditorDecoration> {
    if !ws.shell.line_age.get() {
        return Vec::new();
    }
    let Some(blame) = ws
        .blame
        .blamed
        .with(|b| match b.as_ref().map(|b| &b.lines) {
            Some(Lines::Read(blame)) => Some(blame.clone()),
            _ => None,
        })
    else {
        return Vec::new();
    };
    const DAY: i64 = 24 * 60 * 60;
    let now = now();
    let class = |commit: &BlameCommit| -> &'static str {
        if commit.uncommitted() {
            return "bg-yellow";
        }
        match now - commit.time {
            age if age <= 7 * DAY => "bg-primary",
            age if age <= 30 * DAY => "bg-primary/70",
            age if age <= 183 * DAY => "bg-primary/45",
            age if age <= 730 * DAY => "bg-primary/25",
            _ => "bg-primary/12",
        }
    };
    blame
        .lines
        .iter()
        .enumerate()
        .filter_map(|(line, &id)| {
            let commit = blame.commits.get(id as usize)?;
            let at = nsh_base::EditorPosition::new(line as u32, 0);
            let mut mark = nsh_base::EditorGutterMark::default();
            mark.class = Some(class(commit).into());
            let mut decoration = nsh_base::EditorDecoration::default();
            decoration.range = nsh_base::EditorRange::new(at, at);
            decoration.gutter = Some(mark);
            Some(decoration)
        })
        .collect()
}

/// "Ada · 3d ago · Fix the retry · a1b2c3d", which opens the commit.
fn commit_link(
    ws: Ws,
    blamed: &Blamed,
    commit: &BlameCommit,
    line: Option<usize>,
    now: i64,
) -> View {
    let (repo, hash, subject, file) = (
        blamed.repo.clone(),
        commit.hash.clone(),
        commit.summary.clone(),
        if commit.path.is_empty() {
            blamed.rel.clone()
        } else {
            commit.path.clone()
        },
    );
    let from = blamed.path.clone();
    let hint = format!(
        "{}\n{} · {}\n{}\nShow what this commit changed in the file",
        commit.summary,
        commit.author,
        full_date(commit.time),
        commit.hash
    );
    link(
        &commit.author,
        commit.time,
        &commit.summary,
        &commit.hash,
        now,
        move || {
            ws.open_file_commit(
                repo.clone(),
                hash.clone(),
                subject.clone(),
                file.clone(),
                Some((from.clone(), line)),
            )
        },
        hint,
    )
}

/// A row that opens a commit, with its hint.
fn pressable(press: impl Fn() + 'static, hint: String) -> View {
    tip(
        view()
            .role(AccessibilityRole::Button)
            .flex_row()
            .items_center()
            .min_w(px(0.0))
            .gap_1p5()
            .px_1()
            .rounded(px(4.0))
            .cursor(Cursor::Pointer)
            .hover(|s| s.bg(c("hover")))
            .on_press(press),
        hint,
    )
}

fn quiet(words: String) -> Text {
    text(words)
        .flex_none()
        .text_xs()
        .text_color(c("muted-foreground"))
}

/// An author's name: in full up to a point, then cut short.
fn author_name(author: &str) -> Text {
    one_line(author.to_string())
        .flex_none()
        .max_w(px(180.0))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(c("foreground"))
}

/// A commit's author, age, subject and short hash, in a row that opens
/// it. Short of room the subject gives way, not the name or the age.
fn link(
    author: &str,
    time: i64,
    subject: &str,
    hash: &str,
    now: i64,
    press: impl Fn() + 'static,
    hint: String,
) -> View {
    pressable(press, hint)
        .flex_shrink(1.0)
        .child(author_name(author))
        .child(quiet("·".into()))
        .child(quiet(relative_time(time, now)))
        .child(quiet("·".into()))
        .child(
            one_line(subject.to_string())
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .text_xs()
                .text_color(c("muted-foreground")),
        )
        .child(
            text(super::short(hash).to_string())
                .flex_none()
                .text_xs()
                .font_family(super::kit::mono())
                .text_color(c("muted-foreground")),
        )
}

/// When the file itself last changed, and by whom.
fn file_change(ws: Ws, blamed: &Blamed, now: i64) -> Option<View> {
    let last = blamed.last.clone()??;
    let commit = &last.commit;
    let (repo, hash, subject, file) = (
        blamed.repo.clone(),
        commit.hash.clone(),
        commit.subject.clone(),
        last.path.clone(),
    );
    let from = blamed.path.clone();
    let hint = format!(
        "The file last changed in:\n{}\n{} · {}\n{}\nShow what this commit changed in the file",
        commit.subject,
        commit.author,
        full_date(commit.timestamp),
        commit.hash
    );
    // "File changed 3d ago by Ada": the commit's subject is in the hint.
    Some(
        pressable(
            move || {
                // Where the caret is now, not when the bar was drawn.
                let line = ws
                    .editing
                    .with_untracked(|e| e.as_ref().is_some_and(|e| e.look == Look::Text))
                    .then(|| ws.blame.caret.get_untracked() as usize);
                ws.open_file_commit(
                    repo.clone(),
                    hash.clone(),
                    subject.clone(),
                    file.clone(),
                    Some((from.clone(), line)),
                )
            },
            hint,
        )
        .flex_none()
        .gap_1()
        .child(quiet(format!(
            "File changed {} by",
            relative_time(commit.timestamp, now)
        )))
        .child(author_name(&commit.author))
        .test_id("blame-file"),
    )
}
