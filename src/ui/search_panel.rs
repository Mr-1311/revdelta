//! The Search tab: one field that finds files by name and the lines of
//! text that contain the query. ↑ and ↓ step through the results, showing
//! each; ↵ opens the shown one in the editor.

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::actions;
use super::changes_panel::{ROW_HEIGHT, file_menu_items};
use super::icons::Icons;
use super::workspace::{SidebarTab, Workspace};
use super::{empty_state, file_icon, row_icon, selected_row};
use crate::app::Shown;
use crate::search::{self, MAX_LINES, Options, Results};

/// Typing settles for this long before a search starts.
const DEBOUNCE: Duration = Duration::from_millis(140);
/// Lines kept in view above and below a revealed match.
const REVEAL_MARGIN: usize = 8;
/// File names shown before "Show more".
const FEW_NAMES: usize = 6;

/// The Search tab's state.
pub(super) struct ProjectSearch {
    pub(super) input: Entity<InputState>,
    pub(super) options: Options,
    pub(super) results: Results,
    /// The query and options `results` answer.
    searched: Option<(String, Options)>,
    pub(super) error: Option<SharedString>,
    pub(super) running: bool,
    generation: u64,
    cancel: Arc<AtomicBool>,
    task: Option<Task<()>>,
    /// The result the keyboard is on; shown in the main pane.
    pub(super) active: Option<Hit>,
    /// Files whose matching lines are hidden.
    collapsed: HashSet<PathBuf>,
    /// Every kept file name is listed, not only the first few.
    all_names: bool,
    scroll: UniformListScrollHandle,
}

/// A result that can be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Hit {
    Name(PathBuf),
    Line {
        path: PathBuf,
        /// 0-based line number.
        line: usize,
        /// Byte range of the match within that line.
        first: Range<usize>,
    },
}

/// Where to put the editor's selection once a file has loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reveal {
    pub(super) path: PathBuf,
    line: usize,
    first: Range<usize>,
    /// Move focus into the editor, to start editing there.
    focus: bool,
}

/// One line of the results list. Indices are into `Results`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    NamesHeader,
    Name(usize),
    MoreNames(usize),
    TextHeader,
    File(usize),
    Line(usize, usize),
    Truncated,
}

impl ProjectSearch {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        Self {
            input: cx.new(|cx| InputState::new(window, cx).placeholder("Search files and text")),
            options: Options::default(),
            results: Results::default(),
            searched: None,
            error: None,
            running: false,
            generation: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            task: None,
            active: None,
            collapsed: HashSet::new(),
            all_names: false,
            scroll: UniformListScrollHandle::new(),
        }
    }

    /// A search has run (or failed) for the current query.
    pub(super) fn searched_any(&self) -> bool {
        self.searched.is_some()
    }

    pub(super) fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    fn rows(&self) -> Vec<Row> {
        let results = &self.results;
        let mut rows = Vec::new();
        if !results.names.is_empty() {
            rows.push(Row::NamesHeader);
            let shown = if self.all_names || results.names.len() <= FEW_NAMES + 1 {
                results.names.len()
            } else {
                FEW_NAMES
            };
            rows.extend((0..shown).map(Row::Name));
            if shown < results.names.len() {
                rows.push(Row::MoreNames(results.names.len() - shown));
            }
        }
        if !results.files.is_empty() {
            rows.push(Row::TextHeader);
            for (file_ix, file) in results.files.iter().enumerate() {
                rows.push(Row::File(file_ix));
                if !self.collapsed.contains(&file.path) {
                    rows.extend((0..file.lines.len()).map(|line| Row::Line(file_ix, line)));
                }
            }
            if results.truncated {
                rows.push(Row::Truncated);
            }
        }
        rows
    }

    fn hit(&self, row: Row) -> Option<Hit> {
        match row {
            Row::Name(ix) => Some(Hit::Name(self.results.names[ix].path.clone())),
            Row::Line(file, line) => {
                let file = &self.results.files[file];
                let line = &file.lines[line];
                Some(Hit::Line {
                    path: file.path.clone(),
                    line: line.line,
                    first: line.first.clone(),
                })
            }
            _ => None,
        }
    }

    /// Every result the keyboard can land on, top to bottom, with its row.
    fn hits(&self) -> Vec<(usize, Hit)> {
        self.rows()
            .into_iter()
            .enumerate()
            .filter_map(|(ix, row)| Some((ix, self.hit(row)?)))
            .collect()
    }
}

