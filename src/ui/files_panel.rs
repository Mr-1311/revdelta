//! The Files tab: a lazily expanded tree of the project folder.

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::changes_panel::ROW_HEIGHT;
use super::icons::Icons;
use super::workspace::Workspace;
use super::{Picked, hint, pick, selected_row};
use crate::app::{Shown, display_name};
use crate::tree::TreeRow;

impl Workspace {
    pub(super) fn render_files(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(project) = self.project.as_deref() else {
            return hint("Add a project folder to browse its files.", cx);
        };
        let rows = self.tree.rows(project);
        if rows.is_empty() {
            return hint("This folder is empty.", cx);
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .children(self.render_tree_pick_bar(cx))
            .child(
                uniform_list(
                    "file-tree",
                    rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        rows[range]
                            .iter()
                            .map(|row| this.render_tree_row(row.clone(), cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
            .into_any_element()
    }

    /// A click on a tree row: plain opens a file or folder, shift and ⌘
    /// pick several rows.
    fn click_tree(
        &mut self,
        path: PathBuf,
        is_dir: bool,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.project.as_deref() else {
            return;
        };
        let order: Vec<PathBuf> = self
            .tree
            .rows(project)
            .into_iter()
            .map(|row| row.path)
            .collect();
        let picked = pick(
            &mut self.tree_picked,
            &mut self.tree_anchor,
            &order,
            path.clone(),
            event.modifiers(),
        );
        if picked == Picked::One {
            if is_dir {
                self.tree.toggle(&path);
            } else {
                self.open(Shown::File(path), window, cx);
            }
        }
        cx.notify();
    }

    /// Picks every visible row of the tree.
    pub(super) fn pick_whole_tree(&mut self, cx: &mut Context<Self>) {
        if let Some(project) = self.project.as_deref() {
            self.tree_picked = self
                .tree
                .rows(project)
                .into_iter()
                .map(|row| row.path)
                .collect();
            cx.notify();
        }
    }

    /// Moves `paths` to the Trash (Recycle Bin on Windows) after the user
    /// confirms.
    pub(super) fn move_to_trash(
        &mut self,
        mut paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A folder takes its picked contents with it.
        let all = paths.clone();
        paths.retain(|path| {
            !all.iter()
                .any(|other| other != path && path.starts_with(other))
        });
        let message = match paths.as_slice() {
            [] => return,
            [path] => format!("Move “{}” to the Trash?", display_name(path)),
            _ => format!("Move {} items to the Trash?", paths.len()),
        };
        let loses_edits = self.editing.as_ref().is_some_and(|editing| {
            editing.dirty && paths.iter().any(|path| editing.path.starts_with(path))
        });
        let detail = if loses_edits {
            "Unsaved edits to the open file are lost."
        } else {
            "You can put them back from the Trash."
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some(detail),
            &["Move to Trash", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let trashed = paths.clone();
            let result = cx
                .background_spawn(async move { trash_all(&trashed) })
                .await;
            this.update(cx, |this, cx| {
                if matches!(&this.shown, Some(Shown::File(open)) if paths.iter().any(|path| open.starts_with(path)))
                {
                    this.shown = None;
                    this.editing = None;
                }
                this.tree_picked.clear();
                this.error = result
                    .err()
                    .map(|err| format!("Could not move to the Trash: {err}").into());
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    /// The actions for several picked tree rows, above the tree.
    fn render_tree_pick_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.tree_picked.len() < 2 {
            return None;
        }
        let theme = cx.theme();
        let paths = self.tree_picked.clone();
        Some(
            h_flex()
                .flex_none()
                .h(ROW_HEIGHT)
                .pl_3()
                .pr_2()
                .gap_1()
                .bg(theme.list_active)
                .border_b_1()
                .border_color(theme.sidebar_border)
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("{} selected", self.tree_picked.len())),
                )
                .child(
                    Button::new("pick-trash")
                        .small()
                        .danger()
                        .icon(Icons::Trash)
                        .label("Move to Trash")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.move_to_trash(paths.clone(), window, cx)
                        })),
                )
                .child(
                    Button::new("pick-tree-clear")
                        .ghost()
                        .small()
                        .icon(IconName::Close)
                        .tooltip("Clear Selection (Esc)")
                        .on_click(cx.listener(|this, _, _, cx| this.clear_extra_picks(cx))),
                )
                .into_any_element(),
        )
    }

    fn render_tree_row(&self, row: TreeRow, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let open = matches!(&self.shown, Some(Shown::File(path)) if *path == row.path);
        let selected = open || self.tree_picked.contains(&row.path);
        let rel = self
            .project
            .as_deref()
            .and_then(|project| row.path.strip_prefix(project).ok())
            .map(|rel| rel.display().to_string())
            .unwrap_or_default();
        let id = |what: &str| ElementId::Name(format!("{what}-{rel}").into());
        let marker = match (row.is_dir, row.expanded) {
            (true, true) => "▾",
            (true, false) => "▸",
            (false, _) => "",
        };
        let path = row.path.clone();
        let trash_path = row.path.clone();
        let is_dir = row.is_dir;

        h_flex()
            .id(id("tree"))
            .test_support()
            .group("tree-row")
            .pl(px(9. + 14. * row.depth as f32))
            .pr_2()
            .w_full()
            .h(ROW_HEIGHT)
            .gap_1()
            .text_sm()
            .cursor_pointer()
            .when(open, |this| this.font_weight(FontWeight::MEDIUM))
            .map(|this| selected_row(this, selected, cx))
            .when(!selected, |this| {
                this.hover(|this| this.bg(theme.list_hover))
            })
            .child(
                div()
                    .w_3()
                    .flex_none()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(marker),
            )
            .child(div().flex_1().min_w_0().truncate().child(row.name))
            .child(
                div()
                    .flex_none()
                    .when(!selected, |this| this.opacity(0.))
                    .group_hover("tree-row", |this| this.opacity(1.))
                    .child(
                        Button::new(id("trash"))
                            .ghost()
                            .small()
                            .icon(Icons::Trash)
                            .tooltip("Move to Trash")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.move_to_trash(vec![trash_path.clone()], window, cx)
                            })),
                    ),
            )
            .on_click(cx.listener(move |this, event, window, cx| {
                this.click_tree(path.clone(), is_dir, event, window, cx)
            }))
            .into_any_element()
    }
}

#[cfg(not(test))]
fn trash_all(paths: &[PathBuf]) -> Result<(), String> {
    trash::delete_all(paths).map_err(|err| err.to_string())
}

/// Tests delete outright instead of filling the real Trash.
#[cfg(test)]
fn trash_all(paths: &[PathBuf]) -> Result<(), String> {
    for path in paths {
        let removed = if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        removed.map_err(|err| err.to_string())?;
    }
    Ok(())
}
