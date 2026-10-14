//! The Changes tab: every repository's staged and unstaged files, and the
//! commit box.

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::icons::Icons;
use super::workspace::Workspace;
use super::{Picked, copy_text, empty_state, pick, row_icon, selected_row, status_badge};
use crate::app::{Repo, Selection, Shown};
use crate::git;
use crate::git::status::{ChangeKind, FileEntry};

/// Every line of the list is this tall, which is what lets it be virtualized.
pub(super) const ROW_HEIGHT: Pixels = px(30.);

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
            // One repository needs no header: the title bar names it.
            if self.repos.len() > 1 {
                rows.push(ChangeRow::Repo { repo: repo_ix });
            }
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
            return self.render_welcome_hint(cx);
        }
        if self.loading {
            return empty_state(Icons::LoaderCircle, "Looking for repositories…", None, cx);
        }
        if self.repos.is_empty() {
            return empty_state(
                Icons::FolderGit2,
                "No git repositories here",
                Some("Files are still browsable from the Files tab.".into()),
                cx,
            );
        }
        let clean = self
            .repos
            .iter()
            .all(|repo| repo.error.is_none() && repo.status.entries.is_empty());
        if clean {
            return empty_state(
                Icons::CircleCheck,
                "Working tree clean",
                Some("Nothing to commit. Changes show up here as you make them.".into()),
                cx,
            );
        }
        let rows = self.change_rows();
        v_flex()
            .flex_1()
            .min_h_0()
            .children(self.render_pick_bar(cx))
            .child(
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
                .pt_1()
                .flex_1()
                .min_h_0(),
            )
            .into_any_element()
    }

    /// The sidebar's prompt to open a first project.
    pub(super) fn render_welcome_hint(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .flex_1()
            .min_h_0()
            .child(empty_state(Icons::FolderOpen, "No project open", None, cx))
            .into_any_element()
    }

    /// A click on a change row: plain opens it, shift and ⌘ pick several
    /// rows of the same section.
    fn click_change(
        &mut self,
        selection: Selection,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let section: Vec<Selection> = self
            .change_selections()
            .into_iter()
            .filter(|row| row.repo == selection.repo && row.staged == selection.staged)
            .collect();
        let picked = pick(
            &mut self.picked,
            &mut self.picked_anchor,
            &section,
            selection.clone(),
            event.modifiers(),
        );
        if picked == Picked::One {
            self.open(Shown::Change(selection), window, cx);
        }
        cx.notify();
    }

    /// Picks every row of the section the selection is in.
    pub(super) fn pick_whole_section(&mut self, cx: &mut Context<Self>) {
        let Some(first) = self
            .picked_anchor
            .clone()
            .or_else(|| self.picked.first().cloned())
        else {
            return;
        };
        self.picked = self
            .change_selections()
            .into_iter()
            .filter(|row| row.repo == first.repo && row.staged == first.staged)
            .collect();
        cx.notify();
    }

    /// The rows an action on `clicked` applies to: the whole selection
    /// when the row is part of one, otherwise the row alone.
    fn acted_on(&self, clicked: &Selection) -> Vec<Selection> {
        if self.picked.len() > 1 && self.picked.contains(clicked) {
            self.picked.clone()
        } else {
            vec![clicked.clone()]
        }
    }

    /// Each row's path, and whether it is an untracked file.
    fn discard_list(&self, rows: &[Selection]) -> Vec<(String, bool)> {
        rows.iter()
            .map(|row| {
                let untracked = self
                    .repos
                    .iter()
                    .filter(|repo| repo.path == row.repo)
                    .flat_map(|repo| &repo.status.entries)
                    .any(|entry| {
                        entry.path == row.path && entry.unstaged == Some(ChangeKind::Untracked)
                    });
                (row.path.clone(), untracked)
            })
            .collect()
    }

    /// Stages (or unstages) `rows`, which all belong to one repository.
    fn set_staged(&mut self, rows: Vec<Selection>, stage: bool, cx: &mut Context<Self>) {
        let Some(repo) = rows.first().map(|row| row.repo.clone()) else {
            return;
        };
        let paths: Vec<String> = rows.into_iter().map(|row| row.path).collect();
        self.picked.clear();
        self.run_git(cx, move || {
            if stage {
                git::commit::stage(&repo, &paths)
            } else {
                git::commit::unstage(&repo, &paths)
            }
        });
    }

    fn discard_rows(&mut self, rows: Vec<Selection>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = rows.first().map(|row| row.repo.clone()) else {
            return;
        };
        let files = self.discard_list(&rows);
        self.discard(repo, files, window, cx);
    }

    /// The actions for several picked changes, above the list.
    fn render_pick_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.picked.len() < 2 {
            return None;
        }
        let theme = cx.theme();
        let rows = self.picked.clone();
        let staged = rows[0].staged;

        let bar = h_flex()
            .flex_none()
            .mx_2()
            .mt_2()
            .mb_1()
            .h(px(36.))
            .pl_3()
            .pr_1()
            .gap_1()
            .rounded(theme.radius)
            .bg(theme.list_active)
            .border_1()
            .border_color(theme.list_active_border.opacity(0.45))
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("{} selected", rows.len())),
            );
        let bar = if staged {
            bar.child(
                Button::new("pick-unstage")
                    .small()
                    .icon(IconName::Minus)
                    .label("Unstage")
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_staged(rows.clone(), false, cx)),
                    ),
            )
        } else {
            let discarded = rows.clone();
            bar.child(
                Button::new("pick-discard")
                    .small()
                    .ghost()
                    .icon(IconName::Undo2)
                    .tooltip("Discard Changes")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.discard_rows(discarded.clone(), window, cx);
                    })),
            )
            .child(
                Button::new("pick-stage")
                    .small()
                    .primary()
                    .icon(IconName::Plus)
                    .label("Stage")
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_staged(rows.clone(), true, cx)),
                    ),
            )
        };
        Some(
            bar.child(
                Button::new("pick-clear")
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .tooltip("Clear Selection (Esc)")
                    .on_click(cx.listener(|this, _, _, cx| this.clear_extra_picks(cx))),
            )
            .into_any_element(),
        )
    }

    /// `None` only if the row outlived the status it was built from.
    fn render_change_row(&self, row: ChangeRow, cx: &mut Context<Self>) -> Option<AnyElement> {
        let note = |icon: Icons, text: SharedString, color: Hsla| {
            h_flex()
                .h(ROW_HEIGHT)
                .w_full()
                .px_3()
                .gap_2()
                .text_xs()
                .text_color(color)
                .child(row_icon(icon, color))
                .child(div().min_w_0().truncate().child(text))
                .into_any_element()
        };
        Some(match row {
            ChangeRow::Repo { repo } => self.render_repo_header(repo, self.repos.get(repo)?, cx),
            ChangeRow::Error { repo } => note(
                Icons::CircleAlert,
                self.repos.get(repo)?.error.clone()?.into(),
                cx.theme().danger,
            ),
            ChangeRow::NoChanges => note(
                Icons::CircleCheck,
                "No changes".into(),
                cx.theme().muted_foreground,
            ),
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
        let active = self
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
            .hover(|this| this.bg(theme.list_hover))
            .child(row_icon(
                Icons::FolderGit2,
                if active {
                    theme.list_active_border
                } else {
                    theme.muted_foreground
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .child(repo.name.clone()),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(
                        Icon::new(Icons::GitBranch)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .child(format!("{branch}{sync}")),
            )
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new("Make this the repository to commit to")
                    .build(window, cx)
            })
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
        let theme = cx.theme();
        let path = repo.path.clone();
        let (title, button) = if staged {
            (
                "Staged",
                Button::new(("unstage-all", ix))
                    .icon(IconName::Minus)
                    .label("Unstage All")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let repo = path.clone();
                        this.picked.clear();
                        this.run_git(cx, move || git::commit::unstage_all(&repo));
                    })),
            )
        } else {
            (
                "Changes",
                Button::new(("stage-all", ix))
                    .icon(IconName::Plus)
                    .label("Stage All")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let repo = path.clone();
                        this.picked.clear();
                        this.run_git(cx, move || git::commit::stage_all(&repo));
                    })),
            )
        };
        h_flex()
            .h(ROW_HEIGHT)
            .w_full()
            .pl_3()
            .pr_1p5()
            .gap_1p5()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(title),
            )
            .child(
                div()
                    .px_1p5()
                    .rounded_full()
                    .bg(theme.muted)
                    .text_size(px(10.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(count.to_string()),
            )
            .child(div().flex_1())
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
        let workspace = cx.entity().downgrade();
        let theme = cx.theme();
        let selection = Selection {
            repo: repo.path.clone(),
            path: entry.path.clone(),
            staged,
        };
        let open = match &self.shown {
            Some(Shown::Change(shown)) => *shown == selection,
            // The file open in the editor stays marked among its changes.
            Some(Shown::File(path)) => {
                !selection.staged && selection.repo.join(&selection.path) == *path
            }
            _ => false,
        };
        let selected = open || self.picked.contains(&selection);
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

        let actions = if staged {
            let unstaged = selection.clone();
            h_flex().child(
                Button::new(id("unstage"))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Minus)
                    .tooltip("Unstage")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_staged(vec![unstaged.clone()], false, cx)
                    })),
            )
        } else {
            let (discarded, stagee) = (selection.clone(), selection.clone());
            h_flex()
                .child(
                    Button::new(id("discard"))
                        .ghost()
                        .xsmall()
                        .icon(if untracked {
                            Icons::Trash.into()
                        } else {
                            Icon::from(IconName::Undo2)
                        })
                        .tooltip(if untracked {
                            "Delete File"
                        } else {
                            "Discard Changes"
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.discard_rows(vec![discarded.clone()], window, cx);
                        })),
                )
                .child(
                    Button::new(id("stage"))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Plus)
                        .tooltip("Stage")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_staged(vec![stagee.clone()], true, cx)
                        })),
                )
        };

        let clicked = selection.clone();
        let menu = change_menu(workspace, selection.clone(), untracked);
        h_flex()
            .id(id("file"))
            .test_support()
            .group("change-row")
            .pl(px(10.))
            .pr_1p5()
            .h(ROW_HEIGHT)
            .w_full()
            .gap_2()
            .text_sm()
            .cursor_pointer()
            .map(|this| selected_row(this, selected, cx))
            .when(!selected, |this| {
                this.hover(|this| this.bg(theme.list_hover))
            })
            .child(status_badge(letter, color))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .overflow_hidden()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .when(open, |this| this.font_weight(FontWeight::MEDIUM))
                            .when(kind == Some(ChangeKind::Deleted), |this| {
                                this.line_through().text_color(theme.muted_foreground)
                            })
                            .child(name),
                    )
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
            // Row buttons show on hover and on picked rows, leaving the rest
            // of the width to long names.
            .child(
                actions
                    .flex_none()
                    .gap_0p5()
                    .when(!selected, |this| this.opacity(0.))
                    .group_hover("change-row", |this| this.opacity(1.)),
            )
            .on_click(cx.listener(move |this, event, window, cx| {
                this.click_change(clicked.clone(), event, window, cx)
            }))
            .context_menu(menu)
            .into_any_element()
    }
}

