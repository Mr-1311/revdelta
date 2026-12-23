//! The find bar: ⌘F looks for text in the file the main pane shows, as an
//! editor's find does, over the code editor, the rich editor or a diff.
//! The bar holds the query and its options; each view finds in its own
//! way.
//!
//! - The code editor finds itself: the bar hands it an `EditorSearch`, and
//!   it marks the matches, steps through them and replaces them.
//! - The rich editor marks what a plugin of its document decorates: the
//!   bar sets the plugin's pattern, and steps by selecting a match.
//! - NSH's diff view has no search, so the bar finds in the patch's lines
//!   itself: it counts every match, tints the line of the one it is on
//!   (the view's line selection) and scrolls there, placing the line by
//!   the changes' boxes the view reports.
//!
//! The project search marks its query in a file opened from its results;
//! while the bar is open its query is the one marked, and closing the bar
//! brings the project search's marks back.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nsh_base::rich_editor::model::Node;
use nsh_base::rich_editor::state::{
    ADD_TO_HISTORY, Decoration, DecorationSet, EditorState, Plugin, PluginSpec, TextSelection,
};
use nsh_base::{
    DiffHunkBounds, DiffLineRange, DiffSide, DiffViewApi, DiffViewEvent, EditorApi, EditorCommand,
    EditorSearch, EditorSearchResult, input,
};
use nsh_core::keymap::When;
use nsh_core::prelude::*;
use regex::Regex;

use super::icons::Icon;
use super::kit::{Size, Toggled as _, Tone, btn, c, icon, icon_button, line, tip, tok};
use super::state::{Look, Tab, Ws};
use crate::app::Shown;
use crate::search::{Options, text_pattern};

/// A row of the diff, as `workspace` lays its lines out.
pub const DIFF_LINE_HEIGHT: f32 = 20.0;
/// The rich editor's marks: every match, and the one the bar is on.
const RICH_MATCH: &str = "bg-yellow/25";
const RICH_CURRENT: &str = "bg-yellow/60";

/// What the bar finds in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Editor,
    Rich,
    Diff,
}

impl Target {
    /// Whether matches can be replaced there: a diff is read-only.
    fn replaces(self) -> bool {
        self != Target::Diff
    }
}

/// What the query found where the bar looks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    pub count: usize,
    /// The match the bar is on, from 0.
    pub current: Option<usize>,
    /// Why the query is not a regular expression.
    pub error: Option<SharedString>,
}

/// A match in a diff: the line it is on and where that line shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DiffMatch {
    side: DiffSide,
    /// The line of its side, as the view counts them: the patch's lines
    /// of that side, in order.
    line: u32,
    row: usize,
}

/// A diff's matches, and the rows of its changes (`hunk_bounds` places
/// those).
#[derive(Debug, Clone, Default)]
struct DiffFind {
    matches: Vec<DiffMatch>,
    changes: Vec<Range<usize>>,
}

/// The bar's state, one per tab.
#[derive(Clone, Copy)]
pub struct FindState {
    pub open: Signal<bool>,
    pub query: Signal<String>,
    pub options: Signal<Options>,
    /// The replace field shows.
    pub replacing: Signal<bool>,
    pub replacement: Signal<String>,
    pub found: Signal<Found>,
    pub field: ElementRef,
    pub replace_field: ElementRef,
    /// Bumped by each change of the query, so a late jump to its first
    /// match drops itself.
    generation: Stored<u64>,
    diff: Stored<DiffFind>,
    /// The diff's viewport height, as its `onScroll` reports it.
    viewport: Stored<f32>,
}

impl FindState {
    pub fn new() -> Self {
        Self {
            open: signal(false),
            query: signal(String::new()),
            options: signal(Options::default()),
            replacing: signal(false),
            replacement: signal(String::new()),
            found: signal(Found::default()),
            field: element_ref(),
            replace_field: element_ref(),
            generation: stored(0),
            diff: stored(DiffFind::default()),
            viewport: stored(0.0),
        }
    }

    /// Follows the diff's scroll, for its viewport's height.
    pub fn diff_scrolled(self, event: &DiffViewEvent) {
        if let DiffViewEvent::Scroll(_, _, size) = event {
            self.viewport.with(|viewport| *viewport = size.height.0);
        }
    }

    /// The query as a pattern; `None` while it is empty.
    fn pattern(self) -> Option<Result<Regex, String>> {
        let query = self.query.get_untracked();
        (!query.is_empty()).then(|| text_pattern(&query, self.options.get_untracked()))
    }
}

impl Default for FindState {
    fn default() -> Self {
        Self::new()
    }
}

