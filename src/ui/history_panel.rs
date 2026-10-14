//! The History tab, plus the title-bar and main-pane controls that act on a
//! repository as a whole: branches, going back to a commit, and syncing.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::hint;
use super::workspace::{BranchPromptKind, SyncKind, Workspace};
use crate::app::{Shown, relative_time};
use crate::git;
use crate::git::branch::ResetMode;
use crate::git::log::Commit;

fn short(hash: &str) -> &str {
    &hash[..hash.len().min(7)]
}

impl Workspace {
    pub(super) fn render_history(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(repo) = self.active_repo() else {
            return hint("No git repository to show history for.", cx);
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or(0);
        let repo_path = repo.path.clone();

        v_flex()
            .flex_1()
            .min_h_0()
            // With several repositories, say whose history this is and let
            // the user pick another.
            .when(self.repos.len() > 1, |this| {
                let workspace = cx.entity().downgrade();
                let repos: Vec<_> = self
                    .repos
                    .iter()
                    .map(|repo| (repo.name.clone(), repo.path.clone()))
                    .collect();
                let active = repo_path.clone();
                this.child(
                    h_flex().px_2().pt_2().child(
                        Button::new("history-repo")
                            .ghost()
                            .small()
                            .label(repo.name.clone())
                            .dropdown_caret(true)
                            .dropdown_menu(move |mut menu, _, _| {
                                for (name, path) in &repos {
                                    let (workspace, target) = (workspace.clone(), path.clone());
                                    menu = menu.item(
                                        PopupMenuItem::new(name.clone())
                                            .checked(*path == active)
                                            .on_click(move |_, _, cx| {
                                                let target = target.clone();
                                                workspace
                                                    .update(cx, |this, cx| {
                                                        this.set_active_repo(target, cx)
                                                    })
                                                    .ok();
                                            }),
                                    );
                                }
                                menu
                            }),
                    ),
                )
            })
            .when(self.history.is_empty(), |this| {
                this.child(hint("No commits yet.", cx))
            })
            .when(!self.history.is_empty(), |this| {
                this.child(
                    uniform_list(
                        "history-list",
                        self.history.len(),
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .filter_map(|ix| {
                                    let commit = this.history.get(ix)?;
                                    Some(this.render_commit_row(ix, commit, now, cx))
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .flex_1()
                    .min_h_0(),
                )
            })
            .when(self.history_more, |this| {
                this.child(
                    h_flex().flex_none().p_2().justify_center().child(
                        Button::new("history-more")
                            .ghost()
                            .small()
                            .label("Load Older Commits")
                            .on_click(cx.listener(|this, _, _, cx| this.load_history(true, cx))),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_commit_row(
        &self,
        ix: usize,
        commit: &Commit,
        now: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let repo = self.active_repo().map(|repo| repo.path.clone());
        let selected = matches!(
            &self.shown,
            Some(Shown::Commit { repo: shown_repo, hash, .. })
                if *hash == commit.hash && Some(shown_repo) == repo.as_ref()
        );
        let target = repo.map(|repo| Shown::Commit {
            repo,
            hash: commit.hash.clone(),
            subject: commit.subject.clone(),
        });

        v_flex()
            .id(("commit", ix))
            .test_support()
            .px_3()
            .w_full()
            .h(px(44.))
            .justify_center()
            .cursor_pointer()
            .when(selected, |this| this.bg(theme.list_active))
            .when(!selected, |this| {
                this.hover(|this| this.bg(theme.list_hover))
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(commit.subject.clone()),
                    )
                    .children(commit.refs.iter().map(|name| {
                        div()
                            .flex_none()
                            .px_1()
                            .rounded_sm()
                            .bg(theme.secondary)
                            .text_xs()
                            .text_color(theme.secondary_foreground)
                            .child(name.trim_start_matches("HEAD -> ").to_string())
                    })),
            )
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "{} · {} · {}",
                        commit.short_hash,
                        commit.author,
                        relative_time(commit.timestamp, now)
                    )),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(target) = target.clone() {
                    this.open(target, window, cx);
                }
            }))
            .into_any_element()
    }

    /// Actions on the commit shown in the main pane.
    pub(super) fn render_commit_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Some(Shown::Commit {
            repo,
            hash,
            subject,
        }) = &self.shown
        else {
            return None;
        };
        let theme = cx.theme();
        let checkout = (repo.clone(), hash.clone());
        let branch_from = (repo.clone(), hash.clone());
        let soft = (repo.clone(), hash.clone());
        let hard = (repo.clone(), hash.clone());

        Some(
            h_flex()
                .flex_none()
                .px_3()
                .py_1()
                .gap_2()
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(short(hash).to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .child(subject.clone()),
                )
                .child(
                    Button::new("checkout-commit")
                        .small()
                        .label("Check Out")
                        .tooltip("Put the files back to this commit, on no branch")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let (repo, hash) = checkout.clone();
                            this.run_git(cx, move || git::branch::checkout_detached(&repo, &hash));
                        })),
                )
                .child(
                    Button::new("branch-from-commit")
                        .small()
                        .label("New Branch…")
                        .tooltip("Start a branch at this commit")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let (repo, hash) = branch_from.clone();
                            this.set_active_repo(repo, cx);
                            this.begin_branch_prompt(
                                BranchPromptKind::Create { start: Some(hash) },
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("reset-soft")
                        .small()
                        .label("Soft Reset")
                        .tooltip("Move the branch here and keep later changes staged")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let (repo, hash) = soft.clone();
                            this.reset_to(repo, hash, ResetMode::Soft, window, cx);
                        })),
                )
                .child(
                    Button::new("reset-hard")
                        .small()
                        .danger()
                        .label("Hard Reset")
                        .tooltip("Move the branch here and discard all later changes")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let (repo, hash) = hard.clone();
                            this.reset_to(repo, hash, ResetMode::Hard, window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// The name field shown while a branch is being created or renamed.
    pub(super) fn render_branch_prompt_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let prompt = self.branch_prompt.as_ref()?;
        let theme = cx.theme();
        let (title, confirm) = match &prompt.kind {
            BranchPromptKind::Create { start: Some(hash) } => {
                (format!("New branch at {}", short(hash)), "Create Branch")
            }
            BranchPromptKind::Create { start: None } => ("New branch".to_string(), "Create Branch"),
            BranchPromptKind::Rename { old } => (format!("Rename “{old}” to"), "Rename Branch"),
        };
        Some(
            h_flex()
                .flex_none()
                .px_3()
                .py_1()
                .gap_2()
                .border_b_1()
                .border_color(theme.border)
                .child(div().flex_none().text_sm().child(title))
                .child(div().flex_1().child(Input::new(&self.branch_input).small()))
                .child(
                    Button::new("submit-branch")
                        .primary()
                        .small()
                        .label(confirm)
                        .on_click(cx.listener(|this, _, _, cx| this.submit_branch_prompt(cx))),
                )
                .child(
                    Button::new("cancel-branch")
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.branch_prompt = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// The active repository's branch, opening the list of branches.
    pub(super) fn render_branch_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let repo = self.active_repo()?;
        let status = &repo.status;
        let label = match (&status.branch, &status.head) {
            (Some(branch), _) => branch.clone(),
            (None, Some(head)) => format!("detached {}", short(head)),
            (None, None) => "no commits".to_string(),
        };
        let label = if self.repos.len() > 1 {
            format!("{} · {label}", repo.name)
        } else {
            label
        };
        let branches = repo.branches.clone();
        let path = repo.path.clone();
        let workspace = cx.entity().downgrade();

        Some(
            Button::new("branch-menu")
                .ghost()
                .small()
                .label(label)
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, window, cx| {
                    for branch in &branches {
                        let (workspace, repo) = (workspace.clone(), path.clone());
                        let name = branch.name.clone();
                        menu = menu.item(
                            PopupMenuItem::new(branch.name.clone())
                                .checked(branch.current)
                                .on_click(move |_, _, cx| {
                                    let (repo, name) = (repo.clone(), name.clone());
                                    workspace
                                        .update(cx, |this, cx| {
                                            this.run_git(cx, move || {
                                                git::branch::switch(&repo, &name)
                                            })
                                        })
                                        .ok();
                                }),
                        );
                    }
                    if !branches.is_empty() {
                        menu = menu.separator();
                    }
                    let creator = workspace.clone();
                    menu = menu.item(PopupMenuItem::new("New Branch…").on_click(
                        move |_, window, cx| {
                            creator
                                .update(cx, |this, cx| {
                                    this.begin_branch_prompt(
                                        BranchPromptKind::Create { start: None },
                                        window,
                                        cx,
                                    )
                                })
                                .ok();
                        },
                    ));
                    if let Some(current) = branches.iter().find(|branch| branch.current) {
                        let (renamer, old) = (workspace.clone(), current.name.clone());
                        menu = menu.item(PopupMenuItem::new("Rename Current Branch…").on_click(
                            move |_, window, cx| {
                                let old = old.clone();
                                renamer
                                    .update(cx, |this, cx| {
                                        this.begin_branch_prompt(
                                            BranchPromptKind::Rename { old },
                                            window,
                                            cx,
                                        )
                                    })
                                    .ok();
                            },
                        ));
                    }
                    // The checked-out branch cannot be deleted, so it is not offered.
                    let others: Vec<_> = branches
                        .iter()
                        .filter(|branch| !branch.current)
                        .map(|branch| branch.name.clone())
                        .collect();
                    if !others.is_empty() {
                        let (workspace, repo) = (workspace.clone(), path.clone());
                        menu = menu.submenu("Delete Branch", window, cx, move |mut menu, _, _| {
                            for name in &others {
                                let (workspace, repo) = (workspace.clone(), repo.clone());
                                let name = name.clone();
                                menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                                    move |_, _, cx| {
                                        let (repo, name) = (repo.clone(), name.clone());
                                        workspace
                                            .update(cx, |this, cx| {
                                                this.run_git(cx, move || {
                                                    git::branch::delete(&repo, &name)
                                                })
                                            })
                                            .ok();
                                    },
                                ));
                            }
                            menu
                        });
                    }
                    menu
                })
                .into_any_element(),
        )
    }

    /// Fetch, Pull and Push for the active repository.
    pub(super) fn render_sync_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(repo) = self.active_repo() else {
            return Vec::new();
        };
        let status = &repo.status;
        let no_remote = repo.remotes.is_empty();
        let count = |label: &str, arrow: &str, n: u32| match n {
            0 => label.to_string(),
            n => format!("{label} {arrow}{n}"),
        };
        [
            (SyncKind::Fetch, "fetch", "Fetch".to_string()),
            (SyncKind::Pull, "pull", count("Pull", "↓", status.behind)),
            (SyncKind::Push, "push", count("Push", "↑", status.ahead)),
        ]
        .into_iter()
        .map(|(kind, id, label)| {
            Button::new(id)
                .ghost()
                .small()
                .label(label)
                .loading(self.syncing == Some(kind))
                .disabled(self.syncing.is_some() || no_remote)
                .when(no_remote, |this| this.tooltip("Add a remote first"))
                .on_click(cx.listener(move |this, _, _, cx| this.sync(kind, cx)))
                .into_any_element()
        })
        .collect()
    }
}
