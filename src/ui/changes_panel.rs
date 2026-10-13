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

impl Workspace {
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
        v_flex()
            .pb_2()
            .children(
                self.repos
                    .iter()
                    .enumerate()
                    .map(|(ix, repo)| self.render_repo(ix, repo, cx))
                    .collect::<Vec<_>>(),
            )
            .into_any_element()
    }

    fn render_repo(&self, ix: usize, repo: &Repo, cx: &mut Context<Self>) -> AnyElement {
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
        let staged: Vec<_> = status.entries.iter().filter(|e| e.staged.is_some()).collect();
        let unstaged: Vec<_> = status
            .entries
            .iter()
            .filter(|e| e.unstaged.is_some())
            .collect();
        // With one repository there is nothing to tell apart.
        let active = self.repos.len() > 1
            && self.active_repo().is_some_and(|active| active.path == repo.path);
        let path = repo.path.clone();
        let stage_all_path = repo.path.clone();
        let unstage_all_path = repo.path.clone();

        v_flex()
            .child(
                h_flex()
                    .id(("repo", ix))
                    .test_support()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .gap_2()
                    .cursor_pointer()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(active, |this| this.text_color(theme.primary))
                            .child(repo.name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("{branch}{sync}")),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_active_repo(path.clone(), cx);
                    })),
            )
            .when_some(repo.error.clone(), |this, error| {
                this.child(div().px_3().text_xs().text_color(theme.danger).child(error))
            })
            .when(
                repo.error.is_none() && staged.is_empty() && unstaged.is_empty(),
                |this| {
                    this.child(
                        div()
                            .px_3()
                            .py_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("No changes"),
                    )
                },
            )
            .when(!staged.is_empty(), |this| {
                this.child(section_header(
                    format!("Staged ({})", staged.len()),
                    Button::new(("unstage-all", ix))
                        .ghost()
                        .xsmall()
                        .label("Unstage All")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let repo = unstage_all_path.clone();
                            this.run_git(cx, move || git::commit::unstage_all(&repo));
                        })),
                    cx,
                ))
                .children(
                    staged
                        .iter()
                        .enumerate()
                        .map(|(row, entry)| self.render_file(ix, row, repo, entry, true, cx))
                        .collect::<Vec<_>>(),
                )
            })
            .when(!unstaged.is_empty(), |this| {
                this.child(section_header(
                    format!("Changes ({})", unstaged.len()),
                    Button::new(("stage-all", ix))
                        .ghost()
                        .xsmall()
                        .label("Stage All")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let repo = stage_all_path.clone();
                            this.run_git(cx, move || git::commit::stage_all(&repo));
                        })),
                    cx,
                ))
                .children(
                    unstaged
                        .iter()
                        .enumerate()
                        .map(|(row, entry)| self.render_file(ix, row, repo, entry, false, cx))
                        .collect::<Vec<_>>(),
                )
            })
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
        let selected =
            matches!(&self.shown, Some(Shown::Change(shown)) if *shown == selection);
        let kind = if staged { entry.staged } else { entry.unstaged };
        let (letter, color) = match kind {
            _ if entry.conflicted => ("!", theme.danger),
            Some(kind @ (ChangeKind::Added | ChangeKind::Untracked)) => (kind.letter(), theme.green),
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
            .h_6()
            .gap_2()
            .text_sm()
            .cursor_pointer()
            .when(selected, |this| this.bg(theme.list_active))
            .when(!selected, |this| this.hover(|this| this.bg(theme.list_hover)))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(div().flex_none().child(name))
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
            .on_click(cx.listener(move |this, _, _, cx| {
                this.show(Shown::Change(selection.clone()), cx)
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
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_amend(window, cx)
                                })),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("commit")
                                .primary()
                                .small()
                                .label(target)
                                .disabled(!can_commit)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit(window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn section_header(text: String, action: Button, cx: &App) -> impl IntoElement {
    h_flex()
        .pl_3()
        .pr_2()
        .pt_2()
        .pb_1()
        .child(
            div()
                .flex_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(text.to_uppercase()),
        )
        .child(action)
}