/// What the main pane shows that the bar can find in (tracked). Not a
/// picture, a PDF or a player, not the Markdown preview, not the Stats
/// page over the pane.
pub fn target(ws: Ws) -> Option<Target> {
    if matches!(ws.tab.get(), Tab::Stats | Tab::Worktrees)
        || ws.diff_error.with(Option::is_some)
        || ws.media.with(Option::is_some)
        || ws.preview.with(Option::is_some)
    {
        return None;
    }
    match ws
        .shown
        .with(|shown| shown.as_ref().map(|s| matches!(s, Shown::File(_))))?
    {
        true => match ws.editing.with(|e| e.as_ref().map(|e| e.look))? {
            Look::Text => Some(Target::Editor),
            Look::Rich => Some(Target::Rich),
            Look::Preview => None,
        },
        false => ws.diff.with(Option::is_some).then_some(Target::Diff),
    }
}

// --- Commands -------------------------------------------------------------------

/// ⌘F (⌥⌘F with `replace`): opens the bar over what shows, its query the
/// selected text if any; with nothing to find in, the project search.
pub fn open(ws: Ws, replace: bool) {
    let Some(target) = untracked(|| target(ws)) else {
        focus_project_search(ws);
        return;
    };
    let find = ws.find;
    if let Some(picked) = selected_text(ws, target).filter(|t| !t.is_empty() && !t.contains('\n')) {
        let query = if find.options.get_untracked().regex {
            regex::escape(&picked)
        } else {
            picked
        };
        find.query.set(query);
    }
    let replace = replace && target.replaces();
    batch(|| {
        find.open.set(true);
        if replace {
            find.replacing.set(true);
        }
    });
    // With a query to replace, the keyboard goes to the replacement.
    let field = if replace && !find.query.with_untracked(String::is_empty) {
        find.replace_field
    } else {
        find.field
    };
    // The bar mounts in the next frame.
    set_timeout(Duration::from_millis(30), move || field.focus());
}

/// ⇧⌘F: the Search tab, its field focused with its query selected, to type
/// over.
pub fn focus_project_search(ws: Ws) {
    ws.focus_search();
    let field = ws.search.field;
    let len = ws.search.query.with_untracked(|q| q.encode_utf16().count()) as u32;
    field.focus();
    // The panel mounts its field in the next frame when the tab was another.
    set_timeout(Duration::from_millis(40), move || {
        field.focus();
        field.set_selection(0, len);
    });
}

/// ⌘G / ⇧⌘G: the next or previous match, opening the bar first.
pub fn step(ws: Ws, forward: bool) {
    let Some(target) = untracked(|| target(ws)) else {
        return;
    };
    if !ws.find.open.get_untracked() {
        open(ws, false);
        return;
    }
    match target {
        Target::Editor => {
            if let Some(api) = ws.editor.api::<EditorApi>() {
                api.run(if forward {
                    EditorCommand::FindNext
                } else {
                    EditorCommand::FindPrevious
                });
            }
        }
        Target::Rich => rich_step(ws, forward),
        Target::Diff => diff_step(ws, forward),
    }
}

/// Esc: closes the bar, its marks with it, and gives the keyboard back to
/// the editor.
pub fn close(ws: Ws) {
    let find = ws.find;
    if !find.open.get_untracked() {
        return;
    }
    let target = untracked(|| target(ws));
    batch(|| {
        find.open.set(false);
        find.found.set(Found::default());
    });
    if let Some(api) = ws.diff_view.api::<DiffViewApi>() {
        api.set_selected_lines(None);
    }
    if let Some(marks) = ws.rich_marks() {
        marks.set(None);
        redecorate(ws);
    }
    if matches!(target, Some(Target::Editor | Target::Rich)) {
        ws.focus_editor();
    }
}

/// Replaces the match the bar is on (and goes to the next), or every one.
pub fn replace(ws: Ws, all: bool) {
    let with = ws.find.replacement.get_untracked();
    match untracked(|| target(ws)) {
        Some(Target::Editor) => {
            if let Some(api) = ws.editor.api::<EditorApi>() {
                if all {
                    api.replace_all(with);
                } else {
                    api.replace(with);
                }
            }
        }
        Some(Target::Rich) => rich_replace(ws, all, &with),
        Some(Target::Diff) | None => {}
    }
}

/// The view's selected text, the query ⌘F starts with.
fn selected_text(ws: Ws, target: Target) -> Option<String> {
    match target {
        Target::Editor => ws.editor.api::<EditorApi>().map(|api| api.selected_text()),
        Target::Rich => {
            let state = ws.rich_session()?.state();
            let (from, to) = (state.selection().from(), state.selection().to());
            Some(state.doc().text_between(from, to, Some("\n"), None))
        }
        Target::Diff => None,
    }
}

