//! The Search tab: one field that finds files by name and the lines of
//! text that contain the query. ↑ and ↓ step through the results, showing
//! each; ↵ opens the shown one in the editor.

use std::ops::Range;

use nsh_base::input;
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use super::changes_panel::file_menu_items;
use super::icons::Icon;
use super::kit::{
    Clickable as _, Clip, ROW, Size, Toggled as _, Tone, btn, c, count_pill, empty_state, icon,
    icon_button, line, list_row, mono, row_icon, tip, tip_live, tok, with_menu,
};
use super::state::{Hit, Tab, Ws};
use crate::app::Shown;
use crate::search::{MAX_LINES, Options};

/// File names shown before "Show more".
const FEW_NAMES: usize = 6;

/// One line of the results list. Indices are into `Results`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    NamesHeader,
    Name(usize),
    MoreNames(usize),
    TextHeader,
    File(usize),
    Line(usize, usize),
    Truncated,
}

/// The rows the results make (tracked).
pub fn rows(ws: Ws) -> Vec<Row> {
    let search = ws.search;
    let all_names = search.all_names.get();
    let collapsed = search.collapsed.get();
    search.results.with(|results| {
        let mut rows = Vec::new();
        if !results.names.is_empty() {
            rows.push(Row::NamesHeader);
            let shown = if all_names || results.names.len() <= FEW_NAMES + 1 {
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
                if !collapsed.contains(&file.path) {
                    rows.extend((0..file.lines.len()).map(|line| Row::Line(file_ix, line)));
                }
            }
            if results.truncated {
                rows.push(Row::Truncated);
            }
        }
        rows
    })
}

/// The result `row` stands for, if it can be opened.
pub fn hit(ws: Ws, row: Row) -> Option<Hit> {
    ws.search.results.with_untracked(|results| match row {
        Row::Name(ix) => Some(Hit::Name(results.names.get(ix)?.path.clone())),
        Row::Line(file, line) => {
            let file = results.files.get(file)?;
            let line = file.lines.get(line)?;
            Some(Hit::Line {
                path: file.path.clone(),
                line: line.line,
                first: line.first.clone(),
            })
        }
        _ => None,
    })
}

pub fn panel(ws: Ws) -> AnyElement {
    let field_ref = ws.search.field;
    // Coming to the tab puts the keyboard in the field.
    set_timeout(std::time::Duration::from_millis(30), move || {
        field_ref.focus()
    });
    let search = ws.search;
    let focused = signal(false);
    let several = computed(move || !ws.is_remote() && ws.repos.with(|repos| repos.len() > 1));
    let toggle =
        |which: Icon, hint: &'static str, on: fn(&Options) -> bool, flip: fn(&mut Options)| {
            tip(
                btn(Tone::Ghost, Size::Tiny, Some(which), None, move || {
                    ws.toggle_search_option(flip)
                })
                .toggled(move || search.options.with(on))
                .label(hint),
                hint,
            )
        };
    let field = view()
        .flex_row()
        .items_center()
        .h(px(30.0))
        .pl_2()
        .pr_1()
        .gap_1p5()
        .rounded(px(7.0))
        .border_1()
        .border_color(c("input"))
        .bg(c("background"))
        .child(icon(Icon::Search, 14.0, c("muted-foreground")))
        .child(
            input()
                .element_ref(&field_ref)
                .value(move || search.query.get())
                .on_change(move |text_: &str| {
                    search.query.set(text_.to_owned());
                    ws.schedule_search(true);
                })
                .on_submit(move |_: &str| ws.submit_search())
                .on_focus(move |_: &()| focused.set(true))
                .on_blur(move |_: &()| focused.set(false))
                .placeholder("Search files and text")
                .label("Search")
                .test_id("search-field")
                .flex_1()
                .text_size(px(13.0))
                .text_color(c("foreground"))
                .placeholder_color(move || color(tok("muted-foreground"))),
        )
        // The field's own keys step through results and clear it.
        .child(dynamic(move || {
            focused.get().then(|| {
                let keys = KeyOptions {
                    when: When::Always,
                    repeat: true,
                    ..Default::default()
                };
                on_key_with("down", keys, move |_| ws.step_search(true));
                on_key_with("up", keys, move |_| ws.step_search(false));
                on_key_with("escape", keys, move |_| ws.clear_search());
                view()
            })
        }))
        .child(when(
            move || search.query.with(|query| !query.is_empty()),
            move || icon_button(Icon::CircleX, "Clear", move || ws.clear_search()),
        ))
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
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            view()
                .flex_none()
                .px_2()
                .pt_1()
                .pb_2()
                .gap_1p5()
                .child(field)
                .child(dynamic(move || several.get().then(|| scope_toggle(ws))))
                .child(dynamic(move || {
                    search.error.get().map(|error| {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .px_1()
                            .child(icon(Icon::CircleX, 12.0, c("danger")))
                            .child(line(error).text_xs().text_color(c("danger")))
                    })
                })),
        )
        .child(dynamic(move || results(ws)))
        .into_element()
}

