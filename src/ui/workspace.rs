//! The window: the tabs in the title bar and, for a project, the bar under
//! them, the sidebar and its tabs, the main pane with the terminal under it,
//! and what floats over them (dialogs, toasts).

use std::path::{Path, PathBuf};

use nsh_base::{
    DiffLayout, diff_view, editor, h_resizable, resizable_panel, tab, tabs, v_resizable,
};
use nsh_core::desktop::{QuitMode, TitleBarOptions, TitleBarStyle, WindowAttributes};
use nsh_core::element::Reactive;
use nsh_core::element::desktop::{self, set_quit_mode};
use nsh_core::geometry::{Axis, size};
use nsh_core::prelude::*;

use super::dialogs::Host;
use super::icons::Icon;
use super::kit::{
    Clip, Entry, Size, Toggled as _, Tone, btn, c, chip, divider, dropdown, empty_block,
    empty_state, filter_dropdown, icon, icon_button, mono, row_icon, spacer, tip, tip_live, tok,
    toolbar, toolbar_end, toolbar_start,
};
use super::shell::Shell;
use super::shortcuts::Command;
use super::state::{Look, Tab, Ws};
use super::tab_strip::{self, TITLE_BAR};
use super::{
    changes_panel, dialogs, diff_ruler, files_panel, find_bar, history_panel, markdown_view,
    new_tab, search_panel, stats_panel,
};
use crate::app::{Shown, display_name, is_markdown};
use crate::store::{Appearance, Store};

/// The bar under the tabs.
const BAR: f32 = 36.0;

/// The window's size when it opens, and the least the user may give it.
const DEFAULT_SIZE: (f32, f32) = (1280.0, 800.0);
const MIN_SIZE: (f32, f32) = (720.0, 420.0);

/// What `App` starts with.
#[derive(Debug, Clone, PartialEq, Props)]
pub struct AppProps {
    /// A project folder to open; the last one opens when it is left out.
    pub project: Prop<Option<SharedString>>,
    /// Where the project list is kept; the system's config folder when it
    /// is left out.
    pub store: Prop<Option<SharedString>>,
    /// Leaves the project's files unwatched (tests refresh by hand).
    #[prop(default)]
    pub no_watch: Prop<bool>,
    /// Where the New Tab page looks for repositories; the home folder when
    /// it is left out.
    pub home: Prop<Option<SharedString>>,
}

/// RevDelta's window.
#[component]
pub fn App(props: AppProps) -> impl IntoElement {
    // Hosts that mount the root without props (`nsh test`, `nsh run`) name
    // them in the environment.
    let store = props
        .store
        .get_untracked()
        .map(|path| PathBuf::from(path.as_str()))
        .or_else(|| std::env::var_os("REVDELTA_STORE").map(PathBuf::from))
        .or_else(Store::default_path);
    let project = props
        .project
        .get_untracked()
        .map(|path| PathBuf::from(path.as_str()))
        .or_else(|| std::env::var_os("REVDELTA_PROJECT").map(PathBuf::from));
    let home = props
        .home
        .get_untracked()
        .map(|path| PathBuf::from(path.as_str()))
        .or_else(dirs::home_dir);
    let watch = !props.no_watch.get_untracked();
    // Closing the window quits, as it did before NSH let a Mac app stay
    // open with no window.
    set_quit_mode(QuitMode::LastWindowClosed);
    // Here, as the terminals' emulator is found through the components
    // above them.
    super::terminal_view::provide_emulator();
    let mut title_bar = TitleBarOptions::default();
    title_bar.style = TitleBarStyle::Hidden;
    title_bar.height = Some(px(TITLE_BAR));
    let mut attributes = WindowAttributes::default();
    attributes.title_bar = Some(title_bar);
    attributes.min_size = Some(Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1))));
    // A Rust root has no window of its own: its views would go to the
    // hidden host the app runs in.
    desktop::window()
        .id("main")
        .title("RevDelta")
        .default_size(size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1)))
        .attributes(attributes)
        .content(move || window_content(store.clone(), project.clone(), home.clone(), watch))
}

/// What the window shows. It is made in the window, so the title bar and
/// the shortcuts are the window's.
fn window_content(
    store: Option<PathBuf>,
    project: Option<PathBuf>,
    home: Option<PathBuf>,
    watch: bool,
) -> impl IntoElement {
    #[cfg(test)]
    let test_key = store.clone();
    let shell = Shell::new(store, project, home, watch);
    #[cfg(test)]
    if let Some(key) = test_key {
        test_hook::serve(shell, key);
    }
    super::shortcuts::bind(shell);
    super::machines::watch_focus(shell);
    #[cfg(debug_assertions)]
    super::demo::run(shell);
    super::menu_bar::install(shell);
    super::updates::check_on_start(shell);
    // The theme follows the choice made last time.
    if shell.appearance.get_untracked() != Appearance::System {
        shell.set_appearance(shell.appearance.get_untracked());
    }
    view()
        .flex_1()
        .bg(c("background"))
        .text_color(c("foreground"))
        .child(tab_strip::strip(shell))
        .child(view().flex_1().min_h(px(0.0)).child(pages(shell)))
        .child(dynamic(move || {
            // Follows the tab that shows.
            let _ = (shell.active.get(), shell.pages.with(Vec::len));
            let over = untracked(|| shell.current()).map_or_else(|| Host::window(shell), Host::tab);
            Some(
                view()
                    .absolute()
                    .inset_0()
                    .pointer_events(PointerEvents::BoxNone)
                    .child(dialogs::overlay(over))
                    .child(over.toasts.view()),
            )
        }))
}

// --- Tabs' pages --------------------------------------------------------------

/// A page per tab. Only the one that shows is laid out, but each stays
/// mounted once it has shown, so it keeps its scroll positions and its
/// shell. Pages stay in the order they were made: dragging a tab does not
/// touch them.
fn pages(shell: Shell) -> AnyElement {
    let by_age = move || {
        let mut pages = shell.pages.get();
        pages.sort_by_key(|page| page.id);
        pages
    };
    each(
        by_age,
        |page| page.id,
        move |page, _| {
            let page = page.get_untracked();
            let id = page.id;
            let shown = move || shell.active.get() == id;
            let seen = signal(false);
            effect(move || {
                if shown() {
                    seen.set(true);
                }
                if let Some(ws) = page.ws {
                    ws.on_screen.set(shown());
                }
            });
            view()
                .flex_1()
                .min_h(px(0.0))
                .style_when(move || !shown(), |s| s.hidden())
                .child(when(
                    move || seen.get(),
                    move || match page.ws {
                        Some(ws) => project_page(ws).into_element(),
                        None => new_tab::page(shell, id).into_element(),
                    },
                ))
        },
    )
}