/// The query or its options changed: every view finds again, and goes to
/// the first match from where it is.
fn query_changed(ws: Ws) {
    let find = ws.find;
    let generation = find.generation.with(|g| {
        *g += 1;
        *g
    });
    match untracked(|| target(ws)) {
        // The editor takes the new search in its own effect, then reports
        // it: then it goes on to the first match, unless it is on one.
        Some(Target::Editor) => {
            if find.query.with_untracked(String::is_empty) {
                return;
            }
            ws.task(async move {
                timer(Duration::from_millis(1)).await;
                if find.generation.with(|g| *g) != generation {
                    return;
                }
                let on_one = find
                    .found
                    .with_untracked(|f| f.current.is_some() || f.count == 0);
                if !on_one && let Some(api) = ws.editor.api::<EditorApi>() {
                    api.run(EditorCommand::FindNext);
                }
            });
        }
        Some(Target::Rich) => rich_refresh(ws, true),
        Some(Target::Diff) => diff_refresh(ws, true),
        None => {}
    }
}

// --- The code editor ------------------------------------------------------------

/// The search the code editor marks (tracked): the bar's while it is open,
/// else the project search's.
pub fn editor_search(ws: Ws) -> Option<EditorSearch> {
    let find = ws.find;
    if !find.open.get() {
        return ws.editor_search.get();
    }
    let query = find.query.get();
    if query.is_empty() {
        return None;
    }
    let options = find.options.get();
    let mut search = EditorSearch::new(query);
    search.case_sensitive = options.case_sensitive;
    search.whole_word = options.whole_word;
    search.regex = options.regex;
    Some(search)
}

/// Takes what the code editor's search found, for the bar's count.
pub fn editor_found(ws: Ws, result: &EditorSearchResult) {
    let find = ws.find;
    if !find.open.get_untracked() {
        return;
    }
    let found = Found {
        count: result.count as usize,
        current: result.current.map(|c| c as usize),
        error: result.error.clone(),
    };
    if find.found.with_untracked(|f| *f != found) {
        find.found.set(found);
    }
}

// --- The rich editor ------------------------------------------------------------

/// What the find bar has a rich editor's document mark, shared by its
/// plugin and the bar.
#[derive(Clone, Default)]
pub struct RichMarks(Arc<Mutex<Option<Regex>>>);

impl RichMarks {
    /// The plugin that marks the matches in the document.
    pub fn plugin(&self) -> Plugin {
        Arc::new(MarksPlugin(self.clone()))
    }

    fn set(&self, pattern: Option<Regex>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = pattern;
    }

    fn pattern(&self) -> Option<Regex> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Decorates every match of the bar's pattern; the selected one stronger.
struct MarksPlugin(RichMarks);

impl PluginSpec for MarksPlugin {
    fn decorations(&self, state: &EditorState) -> Option<DecorationSet> {
        let pattern = self.0.pattern()?;
        let found = rich_matches(state.doc(), &pattern);
        if found.is_empty() {
            return None;
        }
        let selected = (state.selection().from(), state.selection().to());
        let decorations = found
            .iter()
            .map(|m| {
                let class = if (m.from, m.to) == selected {
                    RICH_CURRENT
                } else {
                    RICH_MATCH
                };
                let attrs = BTreeMap::from([("class".to_string(), class.into())]);
                Decoration::inline(m.from, m.to, attrs)
            })
            .collect();
        Some(DecorationSet::create(state.doc(), decorations))
    }
}

/// A match in a rich editor's document.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RichMatch {
    from: usize,
    to: usize,
    /// The text of its block, and where in it the match is: what a
    /// replacement's groups are taken from.
    block: Arc<str>,
    bytes: Range<usize>,
}

/// Every match of `pattern` in `doc`, block by block: a match does not
/// cross from one paragraph to the next, as text does not.
fn rich_matches(doc: &Node, pattern: &Regex) -> Vec<RichMatch> {
    let mut found = Vec::new();
    doc.descendants(&mut |node, pos, _, _| {
        if !node.is_textblock() {
            return true;
        }
        // The block's text, and where each piece of it starts: its byte in
        // the text and its position in the document. An inline node that
        // is not text (an image, a line break) is one character.
        let mut text = String::new();
        let mut pieces: Vec<(usize, usize)> = Vec::new();
        node.for_each(&mut |child, offset, _| {
            pieces.push((text.len(), pos + 1 + offset));
            match child.text() {
                Some(piece) => text.push_str(piece),
                None => text.push('\u{FFFC}'),
            }
        });
        let block: Arc<str> = text.as_str().into();
        let position = |byte: usize| -> usize {
            let at = pieces.partition_point(|(start, _)| *start <= byte);
            let (start, pos) = pieces[at.saturating_sub(1)];
            pos + text[start..byte].encode_utf16().count()
        };
        for m in pattern.find_iter(&text) {
            if m.is_empty() || pieces.is_empty() {
                continue;
            }
            found.push(RichMatch {
                from: position(m.start()),
                to: position(m.end()),
                block: block.clone(),
                bytes: m.range(),
            });
        }
        false
    });
    found
}

