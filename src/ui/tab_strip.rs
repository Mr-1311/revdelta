//! The tabs, in the title bar beside the window's own buttons: a tab per
//! open project, the New Tab page's, and the button that opens it. They are
//! all as wide as each other and share what room there is, then scroll.

use std::path::PathBuf;

use nsh_base::{TitleBarElement, title_bar};
use nsh_core::element::{ClaimRequest, ResponderEvent, TouchClaim};
use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{Entry, c, icon, icon_button, item, line, row_icon, spacer, tok, with_menu};
use super::machines::{machine_of, os_icon};
use super::shell::{Page, Shell};
use super::workspace::{reveal, reveal_label};
use crate::app::tab_titles;
use crate::project;

/// The title bar's height, which the window's own buttons center in.
pub const TITLE_BAR: f32 = 40.0;
const TAB_HEIGHT: f32 = 33.0;
/// More than the tallest scroll bar the system draws.
const SCROLL_BAR: f32 = 20.0;
const MIN_TAB: f32 = 120.0;
const MAX_TAB: f32 = 220.0;
/// What the title bar keeps for the plus button and for dragging the window.
const RESERVED: f32 = 96.0;
/// How far the pointer moves on a tab before it drags it.
const DRAG_SLOP: f32 = 4.0;

/// How wide each of `count` tabs is in `room` points.
fn tab_width(room: f32, count: usize) -> f32 {
    (room / count.max(1) as f32).clamp(MIN_TAB, MAX_TAB)
}

/// The slot a tab dragged from slot `from` by `moved` points is over.
fn slot_at(from: usize, moved: f32, width: f32, count: usize) -> usize {
    let center = (from as f32 + 0.5) * width + moved;
    ((center / width).max(0.0) as usize).min(count.saturating_sub(1))
}

/// Where to scroll so the tab at `index` shows in `seen` points of the row,
/// moving as little as it takes from `scrolled`.
fn scroll_for(index: usize, width: f32, seen: f32, scrolled: f32) -> f32 {
    let left = index as f32 * width;
    if left < scrolled {
        left
    } else if left + width > scrolled + seen {
        left + width - seen
    } else {
        scrolled
    }
}

/// A tab being dragged: where it started and how far it has come.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Drag {
    id: u64,
    from: usize,
    moved: f32,
}

/// The title bar: NSH's, which drags the window, zooms it on a double
/// click and keeps its content clear of the window's own buttons.
pub fn strip(shell: Shell) -> TitleBarElement {
    // The bar's width less the window's buttons.
    let bar_width = signal(0.0_f32);
    let room = move || bar_width.get() - RESERVED;
    let width = computed(move || tab_width(room(), shell.pages.with(Vec::len)));
    let row = computed(move || width.get() * shell.pages.with(Vec::len) as f32);
    let drag = signal(None::<Drag>);
    let scroller = element_ref();
    let scrolled = stored(0.0_f32);
    // The tab that shows stays in sight.
    effect(move || {
        let active = shell.active.get();
        let at = shell
            .pages
            .with(|pages| pages.iter().position(|page| page.id == active));
        let (Some(at), width) = (at, width.get()) else {
            return;
        };
        let seen = untracked(|| row.get().min(room()));
        let target = scroll_for(at, width, seen, scrolled.get());
        if target != scrolled.get() {
            scroller.scroll_to(point(px(target), px(0.0)), true);
        }
    });
    let content = view()
        .flex_row()
        .flex_1()
        .items_end()
        // As tall in full screen, where the window has no buttons.
        .h(px(TITLE_BAR))
        .px_2()
        .gap_1()
        .on_layout(move |frame: &Bounds<Points>| bar_width.set(frame.size.width.0))
        .child(
            // NSH keeps a horizontal scroll view's bar on the desktop, so
            // the view runs past this clip and the bar shows below it.
            view()
                .flex_shrink(1.0)
                .w(move || px(row.get().min(room().max(MIN_TAB))))
                .h(px(TAB_HEIGHT))
                .overflow_hidden()
                .window_drag(false)
                .child(
                    scroll()
                        .element_ref(&scroller)
                        .on_scroll(move |event: &ScrollEvent| {
                            scrolled.replace(event.offset.x.0);
                        })
                        .horizontal()
                        .w_full()
                        .h(px(TAB_HEIGHT + SCROLL_BAR))
                        .child(
                            view()
                                .flex_row()
                                .h(px(TAB_HEIGHT))
                                .w(move || px(row.get()))
                                .child(each(
                                    move || shell.pages.get(),
                                    |page| page.id,
                                    move |page, index| tab(shell, page, index, width, drag),
                                )),
                        ),
                ),
        )
        .child(
            view()
                .flex_none()
                .h(px(TAB_HEIGHT))
                .justify_center()
                .window_drag(false)
                .child(icon_button(Icon::Plus, "New Tab (⌘T)", move || {
                    shell.new_tab()
                })),
        )
        .child(spacer());
    title_bar().bg(c("title-bar")).child(content)
}

