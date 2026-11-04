//! The strip beside a diff that marks where its changes are and which part
//! of it shows, as an editor's overview ruler does. Pressing a mark goes to
//! that change, pressing elsewhere centers the diff there, and dragging the
//! thumb scrolls it.
//!
//! The diff view reports its rows' scroll (`onScroll`) and each change's
//! box in them (`onHunkBoundsChange`), so the marks follow wrapped lines
//! and collapsed parts; the strip maps the rows' height onto its own.

use nsh_base::{DiffHunk, DiffHunkBounds, DiffViewApi, DiffViewEvent};
use nsh_core::prelude::*;

use super::kit::{Clickable, c, tok};
use super::state::Ws;

/// The thinnest a mark gets, so a one-line change still shows.
const MIN_MARK: f32 = 3.0;
/// The shortest the thumb gets, so it stays easy to grab.
const MIN_THUMB: f32 = 24.0;
/// How far from a mark a press still takes it.
const MARK_SLOP: f32 = 4.0;
const WIDTH: f32 = 12.0;

/// Where the diff's rows are scrolled, as its `onScroll` reports them.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Geometry {
    pub offset: f32,
    pub content: f32,
    pub viewport: f32,
}

impl Geometry {
    /// Points of the strip (as tall as the viewport) per point of rows.
    fn scale(self) -> f32 {
        if self.viewport <= 0.0 {
            0.0
        } else {
            self.viewport / self.content.max(self.viewport)
        }
    }

    /// How far the rows scroll.
    fn range(self) -> f32 {
        (self.content - self.viewport).max(0.0)
    }

    /// The thumb's top and height, while the rows are taller than the view.
    pub fn thumb(self) -> Option<(f32, f32)> {
        if self.range() <= 0.0 {
            return None;
        }
        let height = (self.viewport * self.scale())
            .max(MIN_THUMB)
            .min(self.viewport);
        let top = self.offset.clamp(0.0, self.range()) / self.range() * (self.viewport - height);
        Some((top, height))
    }

    /// The offset that centers the rows at `y` on the strip.
    pub fn centered_at(self, y: f32) -> f32 {
        let scale = self.scale();
        if scale <= 0.0 {
            return 0.0;
        }
        (y / scale - self.viewport / 2.0).clamp(0.0, self.range())
    }

    /// The offset after the thumb, grabbed at `from`, moved `delta` points.
    pub fn dragged(self, from: f32, delta: f32) -> f32 {
        let travel = self
            .thumb()
            .map_or(0.0, |(_, height)| self.viewport - height);
        if travel <= 0.0 {
            return from;
        }
        (from + delta * self.range() / travel).clamp(0.0, self.range())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    Added,
    Deleted,
    Modified,
}

/// A change's place on the strip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mark {
    pub hunk: u32,
    pub top: f32,
    pub height: f32,
}

/// The marks of the changes at `bounds` in the rows.
pub fn marks(bounds: &[DiffHunkBounds], geometry: Geometry) -> Vec<Mark> {
    let scale = geometry.scale();
    bounds
        .iter()
        .map(|b| Mark {
            hunk: b.index,
            top: b.bounds.origin.y.0 * scale,
            height: (b.bounds.size.height.0 * scale).max(MIN_MARK),
        })
        .collect()
}

/// The mark under `y`, or the nearest within a few points of it.
pub fn mark_at(marks: &[Mark], y: f32) -> Option<&Mark> {
    let distance = |mark: &Mark| {
        if y < mark.top {
            mark.top - y
        } else {
            (y - mark.top - mark.height).max(0.0)
        }
    };
    marks
        .iter()
        .filter(|mark| distance(mark) <= MARK_SLOP)
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
}

fn kind(hunk: &DiffHunk) -> MarkKind {
    match (hunk.old_lines, hunk.new_lines) {
        (0, _) => MarkKind::Added,
        (_, 0) => MarkKind::Deleted,
        _ => MarkKind::Modified,
    }
}