/// The rich editor's matches now, and the one its selection is on.
fn rich_found(ws: Ws) -> Option<(Vec<RichMatch>, Option<usize>)> {
    let pattern = ws.rich_marks()?.pattern()?;
    let state = ws.rich_session()?.state();
    let found = rich_matches(state.doc(), &pattern);
    let selected = (state.selection().from(), state.selection().to());
    let current = found.iter().position(|m| (m.from, m.to) == selected);
    Some((found, current))
}

/// Has the rich editor draw its decorations again: a transaction that
/// changes nothing, which undo skips.
fn redecorate(ws: Ws) {
    let Some(session) = ws.rich_session() else {
        return;
    };
    let mut tr = session.state().tr();
    tr.set_meta(ADD_TO_HISTORY, false.into());
    session.dispatch(tr).ok();
}

/// Sets the bar's query on the rich editor; with `jump`, goes to the first
/// match from the caret unless the selection is on one.
fn rich_refresh(ws: Ws, jump: bool) {
    let Some(marks) = ws.rich_marks() else {
        return;
    };
    let find = ws.find;
    let (pattern, error) = match find.pattern() {
        Some(Ok(pattern)) => (Some(pattern), None),
        Some(Err(error)) => (None, Some(SharedString::from(error))),
        None => (None, None),
    };
    marks.set(pattern);
    redecorate(ws);
    let (found, current) = rich_found(ws).unwrap_or_default();
    if jump && current.is_none() && !found.is_empty() {
        rich_step(ws, true);
        return;
    }
    find.found.set(Found {
        count: found.len(),
        current,
        error,
    });
}

/// Follows an edit in the rich editor: its matches moved.
pub fn rich_edited(ws: Ws) {
    if !ws.find.open.get_untracked() || untracked(|| target(ws)) != Some(Target::Rich) {
        return;
    }
    let (found, current) = rich_found(ws).unwrap_or_default();
    ws.find.found.update(|f| {
        f.count = found.len();
        f.current = current;
    });
}

/// Selects the next (or previous) match in the rich editor, wrapping, and
/// scrolls to it.
fn rich_step(ws: Ws, forward: bool) {
    let (Some(session), Some((found, current))) = (ws.rich_session(), rich_found(ws)) else {
        return;
    };
    if found.is_empty() {
        return;
    }
    let state = session.state();
    let from = state.selection().from();
    let len = found.len();
    let next = match (current, forward) {
        (Some(ix), true) => (ix + 1) % len,
        (Some(ix), false) => (ix + len - 1) % len,
        (None, true) => found.iter().position(|m| m.from >= from).unwrap_or(0),
        (None, false) => found.iter().rposition(|m| m.from < from).unwrap_or(len - 1),
    };
    let m = &found[next];
    let mut tr = state.tr();
    tr.set_selection(TextSelection::create(state.doc(), m.from, Some(m.to)));
    tr.scroll_into_view();
    session.dispatch(tr).ok();
    ws.find.found.set(Found {
        count: found.len(),
        current: Some(next),
        error: None,
    });
}

/// Replaces in the rich editor: the selected match (then goes to the
/// next), or every match as one edit.
fn rich_replace(ws: Ws, all: bool, with: &str) {
    let (Some(session), Some((found, current))) = (ws.rich_session(), rich_found(ws)) else {
        return;
    };
    let regex = ws.find.options.get_untracked().regex;
    let pattern = ws.rich_marks().and_then(|marks| marks.pattern());
    let replacement = |m: &RichMatch| -> String {
        match (&pattern, regex) {
            (Some(pattern), true) => pattern
                .captures_at(&m.block, m.bytes.start)
                .filter(|caps| caps.get(0).is_some_and(|all| all.range() == m.bytes))
                .map(|caps| {
                    let mut out = String::new();
                    caps.expand(with, &mut out);
                    out
                })
                .unwrap_or_else(|| with.to_string()),
            _ => with.to_string(),
        }
    };
    let state = session.state();
    let mut tr = state.tr();
    if all {
        if found.is_empty() {
            return;
        }
        for m in found.iter().rev() {
            tr.insert_text(&replacement(m), Some(m.from), Some(m.to));
        }
        session.dispatch(tr).ok();
        ws.rich_changed();
        return;
    }
    let Some(ix) = current else {
        rich_step(ws, true);
        return;
    };
    let m = &found[ix];
    tr.insert_text(&replacement(m), Some(m.from), Some(m.to));
    session.dispatch(tr).ok();
    ws.rich_changed();
    rich_step(ws, true);
}

// --- The diff -------------------------------------------------------------------

/// A line of a patch: its side, its line there, the row it shows on and
/// its text.
type PatchLine<'a> = (DiffSide, u32, usize, &'a str);

/// The rows of a patch's lines, as they are read.
#[derive(Default)]
struct Rows<'a> {
    split: bool,
    lines: Vec<PatchLine<'a>>,
    changes: Vec<Range<usize>>,
    rows: usize,
    old_at: u32,
    new_at: u32,
    deleted: Vec<&'a str>,
    added: Vec<&'a str>,
}