fn project_page(ws: Ws) -> View {
    view().flex_1().min_h(px(0.0)).child(bar(ws)).child(
        view()
            .flex_row()
            .flex_1()
            .min_h(px(0.0))
            .child(rail(ws))
            .child(
                h_resizable()
                    .flex_1()
                    .handle_style(|s| s.w(px(1.0)).bg(c("border")))
                    .child(
                        resizable_panel()
                            .size(px(300.0))
                            .min_size(px(220.0))
                            .max_size(px(600.0))
                            .child(sidebar(ws)),
                    )
                    .child(resizable_panel().child(right_pane(ws))),
            ),
    )
}

// --- Bar ----------------------------------------------------------------------

/// What acts on the selected repository, under the tabs: on the left the
/// machine (when others are added), repository (in a project of several),
/// worktree (when linked) and branch, as a breadcrumb; its remote and the
/// terminal on the right.
fn bar(ws: Ws) -> View {
    let several = computed(move || ws.repos.with(|repos| repos.len() > 1));
    let any = computed(move || ws.active().is_some());
    // A repository with worktrees besides its own folder names the one shown.
    let linked = computed(move || ws.active().is_some_and(|repo| repo.worktrees.len() > 1));
    let remote = computed(move || ws.is_remote());
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .h(px(BAR))
        .px_2()
        .gap_1()
        .bg(c("background"))
        .border_b_1()
        .border_color(move || {
            if remote.get() {
                tok("primary").opacity(0.45)
            } else {
                tok("border")
            }
        })
        .child(super::machines::bar_button(ws))
        .child(when(
            move || several.get(),
            move || {
                view()
                    .flex_row()
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .items_center()
                    .gap_0p5()
                    .child(super::repos::repo_button(ws))
                    .child(icon(Icon::ChevronRight, 12.0, c("muted-foreground")).opacity(0.7))
            },
        ))
        .child(when(
            move || linked.get(),
            move || {
                view()
                    .flex_row()
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .items_center()
                    .gap_0p5()
                    .child(super::worktrees::bar_button(ws))
                    .child(icon(Icon::ChevronRight, 12.0, c("muted-foreground")).opacity(0.7))
            },
        ))
        .child(when(
            move || any.get(),
            move || history_panel::branch_menu(ws),
        ))
        .child(dynamic(move || operation_pill(ws)))
        .child(spacer())
        .child(dynamic(move || dialogs::remote_menu(ws)))
        .child(dynamic(move || history_panel::sync_buttons(ws)))
        .child(divider())
        .child(tip(
            btn(
                Tone::Ghost,
                Size::Small,
                Some(Icon::SquareTerminal),
                None,
                move || ws.toggle_terminal(),
            )
            .toggled(move || ws.terminal_open.get())
            .label("Terminal"),
            "Terminal (⌃`)",
        ))
}

/// [`menu_trigger`] with a clip of its own, for a button made elsewhere.
pub fn menu_trigger_with(which: Icon, label: impl IntoReactive<SharedString>) -> View {
    let label = label.into_reactive();
    let clip = Clip::new();
    clip.tip(
        view().child(menu_trigger(which, label.clone(), clip, 200.0)),
        label,
        None,
    )
}

/// The look of a button that opens a menu: an icon, a label and a caret.
/// The clip watches the label.
fn menu_trigger(which: Icon, label: Reactive<SharedString>, clip: Clip, max_w: f32) -> View {
    view()
        .flex_row()
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .items_center()
        .gap_1p5()
        .h(px(26.0))
        .px_2()
        .rounded(px(5.0))
        .hover(|s| s.bg(c("hover")))
        .cursor(Cursor::Pointer)
        .child(row_icon(which, c("muted-foreground")))
        .child(
            clip.line(label)
                .max_w(px(max_w))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c("foreground")),
        )
        .child(icon(Icon::ChevronDown, 12.0, c("muted-foreground")))
}

/// A ghost button with a label and a caret, opening a menu.
pub fn menu_button(
    which: Icon,
    label: impl IntoReactive<SharedString>,
    hint: &'static str,
    entries: impl Fn() -> Vec<Entry> + 'static,
) -> AnyElement {
    let label = label.into_reactive();
    // A label cut short shows whole above the hint.
    let clip = Clip::new();
    let trigger = menu_trigger(which, label.clone(), clip, 240.0);
    clip.tip(view().child(dropdown(trigger, entries)), label, Some(hint))
        .into_element()
}

/// [`menu_button`] for a [`filter_dropdown`]: `open` opens it from
/// elsewhere too (a shortcut); `id` is the button's test id.
#[allow(clippy::too_many_arguments)]
pub fn filter_menu_button(
    which: Icon,
    label: impl IntoReactive<SharedString>,
    hint: String,
    id: &'static str,
    open: Signal<bool>,
    placeholder: &'static str,
    items: impl Fn() -> Vec<Entry> + 'static,
    footer: impl Fn() -> Vec<Entry> + 'static,
) -> AnyElement {
    let label = label.into_reactive();
    let clip = Clip::new();
    let trigger = menu_trigger(which, label.clone(), clip, 220.0)
        .test_id(id)
        .label(label.clone());
    let field_id = match id {
        "repo-button" => "repo-filter",
        "branch-button" => "branch-filter",
        _ => "menu-filter",
    };
    clip.tip_with(
        view()
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .child(filter_dropdown(
                trigger,
                open,
                placeholder,
                field_id,
                items,
                footer,
            )),
        label,
        Some(hint.into()),
    )
    .into_element()
}

/// "Reveal in Finder", or what the system's file manager is called.
pub fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else if cfg!(target_os = "windows") {
        "Show in Explorer"
    } else {
        "Show in File Manager"
    }
}

/// Shows `path` selected in the system's file manager.
pub fn reveal(path: &Path) {
    drop(nsh_core::element::reveal_path(path));
}

/// Opens `path` in the app the system uses for it. The platform opens it as
/// a file (`ShellExecuteW` on Windows), with no shell between: a name like
/// `a&calc&.webm` in a repository is a name, never a command to run.
pub fn open_externally(path: &Path) {
    drop(nsh_core::element::open_path(path));
}

// --- Sidebar ------------------------------------------------------------------

/// The rail's width, and the square of each of its buttons.
const RAIL: f32 = 46.0;
const RAIL_BUTTON: f32 = 34.0;

const TABS: [(Tab, &str, Command, Icon); 7] = [
    (
        Tab::Changes,
        "Changes",
        Command::ShowChanges,
        Icon::GitCompare,
    ),
    (Tab::Files, "Files", Command::ShowFiles, Icon::Files),
    (
        Tab::History,
        "History",
        Command::ShowHistory,
        Icon::GitCommitVertical,
    ),
    (Tab::Search, "Search", Command::ShowSearch, Icon::Search),
    (Tab::Stats, "Stats", Command::ShowStats, Icon::ChartColumn),
    (
        Tab::Worktrees,
        "Worktrees",
        Command::ShowWorktrees,
        Icon::GitFork,
    ),
    (
        Tab::Machines,
        "Machines",
        Command::ShowMachines,
        Icon::Laptop,
    ),
];