/// What the strip shows: the diff view's reports, which the pane gives it.
#[derive(Clone, Copy)]
pub struct Ruler {
    geometry: Signal<Geometry>,
    bounds: Signal<Vec<DiffHunkBounds>>,
    hunks: Signal<Vec<DiffHunk>>,
}

impl Default for Ruler {
    fn default() -> Self {
        Self::new()
    }
}

impl Ruler {
    pub fn new() -> Self {
        Self {
            geometry: signal(Geometry::default()),
            bounds: signal(Vec::new()),
            hunks: signal(Vec::new()),
        }
    }

    /// The diff view's `onScroll`.
    pub fn scrolled(self, event: &DiffViewEvent) {
        if let DiffViewEvent::Scroll(offset, content, size) = event {
            self.geometry.set(Geometry {
                offset: offset.y.0,
                content: content.height.0,
                viewport: size.height.0,
            });
        }
    }

    /// The diff view's `onHunkBoundsChange`: reads the changes' kinds too,
    /// once the event has returned (the view may still be on its way into
    /// its ref).
    pub fn moved(self, ws: Ws, bounds: &[DiffHunkBounds]) {
        self.bounds.set(bounds.to_vec());
        set_timeout(std::time::Duration::ZERO, move || {
            if let Some(api) = ws.diff_view.api::<DiffViewApi>() {
                self.hunks.set(api.hunks());
            }
        });
    }
}