/// In a project of several repositories: whether the search looks
/// through the selected one's files or the whole project's.
fn scope_toggle(ws: Ws) -> View {
    let this_repo = ws.search.this_repo;
    let name = computed(move || ws.active().map(|repo| repo.name).unwrap_or_default());
    let segment = move |label: &'static str, this: bool, id: &'static str| {
        let on = move || this_repo.get() == this;
        let hint = move || -> SharedString {
            if this {
                format!("Search only {}'s files", name.get()).into()
            } else {
                "Search every repository of the project".into()
            }
        };
        tip_live(
            view()
                .flex_1()
                .items_center()
                .justify_center()
                .h(px(22.0))
                .px_2()
                .rounded(px(4.0))
                .cursor(Cursor::Pointer)
                .role(AccessibilityRole::Button)
                .label(label)
                .test_id(id)
                .toggled(on)
                .hover(|s| s.bg(c("hover")))
                .style_when(on, |s| {
                    s.bg(c("background")).border_1().border_color(c("border"))
                })
                .on_press(move || {
                    if this_repo.get_untracked() != this {
                        this_repo.set(this);
                        ws.schedule_search(false);
                    }
                })
                .child(
                    text(label)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if on() {
                                tok("foreground")
                            } else {
                                tok("muted-foreground")
                            }
                        }),
                ),
            hint,
            Placement::Bottom,
        )
    };
    view()
        .flex_row()
        .items_center()
        .p(px(2.0))
        .gap_0p5()
        .rounded(px(6.0))
        .bg(c("muted"))
        .child(segment("This repository", true, "scope-this"))
        .child(segment("All", false, "scope-all"))
}

fn results(ws: Ws) -> AnyElement {
    let search = ws.search;
    if ws.project.with(Option::is_none) {
        return empty_state(
            Icon::FolderOpen,
            "No project open",
            Some("Add a folder to search its files.".into()),
        )
        .into_element();
    }
    let query = search.query.get().trim().to_string();
    if query.is_empty() {
        return empty_state(
            Icon::TextSearch,
            "Search the project",
            Some(
                "Find files by name and lines by their text. Files that .gitignore skips are \
                 left out."
                    .into(),
            ),
        )
        .into_element();
    }
    let empty = untracked(|| rows(ws)).is_empty();
    let running = search.running.get();
    let searched = search.searched.with(Option::is_some);
    let has_results = search
        .results
        .with(|r| !r.names.is_empty() || !r.files.is_empty());
    if empty && !has_results {
        if running || !searched {
            return empty_state(Icon::LoaderCircle, "Searching…", None).into_element();
        }
        if search.error.with(Option::is_some) {
            return view().flex_1().into_element();
        }
        return empty_state(
            Icon::SearchX,
            "No results",
            Some(format!("No file names or lines match “{query}”.")),
        )
        .into_element();
    }
    let rows = computed(move || rows(ws));
    let list = element_ref();
    // A new query starts at the top; the keyboard's result stays in view.
    effect(move || {
        search.scroll_top.get();
        list.scroll_to_index(0, percentage(0.0), px(0.0), false);
    });
    effect(move || {
        let Some(active) = search.active.get() else {
            return;
        };
        let at = untracked(|| {
            rows.with(|rows| {
                rows.iter()
                    .position(|row| hit(ws, *row).as_ref() == Some(&active))
            })
        });
        if let Some(at) = at {
            list.scroll_to_index(at as u32, percentage(0.5), px(0.0), false);
        }
    });
    nsh_core::element::list(
        move || rows.with(Vec::len),
        move |at| {
            let row = computed(move || rows.with(|rows| rows.get(at.index()).copied()));
            dynamic(move || row.get().and_then(|row| result_row(ws, row)))
        },
    )
    .element_ref(&list)
    .estimated_item_size(px(ROW))
    .flex_1()
    .test_id("search-results")
    .into_element()
}