/// The sidebar's tabs, as a column of icons at the window's left edge, out
/// of the resizable sidebar: it has room for more tabs than a row across
/// the sidebar has, and stays put as the sidebar is resized. Each icon
/// names itself on hover; the accent bar springs to the open one.
fn rail(ws: Ws) -> View {
    // The selected repository's changes, as the Changes tab lists them;
    // a dot says the others have some too.
    let changes = computed(move || ws.active().map_or(0, |repo| repo.status.entries.len()));
    let elsewhere = computed(move || {
        if ws.is_remote() {
            return false;
        }
        let chosen = ws.active().map(|repo| repo.path);
        ws.repos.with(|repos| {
            repos
                .iter()
                .any(|repo| Some(&repo.path) != chosen.as_ref() && !repo.status.entries.is_empty())
        })
    });
    let item = move |(which_tab, label, command, which): (Tab, &'static str, Command, Icon)| {
        let active = move || ws.tab.get() == which_tab;
        let button = tab()
            .selected(active)
            .accessibility_label(Some(label.into()))
            .test_id(&format!("tab-{}", label.to_lowercase()))
            .on_press(move |_: &()| ws.set_tab(which_tab))
            .items_center()
            .justify_center()
            .size(px(RAIL_BUTTON))
            .rounded(px(7.0))
            .cursor(Cursor::Pointer)
            .hover(|s| s.bg(c("hover")))
            .style_when(active, |s| s.bg(c("rail-active")))
            .child(icon(which, 18.0, move || {
                if active() {
                    tok("foreground")
                } else {
                    tok("tab-foreground")
                }
            }))
            .child(when(
                move || which_tab == Tab::Changes && changes.get() > 0,
                move || count_badge(changes),
            ))
            .child(when(
                move || which_tab == Tab::Changes && elsewhere.get(),
                elsewhere_dot,
            ))
            .child(when(
                move || which_tab == Tab::Machines,
                move || super::machines::rail_dot(ws),
            ));
        // The tab takes no tooltip of its own: a view around it does.
        let keys = command.key_label().unwrap_or_default();
        let hint = format!("{label}  {keys}");
        tip_live(
            view().child(button),
            move || {
                if which_tab == Tab::Changes && elsewhere.get() {
                    format!("{hint}\nOther repositories have changes").into()
                } else if which_tab == Tab::Machines
                    && let Some(more) = super::machines::rail_hint(ws)
                {
                    format!("{hint}\n{more}").into()
                } else {
                    hint.clone().into()
                }
            },
            Placement::Right,
        )
    };
    view()
        .flex_none()
        .w(px(RAIL))
        .bg(c("rail"))
        .border_r_1()
        .border_color(c("border"))
        .child(
            tabs()
                .orientation(Axis::Vertical)
                .accessibility_label(Some("Sidebar".into()))
                .items_center()
                .gap_1()
                .py_1p5()
                .indicator_style(|s| {
                    s.left(px(0.0))
                        .w(px(2.0))
                        .my(px(9.0))
                        .rounded_r(px(2.0))
                        .bg(c("row-active-border"))
                })
                .children(TABS.map(item)),
        )
}

/// The number of changes on the Changes icon's corner.
fn count_badge(changes: Memo<usize>) -> View {
    view()
        .absolute()
        .top(px(1.0))
        .right(px(-1.0))
        .min_w(px(15.0))
        .h(px(15.0))
        .px(px(3.0))
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(c("primary"))
        // A ring of the rail's color parts it from the icon under it.
        .border(px(1.5))
        .border_color(c("rail"))
        .pointer_events(PointerEvents::None)
        .child(
            text(move || match changes.get() {
                count if count > 99 => "99+".to_string(),
                count => count.to_string(),
            })
            .text_size(px(9.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c("primary-foreground")),
        )
}

/// The dot on the Changes icon's lower corner while other repositories
/// than the selected one have changes.
fn elsewhere_dot() -> View {
    view()
        .absolute()
        .bottom(px(3.0))
        .right(px(2.0))
        .size(px(8.0))
        .rounded_full()
        .bg(c("muted-foreground"))
        .border(px(1.5))
        .border_color(c("rail"))
        .test_id("changes-elsewhere")
        .pointer_events(PointerEvents::None)
}

fn sidebar(ws: Ws) -> View {
    view()
        .flex_1()
        .bg(c("sidebar"))
        .pt_1()
        .child(dynamic(move || match ws.tab.get() {
            Tab::Changes => changes_panel::panel(ws).into_element(),
            Tab::Files => files_panel::panel(ws).into_element(),
            Tab::History => history_panel::panel(ws).into_element(),
            Tab::Search => search_panel::panel(ws).into_element(),
            Tab::Stats => stats_panel::panel(ws).into_element(),
            Tab::Worktrees => super::worktrees::panel(ws),
            Tab::Machines => super::machines_page::panel(ws),
        }))
        .child(when(
            move || ws.tab.get() == Tab::Changes,
            move || changes_panel::commit_box(ws),
        ))
}

// --- Main pane ----------------------------------------------------------------

/// The main pane, with the terminal under it. The terminal stays mounted
/// while hidden, so its shell keeps running.
fn right_pane(ws: Ws) -> AnyElement {
    v_resizable()
        .flex_1()
        .handle_style(|s| s.h(px(1.0)).bg(c("border")))
        .on_resize(move |sizes: &Vec<Points>| {
            // A hidden tab lays out at no size.
            if ws.terminal_open.get_untracked()
                && let Some(height) = sizes.last().filter(|height| height.0 > 0.0)
            {
                ws.terminal_resized(height.0);
            }
        })
        .child(resizable_panel().child(main_pane(ws)))
        .child(
            resizable_panel()
                .size(move || Some(px(ws.terminal_height.get())))
                .min_size(px(100.0))
                .visible(move || ws.terminal_open.get())
                .child(dynamic(move || {
                    ws.terminal_cwd
                        .get()
                        .map(|cwd| super::terminal_view::terminal(ws, cwd))
                })),
        )
        .into_element()
}

fn main_pane(ws: Ws) -> View {
    // Only a change to or from Stats, not between the other tabs. The
    // overview of repositories goes over either.
    let overview = computed(move || ws.overview.get());
    let stats = computed(move || ws.tab.get() == Tab::Stats && !overview.get());
    let worktrees = computed(move || ws.tab.get() == Tab::Worktrees && !overview.get());
    let machines = computed(move || ws.tab.get() == Tab::Machines && !overview.get());
    let covered =
        computed(move || stats.get() || worktrees.get() || machines.get() || overview.get());
    view()
        .flex_1()
        .bg(c("background"))
        .child(dynamic(move || remote_banner(ws)))
        .child(dynamic(move || {
            ws.error.get().map(|error| error_banner(ws, error))
        }))
        .child(dynamic(move || history_panel::branch_prompt_bar(ws)))
        // The Stats tab's page covers what is shown, which stays mounted
        // under it (the diff's scroll, the editor's undo) for coming back.
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .style_when(move || covered.get(), |s| s.hidden())
                .child(dynamic(move || history_panel::commit_bar(ws)))
                .child(dynamic(move || file_bar(ws)))
                .child(find_bar::bar(ws))
                .child(dynamic(move || content(ws))),
        )
        .child(when(move || stats.get(), move || stats_panel::page(ws)))
        .child(when(
            move || worktrees.get(),
            move || super::worktrees::page(ws),
        ))
        .child(when(
            move || machines.get(),
            move || super::machines_page::page(ws),
        ))
        .child(when(
            move || overview.get(),
            move || super::repos::overview(ws),
        ))
}