/// The name each tab goes by, for tab `id`.
fn title_of(shell: Shell, id: u64) -> String {
    shell.pages.with(|pages| {
        let projects: Vec<PathBuf> = pages
            .iter()
            .filter_map(|page| page.project.clone())
            .collect();
        let titles = shell.machines.with(|all| {
            tab_titles(&projects, |id| {
                all.iter()
                    .find(|machine| machine.id == id)
                    .map(|machine| machine.name.clone())
            })
        });
        pages
            .iter()
            .filter(|page| page.project.is_some())
            .position(|page| page.id == id)
            .and_then(|at| titles.get(at).cloned())
            .unwrap_or_else(|| "New Tab".to_owned())
    })
}

fn tab(
    shell: Shell,
    page: ReadSignal<Page>,
    index: ReadSignal<usize>,
    width: Memo<f32>,
    drag: Signal<Option<Drag>>,
) -> AnyElement {
    let page = page.get_untracked();
    let id = page.id;
    let active = move || shell.active.get() == id;
    let dragged = move || drag.with(|drag| drag.is_some_and(|drag| drag.id == id));
    let title = computed(move || title_of(shell, id));
    // The line between two tabs goes where neither shows.
    let beside_active = move || {
        let next = index.get() + 1;
        active()
            || shell.pages.with(|pages| {
                pages
                    .get(next)
                    .is_some_and(|page| page.id == shell.active.get())
            })
    };
    let changes = page.ws.map(|ws| {
        computed(move || {
            // Only on another machine: its copy that shows, once read.
            if ws.home().is_some() {
                return ws.active().map_or(0, |repo| repo.status.entries.len());
            }
            ws.repos.with(|repos| {
                repos
                    .iter()
                    .map(|repo| repo.status.entries.len())
                    .sum::<usize>()
            })
        })
    });
    let which = match &page.project {
        Some(project) => match project::split(project) {
            // The machine it is on.
            Some((on, _)) => machine_of(shell, on).map_or(Icon::Monitor, |on| os_icon(&on)),
            None => Icon::Folder,
        },
        None => Icon::Plus,
    };
    // How far the tab is from the slot it sits in as the pointer moves it.
    let offset = move || {
        drag.with(|drag| match drag {
            Some(drag) if drag.id == id => {
                drag.moved - (index.get() as f32 - drag.from as f32) * width.get()
            }
            _ => 0.0,
        })
    };
    let begin = move || {
        drag.set(Some(Drag {
            id,
            from: index.get_untracked(),
            moved: 0.0,
        }))
    };
    let follow = move |event: &ResponderEvent| {
        let moved = event.gesture.delta.x.0;
        let Some(from) = drag.with_untracked(|drag| drag.map(|drag| drag.from)) else {
            return;
        };
        drag.update(|drag| {
            if let Some(drag) = drag {
                drag.moved = moved;
            }
        });
        let count = shell.pages.with_untracked(Vec::len);
        let slot = slot_at(from, moved, width.get_untracked(), count);
        if slot != index.get_untracked() {
            shell.move_tab(id, slot);
        }
    };
    let end = move || {
        if drag.get_untracked().is_some() {
            drag.set(None);
            shell.tabs_moved();
        }
    };
    let row = view()
        .group()
        .flex_row()
        .flex_none()
        .items_center()
        .w(move || px(width.get()))
        .h(px(TAB_HEIGHT))
        .pl_2p5()
        .pr(move || px(if active() { 28.0 } else { 10.0 }))
        .gap_1p5()
        .rounded_t(px(9.0))
        .cursor(Cursor::Pointer)
        .bg(move || {
            if active() {
                tok("background")
            } else {
                tok("background").opacity(0.0)
            }
        })
        .hover(move |s| {
            s.bg(move || {
                if active() {
                    tok("background")
                } else {
                    tok("hover")
                }
            })
        })
        .style_when(dragged, |s| s.opacity(0.92))
        .translate_x(move || DefiniteLength::from(px(offset())))
        .z_index(move || i32::from(dragged()))
        .role(AccessibilityRole::Tab)
        .accessibility_state(move || AccessibilityState {
            selected: active(),
            ..AccessibilityState::default()
        })
        .label(move || SharedString::from(title.get()))
        .test_id(&format!("project-tab-{id}"))
        .on_press(move || shell.activate(id))
        // A middle click closes the tab, as in a browser.
        .on_aux_click(move |event: &AuxClickEvent| {
            if matches!(event.button, AuxClickButton::Middle) {
                shell.close(id);
            }
        })
        .claim_touches(TouchClaim::on_move().ask(move |request: &ClaimRequest| {
            let moved = request.event.gesture.delta;
            if moved.x.0.hypot(moved.y.0) >= DRAG_SLOP {
                request.claim();
            }
        }))
        .keep_touches(true)
        .on_responder_grant(move |_: &ResponderEvent| begin())
        .on_responder_move(follow)
        .on_responder_release(move |_: &ResponderEvent| end())
        .on_responder_terminate(move |_: &ResponderEvent| end())
        .child(row_icon(which, move || {
            if active() {
                tok("foreground")
            } else {
                tok("muted-foreground")
            }
        }))
        .child(
            line(move || SharedString::from(title.get()))
                .flex_1()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if active() {
                        tok("foreground")
                    } else {
                        tok("tab-foreground")
                    }
                }),
        )
        .child(changes.map(|changes| {
            when(
                move || changes.get() > 0,
                move || {
                    view()
                        .flex_none()
                        .px_1p5()
                        .rounded_full()
                        .group_hover(|s| s.opacity(0.0))
                        .bg(move || tok("row-active-border").opacity(0.2))
                        .child(
                            text(move || changes.get().to_string())
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c("row-active-border")),
                        )
                },
            )
        }))
        .child(close_button(shell, id, active))
        .child(
            view()
                .absolute()
                .right(px(0.0))
                .top(px(9.0))
                .bottom(px(10.0))
                .w(px(1.0))
                .bg(c("title-bar-border"))
                .pointer_events(PointerEvents::None)
                .style_when(beside_active, |s| s.opacity(0.0)),
        );
    with_menu(row, move || tab_menu(shell, id)).into_element()
}

