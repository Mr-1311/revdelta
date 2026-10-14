//! Which viewer a PDF, sound or video file gets.

use std::path::PathBuf;

use gpui_kit::*;

use super::pdf_view::PdfView;
use super::player_view::PlayerView;
use super::workspace::Workspace;
use crate::app::Shown;
use crate::media::{MediaKind, media_kind};

pub(crate) enum MediaPanel {
    Pdf(Entity<PdfView>),
    Player(Entity<PlayerView>),
    /// A player being made; it needs the window, which is busy right now.
    Pending(PathBuf),
}

impl MediaPanel {
    pub(super) fn path(&self, cx: &App) -> PathBuf {
        match self {
            MediaPanel::Pdf(view) => view.read(cx).path.clone(),
            MediaPanel::Player(view) => view.read(cx).path.clone(),
            MediaPanel::Pending(path) => path.clone(),
        }
    }

    pub(super) fn element(&self) -> AnyElement {
        match self {
            MediaPanel::Pdf(view) => view.clone().into_any_element(),
            MediaPanel::Player(view) => view.clone().into_any_element(),
            MediaPanel::Pending(_) => div().into_any_element(),
        }
    }
}

/// The file to open in a viewer, for what `shown` is about: the file
/// itself, or the working-tree copy of a changed one. A deleted file has
/// none and falls back to its diff.
pub(super) fn shown_media(shown: &Shown) -> Option<(PathBuf, MediaKind)> {
    let path = match shown {
        Shown::File(path) => path.clone(),
        Shown::Change(selection) => selection.repo.join(&selection.path),
        Shown::Commit { .. } => return None,
    };
    let kind = media_kind(&path).filter(|kind| !matches!(kind, MediaKind::Image(_)))?;
    path.is_file().then_some((path, kind))
}

impl Workspace {
    pub(super) fn open_media(
        &mut self,
        path: PathBuf,
        kind: MediaKind,
        cx: &mut Context<Self>,
    ) -> MediaPanel {
        match kind {
            MediaKind::Pdf => MediaPanel::Pdf(cx.new(|cx| PdfView::new(path, None, cx))),
            _ => {
                let (window, target) = (self.window, path.clone());
                cx.spawn(async move |this, cx| {
                    cx.update_window(window, |_, window, cx| {
                        let player =
                            cx.new(|cx| PlayerView::new(target.clone(), kind, window, cx));
                        this.update(cx, |this, cx| {
                            // Unless something else was opened meanwhile.
                            if matches!(&this.media, Some(MediaPanel::Pending(path)) if *path == target)
                            {
                                this.media = Some(MediaPanel::Player(player));
                                cx.notify();
                            }
                        })
                        .ok();
                    })
                    .ok();
                })
                .detach();
                MediaPanel::Pending(path)
            }
        }
    }
}
