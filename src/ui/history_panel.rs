//! The History tab, plus the title-bar and main-pane controls that act on a
//! repository as a whole: branches, going back to a commit, and syncing.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::icons::Icons;
use super::workspace::{BranchPromptKind, SyncKind, Workspace};
use super::{chip, copy_text, divider, empty_state};
use crate::app::{Shown, relative_time};
use crate::git;
use crate::git::branch::ResetMode;
use crate::git::log::Commit;

fn short(hash: &str) -> &str {
    &hash[..hash.len().min(7)]
}

/// How a decoration from `git log` reads: its name, and the color that
/// says what it is.
fn ref_style(name: &str, cx: &App) -> (String, Hsla) {
    let theme = cx.theme();
    if let Some(branch) = name.strip_prefix("HEAD -> ") {
        (branch.to_string(), theme.list_active_border)
    } else if name == "HEAD" {
        ("HEAD".to_string(), theme.list_active_border)
    } else if let Some(tag) = name.strip_prefix("tag: ") {
        (tag.to_string(), theme.yellow)
    } else if name.contains('/') {
        (name.to_string(), theme.muted_foreground)
    } else {
        (name.to_string(), theme.cyan)
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Height of one commit in the history list.
const COMMIT_ROW: Pixels = px(48.);

impl Workspace {
    pub(super) fn render_history(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(repo) = self.active_repo() else {
            return empty_state(
                Icons::GitCommitVertical,
                "No history to show",
                Some("Open a folder that holds a git repository.".into()),
                cx,
            );
        };
        let now = now();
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
                    h_flex().px_2().pb_1().child(
                        Button::new("history-repo")
                            .ghost()
                            .small()
                            .icon(Icons::FolderGit2)
                            .label(repo.name.clone())
                            .dropdown_caret(true)
                            .dropdown_menu(move |mut menu, _, _| {
                                menu = menu.label("Repositories");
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
                this.child(empty_state(
                    Icons::GitCommitVertical,
                    "No commits yet",
                    Some("Commits show up here once you make the first one.".into()),
                    cx,
                ))
            })
            .when(!self.history.is_empty(), |this| {
                let count = self.history.len();
                this.child(
                    uniform_list(
                        "history-list",
                        count,
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .filter_map(|ix| {
                                    let commit = this.history.get(ix)?;
                                    let last = ix + 1 == this.history.len() && !this.history_more;
                                    Some(this.render_commit_row(ix, commit, last, now, cx))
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
                    h_flex()
                        .flex_none()
                        .p_2()
                        .border_t_1()
                        .border_color(cx.theme().sidebar_border)
                        .justify_center()
                        .child(
                            Button::new("history-more")
                                .ghost()
                                .small()
                                .icon(IconName::ChevronDown)
                                .label("Load Older Commits")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.load_history(true, cx)),
                                ),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_commit_row(
        &self,
        ix: usize,
        commit: &Commit,
        last: bool,
        now: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace = cx.entity().downgrade();
        let theme = cx.theme();
        let repo = self.active_repo().map(|repo| repo.path.clone());
        let selected = matches!(
            &self.shown,
            Some(Shown::Commit { repo: shown_repo, hash, .. })
                if *hash == commit.hash && Some(shown_repo) == repo.as_ref()
        );
        let target = repo.clone().map(|repo| Shown::Commit {
            repo,
            hash: commit.hash.clone(),
            subject: commit.subject.clone(),
        });
        let head = commit
            .refs
            .iter()
            .any(|name| name == "HEAD" || name.starts_with("HEAD -> "));
        let accent = theme.list_active_border;
        // The line through every dot, broken off past the first and last.
        let line = div()
            .absolute()
            .left(px(19.))
            .w(px(2.))
            .bg(theme.border)
            .when(ix == 0, |this| this.top(COMMIT_ROW / 2.))
            .when(ix > 0, |this| this.top_0())
            .when(last, |this| this.h(COMMIT_ROW / 2.))
            .when(!last, |this| this.bottom_0());
        let dot = div()
            .absolute()
            .left(px(15.))
            .top(COMMIT_ROW / 2. - px(5.))
            .size(px(10.))
            .rounded_full()
            .border_2()
            .border_color(if head { accent } else { theme.muted_foreground })
            .bg(if head { accent } else { theme.sidebar });

        let menu = repo.map(|repo| commit_menu(workspace, repo, commit.clone()));
        let row = h_flex()
            .id(("commit", ix))
            .test_support()
            .relative()
            .h(COMMIT_ROW)
            .w_full()
            .pl(px(34.))
            .pr_3()
            .cursor_pointer()
            .map(|this| super::selected_row(this, selected, cx))
            .when(!selected, |this| {
                this.hover(|this| this.bg(theme.list_hover))
            })
            .child(line)
            .child(dot)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .when(selected || head, |this| {
                                        this.font_weight(FontWeight::MEDIUM)
                                    })
                                    .child(commit.subject.clone()),
                            )
                            .children(commit.refs.iter().take(2).map(|name| {
                                let (name, color) = ref_style(name, cx);
                                chip(name, color)
                            }))
                            .when(commit.refs.len() > 2, |this| {
                                this.child(chip(
                                    format!("+{}", commit.refs.len() - 2),
                                    theme.muted_foreground,
                                ))
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(commit.short_hash.clone()),
                            )
                            .child(div().min_w_0().truncate().child(format!(
                                "{} · {}",
                                commit.author,
                                relative_time(commit.timestamp, now)
                            ))),
                    ),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(target) = target.clone() {
                    this.open(target, window, cx);
                }
            }));
        match menu {
            Some(menu) => row.context_menu(menu).into_any_element(),
            None => row.into_any_element(),
        }
    }

    pub(super) fn checkout_commit(&mut self, repo: PathBuf, hash: String, cx: &mut Context<Self>) {
        self.run_git(cx, move || git::branch::checkout_detached(&repo, &hash));
    }

    pub(super) fn branch_from_commit(
        &mut self,
        repo: PathBuf,
        hash: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_repo(repo, cx);
        self.begin_branch_prompt(BranchPromptKind::Create { start: Some(hash) }, window, cx);
    }

    /// The shown commit's message and actions, above its diff.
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
        let details = self
            .history
            .iter()
            .find(|commit| commit.hash == *hash)
            .map(|commit| {
                format!(
                    "{} · {}",
                    commit.author,
                    relative_time(commit.timestamp, now())
                )
            });
        let checkout = (repo.clone(), hash.clone());
        let branch_from = (repo.clone(), hash.clone());
        let soft = (repo.clone(), hash.clone());
        let hard = (repo.clone(), hash.clone());
        let copied = hash.clone();

        Some(
            h_flex()
                .flex_none()
                .px_3()
                .py_2()
                .gap_3()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.sidebar)
                .child(
                    div()
                        .flex_none()
                        .p_1p5()
                        .rounded(theme.radius)
                        .bg(theme.list_active)
                        .child(
                            Icon::new(Icons::GitCommitHorizontal)
                                .small()
                                .text_color(theme.list_active_border),
                        ),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(subject.clone()),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(
                                    Button::new("copy-hash")
                                        .ghost()
                                        .xsmall()
                                        .compact()
                                        .icon(IconName::Copy)
                                        .label(short(hash).to_string())
                                        .tooltip("Copy Full Hash")
                                        .on_click(move |_, _, cx| copy_text(copied.clone(), cx)),
                                )
                                .children(
                                    details
                                        .map(|details| div().min_w_0().truncate().child(details)),
                                ),
                        ),
                )
                .child(
                    Button::new("checkout-commit")
                        .small()
                        .outline()
                        .label("Check Out")
                        .tooltip("Put the files back to this commit, on no branch")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let (repo, hash) = checkout.clone();
                            this.checkout_commit(repo, hash, cx);
                        })),
                )
                .child(
                    Button::new("branch-from-commit")
                        .small()
                        .outline()
                        .icon(Icons::GitBranchPlus)
                        .label("New Branch…")
                        .tooltip("Start a branch at this commit")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let (repo, hash) = branch_from.clone();
                            this.branch_from_commit(repo, hash, window, cx);
                        })),
                )
                .child(divider(cx))
                .child(
                    Button::new("reset-soft")
                        .small()
                        .ghost()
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
                        .outline()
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
        let icon = match prompt.kind {
            BranchPromptKind::Create { .. } => Icons::GitBranchPlus,
            BranchPromptKind::Rename { .. } => Icons::Pencil,
        };
        Some(
            h_flex()
                .flex_none()
                .m_2()
                .mb_0()
                .pl_3()
                .pr_1p5()
                .py_1p5()
                .gap_2()
                .rounded(theme.radius)
                .bg(theme.list_active)
                .border_1()
                .border_color(theme.list_active_border.opacity(0.45))
                .child(Icon::new(icon).small().text_color(theme.list_active_border))
                .child(
                    div()
                        .flex_none()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
                .child(div().flex_1().child(Input::new(&self.branch_input).small()))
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
                .child(
                    Button::new("submit-branch")
                        .primary()
                        .small()
                        .label(confirm)
                        .on_click(cx.listener(|this, _, _, cx| this.submit_branch_prompt(cx))),
                )
                .into_any_element(),
        )
    }

    /// The active repository's branch, opening the list of branches.
    pub(super) fn render_branch_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let repo = self.active_repo()?;
        let theme = cx.theme();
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
                .icon(Icon::new(Icons::GitBranch).text_color(theme.muted_foreground))
                .label(label)
                .dropdown_caret(true)
                .tooltip("Switch Branch")
                .dropdown_menu(move |mut menu, window, cx| {
                    if !branches.is_empty() {
                        menu = menu.label("Branches");
                    }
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
                    menu = menu.item(
                        PopupMenuItem::new("New Branch…")
                            .icon(Icons::GitBranchPlus)
                            .on_click(move |_, window, cx| {
                                creator
                                    .update(cx, |this, cx| {
                                        this.begin_branch_prompt(
                                            BranchPromptKind::Create { start: None },
                                            window,
                                            cx,
                                        )
                                    })
                                    .ok();
                            }),
                    );
                    if let Some(current) = branches.iter().find(|branch| branch.current) {
                        let (renamer, old) = (workspace.clone(), current.name.clone());
                        menu = menu.item(
                            PopupMenuItem::new("Rename Current Branch…")
                                .icon(Icons::Pencil)
                                .on_click(move |_, window, cx| {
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
                                }),
                        );
                    }
                    // The checked-out branch cannot be deleted, so it is not offered.
                    let others: Vec<_> = branches
                        .iter()
                        .filter(|branch| !branch.current)
                        .map(|branch| branch.name.clone())
                        .collect();
                    if !others.is_empty() {
                        let (workspace, repo) = (workspace.clone(), path.clone());
                        menu = menu.submenu_with_icon(
                            Some(Icons::Trash.into()),
                            "Delete Branch",
                            window,
                            cx,
                            move |mut menu, _, _| {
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
                            },
                        );
                    }
                    menu
                })
                .into_any_element(),
        )
    }

    /// Fetch, Pull and Push for the active repository; none without a
    /// remote. Pull and Push stand out when there is something to move.
    pub(super) fn render_sync_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(repo) = self.active_repo() else {
            return Vec::new();
        };
        if repo.remotes.is_empty() {
            return Vec::new();
        }
        let status = &repo.status;
        let busy = self.syncing.is_some();
        let button = |kind: SyncKind, id: &'static str, icon: Icons, count: u32| {
            let label = match (kind, count) {
                (SyncKind::Fetch, _) => None,
                (SyncKind::Pull, 0) => Some("Pull".to_string()),
                (SyncKind::Push, 0) => Some("Push".to_string()),
                (SyncKind::Pull, n) => Some(format!("Pull {n}")),
                (_, n) => Some(format!("Push {n}")),
            };
            let tooltip = match kind {
                SyncKind::Fetch => "Fetch from the remote (⌘⇧F)",
                SyncKind::Pull => "Pull, fast-forward only (⌘⇧L)",
                SyncKind::Push => "Push the current branch (⌘⇧P)",
            };
            Button::new(id)
                .small()
                .icon(icon)
                .map(|this| {
                    if count > 0 {
                        this.primary()
                    } else {
                        this.ghost()
                    }
                })
                .when_some(label, |this, label| this.label(label))
                .loading(self.syncing == Some(kind))
                .disabled(busy)
                .tooltip(tooltip)
                .on_click(cx.listener(move |this, _, _, cx| this.sync(kind, cx)))
                .into_any_element()
        };
        vec![
            button(SyncKind::Fetch, "fetch", Icons::RefreshCw, 0),
            button(
                SyncKind::Pull,
                "pull",
                Icons::ArrowDownToLine,
                status.behind,
            ),
            button(SyncKind::Push, "push", Icons::ArrowUpFromLine, status.ahead),
        ]
    }
}