impl Workspace {
    /// Shows the Search tab with its field focused and its text selected,
    /// ready to type over.
    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(SidebarTab::Search, cx);
        self.search.input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    pub(super) fn search_input_event(
        &mut self,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => self.schedule_search(true, cx),
            InputEvent::PressEnter { .. } => {
                let hit = self
                    .search
                    .active
                    .clone()
                    .or_else(|| self.search.hits().into_iter().next().map(|(_, hit)| hit));
                if let Some(hit) = hit {
                    self.open_hit(hit, true, window, cx);
                }
            }
            _ => {}
        }
    }

    /// Runs the search for what the field holds, after a pause while the
    /// user is still typing.
    pub(super) fn schedule_search(&mut self, debounce: bool, cx: &mut Context<Self>) {
        let search = &mut self.search;
        search.generation += 1;
        search.cancel.store(true, Ordering::Relaxed);
        let query = search.query(cx);
        let (Some(project), false) = (self.project.clone(), query.is_empty()) else {
            search.task = None;
            search.running = false;
            search.results = Results::default();
            search.searched = None;
            search.error = None;
            search.active = None;
            cx.notify();
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        search.cancel = cancel.clone();
        search.running = true;
        let generation = search.generation;
        let options = search.options;
        search.task = Some(cx.spawn(async move |this, cx| {
            if debounce && !cfg!(test) {
                cx.background_executor().timer(DEBOUNCE).await;
            }
            let asked = query.clone();
            let result = cx
                .background_spawn(async move { search::search(&project, &asked, options, &cancel) })
                .await;
            this.update(cx, |this, cx| {
                let search = &mut this.search;
                if search.generation != generation {
                    return;
                }
                search.running = false;
                let new_query = search.searched.as_ref() != Some(&(query.clone(), options));
                match result {
                    Ok(results) => {
                        search.results = results;
                        search.error = None;
                    }
                    Err(message) => {
                        search.results = Results::default();
                        search.error = Some(message.into());
                    }
                }
                search.searched = Some((query, options));
                if new_query {
                    search.all_names = false;
                    search.collapsed.clear();
                    search.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
                // The keyboard stays on its result while it is still there.
                let hits = search.hits();
                if search
                    .active
                    .as_ref()
                    .is_none_or(|active| new_query || !hits.iter().any(|(_, hit)| hit == active))
                {
                    search.active = None;
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn toggle_search_option(&mut self, toggle: fn(&mut Options), cx: &mut Context<Self>) {
        toggle(&mut self.search.options);
        self.schedule_search(false, cx);
    }

    /// Moves the keyboard to the next or previous result and shows it.
    pub(super) fn step_search(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hits = self.search.hits();
        if hits.is_empty() {
            return;
        }
        let current = self
            .search
            .active
            .as_ref()
            .and_then(|active| hits.iter().position(|(_, hit)| hit == active));
        let next = match (current, forward) {
            (None, true) => 0,
            (None, false) => hits.len() - 1,
            (Some(ix), true) => (ix + 1).min(hits.len() - 1),
            (Some(ix), false) => ix.saturating_sub(1),
        };
        let (row, hit) = hits[next].clone();
        self.search
            .scroll
            .scroll_to_item(row, ScrollStrategy::Center);
        self.open_hit(hit, false, window, cx);
    }

    /// Empties the field, or, when it is empty already, leaves it.
    pub(super) fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.query(cx).is_empty() {
            self.focus_handle.focus(window, cx);
            return;
        }
        self.search
            .input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.schedule_search(false, cx);
    }

    /// Shows a result: a file, or a file with the match selected.
    fn open_hit(&mut self, hit: Hit, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.search.active = Some(hit.clone());
        match hit {
            Hit::Name(path) => {
                self.reveal = None;
                let shown = Shown::File(path);
                if self.shown.as_ref() == Some(&shown) {
                    if focus {
                        self.editor
                            .update(cx, |editor, cx| editor.focus(window, cx));
                    }
                } else {
                    self.open(shown, window, cx);
                }
            }
            Hit::Line { path, line, first } => {
                let loaded = self
                    .editing
                    .as_ref()
                    .is_some_and(|editing| editing.path == path);
                self.reveal = Some(Reveal {
                    path: path.clone(),
                    line,
                    first,
                    focus,
                });
                if loaded {
                    self.apply_reveal(window, cx);
                } else {
                    self.open(Shown::File(path), window, cx);
                }
            }
        }
        cx.notify();
    }

    /// Selects the match a result pointed at, now that its file is in the
    /// editor, and marks every other match of the query there.
    pub(super) fn apply_reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reveal) = self.reveal.take() else {
            return;
        };
        let options = self.search.options;
        let query = self.search.query(cx);
        self.editor.update(cx, |editor, cx| {
            use gpui_kit::component::input::RopeExt as _;
            let text = editor.text();
            let lines = text.lines_len();
            if reveal.line >= lines {
                return;
            }
            let start = text.line_start_offset(reveal.line);
            let end_of_line = text.line_end_offset(reveal.line);
            let range = (start + reveal.first.start).min(end_of_line)
                ..(start + reveal.first.end).min(end_of_line);
            // Scrolling only brings a selection just into view; passing by
            // lines a little above and below it first leaves room around it.
            let around = |line: usize| text.line_start_offset(line.min(lines - 1));
            let (above, below) = (
                around(reveal.line.saturating_sub(REVEAL_MARGIN)),
                around(reveal.line + REVEAL_MARGIN),
            );
            if options.regex || options.whole_word {
                editor.close_search(cx);
            } else {
                editor.set_search_query(query, !options.case_sensitive, cx);
            }
            editor.set_selected_range(range.clone(), cx);
            if reveal.focus {
                editor.focus(window, cx);
            }
            // Scrolling waits for the next layout and only the last request
            // counts, so each step gets a frame of its own.
            let editor = cx.entity().downgrade();
            reveal_in_frames(editor, vec![above..above, below..below, range], window);
        });
        cx.notify();
    }

    pub(super) fn render_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let options = self.search.options;
        let toggle = |id: &'static str, icon: Icons, tip: &'static str, on: bool| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .selected(on)
                .toggled(on)
                .tooltip(tip)
        };
        let field = Input::new(&self.search.input)
            .cleanable(true)
            .prefix(
                Icon::new(IconName::Search)
                    .small()
                    .text_color(theme.muted_foreground),
            )
            .suffix(
                h_flex()
                    .gap_0p5()
                    .child(
                        toggle(
                            "search-case",
                            Icons::CaseSensitive,
                            "Match Case",
                            options.case_sensitive,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_search_option(|o| o.case_sensitive ^= true, cx)
                        })),
                    )
                    .child(
                        toggle(
                            "search-word",
                            Icons::WholeWord,
                            "Whole Word",
                            options.whole_word,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_search_option(|o| o.whole_word ^= true, cx)
                        })),
                    )
                    .child(
                        toggle(
                            "search-regex",
                            Icons::Regex,
                            "Regular Expression",
                            options.regex,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_search_option(|o| o.regex ^= true, cx)
                        })),
                    ),
            );
        v_flex()
            .flex_1()
            .min_h_0()
            .key_context("ProjectSearch")
            .on_action(cx.listener(|this, _: &actions::SearchNext, window, cx| {
                this.step_search(true, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &actions::SearchPrevious, window, cx| {
                    this.step_search(false, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &actions::ClearSearch, window, cx| {
                this.clear_search(window, cx)
            }))
            .child(
                v_flex()
                    .flex_none()
                    .px_2()
                    .pb_2()
                    .gap_1p5()
                    .child(div().id("search-field").test_support().child(field))
                    .when_some(self.search.error.clone(), |this, error| {
                        this.child(
                            h_flex()
                                .gap_1p5()
                                .px_1()
                                .text_xs()
                                .text_color(theme.danger)
                                .child(Icon::new(IconName::CircleX).xsmall())
                                .child(div().min_w_0().child(error)),
                        )
                    }),
            )
            .child(self.render_search_results(cx))
            .into_any_element()
    }

    fn render_search_results(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.project.is_none() {
            return empty_state(
                Icons::FolderOpen,
                "No project open",
                Some("Add a folder to search its files.".into()),
                cx,
            );
        }
        let query = self.search.query(cx);
        if query.is_empty() {
            return empty_state(
                Icons::TextSearch,
                "Search the project",
                Some(
                    "Find files by name and lines by their text. Files that .gitignore \
                     skips are left out."
                        .into(),
                ),
                cx,
            );
        }
        let rows = self.search.rows();
        if rows.is_empty() {
            if self.search.running || self.search.searched.is_none() {
                return empty_state(Icons::LoaderCircle, "Searching…", None, cx);
            }
            if self.search.error.is_some() {
                return div().flex_1().into_any_element();
            }
            return empty_state(
                Icons::SearchX,
                "No results",
                Some(format!("No file names or lines match “{query}”.").into()),
                cx,
            );
        }
        uniform_list(
            "search-results",
            rows.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                rows[range]
                    .iter()
                    .map(|row| this.render_search_row(*row, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.search.scroll)
        .flex_1()
        .min_h_0()
        .into_any_element()
    }

    fn render_search_row(&self, row: Row, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let results = &self.search.results;
        match row {
            Row::NamesHeader => {
                search_header("Files", results.name_total.to_string(), None, cx).into_any_element()
            }
            Row::TextHeader => {
                let files = results.files.len();
                let detail = format!("in {files} {}", if files == 1 { "file" } else { "files" });
                let lines = if results.truncated {
                    format!("{MAX_LINES}+")
                } else {
                    results.line_total.to_string()
                };
                let all_collapsed = results
                    .files
                    .iter()
                    .all(|file| self.search.collapsed.contains(&file.path));
                search_header("Text", lines, Some(detail), cx)
                    .child(div().flex_1())
                    .child(
                        Button::new("search-fold")
                            .ghost()
                            .xsmall()
                            .icon(if all_collapsed {
                                Icons::UnfoldVertical
                            } else {
                                Icons::ChevronsDownUp
                            })
                            .tooltip(if all_collapsed {
                                "Expand All"
                            } else {
                                "Collapse All"
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let search = &mut this.search;
                                if all_collapsed {
                                    search.collapsed.clear();
                                } else {
                                    search.collapsed = search
                                        .results
                                        .files
                                        .iter()
                                        .map(|f| f.path.clone())
                                        .collect();
                                }
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            }
            Row::MoreNames(more) => h_flex()
                .id("search-more-names")
                .test_support()
                .h(ROW_HEIGHT)
                .w_full()
                .pl(px(34.))
                .gap_1()
                .text_xs()
                .text_color(theme.link)
                .cursor_pointer()
                .hover(|this| this.bg(theme.list_hover))
                .child(format!("Show {more} more"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.search.all_names = true;
                    cx.notify();
                }))
                .into_any_element(),
            Row::Truncated => div()
                .h(ROW_HEIGHT)
                .w_full()
                .px_3()
                .flex()
                .items_center()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format!(
                    "Showing the first {MAX_LINES} lines. Narrow the search to see more."
                ))
                .into_any_element(),
            Row::Name(ix) => self.render_name_row(ix, cx),
            Row::File(ix) => self.render_file_group(ix, cx),
            Row::Line(file, line) => self.render_line_row(file, line, cx),
        }
    }

    fn render_name_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let workspace = cx.entity().downgrade();
        let theme = cx.theme();
        let name = &self.search.results.names[ix];
        let hit = Hit::Name(name.path.clone());
        let selected = self.search.active.as_ref() == Some(&hit);
        let open = matches!(&self.shown, Some(Shown::File(path)) if *path == name.path);
        let highlight = HighlightStyle {
            color: Some(theme.list_active_border),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let split = name.rel.rfind('/').map_or(0, |ix| ix + 1);
        let marks = |range: Range<usize>| {
            name.positions
                .iter()
                .filter(|&&at| range.contains(&at))
                .map(|&at| {
                    let len = name.rel[at..].chars().next().map_or(1, char::len_utf8);
                    (at - range.start..at - range.start + len, highlight)
                })
                .collect::<Vec<_>>()
        };
        let base = &name.rel[split..];
        let dir = name.rel[..split].trim_end_matches('/');
        let base_text =
            StyledText::new(base.to_string()).with_highlights(marks(split..name.rel.len()));
        let dir_text = StyledText::new(dir.to_string()).with_highlights(marks(0..dir.len()));
        let menu_path = name.path.clone();
        let rel = name.rel.clone();
        h_flex()
            .id(("search-name", ix))
            .test_support()
            .h(ROW_HEIGHT)
            .w_full()
            .pl(px(10.))
            .pr_1p5()
            .gap_1p5()
            .text_sm()
            .cursor_pointer()
            .map(|this| selected_row(this, selected, cx))
            .when(!selected, |this| {
                this.hover(|this| this.bg(theme.list_hover))
            })
            .child(row_icon(
                file_icon(&name.path, false, false),
                theme.muted_foreground,
            ))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .max_w_full()
                            .truncate()
                            .when(open, |this| this.font_weight(FontWeight::MEDIUM))
                            .child(base_text),
                    )
                    .when(!dir.is_empty(), |this| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(dir_text),
                        )
                    }),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| {
                    this.open_hit(hit.clone(), false, window, cx)
                }),
            )
            .context_menu(move |menu, _, _| {
                file_menu_items(menu, &workspace, menu_path.clone(), Some(rel.clone()))
            })
            .into_any_element()
    }

    fn render_file_group(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let workspace = cx.entity().downgrade();
        let theme = cx.theme();
        let file = &self.search.results.files[ix];
        let collapsed = self.search.collapsed.contains(&file.path);
        let (dir, base) = match file.rel.rsplit_once('/') {
            Some((dir, base)) => (dir.to_string(), base.to_string()),
            None => (String::new(), file.rel.clone()),
        };
        let path = file.path.clone();
        let menu_path = file.path.clone();
        let rel = file.rel.clone();
        h_flex()
            .id(("search-file", ix))
            .test_support()
            .h(ROW_HEIGHT)
            .w_full()
            .pl(px(6.))
            .pr_2()
            .gap_1()
            .text_sm()
            .cursor_pointer()
            .hover(|this| this.bg(theme.list_hover))
            .child(row_icon(
                if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                },
                theme.muted_foreground,
            ))
            .child(row_icon(
                file_icon(&file.path, false, false),
                theme.muted_foreground,
            ))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .ml_0p5()
                    .gap_1p5()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .max_w_full()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(base),
                    )
                    .when(!dir.is_empty(), |this| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(dir),
                        )
                    }),
            )
            .child(count_pill(file.lines.len().to_string(), cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                let collapsed = &mut this.search.collapsed;
                if !collapsed.remove(&path) {
                    collapsed.insert(path.clone());
                }
                cx.notify();
            }))
            .context_menu(move |menu, _, _| {
                file_menu_items(menu, &workspace, menu_path.clone(), Some(rel.clone()))
            })
            .into_any_element()
    }

    fn render_line_row(
        &self,
        file_ix: usize,
        line_ix: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let file = &self.search.results.files[file_ix];
        let line = &file.lines[line_ix];
        let hit = Hit::Line {
            path: file.path.clone(),
            line: line.line,
            first: line.first.clone(),
        };
        let selected = self.search.active.as_ref() == Some(&hit);
        let mark = HighlightStyle {
            color: Some(theme.foreground),
            background_color: Some(theme.yellow.opacity(if theme.mode.is_dark() {
                0.32
            } else {
                0.38
            })),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let preview = StyledText::new(line.preview.clone())
            .with_highlights(line.ranges.iter().map(|range| (range.clone(), mark)));
        h_flex()
            .id(ElementId::Name(
                format!("search-line-{file_ix}-{line_ix}").into(),
            ))
            .test_support()
            .h(ROW_HEIGHT)
            .w_full()
            .pl(px(26.))
            .pr_2()
            .gap_2()
            .cursor_pointer()
            .map(|this| selected_row(this, selected, cx))
            .when(!selected, |this| {
                this.hover(|this| this.bg(theme.list_hover))
            })
            .child(
                div()
                    .flex_none()
                    .min_w(px(28.))
                    .text_right()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .child((line.line + 1).to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.foreground.opacity(0.85))
                    .child(preview),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                // A double click goes on into the editor.
                let focus = event.click_count() > 1;
                this.open_hit(hit.clone(), focus, window, cx)
            }))
            .into_any_element()
    }
}

