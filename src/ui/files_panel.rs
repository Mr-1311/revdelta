//! The Files tab: a lazily expanded tree of the project folder.

use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::hint;
use super::workspace::Workspace;
use crate::app::Shown;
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
        .min_h_0()
        .into_any_element()
    }

    fn render_tree_row(&self, row: TreeRow, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let selected = matches!(&self.shown, Some(Shown::File(path)) if *path == row.path);
        let id = self
            .project
            .as_deref()
            .and_then(|project| row.path.strip_prefix(project).ok())
            .map(|rel| format!("tree-{}", rel.display()))
            .unwrap_or_default();
        let marker = match (row.is_dir, row.expanded) {
            (true, true) => "▾",
            (true, false) => "▸",
            (false, _) => "",
        };
        let path = row.path.clone();
        let is_dir = row.is_dir;

        h_flex()
            .id(ElementId::Name(id.into()))
            .test_support()
            .pl(px(12. + 14. * row.depth as f32))
            .pr_3()
            .w_full()
            .h_6()
            .gap_1()
            .text_sm()
            .cursor_pointer()
            .when(selected, |this| this.bg(theme.list_active))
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
            .child(div().min_w_0().truncate().child(row.name))
            .on_click(cx.listener(move |this, _, window, cx| {
                if is_dir {
                    this.tree.toggle(&path);
                    cx.notify();
                } else {
                    this.open(Shown::File(path.clone()), window, cx);
                }
            }))
            .into_any_element()
    }
}