/// What the main pane shows under its bars.
fn content(ws: Ws) -> AnyElement {
    let shown = ws.shown.get();
    let error = ws.diff_error.get();
    match (&shown, error) {
        (None, _) => placeholder(ws).into_element(),
        (Some(_), Some(error)) => empty_state(
            Icon::TriangleAlert,
            "Can't show this file",
            Some(error.to_string()),
        )
        .into_element(),
        (Some(_), None) if ws.media.with(Option::is_some) => {
            let (path, kind) = ws.media.get_untracked().expect("checked");
            super::media_view::media(path, kind, ws.active_machine_untracked()).into_element()
        }
        (Some(_), None) if ws.preview.with(Option::is_some) => {
            super::preview::preview(ws).into_element()
        }
        (Some(Shown::File(_)), None) => file_editor(ws).into_element(),
        (Some(Shown::Commit { file: None, .. }), None)
            if ws
                .commit_files
                .with(|files| files.as_ref().is_some_and(|f| f.files.is_empty())) =>
        {
            empty_state(
                Icon::GitCommitVertical,
                "No file changes",
                Some("This commit changed no files.".into()),
            )
            .into_element()
        }
        (Some(_), None) => diff_pane(ws).into_element(),
    }
}

/// The open file, and under it who last changed it.
fn file_editor(ws: Ws) -> AnyElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(file_text(ws))
        .child(super::blame_bar::bar(ws))
        .into_element()
}

fn file_text(ws: Ws) -> AnyElement {
    // A new file (or one reloaded from disk, or switched between the rich
    // editor, the preview and its text) starts a new editor; typing does
    // not.
    let key = computed(move || {
        ws.editing
            .with(|editing| editing.as_ref().map(|e| (e.path.clone(), e.load, e.look)))
    });
    dynamic(move || {
        let (path, _, look) = key.get()?;
        match look {
            Look::Rich => {
                let session = ws.rich_session()?;
                return Some(markdown_view::rich_view(ws, session).into_element());
            }
            Look::Preview => {
                let folder = path.parent().unwrap_or(&path);
                return Some(markdown_view::preview(ws, &ws.editor_value(), folder).into_element());
            }
            Look::Text => {}
        }
        // The editor knows its languages by file name and extension: Dart,
        // Scala, SQL, Dockerfiles and the rest. A whole path is never taken
        // for a language's own name, as a bare file name could be.
        let language = path.to_string_lossy().into_owned();
        Some(
            editor()
                .component_ref(&ws.editor)
                .default_value(Some(ws.editor_value()))
                .language(Some(SharedString::from(language)))
                .soft_wrap(move || ws.soft_wrap.get())
                .line_numbers(true)
                .folding(true)
                .active_line(true)
                .indent_guides(true)
                .font_family(Some(mono()))
                .font_size(px(13.0))
                .line_height(px(20.0))
                .search(move || find_bar::editor_search(ws))
                .on_search_change(move |found: &nsh_base::EditorSearchResult| {
                    find_bar::editor_found(ws, found)
                })
                .decorations(move || super::blame_bar::age_marks(ws))
                .on_change(move |value: &SharedString| ws.editor_changed(value))
                .on_selection_change(move |selections: &Vec<nsh_base::EditorSelection>| {
                    // The primary selection is the last.
                    if let Some(primary) = selections.last() {
                        let (a, b) = if primary.anchor <= primary.head {
                            (primary.anchor, primary.head)
                        } else {
                            (primary.head, primary.anchor)
                        };
                        // A selection that ends at a line's start (Shift+Down)
                        // does not take that line.
                        let last = if b.line > a.line && b.column == 0 {
                            b.line - 1
                        } else {
                            b.line
                        };
                        batch(|| {
                            if ws.blame.caret.get_untracked() != primary.head.line {
                                ws.blame.caret.set(primary.head.line);
                            }
                            if ws.blame.selected.get_untracked() != (a.line, last) {
                                ws.blame.selected.set((a.line, last));
                            }
                        });
                    }
                })
                .flex_1()
                .into_element(),
        )
    })
}

fn diff_pane(ws: Ws) -> AnyElement {
    dynamic(move || {
        let diff = ws.diff.get()?;
        let two_sided = diff.additions > 0 && diff.deletions > 0;
        let split = move || ws.split.get() && two_sided;
        let ruler = diff_ruler::Ruler::new();
        // A selectable view, so the code selects and copies across lines as
        // a page's text does; the gutter and headers stay out of it. The
        // ruler beside it marks the changes.
        Some(
            view()
                .flex_row()
                .flex_1()
                .child(
                    view().selectable(true).flex_1().child(
                        diff_view()
                            .component_ref(&ws.diff_view)
                            .patch(Some(diff.patch.clone()))
                            .layout(move || {
                                if split() {
                                    DiffLayout::Split
                                } else {
                                    DiffLayout::Unified
                                }
                            })
                            .soft_wrap(move || ws.soft_wrap.get())
                            .font_family(Some(mono()))
                            .font_size(px(12.5))
                            .line_height(px(find_bar::DIFF_LINE_HEIGHT))
                            .styles(diff_styles())
                            .classes(diff_classes())
                            .on_line_number_press(move |line: &nsh_base::DiffLine| {
                                if line.side == nsh_base::DiffSide::New {
                                    ws.edit_at_line(line.line as usize);
                                }
                            })
                            .on_scroll(move |e: &nsh_base::DiffViewEvent| {
                                ruler.scrolled(e);
                                ws.find.diff_scrolled(e);
                            })
                            .on_hunk_bounds_change(move |bounds: &Vec<nsh_base::DiffHunkBounds>| {
                                ruler.moved(ws, bounds)
                            })
                            .flex_1(),
                    ),
                )
                .child(diff_ruler::ruler(ws, ruler)),
        )
    })
}

/// A patch read elsewhere than the shown change (another machine's file,
/// its commit) in the same diff view as the main pane's, following the
/// same split and wrap switches.
pub(super) fn patch_view(ws: Ws, patch: SharedString) -> View {
    let (mut added, mut deleted) = (false, false);
    for line in patch.lines() {
        added |= line.starts_with('+') && !line.starts_with("+++");
        deleted |= line.starts_with('-') && !line.starts_with("---");
    }
    let two_sided = added && deleted;
    view().selectable(true).flex_1().min_h(px(0.0)).child(
        diff_view()
            .patch(Some(patch))
            .layout(move || {
                if ws.split.get() && two_sided {
                    DiffLayout::Split
                } else {
                    DiffLayout::Unified
                }
            })
            .soft_wrap(move || ws.soft_wrap.get())
            .font_family(Some(mono()))
            .font_size(px(12.5))
            .line_height(px(find_bar::DIFF_LINE_HEIGHT))
            .styles(diff_styles())
            .classes(diff_classes())
            .flex_1(),
    )
}