/// The strip for the shown diff, from what `ruler` holds of it.
pub fn ruler(ws: Ws, ruler: Ruler) -> View {
    let marks = computed(move || {
        ruler
            .bounds
            .with(|bounds| marks(bounds, ruler.geometry.get()))
    });
    let scroll_to = move |offset: f32| {
        if let Some(api) = ws.diff_view.api::<DiffViewApi>() {
            api.set_scroll_offset(point(px(0.0), px(offset)));
        }
    };
    // Where the rows were when the thumb was grabbed.
    let grabbed = signal(None::<f32>);
    let thumb = move || ruler.geometry.get().thumb();
    let thumb_view = view()
        .absolute()
        .left(px(1.0))
        .right(px(1.0))
        .top(move || px(thumb().map_or(0.0, |(top, _)| top)))
        .h(move || px(thumb().map_or(0.0, |(_, height)| height)))
        .opacity(move || if thumb().is_some() { 1.0_f32 } else { 0.0 })
        .rounded(px(2.0))
        .bg(move || {
            let alpha = if grabbed.get().is_some() { 0.5 } else { 0.3 };
            tok("muted-foreground").opacity(alpha)
        })
        .test_id("diff-thumb")
        .claim_touches(TouchClaim::on_start().ask(|request: &ClaimRequest| request.claim()))
        .keep_touches(true)
        .on_responder_grant(move |_: &ResponderEvent| {
            grabbed.set(Some(ruler.geometry.get_untracked().offset));
        })
        .on_responder_move(move |e: &ResponderEvent| {
            if let Some(from) = grabbed.get_untracked() {
                scroll_to(
                    ruler
                        .geometry
                        .get_untracked()
                        .dragged(from, e.gesture.delta.y.0),
                );
            }
        })
        .on_responder_release(move |_: &ResponderEvent| grabbed.set(None))
        .on_responder_terminate(move |_: &ResponderEvent| grabbed.set(None));
    view()
        .relative()
        .flex_none()
        .w(px(WIDTH))
        .border_l_1()
        .border_color(c("border"))
        .bg(move || tok("muted").opacity(0.35))
        .cursor(Cursor::Pointer)
        .test_id("diff-ruler")
        .label("Changes in this file")
        .on_click(move |press: &PressEvent| {
            let y = press.position.y.0;
            let geometry = ruler.geometry.get_untracked();
            // A press on the thumb is its drag's.
            if let Some((top, height)) = geometry.thumb()
                && (top..=top + height).contains(&y)
            {
                return;
            }
            let hunk = marks.with_untracked(|marks| mark_at(marks, y).map(|mark| mark.hunk));
            match (hunk, ws.diff_view.api::<DiffViewApi>()) {
                (Some(hunk), Some(api)) => api.go_to_hunk(hunk),
                _ => scroll_to(geometry.centered_at(y)),
            }
        })
        .child(dynamic(move || {
            let hunks = ruler.hunks.get();
            let views = marks.get().into_iter().map(|mark| {
                let color = match hunks.iter().find(|h| h.index == mark.hunk).map(kind) {
                    Some(MarkKind::Added) => "green",
                    Some(MarkKind::Deleted) => "red",
                    _ => "row-active-border",
                };
                view()
                    .absolute()
                    .left(px(2.0))
                    .right(px(2.0))
                    .top(px(mark.top))
                    .h(px(mark.height))
                    .rounded(px(1.0))
                    .bg(move || tok(color).opacity(0.85))
                    .test_id(&format!("diff-mark-{}", mark.hunk))
            });
            view()
                .absolute()
                .inset_0()
                .children(views.collect::<Vec<_>>())
        }))
        .child(thumb_view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(index: u32, top: f32, height: f32) -> DiffHunkBounds {
        let mut b = DiffHunkBounds::default();
        b.index = index;
        b.bounds = Bounds {
            origin: point(px(0.0), px(top)),
            size: size(px(600.0), px(height)),
        };
        b
    }

    const LONG: Geometry = Geometry {
        offset: 0.0,
        content: 4000.0,
        viewport: 400.0,
    };

    #[test]
    fn a_short_diff_marks_its_changes_where_they_are() {
        let short = Geometry {
            offset: 0.0,
            content: 300.0,
            viewport: 400.0,
        };
        let marks = marks(&[bounds(0, 40.0, 60.0), bounds(1, 200.0, 1.0)], short);
        assert_eq!((marks[0].top, marks[0].height), (40.0, 60.0));
        // A one-line change still shows.
        assert_eq!((marks[1].top, marks[1].height), (200.0, MIN_MARK));
        assert_eq!(short.thumb(), None);
    }

    #[test]
    fn a_long_diff_fits_its_marks_and_shows_its_viewport() {
        let marks = marks(&[bounds(0, 2000.0, 400.0)], LONG);
        assert_eq!((marks[0].top, marks[0].height), (200.0, 40.0));
        assert_eq!(LONG.thumb(), Some((0.0, 40.0)));
        let end = Geometry {
            offset: 3600.0,
            ..LONG
        };
        assert_eq!(end.thumb(), Some((360.0, 40.0)));
    }

    #[test]
    fn presses_take_the_mark_under_them_or_center_there() {
        let marks = marks(&[bounds(0, 400.0, 100.0), bounds(1, 3000.0, 20.0)], LONG);
        assert_eq!(mark_at(&marks, 45.0).map(|m| m.hunk), Some(0));
        // A few points off the thin second mark still takes it.
        assert_eq!(mark_at(&marks, 297.0).map(|m| m.hunk), Some(1));
        assert_eq!(mark_at(&marks, 150.0), None);
        // The middle of the strip centers the middle of the rows.
        assert_eq!(LONG.centered_at(200.0), 1800.0);
        assert_eq!(LONG.centered_at(0.0), 0.0);
        assert_eq!(LONG.centered_at(400.0), 3600.0);
    }

    #[test]
    fn a_drag_moves_the_rows_as_far_as_the_thumb() {
        // The thumb travels 360 points over 3600 points of rows.
        assert_eq!(LONG.dragged(0.0, 36.0), 360.0);
        assert_eq!(LONG.dragged(3000.0, 360.0), 3600.0);
        assert_eq!(LONG.dragged(100.0, -50.0), 0.0);
    }
}