/// The right-click menu of a change row. It acts on every picked row when the
/// clicked one is among them.
fn change_menu(
    workspace: WeakEntity<Workspace>,
    selection: Selection,
    untracked: bool,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |mut menu, _, cx| {
        let Some(this) = workspace.upgrade() else {
            return menu;
        };
        let rows = this.read(cx).acted_on(&selection);
        let count = rows.len();
        let many = |verb: &str| match count {
            1 => verb.to_string(),
            n => format!("{verb} {n} Files"),
        };
        let act = |f: fn(&mut Workspace, Vec<Selection>, &mut Window, &mut Context<Workspace>)| {
            let (workspace, rows) = (workspace.clone(), rows.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                workspace
                    .update(cx, |this, cx| f(this, rows.clone(), window, cx))
                    .ok();
            }
        };
        menu = if selection.staged {
            menu.item(
                PopupMenuItem::new(many("Unstage"))
                    .icon(IconName::Minus)
                    .on_click(act(|this, rows, _, cx| this.set_staged(rows, false, cx))),
            )
        } else {
            let discard = if count == 1 && untracked {
                "Delete File…".to_string()
            } else {
                many("Discard Changes") + "…"
            };
            menu.item(
                PopupMenuItem::new(many("Stage"))
                    .icon(IconName::Plus)
                    .on_click(act(|this, rows, _, cx| this.set_staged(rows, true, cx))),
            )
            .item(
                PopupMenuItem::new(discard)
                    .icon(if count == 1 && untracked {
                        Icon::from(Icons::Trash)
                    } else {
                        Icon::from(IconName::Undo2)
                    })
                    .on_click(act(|this, rows, window, cx| {
                        this.discard_rows(rows, window, cx)
                    })),
            )
        };
        let file = selection.repo.join(&selection.path);
        file_menu_items(
            menu.separator(),
            &workspace,
            file,
            Some(selection.path.clone()),
        )
    }
}