impl<'a> Rows<'a> {
    /// Lays out the change read so far: its deleted lines, then its added
    /// ones; side by side, a row for each pair.
    fn flush(&mut self) {
        if self.deleted.is_empty() && self.added.is_empty() {
            return;
        }
        let start = self.rows;
        let (deleted, added) = (
            std::mem::take(&mut self.deleted),
            std::mem::take(&mut self.added),
        );
        let (old_rows, new_rows) = (deleted.len(), added.len());
        for (i, text) in deleted.into_iter().enumerate() {
            self.lines
                .push((DiffSide::Old, self.old_at, start + i, text));
            self.old_at += 1;
        }
        let added_start = if self.split { start } else { start + old_rows };
        for (i, text) in added.into_iter().enumerate() {
            self.lines
                .push((DiffSide::New, self.new_at, added_start + i, text));
            self.new_at += 1;
        }
        self.rows += if self.split {
            old_rows.max(new_rows)
        } else {
            old_rows + new_rows
        };
        self.changes.push(start..self.rows);
    }
}

/// The lines of a patch with the rows the diff view shows them on, and the
/// rows of each change: a patch hunk's header is a row, each unchanged
/// line one, and a change's deleted lines then its added ones (side by
/// side in `split`: a row for each pair). A file's header is a row when
/// the patch has several.
fn patch_rows(patch: &str, split: bool) -> (Vec<PatchLine<'_>>, Vec<Range<usize>>) {
    let several = patch
        .lines()
        .filter(|l| l.starts_with("diff --git "))
        .count()
        > 1;
    let mut out = Rows {
        split,
        ..Rows::default()
    };
    // The old and new lines the hunk still has.
    let mut left = (0usize, 0usize);
    for text in patch.split('\n') {
        if left == (0, 0) {
            out.flush();
            if several && text.starts_with("diff --git ") {
                out.rows += 1;
            }
            if let Some(counts) = hunk_counts(text) {
                out.rows += 1;
                left = counts;
            }
            continue;
        }
        match text.as_bytes().first() {
            Some(b'-') => {
                out.deleted.push(&text[1..]);
                left.0 = left.0.saturating_sub(1);
            }
            Some(b'+') => {
                out.added.push(&text[1..]);
                left.1 = left.1.saturating_sub(1);
            }
            Some(b'\\') => {}
            _ => {
                out.flush();
                let line = out.new_at;
                out.lines
                    .push((DiffSide::New, line, out.rows, text.get(1..).unwrap_or("")));
                out.rows += 1;
                out.old_at += 1;
                out.new_at += 1;
                left = (left.0.saturating_sub(1), left.1.saturating_sub(1));
            }
        }
    }
    out.flush();
    (out.lines, out.changes)
}

/// The old and new line counts of a hunk header (`@@ -1,4 +1,5 @@`).
fn hunk_counts(header: &str) -> Option<(usize, usize)> {
    let rest = header.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let count = |range: &str| -> Option<usize> {
        match range.split_once(',') {
            Some((_, count)) => count.parse().ok(),
            None => range.parse::<usize>().ok().map(|_| 1),
        }
    };
    Some((count(old)?, count(new)?))
}

/// Every match of `pattern` in `patch`'s lines, in the order they show.
fn diff_matches(patch: &str, split: bool, pattern: &Regex) -> DiffFind {
    let (lines, changes) = patch_rows(patch, split);
    let mut matches: Vec<DiffMatch> = lines
        .iter()
        .flat_map(|&(side, line, row, text)| {
            pattern
                .find_iter(text)
                .filter(|m| !m.is_empty())
                .map(move |_| DiffMatch { side, line, row })
        })
        .collect();
    // Side by side, a row's old line comes before its new one.
    matches.sort_by_key(|m| (m.row, m.side == DiffSide::New));
    DiffFind { matches, changes }
}

/// The top of `row` in the diff's rows: from the box of the change at or
/// before it, which the view reports as it lays out (wrapped lines and
/// all), counting a line for each row past it; a line for each row from
/// the top when the changes do not line up with the view's.
fn row_top(row: usize, changes: &[Range<usize>], bounds: &[DiffHunkBounds]) -> f32 {
    let lh = DIFF_LINE_HEIGHT;
    if bounds.len() != changes.len() || bounds.is_empty() {
        return row as f32 * lh;
    }
    let mut bounds = bounds.to_vec();
    bounds.sort_by_key(|b| b.index);
    match changes.iter().rposition(|change| change.start <= row) {
        Some(k) => {
            let (change, b) = (&changes[k], bounds[k].bounds);
            let (top, height) = (b.origin.y.0, b.size.height.0);
            if row < change.end {
                (top + (row - change.start) as f32 * lh).min(top + height - lh)
            } else {
                top + height + (row - change.end) as f32 * lh
            }
        }
        None => (bounds[0].bounds.origin.y.0 - (changes[0].start - row) as f32 * lh).max(0.0),
    }
}