/// Moves the editor's selection through `steps`, one per frame.
fn reveal_in_frames(
    editor: WeakEntity<EditorState>,
    mut steps: Vec<Range<usize>>,
    window: &mut Window,
) {
    window.on_next_frame(move |window, cx| {
        let step = steps.remove(0);
        let more = editor
            .update(cx, |editor, cx| {
                // The text changed meanwhile: leave it be.
                if step.end > editor.text().len() {
                    return false;
                }
                editor.set_selected_range(step, cx);
                true
            })
            .unwrap_or(false);
        if more && !steps.is_empty() {
            reveal_in_frames(editor, steps, window);
        }
    });
}

/// A section title with its count, like the Changes tab's.
fn search_header(title: &'static str, count: String, detail: Option<String>, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .h(ROW_HEIGHT)
        .w_full()
        .pl_3()
        .pr_1p5()
        .gap_1p5()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(title),
        )
        .child(count_pill(count, cx))
        .when_some(detail, |this, detail| {
            this.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(detail),
            )
        })
}

fn count_pill(count: String, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .flex_none()
        .px_1p5()
        .rounded_full()
        .bg(theme.muted)
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted_foreground)
        .child(count)
}

/// Whether `path` is where a pending reveal points.
pub(super) fn reveals(reveal: &Option<Reveal>, path: &Path) -> bool {
    reveal.as_ref().is_some_and(|reveal| reveal.path == path)
}
