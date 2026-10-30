//! The strip beside a diff that marks where its changes are, as an editor's
//! scroll bar does; pressing it goes to the change nearest the press.
//!
//! The diff view does not tell where its rows are, so the marks follow its
//! layout of a patch: every line the patch shows is a row, each `@@`
//! header a separator row before its lines, and a change takes its deleted
//! then added lines stacked, or about its longer side side by side (the
//! view pairs similar lines, which can take a row or two more). Wrapped
//! lines move the real rows a little from the marks.

use nsh_base::{DiffHunk, DiffViewApi};
use nsh_core::prelude::*;

use super::kit::{Clickable, c, tok};
use super::state::Ws;

/// The diff's row height (`diff_pane`'s line height).
const ROW_HEIGHT: f32 = 20.0;
/// The thinnest a mark gets, so a one-line change still shows.
const MIN_MARK: f32 = 3.0;
const WIDTH: f32 = 12.0;

thread_local! {
    /// The height the strip was last laid out at.
    static LAST_HEIGHT: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    Added,
    Deleted,
    Modified,
}

/// A change's rows: from `row`, `rows` tall.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mark {
    pub hunk: u32,
    pub row: usize,
    pub rows: usize,
    pub kind: MarkKind,
}

/// What the diff view shows of a one-file patch: its old and new texts'
/// line counts, and where each `@@` header's lines start in them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PatchShape {
    pub old_lines: usize,
    pub new_lines: usize,
    pub headers: Vec<(usize, usize)>,
}

impl PatchShape {
    pub fn of(patch: &str) -> Self {
        let mut shape = PatchShape::default();
        let mut in_hunk = false;
        for line in patch.lines() {
            if line.starts_with("@@") {
                in_hunk = true;
                shape.headers.push((shape.old_lines, shape.new_lines));
                continue;
            }
            if !in_hunk {
                continue;
            }
            match line.as_bytes().first() {
                Some(b' ') | None => {
                    shape.old_lines += 1;
                    shape.new_lines += 1;
                }
                Some(b'-') => shape.old_lines += 1,
                Some(b'+') => shape.new_lines += 1,
                // "\ No newline at end of file", or the next file.
                _ => {}
            }
        }
        shape
    }
}

/// The marks of the view's `hunks` (lines counted in the patch's texts) and
/// the diff's row count.
pub fn marks(hunks: &[DiffHunk], shape: &PatchShape, split: bool) -> (Vec<Mark>, usize) {
    let rows_of = |hunk: &DiffHunk| {
        let (old, new) = (hunk.old_lines as usize, hunk.new_lines as usize);
        if split { old.max(new) } else { old + new }
    };
    let mut marks = Vec::with_capacity(hunks.len());
    // Rows and old lines of the changes so far.
    let (mut changed_rows, mut changed_old) = (0, 0);
    for hunk in hunks {
        let (old_start, new_start) = (hunk.old_start as usize, hunk.new_start as usize);
        let unchanged = old_start.saturating_sub(changed_old);
        let headers = shape
            .headers
            .iter()
            .filter(|&&(old, new)| old <= old_start || new <= new_start)
            .count();
        let rows = rows_of(hunk);
        marks.push(Mark {
            hunk: hunk.index,
            row: headers + unchanged + changed_rows,
            rows,
            kind: match (hunk.old_lines, hunk.new_lines) {
                (0, _) => MarkKind::Added,
                (_, 0) => MarkKind::Deleted,
                _ => MarkKind::Modified,
            },
        });
        changed_rows += rows;
        changed_old += hunk.old_lines as usize;
    }
    let unchanged = shape.old_lines.saturating_sub(changed_old);
    (marks, shape.headers.len() + unchanged + changed_rows)
}

/// Reads the shown diff view's changes into `hunks`, once its event has
/// returned (the view may still be on its way into its ref).
pub fn read_hunks(ws: Ws, hunks: Signal<Vec<DiffHunk>>) {
    set_timeout(std::time::Duration::ZERO, move || {
        if let Some(api) = ws.diff_view.api::<DiffViewApi>() {
            hunks.set(api.hunks());
        }
    });
}