/// Whether the diff shows side by side, as `workspace` decides (tracked).
fn diff_split(ws: Ws) -> bool {
    ws.split.get()
        && ws.diff.with(|d| {
            d.as_ref()
                .is_some_and(|d| d.additions > 0 && d.deletions > 0)
        })
}

/// Finds the bar's query in the shown diff; with `jump`, goes to the first
/// match from the top of the view.
fn diff_refresh(ws: Ws, jump: bool) {
    let find = ws.find;
    let Some(patch) = ws
        .diff
        .with_untracked(|d| d.as_ref().map(|d| d.patch.clone()))
    else {
        return;
    };
    let split = untracked(|| diff_split(ws));
    let (found, error) = match find.pattern() {
        Some(Ok(pattern)) => (diff_matches(&patch, split, &pattern), None),
        Some(Err(error)) => (DiffFind::default(), Some(SharedString::from(error))),
        None => (DiffFind::default(), None),
    };
    let count = found.matches.len();
    find.diff.with(|diff| *diff = found);
    find.found.set(Found {
        count,
        current: None,
        error,
    });
    let api = ws.diff_view.api::<DiffViewApi>();
    if let Some(api) = &api {
        api.set_selected_lines(None);
    }
    if !jump || count == 0 {
        return;
    }
    // The first match at or below the top of the view.
    let first = api.map_or(0, |api| {
        let (top, bounds) = (api.scroll_offset().y.0, api.hunk_bounds());
        find.diff.with(|diff| {
            diff.matches
                .iter()
                .position(|m| row_top(m.row, &diff.changes, &bounds) >= top)
                .unwrap_or(0)
        })
    });
    diff_go(ws, first);
}

/// Goes to match `ix` of the diff: tints its line and scrolls it into view.
fn diff_go(ws: Ws, ix: usize) {
    let find = ws.find;
    let Some((m, y)) = find.diff.with(|diff| {
        let m = *diff.matches.get(ix)?;
        let bounds = ws
            .diff_view
            .api::<DiffViewApi>()
            .map(|api| api.hunk_bounds())
            .unwrap_or_default();
        Some((m, row_top(m.row, &diff.changes, &bounds)))
    }) else {
        return;
    };
    find.found.update(|f| f.current = Some(ix));
    let Some(api) = ws.diff_view.api::<DiffViewApi>() else {
        return;
    };
    let mut range = DiffLineRange::default();
    range.side = m.side;
    range.start = m.line;
    range.end = m.line;
    api.set_selected_lines(Some(range));
    let viewport = find.viewport.with(|v| *v);
    let top = api.scroll_offset().y.0;
    let lh = DIFF_LINE_HEIGHT;
    if viewport <= 0.0 || y < top || y + lh > top + viewport {
        // A third of the way down, as an editor reveals a match.
        let to = (y - viewport / 3.0).max(0.0);
        api.set_scroll_offset(point(px(0.0), px(to)));
    }
}

/// The next (or previous) match of the diff, wrapping.
fn diff_step(ws: Ws, forward: bool) {
    let count = ws.find.diff.with(|diff| diff.matches.len());
    if count == 0 {
        return;
    }
    let current = ws.find.found.with_untracked(|f| f.current);
    let next = match (current, forward) {
        (None, true) => 0,
        (None, false) => count - 1,
        (Some(ix), true) => (ix + 1) % count,
        (Some(ix), false) => (ix + count - 1) % count,
    };
    diff_go(ws, next);
}

// --- The bar --------------------------------------------------------------------

/// The bar over the main pane's file, while it is open there.
pub fn bar(ws: Ws) -> impl IntoElement {
    let target = computed(move || target(ws));
    let find = ws.find;
    dynamic(move || {
        if !find.open.get() {
            return None;
        }
        let target = target.get()?;
        Some(bar_for(ws, target))
    })
}

