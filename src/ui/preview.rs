//! Pictures in the main pane: an image file on its own, or a changed image
//! as before and after.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::workspace::Workspace;
use crate::app::Shown;
use crate::media::{self, Version};

/// What the pane draws instead of text.
pub(super) struct Preview {
    pub(super) before: Option<PreviewSide>,
    pub(super) after: Option<PreviewSide>,
    /// A change, shown as before and after; otherwise one file.
    pub(super) compare: bool,
}

pub(super) struct PreviewSide {
    image: Arc<Image>,
    size: Option<(u32, u32)>,
    bytes: usize,
}

impl PreviewSide {
    fn new(format: ImageFormat, bytes: Vec<u8>) -> Self {
        Self {
            size: media::image_size(format, &bytes),
            bytes: bytes.len(),
            image: Arc::new(Image::from_bytes(format, bytes)),
        }
    }

    /// e.g. "1920 × 1080 · 240 KB".
    pub(super) fn info(&self) -> String {
        let bytes = human_bytes(self.bytes);
        match self.size {
            Some((width, height)) => format!("{width} × {height} · {bytes}"),
            None => bytes,
        }
    }
}

fn human_bytes(bytes: usize) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} KB", bytes as f64 / 1e3),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}

/// The picture format of what `shown` is about, if it is a picture.
pub(super) fn shown_image(shown: &Shown) -> Option<ImageFormat> {
    match shown {
        Shown::File(path) => media::image_format(path),
        Shown::Change(selection) => media::image_format(Path::new(&selection.path)),
        Shown::Commit { .. } => None,
    }
}

type Loaded = Result<(Option<Vec<u8>>, Option<Vec<u8>>), String>;

fn read_sides(shown: &Shown) -> Loaded {
    match shown {
        Shown::File(path) => std::fs::read(path)
            .map(|bytes| (None, Some(bytes)))
            .map_err(|err| format!("Could not read {}: {err}", path.display())),
        Shown::Change(selection) => {
            let (repo, path) = (&selection.repo, selection.path.as_str());
            let (before, after) = if selection.staged {
                (Version::Commit("HEAD"), Version::Index)
            } else {
                (Version::Index, Version::WorkTree)
            };
            Ok((
                media::read_version(repo, path, before)?,
                media::read_version(repo, path, after)?,
            ))
        }
        Shown::Commit { .. } => Ok((None, None)),
    }
}

impl Workspace {
    /// Loads the picture(s) for `shown` in the background.
    pub(super) fn load_preview(
        &mut self,
        shown: Shown,
        format: ImageFormat,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let compare = matches!(shown, Shown::Change(_));
        cx.spawn(async move |this, cx| {
            let loaded = cx.background_spawn(async move { read_sides(&shown) }).await;
            this.update(cx, |this, cx| {
                if this.diff_generation != generation {
                    return;
                }
                match loaded {
                    Ok((before, after)) => {
                        this.diff_error = None;
                        this.preview = Some(Preview {
                            before: before.map(|bytes| PreviewSide::new(format, bytes)),
                            after: after.map(|bytes| PreviewSide::new(format, bytes)),
                            compare,
                        });
                    }
                    Err(message) => {
                        this.preview = None;
                        this.diff_error = Some(message.into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The file a preview is of, to open in another app.
    pub(super) fn preview_path(&self) -> Option<PathBuf> {
        match &self.shown {
            Some(Shown::File(path)) => Some(path.clone()),
            Some(Shown::Change(selection)) => {
                Some(selection.repo.join(&selection.path)).filter(|path| path.is_file())
            }
            _ => None,
        }
    }

    pub(super) fn render_preview(&self, preview: &Preview, cx: &mut Context<Self>) -> AnyElement {
        if !preview.compare {
            return self.render_preview_side("preview", None, preview.after.as_ref(), "", cx);
        }
        let (before_missing, after_missing) = match &self.shown {
            Some(Shown::Change(selection)) if selection.staged => {
                ("Not in the last commit", "Deleted")
            }
            _ => ("New file", "Deleted"),
        };
        let before = self.render_preview_side(
            "preview-before",
            Some("Before"),
            preview.before.as_ref(),
            before_missing,
            cx,
        );
        let after = self.render_preview_side(
            "preview-after",
            Some("After"),
            preview.after.as_ref(),
            after_missing,
            cx,
        );
        let border = cx.theme().border;
        if self.split {
            h_flex()
                .flex_1()
                .min_h_0()
                .items_stretch()
                .child(before)
                .child(div().w_px().h_full().bg(border))
                .child(after)
                .into_any_element()
        } else {
            v_flex()
                .flex_1()
                .min_h_0()
                .child(before)
                .child(div().h_px().w_full().bg(border))
                .child(after)
                .into_any_element()
        }
    }

    fn render_preview_side(
        &self,
        id: &'static str,
        label: Option<&'static str>,
        side: Option<&PreviewSide>,
        missing: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let picture = match side {
            Some(side) => match (self.actual_size, side.size) {
                (true, Some((width, height))) => img(side.image.clone())
                    .flex_none()
                    .w(px(width as f32))
                    .h(px(height as f32))
                    .into_any_element(),
                _ => img(side.image.clone())
                    .size_full()
                    .object_fit(ObjectFit::ScaleDown)
                    .into_any_element(),
            },
            None => div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(missing)
                .into_any_element(),
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when_some(label, |this, label| {
                this.child(
                    h_flex()
                        .flex_none()
                        .h_7()
                        .px_3()
                        .gap_2()
                        .text_xs()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().font_weight(FontWeight::MEDIUM).child(label))
                        .children(side.map(|side| {
                            div().text_color(theme.muted_foreground).child(side.info())
                        })),
                )
            })
            .child(
                div()
                    .id(id)
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .overflow_scroll()
                    // Transparent parts show as a checkerboard.
                    .bg(checkerboard(theme.border.opacity(0.5), 12.))
                    .when(!self.actual_size || side.is_none(), |this| {
                        this.flex().items_center().justify_center()
                    })
                    .child(picture),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::human_bytes;

    #[test]
    fn byte_counts_read_well() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(240_400), "240 KB");
        assert_eq!(human_bytes(3_260_000), "3.3 MB");
    }
}
