//! The Changes tab: every repository's staged and unstaged files, and the
//! commit box.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::hint;
use super::workspace::Workspace;
use crate::app::{Repo, Selection, Shown};
use crate::git;
use crate::git::status::{ChangeKind, FileEntry};

/// Every line of the list is this tall, which is what lets it be virtualized.
const ROW_HEIGHT: Pixels = px(26.);

/// One line of the Changes list. `repo` indexes `Workspace::repos`; `entry`
/// indexes that repository's status entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangeRow {
    Repo {
        repo: usize,
    },
    Error {
        repo: usize,
    },
    NoChanges,
    Section {
        repo: usize,
        staged: bool,
        count: usize,
    },
    /// `row` is the file's position within its section.
    File {
        repo: usize,
        entry: usize,
        row: usize,
        staged: bool,
    },
}

impl Workspace {
    fn change_rows(&self) -> Vec<ChangeRow> {
        let mut rows = Vec::new();
        for (repo_ix, repo) in self.repos.iter().enumerate() {
            rows.push(ChangeRow::Repo { repo: repo_ix });
            if repo.error.is_some() {
                rows.push(ChangeRow::Error { repo: repo_ix });
                continue;
            }
            let before = rows.len();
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
                rows.extend(
                    files
                        .into_iter()
                        .enumerate()
                        .map(|(row, entry)| ChangeRow::File {
                            repo: repo_ix,
                            entry,
                            row,
                            staged,
                        }),
                );
            }
            if rows.len() == before {
                rows.push(ChangeRow::NoChanges);
            }
        }
        rows
    }

    pub(super) fn render_changes(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.project.is_none() {
            return hint("Add a project folder to see its changes.", cx);
        }
        if self.loading {
            return hint("Looking for repositories…", cx);
        }
        if self.repos.is_empty() {
            return hint("No git repositories in this folder.", cx);
        }
        let rows = self.change_rows();
        uniform_list(
            "changes-list",
            rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                rows[range]
                    .iter()
                    .filter_map(|row| this.render_change_row(*row, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h_0()
        .into_any_element()
    }

    /// `None` only if the row outlived the status it was built from.
    fn render_change_row(&self, row: ChangeRow, cx: &mut Context<Self>) -> Option<AnyElement> {
        let muted = |text: SharedString, color: Hsla| {
            h_flex()
                .h(ROW_HEIGHT)
                .w_full()
                .px_3()
                .text_xs()
                .text_color(color)
                .child(div().truncate().child(text))
                .into_any_element()
        };
        Some(match row {
            ChangeRow::Repo { repo } => self.render_repo_header(repo, self.repos.get(repo)?, cx),
            ChangeRow::Error { repo } => muted(
                self.repos.get(repo)?.error.clone()?.into(),
                cx.theme().danger,
            ),
            ChangeRow::NoChanges => muted("No changes".into(), cx.theme().muted_foreground),
            ChangeRow::Section {
                repo,
                staged,
                count,
            } => self.render_section_header(repo, self.repos.get(repo)?, staged, count, cx),
            ChangeRow::File {
                repo,
                entry,
                row,
                staged,
            } => {
                let repo_ref = self.repos.get(repo)?;
                let entry = repo_ref.status.entries.get(entry)?;
                self.render_file(repo, row, repo_ref, entry, staged, cx)
            }
        })
    }

    fn render_repo_header(&self, ix: usize, repo: &Repo, cx: &mut Context<Self>) -> AnyElement {
        let status = &repo.status;
        let theme = cx.theme();
        let branch = match (&status.branch, &status.head) {
            (Some(branch), _) => branch.clone(),
            (None, Some(head)) => format!("detached {}", &head[..head.len().min(7)]),
            (None, None) => "no commits".into(),
        };
        let mut sync = String::new();
        if status.ahead > 0 {
            sync.push_str(&format!(" ↑{}", status.ahead));
        }
        if status.behind > 0 {
            sync.push_str(&format!(" ↓{}", status.behind));
        }
        // With one repository there is nothing to tell apart.
        let active = self.repos.len() > 1
            && self
                .active_repo()
                .is_some_and(|active| active.path == repo.path);
        let path = repo.path.clone();

        h_flex()
            .id(("repo", ix))
            .test_support()
            .h(ROW_HEIGHT)
            .w_full()
            .px_3()
            .gap_2()
            .cursor_pointer()
            .when(ix > 0, |this| {
                this.border_t_1().border_color(theme.sidebar_border)
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(active, |this| this.text_color(theme.link))
                    .child(repo.name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{branch}{sync}")),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_active_repo(path.clone(), cx);
            }))
            .into_any_element()
    }

    fn render_section_header(
        &self,
        ix: usize,
        repo: &Repo,
        staged: bool,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = repo.path.clone();
        let (title, button) = if staged {
            (
                format!("STAGED ({count})"),
                Button::new(("unstage-all", ix))
                    .label("Unstage All")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let repo = path.clone();
                        this.run_git(cx, move || git::commit::unstage_all(&repo));
                    })),
            )
        } else {
            (
                format!("CHANGES ({count})"),
                Button::new(("stage-all", ix))
                    .label("Stage All")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let repo = path.clone();
                        this.run_git(cx, move || git::commit::stage_all(&repo));
                    })),
            )
        };
        h_flex()
            .h(ROW_HEIGHT)
            .w_full()
            .pl_3()
            .pr_2()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(title),
            )
            .child(button.ghost().xsmall())
            .into_any_element()
    }

    fn render_file(
        &self,
        repo_ix: usize,
        row: usize,
        repo: &Repo,
        entry: &FileEntry,
        staged: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let selection = Selection {
            repo: repo.path.clone(),
            path: entry.path.clone(),
            staged,
        };
        let selected = match &self.shown {
            Some(Shown::Change(shown)) => *shown == selection,
            // The file open in the editor stays marked among its changes.
            Some(Shown::File(path)) => {
                !selection.staged && selection.repo.join(&selection.path) == *path
            }
            _ => false,
        };
        let kind = if staged { entry.staged } else { entry.unstaged };
        let (letter, color) = match kind {
            _ if entry.conflicted => ("!", theme.danger),
            Some(kind @ (ChangeKind::Added | ChangeKind::Untracked)) => {
                (kind.letter(), theme.green)
            }
            Some(kind @ ChangeKind::Deleted) => (kind.letter(), theme.red),
            Some(kind) => (kind.letter(), theme.yellow),
            None => ("", theme.muted_foreground),
        };
        let (dir, name) = match entry.path.rsplit_once('/') {
            Some((dir, name)) => (Some(dir.to_string()), name.to_string()),
            None => (None, entry.path.clone()),
        };
        // Ids read "<what>-<repo>-<s|u>-<row>", e.g. "file-0-u-2".
        let suffix = format!("{repo_ix}-{}-{row}", if staged { "s" } else { "u" });
        let id = |what: &str| ElementId::Name(format!("{what}-{suffix}").into());
        let untracked = kind == Some(ChangeKind::Untracked);
        let (repo_path, file_path) = (repo.path.clone(), entry.path.clone());

        let actions = if staged {
            h_flex().child(
                Button::new(id("unstage"))
                    .ghost()
                    .xsmall()
                    .label("−")
                    .tooltip("Unstage")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let (repo, path) = (repo_path.clone(), file_path.clone());
                        this.run_git(cx, move || git::commit::unstage(&repo, &path));
                    })),
            )
        } else {
            let (discard_repo, discard_path) = (repo_path.clone(), file_path.clone());
            h_flex()
                .child(
                    Button::new(id("discard"))
                        .ghost()
                        .xsmall()
                        .label("↩")
                        .tooltip(if untracked {
                            "Delete File"
                        } else {
                            "Discard Changes"
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.discard(
                                discard_repo.clone(),
                                discard_path.clone(),
                                untracked,
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new(id("stage"))
                        .ghost()
                        .xsmall()
                        .label("+")
                        .tooltip("Stage")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let (repo, path) = (repo_path.clone(), file_path.clone());
                            this.run_git(cx, move || git::commit::stage(&repo, &path));
                        })),
                )
        };

        h_flex()
            .id(id("file"))
            .test_support()
            .px_3()
            .h(ROW_HEIGHT)
            .w_full()
            .gap_2()
            .text_sm()
            .cursor_pointer()
            .when(selected, |this| this.bg(theme.list_active))
            .when(!selected, |this| {
                this.hover(|this| this.bg(theme.list_hover))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .overflow_hidden()
                    .child(div().min_w_0().truncate().child(name))
                    .when_some(dir, |this, dir| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(dir),
                        )
                    }),
            )
            .child(actions)
            .child(
                div()
                    .flex_none()
                    .w_3()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(color)
                    .child(letter),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open(Shown::Change(selection.clone()), window, cx)
            }))
            .into_any_element()
    }

    /// The message field and Commit button for the active repository.
    pub(super) fn render_commit_box(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let repo = self.active_repo()?;
        let theme = cx.theme();
        let staged = repo
            .status
            .entries
            .iter()
            .filter(|entry| entry.staged.is_some())
            .count();
        let target = if self.repos.len() > 1 {
            format!("Commit to {}", repo.name)
        } else {
            "Commit".to_string()
        };
        let can_commit = staged > 0 || self.amend;

        Some(
            v_flex()
                .flex_none()
                .p_2()
                .gap_2()
                .border_t_1()
                .border_color(theme.sidebar_border)
                .child(Textarea::new(&self.commit_input).h(px(72.)))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("amend")
                                .ghost()
                                .small()
                                .label("Amend")
                                .selected(self.amend)
                                .tooltip("Replace the last commit instead of adding one")
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.toggle_amend(window, cx)
                                    }),
                                ),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("commit")
                                .primary()
                                .small()
                                .label(target)
                                .disabled(!can_commit)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.commit(window, cx)),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