fn bar_for(ws: Ws, target: Target) -> View {
    let find = ws.find;
    // A new query, other options or another file: find again. The diff
    // finds again in a new patch or layout, the rich editor in a new
    // document (not as its file turns unsaved).
    let patch = computed(move || ws.diff.with(|d| d.as_ref().map(|d| d.load)));
    let split = computed(move || diff_split(ws));
    let doc = computed(move || {
        ws.editing
            .with(|e| e.as_ref().map(|e| (e.path.clone(), e.load)))
    });
    effect(move || {
        find.query.with(|_| ());
        find.options.with(|_| ());
        match target {
            Target::Diff => {
                patch.get();
                split.get();
            }
            Target::Rich => {
                doc.get();
            }
            Target::Editor => {}
        }
        untracked(|| query_changed(ws));
    });
    let replaces = target.replaces();
    view()
        .flex_none()
        .test_id("find-bar")
        .py_1()
        .pl_1()
        .pr_2()
        .gap_1()
        .border_b_1()
        .border_color(c("border"))
        .bg(c("sidebar"))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(if replaces {
                    let icon_ = move || {
                        if find.replacing.get() {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        }
                    };
                    dynamic(move || {
                        icon_button(icon_(), "Toggle Replace (⌥⌘F)", move || {
                            find.replacing.update(|on| *on = !*on)
                        })
                        .test_id("find-toggle-replace")
                    })
                    .into_element()
                } else {
                    view().w(px(24.0)).into_element()
                })
                .child(find_field(ws))
                .child(count_label(find))
                .child(icon_button(
                    Icon::ChevronUp,
                    "Previous Match (⇧⌘G)",
                    move || step(ws, false),
                ))
                .child(icon_button(
                    Icon::ChevronDown,
                    "Next Match (⌘G)",
                    move || step(ws, true),
                ))
                .child(view().flex_1())
                .child(
                    icon_button(Icon::X, "Close (Esc)", move || close(ws)).test_id("find-close"),
                ),
        )
        .child(when(
            move || replaces && find.replacing.get(),
            move || replace_row(ws),
        ))
}

/// A field of the bar: an input in a box, `trailing` at its end.
fn boxed(field: Input, focused: Signal<bool>, trailing: Option<View>) -> View {
    view()
        .flex_row()
        .flex_shrink(1.0)
        .items_center()
        .w(px(340.0))
        .min_w(px(140.0))
        .h(px(26.0))
        .pl_2()
        .pr_0p5()
        .gap_1()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if focused.get() {
                tok("ring")
            } else {
                tok("input")
            }
        })
        .bg(c("background"))
        .child(
            field
                .on_focus(move |_: &()| focused.set(true))
                .on_blur(move |_: &()| focused.set(false))
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(13.0))
                .text_color(c("foreground"))
                .placeholder_color(move || color(tok("muted-foreground"))),
        )
        .child(trailing)
}

fn find_field(ws: Ws) -> View {
    let find = ws.find;
    let focused = signal(false);
    let toggle =
        |which: Icon, hint: &'static str, on: fn(&Options) -> bool, flip: fn(&mut Options)| {
            tip(
                btn(Tone::Ghost, Size::Tiny, Some(which), None, move || {
                    find.options.update(flip)
                })
                .toggled(move || find.options.with(on))
                .label(hint),
                hint,
            )
        };
    let field = input()
        .element_ref(&find.field)
        .value(move || find.query.get())
        .on_change(move |text_: &str| find.query.set(text_.to_owned()))
        // ↵ steps on, the keyboard staying in the field.
        .on_submit(move |_: &str| step(ws, true))
        .submit_behavior(SubmitBehavior::Submit)
        .select_text_on_focus(true)
        .placeholder("Find")
        .label("Find")
        .test_id("find-field");
    let toggles = view()
        .flex_row()
        .flex_none()
        .items_center()
        // The field's own keys: ⇧↵ goes back, Esc closes.
        .child(dynamic(move || {
            focused.get().then(|| {
                let keys = KeyOptions {
                    when: When::Always,
                    ..Default::default()
                };
                on_key_with("shift+enter", keys, move |_| step(ws, false));
                on_key_with("escape", keys, move |_| close(ws));
                view()
            })
        }))
        .child(toggle(
            Icon::CaseSensitive,
            "Match Case",
            |o| o.case_sensitive,
            |o| o.case_sensitive ^= true,
        ))
        .child(toggle(
            Icon::WholeWord,
            "Whole Word",
            |o| o.whole_word,
            |o| o.whole_word ^= true,
        ))
        .child(toggle(
            Icon::Regex,
            "Regular Expression",
            |o| o.regex,
            |o| o.regex ^= true,
        ));
    boxed(field, focused, Some(toggles))
}

/// "3 of 17", "No results", or why the query is not a regular expression.
fn count_label(find: FindState) -> View {
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .min_w(px(72.0))
        .px_1()
        .child(dynamic(move || {
            let found = find.found.get();
            if let Some(error) = found.error {
                return Some(
                    tip(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(icon(Icon::CircleX, 12.0, c("danger")))
                            .child(line("Invalid").text_xs().text_color(c("danger"))),
                        error,
                    )
                    .into_element(),
                );
            }
            if find.query.with(String::is_empty) {
                return None;
            }
            let label = match (found.count, found.current) {
                (0, _) => "No results".to_string(),
                (count, Some(ix)) => format!("{} of {count}", ix + 1),
                (1, None) => "1 result".to_string(),
                (count, None) => format!("{count} results"),
            };
            let none = found.count == 0;
            Some(
                line(label)
                    .text_xs()
                    .text_color(move || {
                        if none {
                            tok("danger")
                        } else {
                            tok("muted-foreground")
                        }
                    })
                    .test_id("find-count")
                    .into_element(),
            )
        }))
}

