//! A PDF as a column of pages. Only the pages in view are rendered, and
//! pages far out of view are let go again, so long documents stay light.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use base64::Engine as _;
use nsh_core::prelude::*;

use super::kit::{c, tok};
use crate::pdf::Document;

/// Pages are drawn at most this wide; wider looks sparse.
const PAGE_WIDTH: f32 = 820.0;
/// Pages kept rendered on either side of the visible ones.
const KEEP: usize = 4;
/// Space around each page.
const MARGIN: f32 = 24.0;

pub fn pdf(path: PathBuf, remote: Option<crate::machine::Machine>) -> AnyElement {
    let document = stored(None::<Document>);
    let pages = signal(Vec::<(f32, f32)>::new());
    let error = signal(None::<SharedString>);
    let opened = signal(false);
    // Rendered pages as `data:` URIs, by index.
    let rendered = signal(HashMap::<usize, SharedString>::new());
    let requested = stored(HashSet::<usize>::new());
    let width = signal(PAGE_WIDTH + 2.0 * MARGIN);
    let first = signal(0_usize);

    spawn(async move {
        let read = path.clone();
        let result = blocking(move || {
            let bytes = match remote {
                Some(machine) => crate::machine::remote::read_file(
                    &machine,
                    &read.to_string_lossy(),
                    64 * 1024 * 1024,
                )
                .map_err(|err| err.message)?,
                None => std::fs::read(&read)
                    .map_err(|err| format!("Could not read {}: {err}", read.display()))?,
            };
            Document::open(bytes)
        })
        .await
        .unwrap_or_else(|_| Err("The PDF reader stopped unexpectedly.".into()));
        match result {
            Ok(opened_document) => {
                let incoming = opened_document.rendered.clone();
                pages.set(opened_document.pages.clone());
                document.with(|slot| *slot = Some(opened_document));
                opened.set(true);
                while let Ok(page) = incoming.recv().await {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(&page.png);
                    let uri: SharedString = format!("data:image/png;base64,{encoded}").into();
                    rendered.update(|rendered| {
                        rendered.insert(page.index, uri);
                    });
                }
            }
            Err(message) => {
                error.set(Some(message.into()));
                opened.set(true);
            }
        }
    });

    // The size a page is shown at, for the pane's width.
    let page_size = move |index: usize| -> (f32, f32) {
        let (w, h) = pages.with(|pages| pages.get(index).copied().unwrap_or((1.0, 1.0)));
        let shown = (width.get() - 2.0 * MARGIN).clamp(120.0, PAGE_WIDTH);
        (shown, shown * h / w.max(1.0))
    };

    // Asks for the pages around `visible` and lets go of those far from it.
    let want = move |visible: std::ops::Range<usize>| {
        let count = pages.with_untracked(Vec::len);
        let keep = visible.start.saturating_sub(KEEP)..(visible.end + KEEP).min(count);
        let scale = pixel_ratio();
        document.with(|document| {
            let Some(document) = document else { return };
            requested.with(|requested| {
                for index in keep.clone() {
                    if requested.insert(index) {
                        let (page_width, _) = document.pages[index];
                        let scale = scale * PAGE_WIDTH / page_width.max(1.0);
                        document.request(index, scale.clamp(0.5, 4.0));
                    }
                }
                requested.retain(|index| keep.contains(index));
            });
        });
        let far: Vec<usize> = rendered.with_untracked(|rendered| {
            rendered
                .keys()
                .copied()
                .filter(|index| !keep.contains(index))
                .collect()
        });
        if !far.is_empty() {
            rendered.update(|rendered| {
                for index in far {
                    rendered.remove(&index);
                }
            });
        }
    };

    dynamic(move || {
        if !opened.get() {
            return message("Opening…").into_element();
        }
        if let Some(error) = error.get() {
            return message(error).into_element();
        }
        if pages.with(Vec::is_empty) {
            return message("This PDF has no pages.").into_element();
        }
        want(0..1);
        view()
            .flex_1()
            .bg(c("muted"))
            .on_layout(move |frame: &Bounds<Points>| width.set(frame.size.width.0))
            .child(
                list(
                    move || pages.with(Vec::len),
                    move |at| {
                        view().w_full().items_center().pt(px(MARGIN)).child(
                            view()
                                .w(move || px(page_size(at.index()).0))
                                .h(move || px(page_size(at.index()).1))
                                .bg(rgb(0xffffff))
                                .shadow_sm()
                                .child(dynamic(move || {
                                    let uri = rendered.with(|r| r.get(&at.index()).cloned())?;
                                    Some(
                                        image(uri)
                                            .absolute()
                                            .inset_0()
                                            .object_fit(ResizeMode::Stretch),
                                    )
                                })),
                        )
                    },
                )
                .estimated_item_size(px(PAGE_WIDTH * 1.3))
                .content_padding_bottom(px(MARGIN))
                .on_viewable_items_change(move |items: &ViewableItems| {
                    if let Some((start, end)) = items.viewable {
                        first.set(start);
                        want(start..end + 1);
                    }
                })
                .flex_1()
                .test_id("pdf-pages"),
            )
            .child(
                view()
                    .absolute()
                    .bottom(px(12.0))
                    .right(px(16.0))
                    .px_2()
                    .py_0p5()
                    .rounded(px(6.0))
                    .bg(move || tok("background").opacity(0.85))
                    .border_1()
                    .border_color(c("border"))
                    .child(
                        text(move || {
                            format!("Page {} of {}", first.get() + 1, pages.with(Vec::len))
                        })
                        .text_xs()
                        .text_color(c("muted-foreground")),
                    ),
            )
            .into_element()
    })
}

fn message(text_: impl Into<SharedString>) -> View {
    view().p_4().child(
        text(text_.into())
            .text_sm()
            .text_color(c("muted-foreground")),
    )
}
