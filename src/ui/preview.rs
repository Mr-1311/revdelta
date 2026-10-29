//! Pictures in the main pane: an image file on its own, or a changed image
//! as before and after.

use nsh_core::prelude::*;

use super::kit::c;
use super::state::{Preview, PreviewSide, Ws};
use crate::app::Shown;

pub fn preview(ws: Ws) -> AnyElement {
    dynamic(move || {
        let preview: Preview = ws.preview.get()?;
        if !preview.compare {
            return Some(side(ws, None, preview.after.clone(), "").into_element());
        }
        let staged =
            matches!(ws.shown.get_untracked(), Some(Shown::Change(selection)) if selection.staged);
        let before_missing = if staged {
            "Not in the last commit"
        } else {
            "New file"
        };
        let before = side(ws, Some("Before"), preview.before.clone(), before_missing);
        let after = side(ws, Some("After"), preview.after.clone(), "Deleted");
        Some(
            view()
                .flex_1()
                .min_h(px(0.0))
                .style_when(move || ws.split.get(), |s| s.flex_row())
                .child(before)
                .child(
                    view()
                        .bg(c("border"))
                        .style_when(move || ws.split.get(), |s| s.w(px(1.0)).h_full())
                        .style_when(move || !ws.split.get(), |s| s.h(px(1.0)).w_full()),
                )
                .child(after)
                .into_element(),
        )
    })
}

fn side(
    ws: Ws,
    label: Option<&'static str>,
    side: Option<PreviewSide>,
    missing: &'static str,
) -> View {
    let info = side.as_ref().map(PreviewSide::info);
    let picture =
        match side {
            Some(side) => {
                let size = side.size;
                let uri = side.uri.clone();
                dynamic(move || {
                    let shown = image(uri.clone()).label("Picture");
                    match (ws.actual_size.get(), size) {
                        // At its own size, scrolled both ways when larger.
                        (true, Some((width, height))) => {
                            scroll()
                                .flex_1()
                                .child(scroll().horizontal().child(view().p_4().child(
                                    shown.flex_none().w(px(width as f32)).h(px(height as f32)),
                                )))
                                .into_element()
                        }
                        // Fitted to the pane, never larger than it is.
                        _ => view()
                            .flex_1()
                            .child(
                                shown
                                    .absolute()
                                    .inset(px(16.0))
                                    .resize_mode(ResizeMode::Contain),
                            )
                            .into_element(),
                    }
                })
                .into_element()
            }
            None => view()
                .flex_1()
                .items_center()
                .justify_center()
                .child(text(missing).text_sm().text_color(c("muted-foreground")))
                .into_element(),
        };
    view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(label.map(|label| {
            view()
                .flex_row()
                .flex_none()
                .items_center()
                .h(px(28.0))
                .px_3()
                .gap_2()
                .border_b_1()
                .border_color(c("border"))
                .child(text(label).text_xs().font_weight(FontWeight::MEDIUM))
                .child(info.map(|info| text(info).text_xs().text_color(c("muted-foreground"))))
        }))
        // Transparent parts show on a quiet surface.
        .child(view().flex_1().bg(c("muted")).child(picture))
}