/// Keeps the line numbers, change signs, hunk headers and file headers out
/// of a text selection, so a copy holds the code alone; lets selected
/// lines' text show through their tint.
fn diff_classes() -> nsh_base::DiffViewClasses {
    let mut classes = nsh_base::DiffViewClasses::default();
    let none = || Some(SharedString::from("select-none"));
    classes.gutter = none();
    classes.separator = none();
    classes.file_header = none();
    // The tint of selected lines (the find bar's match too) lies over the
    // text: the theme's opaque selection color would hide it.
    classes.line_selected = Some("opacity-40".into());
    classes
}

/// The line numbers a little smaller than the text: the view sizes their
/// column to the text's digits exactly, which cuts the widest numbers short
/// with an ellipsis at the same size.
fn diff_styles() -> nsh_base::DiffViewStyles {
    use nsh_core::{PropertyValue, StyleKey};
    let mut styles = nsh_base::DiffViewStyles::default();
    // The view reads a part's style declarations only, not typed styles.
    let number = nsh_core::element::Style::default()
        .with(StyleKey::FontSize, PropertyValue::Number(11.5.into()));
    styles.line_number = Some(number.into());
    styles
}

/// Git's message from the last failed action, until dismissed.
fn error_banner(ws: Ws, error: SharedString) -> View {
    view()
        .flex_row()
        .flex_none()
        .items_start()
        .m_2()
        .mb_0()
        .pl_3()
        .pr_1()
        .py_1p5()
        .gap_2()
        .rounded(px(7.0))
        .bg(move || tok("danger").opacity(0.1))
        .border_1()
        .border_color(move || tok("danger").opacity(0.35))
        .child(
            view()
                .pt(px(2.0))
                .child(icon(Icon::CircleAlert, 15.0, c("danger"))),
        )
        .child(
            scroll().flex_1().max_h(px(120.0)).child(
                text(error)
                    .text_sm()
                    .selectable(true)
                    .text_color(c("foreground"))
                    .py(px(1.0)),
            ),
        )
        .child(icon_button(Icon::X, "Dismiss", move || ws.error.set(None)))
}

/// Banner shown above the workspace when viewing a remote machine that is
/// offline, has an auth/host-key/git error, or does not have a copy of this
/// repository, with what can be done about it. Always offers a 1-click return
/// to This Machine, or to the machine the project is on when it is not here.
fn remote_banner(ws: Ws) -> Option<View> {
    use super::state::RemoteViewIssue;
    use crate::machine::ErrorKind;
    if ws.tab.get() == Tab::Machines {
        return None;
    }
    let issue = ws.remote_issue.get()?;
    let id = ws.active_machine.get()?;
    // The copy is not where it was: its folder can be chosen.
    let lost = match &issue {
        RemoteViewIssue::NotFound { .. } => true,
        RemoteViewIssue::Error { error, .. } => error.kind == ErrorKind::NoRepository,
        RemoteViewIssue::Offline { .. } => false,
    };
    // The machine asks something of the user, or has no git to be found:
    // the Machines tab takes its path.
    let access = matches!(
        &issue,
        RemoteViewIssue::Error { error, .. }
            if super::machine_access::offers(error)
                && !crate::machine::access::host_key_changed(error)
    );
    let details = matches!(&issue, RemoteViewIssue::Error { .. }) && !access && !lost;
    let (which, color, title, action) = match issue {
        RemoteViewIssue::Offline { machine_name } => (
            Icon::Clock,
            "muted-foreground",
            format!("{machine_name} is offline"),
            Some(("Retry", false)),
        ),
        RemoteViewIssue::NotFound {
            machine_name,
            repo_name,
        } => (
            Icon::SearchX,
            "muted-foreground",
            format!("No copy of {repo_name} found on {machine_name}"),
            Some(("Look Again", true)),
        ),
        RemoteViewIssue::Error { machine, error } => {
            let (title, _) = super::machines::explain(&machine, &error, None);
            let action = if lost {
                ("Look Again", true)
            } else {
                ("Retry", false)
            };
            (Icon::TriangleAlert, "yellow", title, Some(action))
        }
    };
    let mut row = view()
        .flex_row()
        .flex_none()
        .items_center()
        .gap_2()
        .px_3()
        .py_1p5()
        .bg(move || tok(color).opacity(0.10))
        .border_b_1()
        .border_color(move || tok(color).opacity(0.30))
        .test_id("remote-banner")
        .child(row_icon(which, c(color)))
        .child(
            text(title)
                .flex_1()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(c("foreground")),
        );
    if let Some((label, force_find)) = action {
        row = row.child(btn(
            Tone::Secondary,
            Size::Tiny,
            Some(if force_find {
                Icon::Search
            } else {
                Icon::RefreshCw
            }),
            Some(label.into()),
            move || ws.refresh_remote(force_find),
        ));
    }
    if lost && let Some(repo) = ws.anchor() {
        let id = id.clone();
        row = row.child(
            btn(
                Tone::Secondary,
                Size::Tiny,
                Some(Icon::FolderOpen),
                Some("Choose Folder…".into()),
                move || super::machines::choose_folder(ws, &id, &repo.path),
            )
            .test_id("remote-banner-choose"),
        );
    }
    if access {
        let id = id.clone();
        row = row.child(
            btn(
                Tone::Primary,
                Size::Tiny,
                Some(Icon::KeyRound),
                Some("Set Up Access…".into()),
                move || super::machines::set_up_access(ws, &id),
            )
            .test_id("remote-banner-access"),
        );
    }
    if details {
        let id = id.clone();
        row = row.child(btn(
            Tone::Secondary,
            Size::Tiny,
            Some(Icon::Monitor),
            Some("Show Details".into()),
            move || {
                ws.machines.picked.set(Some(id.clone()));
                ws.set_tab(Tab::Machines);
            },
        ));
    }
    let back = match ws.home() {
        None => Some((Icon::HardDrive, "This Machine".to_string())),
        Some(home) if home.machine == id => None,
        Some(home) => super::machines::machine_of(ws.shell, &home.machine)
            .map(|machine| (super::machines::os_icon(&machine), machine.name)),
    };
    if let Some((which, name)) = back {
        row = row.child(
            btn(
                Tone::Outline,
                Size::Tiny,
                Some(which),
                Some(name.into()),
                move || ws.set_active_machine(None, None),
            )
            .test_id("remote-banner-local"),
        );
    }
    Some(row)
}

