//! A PDF as a column of pages. Only the pages in view are rendered, and
//! pages far out of view are let go again, so long documents stay light.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::*;

use crate::pdf::{Document, Page};

/// Pages are drawn at most this wide; wider looks sparse.
const PAGE_WIDTH: f32 = 820.;
/// Pages kept rendered on either side of the visible ones.
const KEEP: usize = 4;
/// Space around each page.
const MARGIN: f32 = 24.;

pub struct PdfView {
    pub(super) path: PathBuf,
    document: Option<Document>,
    error: Option<SharedString>,
    pages: HashMap<usize, Arc<RenderImage>>,
    requested: HashSet<usize>,
    visible: Range<usize>,
    scroll: UniformListScrollHandle,
    /// The pane's width in the last frame, which sizes the pages.
    width: Rc<Cell<Pixels>>,
    _tasks: Vec<Task<()>>,
}

impl PdfView {
    #[cfg(test)]
    pub(super) fn page_count(&self) -> Option<usize> {
        self.document.as_ref().map(|document| document.pages.len())
    }

    pub fn new(path: PathBuf, bytes: Option<Vec<u8>>, cx: &mut Context<Self>) -> Self {
        let read = path.clone();
        let open = cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move {
                    let bytes = match bytes {
                        Some(bytes) => bytes,
                        None => std::fs::read(&read)
                            .map_err(|err| format!("Could not read {}: {err}", read.display()))?,
                    };
                    Document::open(bytes)
                })
                .await;
            this.update(cx, |this, cx| {
                match opened {
                    Ok(document) => {
                        let rendered = document.rendered.clone();
                        this.document = Some(document);
                        this._tasks.push(cx.spawn(async move |this, cx| {
                            loop {
                                // Tests poll: their scheduler refuses wakeups
                                // that come from the rendering thread.
                                let page = if cfg!(test) {
                                    match rendered.try_recv() {
                                        Ok(page) => page,
                                        Err(async_channel::TryRecvError::Empty) => {
                                            cx.background_executor()
                                                .timer(std::time::Duration::from_millis(10))
                                                .await;
                                            continue;
                                        }
                                        Err(_) => break,
                                    }
                                } else {
                                    match rendered.recv().await {
                                        Ok(page) => page,
                                        Err(_) => break,
                                    }
                                };
                                if this.update(cx, |this, cx| this.receive(page, cx)).is_err() {
                                    break;
                                }
                            }
                        }));
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        });
        Self {
            path,
            document: None,
            error: None,
            pages: HashMap::new(),
            requested: HashSet::new(),
            visible: 0..0,
            scroll: UniformListScrollHandle::new(),
            width: Rc::new(Cell::new(px(PAGE_WIDTH + 2. * MARGIN))),
            _tasks: vec![open],
        }
    }

    fn receive(&mut self, page: Page, cx: &mut Context<Self>) {
        let Some(buffer) = image::ImageBuffer::from_raw(page.width, page.height, page.bgra) else {
            return;
        };
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        if let Some(old) = self.pages.insert(page.index, image) {
            cx.drop_image(old, None);
        }
        cx.notify();
    }

    /// Asks for the pages in `range` and lets go of those far from it.
    fn want(&mut self, range: Range<usize>, scale_factor: f32, cx: &mut Context<Self>) {
        self.visible = range.clone();
        let Some(document) = &self.document else {
            return;
        };
        let keep = range.start.saturating_sub(KEEP)..(range.end + KEEP).min(document.pages.len());
        for index in keep.clone() {
            if self.requested.insert(index) {
                let (width, _) = document.pages[index];
                let scale = scale_factor * PAGE_WIDTH / width.max(1.);
                document.request(index, scale.clamp(0.5, 4.));
            }
        }
        let far: Vec<usize> = self
            .pages
            .keys()
            .copied()
            .filter(|index| !keep.contains(index))
            .collect();
        for index in far {
            if let Some(old) = self.pages.remove(&index) {
                cx.drop_image(old, None);
            }
            self.requested.remove(&index);
        }
    }

    /// Every row is as tall as the first page needs at the current width;
    /// the list requires rows of one height.
    fn page_size(&self, index: usize) -> Size<Pixels> {
        let pages = self
            .document
            .as_ref()
            .map(|d| d.pages.as_slice())
            .unwrap_or_default();
        let (width, height) = pages.get(index).copied().unwrap_or((1., 1.));
        let shown = (f32::from(self.width.get()) - 2. * MARGIN).clamp(120., PAGE_WIDTH);
        size(px(shown), px(shown * height / width.max(1.)))
    }

    fn render_page(&self, index: usize, cx: &App) -> AnyElement {
        let row = self.page_size(0).height + px(MARGIN);
        let page_size = self.page_size(index);
        let page = div()
            .w(page_size.width)
            .h(page_size.height.min(row - px(MARGIN)))
            .bg(white())
            .shadow_sm();
        let page = match self.pages.get(&index) {
            Some(image) => page.child(img(image.clone()).size_full()),
            None => page,
        };
        h_flex()
            .w_full()
            .h(row)
            .justify_center()
            .bg(cx.theme().muted)
            .child(page)
            .into_any_element()
    }
}

impl Render for PdfView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let message = match (&self.error, &self.document) {
            (Some(error), _) => Some(error.clone()),
            (None, None) => Some("Opening…".into()),
            (None, Some(document)) if document.pages.is_empty() => {
                Some("This PDF has no pages.".into())
            }
            _ => None,
        };
        if let Some(message) = message {
            return div()
                .p_4()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(message)
                .into_any_element();
        }
        let count = self
            .document
            .as_ref()
            .map_or(0, |document| document.pages.len());
        let scale_factor = window.scale_factor();
        let first = self.visible.start + 1;
        let width = self.width.clone();
        div()
            .relative()
            .size_full()
            .bg(theme.muted)
            .child(
                canvas(
                    move |bounds, _, _| width.set(bounds.size.width),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                uniform_list(
                    "pdf-pages",
                    count,
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        this.want(range.clone(), scale_factor, cx);
                        range.map(|index| this.render_page(index, cx)).collect()
                    }),
                )
                .track_scroll(&self.scroll)
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .bottom_3()
                    .right_4()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(theme.background.opacity(0.85))
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("Page {first} of {count}")),
            )
            .into_any_element()
    }
}