fn result_row(ws: Ws, row: Row) -> Option<AnyElement> {
    let search = ws.search;
    Some(match row {
        Row::NamesHeader => {
            let total = search.results.with_untracked(|r| r.name_total.to_string());
            header("Files", total, None).into_element()
        }
        Row::TextHeader => {
            let (files, lines, all_collapsed) = search.results.with_untracked(|results| {
                let lines = if results.truncated {
                    format!("{MAX_LINES}+")
                } else {
                    results.line_total.to_string()
                };
                // Folding files one by one leaves this row in place: it
                // follows them, to offer "Expand All" once all are folded.
                let collapsed = search.collapsed.get();
                (
                    results.files.len(),
                    lines,
                    results
                        .files
                        .iter()
                        .all(|file| collapsed.contains(&file.path)),
                )
            });
            let detail = format!("in {files} {}", if files == 1 { "file" } else { "files" });
            header("Text", lines, Some(detail))
                .child(view().flex_1())
                .child(icon_button(
                    if all_collapsed {
                        Icon::UnfoldVertical
                    } else {
                        Icon::ChevronsDownUp
                    },
                    if all_collapsed {
                        "Expand All"
                    } else {
                        "Collapse All"
                    },
                    move || {
                        if all_collapsed {
                            search.collapsed.set(Default::default());
                        } else {
                            search
                                .collapsed
                                .set(search.results.with_untracked(|results| {
                                    results.files.iter().map(|f| f.path.clone()).collect()
                                }));
                        }
                    },
                ))
                .into_element()
        }
        Row::MoreNames(more) => view()
            .flex_row()
            .items_center()
            .h(px(ROW))
            .w_full()
            .pl(px(34.0))
            .cursor(Cursor::Pointer)
            .hover(|s| s.bg(c("hover")))
            .test_id("search-more-names")
            .on_press(move || search.all_names.set(true))
            .child(
                text(format!("Show {more} more"))
                    .text_xs()
                    .text_color(c("primary")),
            )
            .into_element(),
        Row::Truncated => view()
            .flex_row()
            .items_center()
            .h(px(ROW))
            .w_full()
            .px_3()
            .child(
                line(format!(
                    "Showing the first {MAX_LINES} lines. Narrow the search to see more."
                ))
                .text_xs()
                .text_color(c("muted-foreground")),
            )
            .into_element(),
        Row::Name(ix) => name_row(ws, ix)?,
        Row::File(ix) => file_group(ws, ix)?,
        Row::Line(file, line_ix) => line_row(ws, file, line_ix)?,
    })
}