/// A project-relative path: the folder muted, the name in full. Short of
/// room, the folder gives way first, then the name.
pub fn path_label(ws: Ws, path: &Path) -> View {
    let rel_str = untracked(|| ws.tree_root())
        .and_then(|root| ws.relative_in(&root, path))
        .unwrap_or_else(|| path.display().to_string());
    let name = display_name(Path::new(&rel_str));
    let dir = rel_str
        .rsplit_once(['/', '\\'])
        .map(|(dir, _)| dir.to_string())
        .filter(|dir| !dir.is_empty());
    // The folder or the name cut short: the hint shows the whole path.
    let clip = Clip::new();
    let full = rel_str;
    let label = view()
        .flex_row()
        .items_center()
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .gap_1p5()
        .child(row_icon(
            super::file_icon(path, false, false),
            c("muted-foreground"),
        ))
        .child(dir.map(|dir| {
            clip.line(format!("{dir}/"))
                .flex_shrink(1000.0)
                .text_size(px(13.0))
                .text_color(c("muted-foreground"))
        }))
        .child(
            clip.line(name)
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c("foreground")),
        );
    clip.tip(label, full, None)
}

/// The diff and wrap switches, shared by every toolbar that shows text.
pub(super) fn view_toggles(ws: Ws, diff: bool) -> View {
    let toggle = |which: Icon, hint: &'static str, on: Signal<bool>, press: Box<dyn Fn()>| {
        tip(
            btn(Tone::Ghost, Size::Tiny, Some(which), None, press)
                .toggled(move || on.get())
                .label(hint),
            hint,
        )
    };
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .gap_0p5()
        .child(diff.then(|| {
            toggle(
                Icon::UnfoldVertical,
                "Show Whole File (⌘⇧W)",
                ws.whole_file,
                Box::new(move || ws.toggle_whole_file()),
            )
        }))
        .child(diff.then(|| {
            view()
                .flex_row()
                .gap_0p5()
                .child(tip(
                    btn(
                        Tone::Ghost,
                        Size::Tiny,
                        Some(Icon::Columns2),
                        None,
                        move || ws.split.set(true),
                    )
                    .toggled(move || ws.split.get())
                    .label("Side by Side"),
                    "Side by Side (⌘\\)",
                ))
                .child(tip(
                    btn(
                        Tone::Ghost,
                        Size::Tiny,
                        Some(Icon::Rows2),
                        None,
                        move || ws.split.set(false),
                    )
                    .toggled(move || !ws.split.get())
                    .label("Unified"),
                    "Unified (⌘\\)",
                ))
        }))
        .child(toggle(
            Icon::TextWrap,
            "Wrap Long Lines (⌥Z)",
            ws.soft_wrap,
            Box::new(move || ws.shell.toggle_soft_wrap()),
        ))
}

/// Switches a Markdown file between its text and the rich editor or the
/// preview.
fn raw_toggle(ws: Ws, look: Look) -> View {
    tip(
        btn(
            Tone::Ghost,
            Size::Tiny,
            Some(Icon::FileCode),
            Some("Raw".into()),
            move || ws.toggle_raw(),
        )
        .toggled(move || look == Look::Text)
        .test_id("raw-toggle"),
        match look {
            Look::Text => "Show the Markdown formatted",
            Look::Rich | Look::Preview => "Edit the Markdown as text",
        },
    )
}

fn status_chip(staged: bool) -> View {
    if staged {
        chip("Staged", "green")
    } else {
        chip("Unstaged", "yellow")
    }
}

fn open_button(path: PathBuf) -> AnyElement {
    icon_button(Icon::ExternalLink, "Open with Default App", move || {
        open_externally(&path)
    })
    .into_element()
}

/// "2 of 5" and the arrows that step through the changed files of the
/// shown change's repository.
fn file_stepper(ws: Ws, selection: crate::app::Selection) -> View {
    let selections: Vec<_> = if ws.is_remote() {
        let repos: Vec<_> = ws.active().into_iter().collect();
        super::state::change_selections(&repos)
    } else {
        ws.repos
            .with(|repos| super::state::change_selections(repos))
    }
    .into_iter()
    .filter(|row| row.repo == selection.repo)
    .collect();
    let position = selections.iter().position(|row| *row == selection);
    stepper(ws, position, selections.len())
}

/// Where the shown file is among its commit's, and the buttons that step
/// through them.
fn commit_file_stepper(ws: Ws, repo: &Path, hash: &str, file: &str) -> View {
    let (position, count) = ws.commit_files.with(|files| {
        let files = files
            .as_ref()
            .filter(|files| files.repo == repo && files.hash == hash)
            .map(|files| files.files.as_slice())
            .unwrap_or_default();
        (files.iter().position(|f| f.path == file), files.len())
    });
    stepper(ws, position, count)
}

/// "2 of 5" and the previous and next file buttons.
fn stepper(ws: Ws, position: Option<usize>, count: usize) -> View {
    let many = count > 1;
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .gap_0p5()
        .child(position.map(|ix| {
            text(format!("{} of {}", ix + 1, count))
                .px_1()
                .text_xs()
                .text_color(c("muted-foreground"))
        }))
        .child(
            icon_button(Icon::ChevronUp, "Previous File (⌥⌘↑)", move || {
                ws.step_file(false)
            })
            .disabled(!many),
        )
        .child(
            icon_button(Icon::ChevronDown, "Next File (⌥⌘↓)", move || {
                ws.step_file(true)
            })
            .disabled(!many),
        )
}