fn replace_row(ws: Ws) -> View {
    let find = ws.find;
    let focused = signal(false);
    let field = input()
        .element_ref(&find.replace_field)
        .value(move || find.replacement.get())
        .on_change(move |text_: &str| find.replacement.set(text_.to_owned()))
        .on_submit(move |_: &str| replace(ws, false))
        .submit_behavior(SubmitBehavior::Submit)
        .placeholder("Replace")
        .label("Replace")
        .test_id("replace-field");
    let keys = view().child(dynamic(move || {
        focused.get().then(|| {
            let keys = KeyOptions {
                when: When::Always,
                ..Default::default()
            };
            // ⌘↵ replaces every match, over the commit's.
            on_key_with("mod+enter", keys, move |_| replace(ws, true));
            on_key_with("escape", keys, move |_| close(ws));
            view()
        })
    }));
    let any = move || find.found.with(|f| f.count > 0);
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .pl(px(28.0))
        .child(boxed(field, focused, Some(keys)))
        .child(
            tip(
                btn(
                    Tone::Ghost,
                    Size::Tiny,
                    None,
                    Some("Replace".into()),
                    move || replace(ws, false),
                )
                .disabled(move || !any())
                .test_id("replace-one"),
                "Replace this match and go to the next (↵)",
            )
            .ml_1(),
        )
        .child(tip(
            btn(
                Tone::Ghost,
                Size::Tiny,
                None,
                Some("Replace All".into()),
                move || replace(ws, true),
            )
            .disabled(move || !any())
            .test_id("replace-all"),
            "Replace every match (⌘↵)",
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "\
diff --git a/a.txt b/a.txt
index 1..2 100644
--- a/a.txt
+++ b/a.txt
@@ -1,4 +1,4 @@ fn top
 one
-two apples
+two pears
 three
 four apples
@@ -10,2 +10,3 @@
 ten
+--- apples
 eleven
";

    fn pattern(query: &str) -> Regex {
        text_pattern(query, Options::default()).unwrap()
    }

    #[test]
    fn a_patch_lays_out_as_the_diff_shows_it() {
        let (lines, changes) = patch_rows(PATCH, false);
        let rows: Vec<_> = lines
            .iter()
            .map(|&(side, line, row, text)| (side == DiffSide::Old, line, row, text))
            .collect();
        assert_eq!(
            rows,
            [
                (false, 0, 1, "one"),
                (true, 1, 2, "two apples"),
                (false, 1, 3, "two pears"),
                (false, 2, 4, "three"),
                (false, 3, 5, "four apples"),
                (false, 4, 7, "ten"),
                // A line of the hunk, though it reads as a header.
                (false, 5, 8, "--- apples"),
                (false, 6, 9, "eleven"),
            ]
        );
        assert_eq!(changes, [2..4, 8..9]);
        // Side by side, a deleted and an added line share a row.
        let (lines, changes) = patch_rows(PATCH, true);
        assert_eq!(lines[2].2, 2);
        assert_eq!(changes, [2..3, 7..8]);
    }

    #[test]
    fn the_diff_finds_on_both_sides() {
        let found = diff_matches(PATCH, false, &pattern("apples"));
        let at: Vec<_> = found.matches.iter().map(|m| (m.row, m.line)).collect();
        assert_eq!(at, [(2, 1), (5, 3), (8, 5)]);
        assert_eq!(found.matches[0].side, DiffSide::Old);
    }

    #[test]
    fn rows_are_placed_by_the_changes_boxes() {
        let changes = [2..4, 8..9];
        // No boxes yet: a line a row.
        assert_eq!(row_top(5, &changes, &[]), 100.0);
        let mut first = DiffHunkBounds::default();
        first.index = 0;
        first.bounds = Bounds::new(point(px(0.0), px(50.0)), size(px(10.0), px(60.0)));
        let mut second = DiffHunkBounds::default();
        second.index = 1;
        second.bounds = Bounds::new(point(px(0.0), px(200.0)), size(px(10.0), px(20.0)));
        let bounds = [second, first];
        // In a change, under its top; past it, under its bottom.
        assert_eq!(row_top(3, &changes, &bounds), 70.0);
        assert_eq!(row_top(5, &changes, &bounds), 130.0);
        assert_eq!(row_top(8, &changes, &bounds), 200.0);
        // Before the first, above it.
        assert_eq!(row_top(1, &changes, &bounds), 30.0);
    }

    #[test]
    fn hunk_headers_give_their_counts() {
        assert_eq!(hunk_counts("@@ -1,4 +1,5 @@ fn main"), Some((4, 5)));
        assert_eq!(hunk_counts("@@ -3 +3 @@"), Some((1, 1)));
        assert_eq!(hunk_counts("@@ -0,0 +1,2 @@"), Some((0, 2)));
        assert_eq!(hunk_counts(" context"), None);
    }
}