/// The strip for the shown diff, whose changes `read_hunks` puts in
/// `hunks`. `split`: the diff lays out side by side.
pub fn ruler(
    ws: Ws,
    patch: &str,
    hunks: Signal<Vec<DiffHunk>>,
    split: impl Fn() -> bool + 'static,
) -> View {
    let shape = PatchShape::of(patch);
    // A new strip in the place of the last one reports no layout (its frame
    // is the same), so it starts from the last one's height.
    let height = signal(LAST_HEIGHT.get());
    let layout = computed(move || {
        let (marks, total) = hunks.with(|hunks| marks(hunks, &shape, split()));
        // A diff shorter than the pane puts its rows where they are; a
        // longer one fits them in.
        let content = total as f32 * ROW_HEIGHT;
        let scale = if content > height.get() && content > 0.0 {
            height.get() / content
        } else {
            1.0
        };
        (marks, scale)
    });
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
        .on_layout(move |bounds: &Bounds<Points>| {
            LAST_HEIGHT.set(bounds.size.height.0);
            height.set(bounds.size.height.0);
        })
        .on_click(move |press: &PressEvent| {
            let (marks, scale) = layout.get_untracked();
            let y = press.position.y.0;
            let nearest = marks.iter().min_by(|a, b| {
                let distance = |mark: &Mark| {
                    let top = mark.row as f32 * ROW_HEIGHT * scale;
                    let bottom = top + (mark.rows as f32 * ROW_HEIGHT * scale).max(MIN_MARK);
                    if y < top {
                        top - y
                    } else {
                        (y - bottom).max(0.0)
                    }
                };
                distance(a).total_cmp(&distance(b))
            });
            if let (Some(mark), Some(api)) = (nearest, ws.diff_view.api::<DiffViewApi>()) {
                api.go_to_hunk(mark.hunk);
            }
        })
        .child(dynamic(move || {
            let (marks, scale) = layout.get();
            let views = marks.into_iter().map(move |mark| {
                let color = match mark.kind {
                    MarkKind::Added => "green",
                    MarkKind::Deleted => "red",
                    MarkKind::Modified => "row-active-border",
                };
                view()
                    .absolute()
                    .left(px(2.0))
                    .right(px(2.0))
                    .top(px(mark.row as f32 * ROW_HEIGHT * scale))
                    .h(px((mark.rows as f32 * ROW_HEIGHT * scale).max(MIN_MARK)))
                    .rounded(px(1.0))
                    .bg(move || tok(color).opacity(0.85))
                    .test_id(&format!("diff-mark-{}", mark.hunk))
            });
            view()
                .absolute()
                .inset_0()
                .children(views.collect::<Vec<_>>())
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunk(
        index: u32,
        old_start: u32,
        old_lines: u32,
        new_start: u32,
        new_lines: u32,
    ) -> DiffHunk {
        let mut hunk = DiffHunk::default();
        hunk.index = index;
        hunk.old_start = old_start;
        hunk.old_lines = old_lines;
        hunk.new_start = new_start;
        hunk.new_lines = new_lines;
        hunk
    }

    const PATCH: &str = "\
diff --git a/a b/a
--- a/a
+++ b/a
@@ -1,4 +1,5 @@
 one
-two
+2
+3
 three
 four
@@ -20,3 +21,2 @@ fn main
 x
-y
 z
\\ No newline at end of file
";

    #[test]
    fn reads_a_patchs_shape() {
        let shape = PatchShape::of(PATCH);
        assert_eq!((shape.old_lines, shape.new_lines), (7, 7));
        assert_eq!(shape.headers, [(0, 0), (4, 5)]);
    }

    #[test]
    fn places_each_change_after_its_header_and_the_lines_above() {
        let shape = PatchShape::of(PATCH);
        // In the texts: `two` became `2`, `3`; then `y` went.
        let hunks = [hunk(0, 1, 1, 1, 2), hunk(1, 5, 1, 6, 0)];
        let (marks, total) = marks(&hunks, &shape, false);
        // Header, `one`, then the change's 3 rows.
        assert_eq!((marks[0].row, marks[0].rows), (2, 3));
        assert_eq!(marks[0].kind, MarkKind::Modified);
        // ... `three`, `four`, the second header, `x`.
        assert_eq!((marks[1].row, marks[1].rows), (9, 1));
        assert_eq!(marks[1].kind, MarkKind::Deleted);
        assert_eq!(total, 11);
        // Side by side, a change takes its longer side.
        let (marks, total) = super::marks(&hunks, &shape, true);
        assert_eq!((marks[0].rows, marks[1].row), (2, 8));
        assert_eq!(total, 10);
    }
}