/// The strip above the main pane: what is shown, and what can be done
/// with it.
fn file_bar(ws: Ws) -> Option<AnyElement> {
    let shown = ws.shown.get()?;
    if ws.media.with(Option::is_some) {
        let (path, _) = ws.media.get_untracked()?;
        let staged = match &shown {
            Shown::Change(selection) => Some(selection.staged),
            _ => None,
        };
        let remote = ws.is_remote();
        return Some(
            toolbar()
                .child(
                    toolbar_start()
                        .child(path_label(ws, &path))
                        .child(staged.map(status_chip)),
                )
                .child(toolbar_end().child((!remote).then(|| open_button(path))))
                .into_element(),
        );
    }
    if let Some(preview) = ws.preview.get() {
        let remote = ws.is_remote();
        let (path, staged) = match &shown {
            Shown::File(path) => (path.clone(), None),
            Shown::Change(selection) => (
                ws.join_repo_file(&selection.repo, &selection.path),
                Some(selection.staged),
            ),
            Shown::Commit {
                repo,
                file: Some(file),
                ..
            } => (ws.join_repo_file(repo, file), None),
            Shown::Commit { .. } => return None,
        };
        let info = (!preview.compare)
            .then(|| preview.after.as_ref().map(|side| side.info()))
            .flatten();
        let changed =
            matches!(&shown, Shown::File(path) if untracked(|| ws.change_for(path)).is_some());
        let external = (!remote && path.is_file()).then(|| path.clone());
        return Some(
            toolbar()
                .child(
                    toolbar_start()
                        .child(path_label(ws, &path))
                        .child(staged.map(status_chip))
                        .child(info.map(|info| {
                            text(info)
                                .flex_none()
                                .text_xs()
                                .text_color(c("muted-foreground"))
                        })),
                )
                .child(
                    toolbar_end()
                        .child(tip(
                            btn(
                                Tone::Ghost,
                                Size::Tiny,
                                Some(Icon::Maximize),
                                None,
                                move || ws.actual_size.update(|on| *on = !*on),
                            )
                            .toggled(move || ws.actual_size.get())
                            .label("Actual Size"),
                            "Actual Size",
                        ))
                        .child(preview.compare.then(|| {
                            tip(
                                btn(
                                    Tone::Ghost,
                                    Size::Tiny,
                                    Some(if ws.split.get_untracked() {
                                        Icon::Columns2
                                    } else {
                                        Icon::Rows2
                                    }),
                                    None,
                                    move || ws.toggle_diff_mode(),
                                )
                                .label("Side by Side or Stacked"),
                                "Side by Side or Stacked (⌘\\)",
                            )
                        }))
                        .child(external.map(open_button))
                        .child(changed.then(|| {
                            view()
                                .flex_row()
                                .flex_none()
                                .items_center()
                                .child(divider())
                                .child(tip(
                                    btn(
                                        Tone::Ghost,
                                        Size::Tiny,
                                        Some(Icon::GitCompare),
                                        Some("Show Changes".into()),
                                        move || ws.edit_shown(),
                                    ),
                                    "Before and after (⌘E)",
                                ))
                        })),
                )
                .into_element(),
        );
    }
    match shown {
        Shown::File(path) => {
            let editing = ws.editing.get()?;
            let state = match (editing.stale, editing.dirty) {
                (true, _) => Some(chip("Changed on disk", "danger")),
                (false, true) => Some(chip("Unsaved", "yellow")),
                (false, false) => None,
            };
            let changed = untracked(|| ws.change_for(&path)).is_some();
            let dirty = editing.dirty;
            let look = editing.look;
            // A file in a repository has a history once it is committed.
            let history = ws.repo_of(&path).map(|(repo, rel)| {
                let new = ws.is_untracked(&repo, &rel);
                let path = path.clone();
                tip(
                    btn(
                        Tone::Ghost,
                        Size::Tiny,
                        Some(Icon::History),
                        Some("History".into()),
                        move || ws.show_file_history(path.clone()),
                    )
                    .disabled(new)
                    .test_id("file-history"),
                    if new {
                        "No commit history yet"
                    } else {
                        "Every commit that changed this file"
                    },
                )
            });
            // Each line's age in the gutter, for a committed file's text.
            let tracked = ws
                .repo_of(&path)
                .is_some_and(|(repo, rel)| !ws.is_untracked(&repo, &rel));
            let line_age = (tracked && look == Look::Text).then(|| {
                let on = ws.shell.line_age;
                tip(
                    btn(
                        Tone::Ghost,
                        Size::Tiny,
                        Some(Icon::Clock),
                        None,
                        move || ws.shell.toggle_line_age(),
                    )
                    .toggled(move || on.get())
                    .label("Line Age in Gutter")
                    .test_id("line-age"),
                    "Line age in gutter: newer lines stronger",
                )
            });
            // A file a merge left conflicted: resolved here, as it is or
            // with one side's whole file.
            let conflict = ws.repo_of(&path).filter(|(repo, rel)| {
                ws.repos.with(|repos| {
                    repos.iter().any(|r| {
                        r.path == *repo
                            && r.status
                                .entries
                                .iter()
                                .any(|e| e.path == *rel && e.conflicted())
                    })
                })
            });
            let resolve = conflict.map(|(repo, rel)| {
                let (menu_repo, menu_rel) = (repo.clone(), rel.clone());
                let trigger = view()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .h(px(22.0))
                    .px_2()
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(c("border"))
                    .hover(|s| s.bg(c("hover")))
                    .cursor(Cursor::Pointer)
                    .test_id("resolve-menu")
                    .child(
                        text("Resolve")
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(icon(Icon::ChevronDown, 12.0, c("muted-foreground")));
                view()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .child(tip(
                        view().child(dropdown(trigger, move || {
                            changes_panel::resolve_items(ws, menu_repo.clone(), menu_rel.clone())
                        })),
                        "Keep one side's whole file",
                    ))
                    .child(tip(
                        btn(
                            Tone::Secondary,
                            Size::Tiny,
                            Some(Icon::Check),
                            Some("Mark Resolved".into()),
                            move || ws.mark_resolved(repo.clone(), rel.clone()),
                        )
                        .test_id("mark-resolved"),
                        "Saves the file and marks its conflict resolved",
                    ))
                    .child(divider())
            });
            let conflicted = resolve.is_some();
            Some(
                toolbar()
                    .child(
                        toolbar_start()
                            .child(path_label(ws, &path))
                            .child(conflicted.then(|| chip("Conflict", "danger")))
                            .child(state),
                    )
                    .child(
                        toolbar_end()
                            .child(resolve)
                            .child(is_markdown(&path).then(|| raw_toggle(ws, look)))
                            .child(line_age)
                            // The rich editor and the preview wrap their
                            // text themselves.
                            .child((look == Look::Text).then(|| view_toggles(ws, false)))
                            .child(divider())
                            .child(history)
                            .child(changed.then(|| {
                                tip(
                                    btn(
                                        Tone::Ghost,
                                        Size::Tiny,
                                        Some(Icon::GitCompare),
                                        Some("Show Diff".into()),
                                        move || ws.edit_shown(),
                                    ),
                                    "Back to this file's changes (⌘E)",
                                )
                            }))
                            .child(dirty.then(|| {
                                tip(
                                    btn(
                                        Tone::Ghost,
                                        Size::Tiny,
                                        Some(Icon::RotateCcw),
                                        Some("Revert".into()),
                                        move || ws.revert_file(),
                                    ),
                                    "Drop unsaved edits",
                                )
                            }))
                            .child(tip(
                                btn(
                                    Tone::Primary,
                                    Size::Tiny,
                                    Some(Icon::Save),
                                    Some("Save".into()),
                                    move || ws.save(),
                                )
                                .disabled(!dirty),
                                "Save (⌘S)",
                            )),
                    )
                    .into_element(),
            )
        }
        Shown::Commit {
            repo,
            hash,
            file: Some(file),
            ..
        } if ws.diff_error.with(Option::is_none) => {
            let diff = ws.diff.get()?;
            Some(
                toolbar()
                    .child(
                        toolbar_start()
                            .child(path_label(ws, &repo.join(&file)))
                            .child(
                                text(format!("+{}", diff.additions))
                                    .flex_none()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c("green")),
                            )
                            .child(
                                text(format!("−{}", diff.deletions))
                                    .flex_none()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c("red")),
                            )
                            .child(commit_file_stepper(ws, &repo, &hash, &file)),
                    )
                    .child(toolbar_end().child(view_toggles(ws, true)).child(
                        ws.return_to.get().map(|(path, _)| {
                            view()
                                .flex_row()
                                .flex_none()
                                .items_center()
                                .child(divider())
                                .child(tip(
                                    btn(
                                        Tone::Ghost,
                                        Size::Tiny,
                                        Some(Icon::Pencil),
                                        Some("Back to File".into()),
                                        move || ws.back_to_file(),
                                    )
                                    .disabled(!ws.is_remote() && !path.is_file())
                                    .test_id("back-to-file"),
                                    "Open the file again where you were",
                                ))
                        }),
                    ))
                    .into_element(),
            )
        }
        Shown::Change(selection) if ws.diff_error.with(Option::is_none) => {
            let path = ws.join_repo_file(&selection.repo, &selection.path);
            let exists = ws.is_remote() || path.is_file();
            Some(
                toolbar()
                    .child(
                        toolbar_start()
                            .child(path_label(ws, &path))
                            .child(status_chip(selection.staged))
                            .child(file_stepper(ws, selection)),
                    )
                    .child(
                        toolbar_end()
                            .child(view_toggles(ws, true))
                            .child(exists.then(|| {
                                view()
                                    .flex_row()
                                    .flex_none()
                                    .items_center()
                                    .child(divider())
                                    .child(tip(
                                        btn(
                                            Tone::Ghost,
                                            Size::Tiny,
                                            Some(Icon::Pencil),
                                            Some("Edit File".into()),
                                            move || ws.edit_shown(),
                                        ),
                                        "Open the working-tree file in the editor (⌘E)",
                                    ))
                            })),
                    )
                    .into_element(),
            )
        }
        _ => None,
    }
}