/// `text_` with the bytes in `marks` drawn as `mark` styles them.
fn marked(text_: &str, marks: &[Range<usize>], mark: impl Fn(Text) -> Text) -> Text {
    let mut spans = text("");
    let mut at = 0;
    for range in marks {
        let (start, end) = (range.start.min(text_.len()), range.end.min(text_.len()));
        if start < at || !text_.is_char_boundary(start) || !text_.is_char_boundary(end) {
            continue;
        }
        if start > at {
            spans = spans.child(text(text_[at..start].to_string()));
        }
        spans = spans.child(mark(text(text_[start..end].to_string())));
        at = end;
    }
    if at < text_.len() {
        spans = spans.child(text(text_[at..].to_string()));
    }
    spans
}

fn name_row(ws: Ws, ix: usize) -> Option<AnyElement> {
    let name = ws
        .search
        .results
        .with_untracked(|results| results.names.get(ix).cloned())?;
    let hit_ = Hit::Name(name.path.clone());
    let active = hit_.clone();
    let open_path = name.path.clone();
    let selected = move || {
        ws.search.active.with(|a| a.as_ref() == Some(&active))
            || matches!(ws.shown.get(), Some(Shown::File(path)) if path == open_path)
    };
    let split = name.rel.rfind('/').map_or(0, |ix| ix + 1);
    // The fuzzy match's letters, as ranges of one character each.
    let marks = |range: Range<usize>| -> Vec<Range<usize>> {
        name.positions
            .iter()
            .filter(|&&at| range.contains(&at))
            .map(|&at| {
                let len = name.rel[at..].chars().next().map_or(1, char::len_utf8);
                at - range.start..at - range.start + len
            })
            .collect()
    };
    let base = name.rel[split..].to_string();
    let dir = name.rel[..split].trim_end_matches('/').to_string();
    let bold = |t: Text| {
        t.font_weight(FontWeight::BOLD)
            .text_color(c("row-active-border"))
    };
    // The name or its folder cut short: the hint shows the whole path.
    let clip = Clip::new();
    let base_text = clip.watch(marked(&base, &marks(split..name.rel.len()), bold), base);
    let dir_text = clip.watch(marked(&dir, &marks(0..dir.len()), bold), dir.clone());
    let (menu_path, rel) = (name.path.clone(), name.rel.clone());
    let row = list_row(selected)
        .pl(px(10.0))
        .pr_1p5()
        .gap_1p5()
        .test_id(&format!("search-name-{ix}"))
        .label(name.rel.clone())
        .on_press(move || ws.open_hit(hit_.clone(), false))
        .child(row_icon(
            super::file_icon(&name.path, false, false),
            c("muted-foreground"),
        ))
        .child(
            clip.tip(
                view()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap_1p5()
                    .overflow_hidden()
                    .child(
                        base_text
                            .number_of_lines(1)
                            .text_sm()
                            .text_color(c("foreground")),
                    )
                    .child((!dir.is_empty()).then(|| {
                        dir_text
                            .number_of_lines(1)
                            .flex_shrink(1.0)
                            .min_w(px(0.0))
                            .text_xs()
                            .text_color(c("muted-foreground"))
                    })),
                name.rel.clone(),
                None,
            ),
        );
    Some(
        with_menu(row, move || {
            file_menu_items(ws, menu_path.clone(), Some(rel.clone()))
        })
        .into_element(),
    )
}