impl Workspace {
    pub(super) fn render_commit_box(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let repo = self.active_repo()?;
        let theme = cx.theme();
        let staged = repo
            .status
            .entries
            .iter()
            .filter(|entry| entry.staged.is_some())
            .count();
        let label = match (self.amend, staged) {
            (true, _) => "Amend Commit".to_string(),
            (false, 0) => "Commit".to_string(),
            (false, 1) => "Commit 1 File".to_string(),
            (false, n) => format!("Commit {n} Files"),
        };
        let can_commit = staged > 0 || self.amend;
        let branch = repo
            .status
            .branch
            .clone()
            .unwrap_or_else(|| "detached HEAD".into());

        Some(
            v_flex()
                .flex_none()
                .p_2()
                .gap_2()
                .border_t_1()
                .border_color(theme.sidebar_border)
                // With several repositories, say which one is committed to.
                .when(self.repos.len() > 1, |this| {
                    this.child(
                        h_flex()
                            .px_1()
                            .gap_1p5()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(
                                Icon::new(Icons::GitBranch)
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(format!("{} · {branch}", repo.name)),
                            ),
                    )
                })
                .child(Textarea::new(&self.commit_input).h(px(76.)))
                .child(
                    h_flex()
                        .gap_2()
                        .pl_1()
                        .child(
                            Checkbox::new("amend")
                                .label("Amend")
                                .checked(self.amend)
                                .tooltip("Replace the last commit instead of adding one")
                                .on_click(cx.listener(|this, _: &bool, window, cx| {
                                    this.toggle_amend(window, cx)
                                })),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("commit")
                                .primary()
                                .small()
                                .icon(IconName::Check)
                                .label(label)
                                .disabled(!can_commit)
                                .tooltip(if can_commit {
                                    "Commit (⌘↵)"
                                } else {
                                    "Stage changes to commit them"
                                })
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.commit(window, cx)),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// The menu items every file offers: open it, find it, copy where it is.
/// `relative` is the path shown to the user, when there is one.
pub(super) fn file_menu_items(
    mut menu: PopupMenu,
    workspace: &WeakEntity<Workspace>,
    file: PathBuf,
    relative: Option<String>,
) -> PopupMenu {
    let exists = file.is_file();
    if exists {
        let (workspace, edited) = (workspace.clone(), file.clone());
        menu = menu.item(
            PopupMenuItem::new("Open in Editor")
                .icon(Icons::Pencil)
                .on_click(move |_, window, cx| {
                    let edited = edited.clone();
                    workspace
                        .update(cx, |this, cx| this.open(Shown::File(edited), window, cx))
                        .ok();
                }),
        );
        let opened = file.clone();
        menu = menu.item(
            PopupMenuItem::new("Open with Default App")
                .icon(IconName::ExternalLink)
                .on_click(move |_, _, cx| cx.open_with_system(&opened)),
        );
    }
    if file.exists() {
        let revealed = file.clone();
        menu = menu.item(
            PopupMenuItem::new(if cfg!(target_os = "macos") {
                "Reveal in Finder"
            } else {
                "Show in File Manager"
            })
            .icon(IconName::FolderOpen)
            .on_click(move |_, _, cx| cx.reveal_path(&revealed)),
        );
    }
    let absolute = file.display().to_string();
    menu = menu.separator().item(
        PopupMenuItem::new("Copy Path")
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| copy_text(absolute.clone(), cx)),
    );
    if let Some(relative) = relative {
        menu = menu.item(
            PopupMenuItem::new("Copy Relative Path")
                .on_click(move |_, _, cx| copy_text(relative.clone(), cx)),
        );
    }
    menu
}