/// What the main pane shows before anything is picked.
fn placeholder(ws: Ws) -> View {
    let keys = |command: Command| command.key_label().unwrap_or_default();
    let shortcut = |keys: String, what: &'static str| {
        view()
            .flex_row()
            .items_center()
            .w(px(300.0))
            .gap_3()
            .child(
                text(what)
                    .flex_1()
                    .text_sm()
                    .text_color(c("muted-foreground")),
            )
            .child(
                view()
                    .px_1p5()
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(c("border"))
                    .bg(c("muted"))
                    .child(
                        text(keys)
                            .text_xs()
                            .font_family(mono())
                            .text_color(c("foreground")),
                    ),
            )
    };
    let (title, detail) = match ws.tab.get() {
        Tab::Changes => (
            "Select a change to review it",
            "Diffs open here, side by side or unified.",
        ),
        Tab::Files => ("Select a file to open it", "Text files open in the editor."),
        Tab::History => (
            "Select a commit to see what it changed",
            "Right-click a commit to check it out, branch from it or reset to it.",
        ),
        Tab::Search => (
            "Select a result to open it",
            "↑ and ↓ step through results; ↵ opens the file to edit.",
        ),
        // Its own page covers this one.
        Tab::Stats => ("Statistics", ""),
        Tab::Worktrees => ("Worktrees", ""),
        Tab::Machines => ("Machines", ""),
    };
    let which = match ws.tab.get() {
        Tab::Search => Icon::TextSearch,
        _ => Icon::GitCompare,
    };
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_5()
        .child(empty_block(which, title, Some(detail.into())))
        .child(
            view()
                .gap_2()
                .child(shortcut(
                    format!(
                        "{} – {}",
                        keys(Command::ShowChanges),
                        keys(Command::ShowMachines)
                    ),
                    "Sidebar tabs",
                ))
                .child(shortcut(keys(Command::FindInProject), "Search in project"))
                .child(shortcut(keys(Command::Find), "Find in file"))
                .child(shortcut(keys(Command::NextFile), "Next changed file"))
                .child(shortcut(
                    keys(Command::NextChange),
                    "Next change in the file",
                ))
                .child(shortcut(
                    keys(Command::EditFile),
                    "Edit file / back to diff",
                ))
                .child(shortcut(keys(Command::Commit), "Commit"))
                .child(shortcut(keys(Command::ToggleTerminal), "Terminal")),
        )
        .child(view().h(px(64.0)))
}

/// Tests run code on the engine's thread with the window's state, as the
/// old `workspace.update` did: jobs sent for the window whose store is at a
/// path run on it there.
/// Beside the branch while the active repository is in the middle of a
/// merge (or a cherry-pick, revert or rebase): what it is doing and the
/// conflicts left, red while there are some. Pressing it goes to Changes,
/// where it is finished or aborted.
fn operation_pill(ws: Ws) -> Option<View> {
    let repo = ws.active()?;
    let operation = repo.operation?;
    let conflicts = repo.conflicts();
    let (label, color) = match conflicts {
        0 => (operation.doing().to_string(), "yellow"),
        1 => (format!("{} · 1 conflict", operation.doing()), "danger"),
        n => (format!("{} · {n} conflicts", operation.doing()), "danger"),
    };
    let hint = match repo.merge_source() {
        Some(source) => format!(
            "Merging {source} into {}: finish or abort it in Changes",
            repo.status.branch.clone().unwrap_or_default()
        ),
        None => format!(
            "{} in progress: finish or abort it in Changes",
            operation.noun()
        ),
    };
    Some(tip(
        view()
            .role(AccessibilityRole::Button)
            .test_id("operation-pill")
            .flex_row()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(22.0))
            .px_2()
            .rounded(px(5.0))
            .cursor(Cursor::Pointer)
            .bg(move || tok(color).opacity(0.14))
            .hover(move |s| s.bg(tok(color).opacity(0.22)))
            .on_press(move || ws.set_tab(Tab::Changes))
            .child(icon(Icon::GitMerge, 12.0, c(color)))
            .child(
                text(label)
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(color))
                    .number_of_lines(1),
            ),
        hint,
    ))
}

#[cfg(test)]
pub(crate) mod test_hook {
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use std::sync::{LazyLock, Mutex};

    use super::Shell;

    pub type Job = Box<dyn FnOnce(Shell) + Send>;

    /// Repositories whose dialogs' git work waits until a test lets it go,
    /// for what happens meanwhile.
    pub static HELD: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

    /// Waits while a test holds `repo`.
    pub fn wait_while_held(repo: &Path) {
        while HELD.lock().unwrap().contains(repo) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Projects whose searches take this long, as a big project's would.
    pub static SLOW: LazyLock<Mutex<HashMap<PathBuf, std::time::Duration>>> =
        LazyLock::new(Default::default);

    /// Takes as long as a test asked `path`'s work to take.
    pub fn take_time(path: &Path) {
        let wait = SLOW.lock().unwrap().get(path).copied();
        if let Some(wait) = wait {
            std::thread::sleep(wait);
        }
    }

    pub static JOBS: LazyLock<Mutex<HashMap<PathBuf, async_channel::Sender<Job>>>> =
        LazyLock::new(Default::default);

    pub fn serve(shell: Shell, key: PathBuf) {
        let (sender, receiver) = async_channel::unbounded::<Job>();
        JOBS.lock().unwrap().insert(key, sender);
        shell.task(async move {
            while let Ok(job) = receiver.recv().await {
                job(shell);
            }
        });
    }
}