fn file_group(ws: Ws, ix: usize) -> Option<AnyElement> {
    let file = ws
        .search
        .results
        .with_untracked(|results| results.files.get(ix).cloned())?;
    let collapsed_path = file.path.clone();
    let collapsed = move || ws.search.collapsed.with(|c| c.contains(&collapsed_path));
    let (dir, base) = match file.rel.rsplit_once('/') {
        Some((dir, base)) => (dir.to_string(), base.to_string()),
        None => (String::new(), file.rel.clone()),
    };
    let path = file.path.clone();
    let (menu_path, rel) = (file.path.clone(), file.rel.clone());
    // The name or its folder cut short: the hint shows the whole path.
    let clip = Clip::new();
    let row = view()
        .flex_row()
        .items_center()
        .h(px(ROW))
        .w_full()
        .pl(px(6.0))
        .pr_2()
        .gap_1()
        .cursor(Cursor::Pointer)
        .hover(|s| s.bg(c("hover")))
        .test_id(&format!("search-file-{ix}"))
        .on_press(move || {
            ws.search.collapsed.update(|collapsed| {
                if !collapsed.remove(&path) {
                    collapsed.insert(path.clone());
                }
            })
        })
        .child(dynamic(move || {
            row_icon(
                if collapsed() {
                    Icon::ChevronRight
                } else {
                    Icon::ChevronDown
                },
                c("muted-foreground"),
            )
        }))
        .child(row_icon(
            super::file_icon(&file.path, false, false),
            c("muted-foreground"),
        ))
        .child(
            clip.tip(
                view()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .min_w(px(0.0))
                    .ml_0p5()
                    .gap_1p5()
                    .overflow_hidden()
                    .child(clip.line(base).text_sm().font_weight(FontWeight::MEDIUM))
                    .child(
                        (!dir.is_empty())
                            .then(|| clip.line(dir).text_xs().text_color(c("muted-foreground"))),
                    ),
                file.rel.clone(),
                None,
            ),
        )
        .child(count_pill(file.lines.len().to_string()));
    Some(
        with_menu(row, move || {
            file_menu_items(ws, menu_path.clone(), Some(rel.clone()))
        })
        .into_element(),
    )
}

fn line_row(ws: Ws, file_ix: usize, line_ix: usize) -> Option<AnyElement> {
    let (path, found) = ws.search.results.with_untracked(|results| {
        let file = results.files.get(file_ix)?;
        Some((file.path.clone(), file.lines.get(line_ix)?.clone()))
    })?;
    let hit_ = Hit::Line {
        path,
        line: found.line,
        first: found.first.clone(),
    };
    let active = hit_.clone();
    let selected = move || ws.search.active.with(|a| a.as_ref() == Some(&active));
    let mark = |t: Text| {
        t.font_weight(FontWeight::SEMIBOLD)
            .text_color(c("foreground"))
            .bg(move || tok("yellow").opacity(0.35))
    };
    // A line cut short shows whole in the hint.
    let clip = Clip::new();
    let preview = clip.watch(
        marked(&found.preview, &found.ranges, mark),
        found.preview.clone(),
    );
    Some(
        list_row(selected)
            .pl(px(26.0))
            .pr_2()
            .gap_2()
            .test_id(&format!("search-line-{file_ix}-{line_ix}"))
            .on_click(move |press: &PressEvent| {
                // A double click goes on into the editor.
                ws.open_hit(hit_.clone(), press.clicks > 1)
            })
            .child(
                text((found.line + 1).to_string())
                    .min_w(px(28.0))
                    .text_right()
                    .text_xs()
                    .font_family(mono())
                    .text_color(c("muted-foreground")),
            )
            .child(
                clip.tip(
                    preview
                        .number_of_lines(1)
                        .flex_1()
                        .min_w(px(0.0))
                        .text_xs()
                        .font_family(mono())
                        .text_color(move || tok("foreground").opacity(0.85)),
                    found.preview.trim().to_string(),
                    None,
                ),
            )
            .into_element(),
    )
}

/// A section title with its count, like the Changes tab's.
fn header(title: &'static str, count: String, detail: Option<String>) -> View {
    view()
        .flex_row()
        .items_center()
        .h(px(ROW))
        .w_full()
        .pl_3()
        .pr_1p5()
        .gap_1p5()
        .child(
            text(title)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c("muted-foreground")),
        )
        .child(count_pill(count))
        .child(detail.map(|detail| text(detail).text_xs().text_color(c("muted-foreground"))))
}

/// The tab is the Search tab (for the arrow keys).
pub fn searching(ws: Ws) -> bool {
    ws.tab.get_untracked() == Tab::Search
}