/// Always on the tab that shows, on hover on the others, where it covers
/// the end of the tab.
fn close_button(shell: Shell, id: u64, active: impl Fn() -> bool + Copy + 'static) -> View {
    let backing = move || {
        if active() {
            tok("background")
        } else {
            tok("title-bar")
        }
    };
    view()
        .absolute()
        .right(px(5.0))
        .top(px(8.0))
        .size(px(18.0))
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .bg(backing)
        .opacity(0.0)
        .group_hover(|s| s.opacity(1.0))
        .style_when(active, |s| s.opacity(1.0))
        .role(AccessibilityRole::Button)
        .label("Close Tab")
        .on_press(move || shell.close(id))
        .child(icon(Icon::X, 12.0, c("muted-foreground")))
}

fn tab_menu(shell: Shell, id: u64) -> Vec<Entry> {
    let project = shell
        .pages
        .with_untracked(|pages| pages.iter().find(|page| page.id == id).cloned())
        .and_then(|page| page.project);
    let mut entries = vec![
        item("New Tab", move || shell.new_tab()).icon(Icon::Plus),
        Entry::Separator,
        item("Close Tab", move || shell.close(id)).icon(Icon::X),
        item("Close Other Tabs", move || shell.close_others(id))
            .disabled(shell.pages.with_untracked(Vec::len) < 2),
    ];
    if let Some(project) = project {
        entries.push(Entry::Separator);
        // Nothing of it to reveal here when it is on another machine.
        if !project::is_remote(&project) {
            let revealed = project.clone();
            entries.push(item(reveal_label(), move || reveal(&revealed)).icon(Icon::FolderOpen));
        }
        entries.push(
            item("Remove from List", move || {
                shell.remove_project(project.clone())
            })
            .icon(Icon::Trash),
        );
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::{MAX_TAB, MIN_TAB, scroll_for, slot_at, tab_width};

    #[test]
    fn tabs_share_the_room_between_their_limits() {
        assert_eq!(tab_width(1000.0, 2), MAX_TAB);
        assert_eq!(tab_width(1000.0, 5), 200.0);
        assert_eq!(tab_width(1000.0, 50), MIN_TAB);
        assert_eq!(tab_width(0.0, 0), MIN_TAB);
    }

    #[test]
    fn a_tab_lands_in_the_slot_its_middle_is_over() {
        assert_eq!(slot_at(1, 0.0, 100.0, 4), 1);
        assert_eq!(slot_at(1, 49.0, 100.0, 4), 1);
        assert_eq!(slot_at(1, 51.0, 100.0, 4), 2);
        assert_eq!(slot_at(1, -51.0, 100.0, 4), 0);
        // Past either end it stays at that end.
        assert_eq!(slot_at(1, -900.0, 100.0, 4), 0);
        assert_eq!(slot_at(1, 900.0, 100.0, 4), 3);
    }

    #[test]
    fn the_row_scrolls_only_as_far_as_the_tab_needs() {
        // Three of ten tabs show from the second on.
        let scroll = |index| scroll_for(index, 100.0, 300.0, 100.0);
        assert_eq!(scroll(2), 100.0);
        assert_eq!(scroll(0), 0.0);
        assert_eq!(scroll(4), 200.0);
        assert_eq!(scroll(9), 700.0);
    }
}