/// The right-click menu of a commit in the history.
fn commit_menu(
    workspace: WeakEntity<Workspace>,
    repo: PathBuf,
    commit: Commit,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        let act = |f: fn(&mut Workspace, PathBuf, String, &mut Window, &mut Context<Workspace>)| {
            let (workspace, repo, hash) = (workspace.clone(), repo.clone(), commit.hash.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                workspace
                    .update(cx, |this, cx| {
                        f(this, repo.clone(), hash.clone(), window, cx)
                    })
                    .ok();
            }
        };
        let (hash, subject) = (commit.hash.clone(), commit.subject.clone());
        menu.item(
            PopupMenuItem::new("Check Out")
                .icon(Icons::GitCommitHorizontal)
                .on_click(act(|this, repo, hash, _, cx| {
                    this.checkout_commit(repo, hash, cx)
                })),
        )
        .item(
            PopupMenuItem::new("New Branch from Here…")
                .icon(Icons::GitBranchPlus)
                .on_click(act(|this, repo, hash, window, cx| {
                    this.branch_from_commit(repo, hash, window, cx)
                })),
        )
        .separator()
        .item(
            PopupMenuItem::new("Soft Reset to Here")
                .icon(IconName::Undo2)
                .on_click(act(|this, repo, hash, window, cx| {
                    this.reset_to(repo, hash, ResetMode::Soft, window, cx)
                })),
        )
        .item(
            PopupMenuItem::new("Hard Reset to Here…")
                .icon(IconName::TriangleAlert)
                .on_click(act(|this, repo, hash, window, cx| {
                    this.reset_to(repo, hash, ResetMode::Hard, window, cx)
                })),
        )
        .separator()
        .item(
            PopupMenuItem::new("Copy Hash")
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| copy_text(hash.clone(), cx)),
        )
        .item(
            PopupMenuItem::new("Copy Message")
                .on_click(move |_, _, cx| copy_text(subject.clone(), cx)),
        )
    }
}
