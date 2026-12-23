//! The New Tab page: the repositories found under the home folder on one
//! side, the projects added before on the other. Picking one turns the tab
//! into that project. Over the found ones the user picks where to look:
//! here, or on one of their other machines, which is asked only then; a
//! repository found there is added as a project that stays there.

use std::path::{Path, PathBuf};
use std::time::Duration;

use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{
    Entry, Size, Toggled as _, Tone, btn, c, chip, count_pill, dropdown, empty_block, field, icon,
    icon_button, item, line, spacer, tip, tip_live, tok,
};
use super::machines::{self, commits_words, machine_of, os_icon, reach_of, status_dot};
use super::remote_repos::{self, Listing, Offer};
use super::shell::Shell;
use super::state::Dialog;
use crate::app::{display_name, matches_filter, relative_time, tilde_path};
use crate::machine::{ErrorKind, Machine, MachineError};
use crate::project::{self, RemoteProject};

const WIDTH: f32 = 1000.0;
const ROW: f32 = 46.0;
/// A badge read longer ago than this (seconds) is dimmed: the machine may
/// have moved on since.
const STALE: i64 = 60 * 60;

/// What is shown of the found repositories: those not added yet that match.
fn found_rows(shell: Shell, query: &str) -> Option<Vec<PathBuf>> {
    let known = shell.projects.get();
    shell.found.with(|found| {
        found.as_ref().map(|found| {
            found
                .iter()
                .filter(|path| !known.contains(path) && matches_filter(path, query))
                .cloned()
                .collect()
        })
    })
}

/// The added projects that match.
fn known_rows(shell: Shell, query: &str) -> Vec<PathBuf> {
    let machines = shell.machines.get();
    shell.projects.with(|known| {
        known
            .iter()
            .filter(|path| project::matches(path, &machines, query))
            .cloned()
            .collect()
    })
}

/// What is shown of the repositories found on machine `id`: those not added
/// yet that match; `None` before it was looked through (tracked).
fn offered_rows(shell: Shell, id: &str, query: &str) -> Option<Vec<Offer>> {
    let added = shell.projects.get();
    shell.listings.with(|all| {
        let listed = all.get(id)?.listed.as_ref()?;
        Some(
            listed
                .offers
                .iter()
                .filter(|offer| matches_filter(Path::new(&offer.repo.path), query))
                .filter(|offer| {
                    let itself = RemoteProject::new(id, &offer.repo.path).address();
                    !added.contains(&itself)
                })
                .cloned()
                .map(|mut offer| {
                    // Of a project taken off the list since.
                    offer.copy_of = offer.copy_of.filter(|(project, _)| added.contains(project));
                    offer
                })
                .collect(),
        )
    })
}

/// The page of the tab `id`. Each time it shows, it looks again and takes
/// the keyboard.
pub fn page(shell: Shell, id: u64) -> View {
    let query = signal(String::new());
    let field_ref = element_ref();
    effect(move || {
        if shell.active.get() == id {
            untracked(|| shell.scan());
            set_timeout(Duration::from_millis(30), move || field_ref.focus());
        }
    });
    // The machine picked is looked through as it is picked, and again once
    // it was edited.
    effect(move || {
        let Some(id) = shell.source.get().filter(|_| shell.active.get() == id) else {
            return;
        };
        if shell.listings.with(|all| !all.contains_key(&id)) {
            untracked(|| remote_repos::list(shell, &id, false));
        }
    });
    // ↵ in the field opens the first row, added projects first.
    let open_first = move || {
        let query = query.get_untracked();
        untracked(|| {
            if let Some(path) = known_rows(shell, &query).into_iter().next() {
                return shell.open(path);
            }
            match shell.source.get() {
                None => {
                    if let Some(path) =
                        found_rows(shell, &query).and_then(|rows| rows.into_iter().next())
                    {
                        shell.open(path);
                    }
                }
                Some(id) => {
                    if let Some(offer) =
                        offered_rows(shell, &id, &query).and_then(|rows| rows.into_iter().next())
                    {
                        remote_repos::open(shell, &id, offer);
                    }
                }
            }
        });
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .items_center()
        .bg(c("background"))
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .max_w(px(WIDTH))
                .px_6()
                .pt_6()
                .pb_4()
                .gap_5()
                .child(
                    view()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .child(
                            field(query, "Filter repositories…")
                                .element_ref(&field_ref)
                                .test_id("new-tab-filter")
                                .on_submit(move |_: &str| open_first())
                                .flex_1()
                                .h(px(32.0)),
                        )
                        .child(dynamic(move || {
                            let on = source_machine(shell);
                            let (label, hint) = match &on {
                                None => ("Browse…".to_string(), "Open any folder".to_string()),
                                Some(on) => (
                                    format!("Browse {}…", on.name),
                                    format!("Add a repository from any folder on {}", on.name),
                                ),
                            };
                            tip(
                                btn(
                                    Tone::Outline,
                                    Size::Medium,
                                    Some(Icon::FolderOpen),
                                    Some(label.into()),
                                    move || shell.add_project(),
                                )
                                .test_id("new-tab-browse"),
                                super::shortcuts::Command::AddProject.hint(&hint),
                            )
                        })),
                )
                .child(sources(shell))
                .child(
                    view()
                        .flex_row()
                        .flex_1()
                        .min_h(px(0.0))
                        .gap_6()
                        .child(dynamic(move || match source_machine(shell) {
                            None => found_column(shell, query),
                            Some(machine) => machine_column(shell, machine, query),
                        }))
                        .child(known_column(shell, query)),
                ),
        )
}

fn found_column(shell: Shell, query: Signal<String>) -> View {
    let rows = computed(move || query.with(|query| found_rows(shell, query)));
    let count = move || rows.with(|rows| rows.as_ref().map_or(0, Vec::len).to_string());
    column(
        "Found in Your Home Folder",
        count,
        None,
        dynamic(move || match rows.get() {
            None => placeholder(Icon::Search, "Looking for repositories…", None),
            Some(rows) if rows.is_empty() => {
                placeholder(Icon::FolderGit2, "No new repositories", Some(hint(query)))
            }
            Some(rows) => list(shell, rows, false),
        }),
    )
}

fn known_column(shell: Shell, query: Signal<String>) -> View {
    let rows = computed(move || query.with(|query| known_rows(shell, query)));
    let count = move || rows.with(Vec::len).to_string();
    column(
        "Your Projects",
        count,
        None,
        dynamic(move || {
            let rows = rows.get();
            if rows.is_empty() {
                placeholder(
                    Icon::FolderGit2,
                    "No projects",
                    Some(if query.with(String::is_empty) {
                        "Pick a repository to add it here.".to_owned()
                    } else {
                        "Nothing here matches the filter.".to_owned()
                    }),
                )
            } else {
                list(shell, rows, true)
            }
        }),
    )
}

/// Why the found side is empty.
fn hint(query: Signal<String>) -> String {
    if query.with(String::is_empty) {
        "Repositories in other places open with Browse.".to_owned()
    } else {
        "Nothing here matches the filter.".to_owned()
    }
}

/// The machine whose repositories are listed; none for this one (tracked).
fn source_machine(shell: Shell) -> Option<Machine> {
    let id = shell.source.get()?;
    shell
        .machines
        .with(|all| all.iter().find(|machine| machine.id == id).cloned())
}

/// Where repositories are looked for: this machine, one of the others, or
/// one to add.
fn sources(shell: Shell) -> AnyElement {
    dynamic(move || {
        let machines = shell.machines.get();
        view()
            .flex_row()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_1()
            .test_id("new-tab-sources")
            .child(source(shell, None))
            .children(
                machines
                    .into_iter()
                    .map(|machine| source(shell, Some(machine)).into_element())
                    .collect::<Vec<_>>(),
            )
            .child(
                btn(
                    Tone::Ghost,
                    Size::Small,
                    Some(Icon::Plus),
                    Some("Add Machine…".into()),
                    move || {
                        shell.dialog.set(Some(Dialog::AddMachine {
                            name: String::new(),
                            target: String::new(),
                            error: None,
                        }))
                    },
                )
                .test_id("source-add"),
            )
    })
    .into_element()
}

fn source(shell: Shell, machine: Option<Machine>) -> View {
    let id = machine.as_ref().map(|machine| machine.id.clone());
    let name = machine
        .as_ref()
        .map_or_else(|| "This Machine".to_string(), |on| on.name.clone());
    let which = machine.as_ref().map_or(Icon::HardDrive, os_icon);
    let on = {
        let id = id.clone();
        computed(move || shell.source.get() == id)
    };
    let hint = match &machine {
        None => "Repositories in your home folder".to_string(),
        Some(machine) => format!(
            "Look for repositories on {} ({})",
            machine.name, machine.target
        ),
    };
    let dot = id.clone().map(|id| {
        dynamic(move || {
            let reach = reach_of(shell, &id)?;
            Some(status_dot(Some(&reach), false))
        })
    });
    let test_id = format!("source-{}", id.as_deref().unwrap_or("here"));
    tip(
        view()
            .flex_row()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(px(28.0))
            .px_2p5()
            .rounded(px(7.0))
            .border_1()
            .border_color(move || {
                if on.get() {
                    tok("primary").opacity(0.4)
                } else {
                    tok("border")
                }
            })
            .bg(move || tok("primary").opacity(if on.get() { 0.12 } else { 0.0 }))
            .hover(|s| s.bg(c("hover")))
            .cursor(Cursor::Pointer)
            .role(AccessibilityRole::Button)
            .label(name.clone())
            .toggled(move || on.get())
            .test_id(&test_id)
            .on_press(move || shell.source.set(id.clone()))
            .child(icon(which, 14.0, move || {
                tok(if on.get() {
                    "primary"
                } else {
                    "muted-foreground"
                })
            }))
            .child(
                text(name)
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || tok(if on.get() { "primary" } else { "foreground" })),
            )
            .child(dot),
        hint,
    )
}

/// The repositories on `machine`, which was picked: those found, or why
/// they are not and what to do about it.
fn machine_column(shell: Shell, machine: Machine, query: Signal<String>) -> View {
    let id = machine.id.clone();
    let rows = {
        let id = id.clone();
        computed(move || query.with(|query| offered_rows(shell, &id, query)))
    };
    let listing = {
        let id = id.clone();
        computed(move || {
            shell
                .listings
                .with(|all| all.get(&id).cloned())
                .unwrap_or_default()
        })
    };
    // Nothing is counted on a machine that was not looked through: a "0"
    // would say it has none.
    let count = move || {
        let failed = listing.with(|listing| listing.error.is_some());
        rows.with(|rows| match rows {
            Some(rows) if !failed => rows.len().to_string(),
            _ => String::new(),
        })
    };
    let tools = machine_tools(shell, &machine, listing);
    column(
        format!("Found on {}", machine.name),
        count,
        Some(tools),
        dynamic(move || {
            let Listing {
                error,
                listed,
                reading,
            } = listing.get();
            if let Some(err) = error {
                return problem(shell, &machine, err);
            }
            let Some(rows) = rows.get() else {
                return placeholder(
                    Icon::LoaderCircle,
                    format!("Looking through {}'s folders…", machine.name),
                    None,
                );
            };
            if !rows.is_empty() {
                let machine = machine.clone();
                return scroll()
                    .flex_1()
                    .child(
                        view().gap_0p5().children(
                            rows.into_iter()
                                .map(move |offer| offer_row(shell, &machine, offer)),
                        ),
                    )
                    .into_element();
            }
            if query.with(|query| !query.is_empty()) {
                return placeholder(Icon::FolderGit2, "No repositories", Some(hint(query)));
            }
            let listed = listed.unwrap_or_default();
            let detail = if reading {
                None
            } else {
                Some(format!(
                    "Looked in {}. One somewhere else opens with Browse, or add the folder it is \
                     in to the folders searched.",
                    super::machines_page::searched_words(&machine, Some(&listed.searched))
                ))
            };
            let title = if listed.offers.is_empty() {
                "No repositories found"
            } else {
                "No new repositories"
            };
            let edited = machine.id.clone();
            advice(
                Icon::FolderGit2,
                title.to_string(),
                detail,
                view().child(
                    btn(
                        Tone::Secondary,
                        Size::Small,
                        Some(Icon::Search),
                        Some("Search Other Folders…".into()),
                        move || edit(shell, &edited, true),
                    )
                    .test_id("source-folders"),
                ),
            )
        }),
    )
}

/// Opens the dialog that edits machine `id`.
fn edit(shell: Shell, id: &str, folders_first: bool) {
    shell.dialog.set(Some(Dialog::EditMachine {
        id: id.to_string(),
        folders_first,
    }));
}

/// Looking again, and a menu of what else can be done with the machine.
fn machine_tools(shell: Shell, machine: &Machine, listing: Memo<Listing>) -> AnyElement {
    let id = machine.id.clone();
    let again = id.clone();
    let name = machine.name.clone();
    view()
        .flex_row()
        .items_center()
        .child(dynamic(move || {
            if listing.with(|listing| listing.reading) {
                return Some(
                    view()
                        .size(px(24.0))
                        .items_center()
                        .justify_center()
                        .child(icon(Icon::LoaderCircle, 13.0, c("muted-foreground")).animate_spin())
                        .into_element(),
                );
            }
            let again = again.clone();
            Some(
                icon_button(Icon::RefreshCw, format!("Look through {name} again"), {
                    move || remote_repos::list(shell, &again, true)
                })
                .test_id("source-refresh")
                .into_element(),
            )
        }))
        .child(tip(
            view().child(dropdown(
                btn(Tone::Ghost, Size::Tiny, Some(Icon::Ellipsis), None, || {})
                    .label("More")
                    .test_id("source-more"),
                move || {
                    let (edited, folders, removed) = (id.clone(), id.clone(), id.clone());
                    vec![
                        item("Search Other Folders…", move || {
                            edit(shell, &folders, true)
                        })
                        .icon(Icon::Search),
                        item("Edit Machine…", move || edit(shell, &edited, false))
                            .icon(Icon::Pencil)
                            .id("source-edit"),
                        Entry::Separator,
                        item("Remove Machine…", move || {
                            machines::remove(shell, removed.clone())
                        })
                        .icon(Icon::Trash)
                        .id("source-remove"),
                    ]
                },
            )),
            "More",
        ))
        .into_element()
}

/// Why `machine` could not be looked through, and what to do about it.
fn problem(shell: Shell, machine: &Machine, err: MachineError) -> AnyElement {
    let id = machine.id.clone();
    let (title, detail) = machines::explain(machine, &err, None);
    let detail = match err.kind {
        // What is known of a copy is not at stake here.
        ErrorKind::Offline => {
            "It may be asleep, off, or off the network. Try again once it is on.".to_string()
        }
        ErrorKind::Other => err.message.clone(),
        _ => detail,
    };
    let which = match err.kind {
        ErrorKind::Offline => Icon::Clock,
        ErrorKind::Auth => Icon::KeyRound,
        ErrorKind::HostKey => Icon::ShieldAlert,
        _ => Icon::TriangleAlert,
    };
    let retry = {
        let id = id.clone();
        btn(
            Tone::Secondary,
            Size::Small,
            Some(Icon::RefreshCw),
            Some("Retry".into()),
            move || remote_repos::list(shell, &id, true),
        )
        .test_id("source-retry")
    };
    let mut buttons = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap_1p5();
    if err.kind == ErrorKind::GitMissing {
        let git = signal(String::new());
        buttons = buttons
            .child(
                field(git, "/usr/local/bin/git")
                    .w(px(200.0))
                    .h(px(26.0))
                    .test_id("source-git-path")
                    .label("Path of git"),
            )
            .child(
                btn(
                    Tone::Secondary,
                    Size::Small,
                    Some(Icon::RefreshCw),
                    Some("Retry".into()),
                    move || {
                        let typed = git.get_untracked().trim().to_string();
                        remote_repos::list_with_git(shell, &id, typed);
                    },
                )
                .test_id("source-retry"),
            );
    } else if super::machine_access::offers(&err) && !crate::machine::access::host_key_changed(&err)
    {
        buttons = buttons
            .child(
                btn(
                    Tone::Primary,
                    Size::Small,
                    Some(Icon::KeyRound),
                    Some("Set Up Access…".into()),
                    move || {
                        // The dialog reads why from how the machine answered
                        // last, which another tab may have asked since.
                        machines::note_reach(shell, &id, Some(&err));
                        shell
                            .dialog
                            .set(Some(Dialog::MachineAccess { id: id.clone() }));
                    },
                )
                .test_id("source-access"),
            )
            .child(retry);
    } else {
        buttons = buttons.child(retry);
    }
    advice(
        which,
        title,
        Some(detail).filter(|d| !d.is_empty()),
        buttons,
    )
}

/// [`placeholder`] with something to press under it.
fn advice(which: Icon, title: String, detail: Option<String>, buttons: View) -> AnyElement {
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .test_id("source-advice")
        .child(empty_block(which, title, detail))
        .child(buttons)
        .child(view().h(px(64.0)))
        .into_element()
}

/// A repository found on `machine`. One that is a copy of a project added
/// already says so, and opens that project there.
fn offer_row(shell: Shell, machine: &Machine, offer: Offer) -> View {
    let name = display_name(Path::new(&offer.repo.path));
    let place = project::short_path(Some(machine), &offer.repo.path);
    let copy = offer.copy_of.as_ref().map(|(project, _)| {
        tip(
            chip(format!("Copy of {}", display_name(project)), "primary"),
            format!(
                "One of your projects: opens it showing {}'s copy",
                machine.name
            ),
        )
    });
    let id = machine.id.clone();
    row_box(name, place, Icon::FolderGit2, "found", move || {
        remote_repos::open(shell, &id, offer.clone())
    })
    .child(copy)
}

fn column(
    title: impl Into<SharedString>,
    count: impl Fn() -> String + 'static,
    tools: Option<AnyElement>,
    body: impl IntoElement,
) -> View {
    let counted = computed(count);
    view()
        .flex_1()
        .basis(px(0.0))
        .min_w(px(0.0))
        .min_h(px(0.0))
        .gap_2()
        .child(
            view()
                .flex_row()
                .flex_none()
                .items_center()
                .h(px(24.0))
                .gap_2()
                .px_2p5()
                .child(
                    text(title.into())
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c("muted-foreground")),
                )
                .child(when(
                    move || !counted.with(String::is_empty),
                    move || count_pill(move || SharedString::from(counted.get())),
                ))
                .child(spacer())
                .child(tools),
        )
        .child(view().flex_1().min_h(px(0.0)).child(body))
}

fn placeholder(which: Icon, title: impl Into<SharedString>, detail: Option<String>) -> AnyElement {
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .child(empty_block(which, title, detail))
        .child(view().h(px(64.0)))
        .into_element()
}

fn list(shell: Shell, rows: Vec<PathBuf>, known: bool) -> AnyElement {
    scroll()
        .flex_1()
        .child(
            view()
                .gap_0p5()
                .children(rows.into_iter().map(move |path| row(shell, path, known))),
        )
        .into_element()
}

fn row(shell: Shell, path: PathBuf, known: bool) -> View {
    let name = display_name(&path);
    // On another machine: its icon, and its name before the folder now used
    // there.
    let on = RemoteProject::parse(&path).and_then(|there| machine_of(shell, &there.machine));
    let which = on.as_ref().map_or(Icon::FolderGit2, os_icon);
    let shown_path = match &on {
        Some(machine) => {
            let folder = shell.read_store(|store| {
                store
                    .chosen_copy(&machine.id, &path)
                    .map(|folder| project::short_path(Some(machine), folder))
            });
            format!("{} · {}", machine.name, folder.unwrap_or_default())
        }
        None => shell.home.with(|home| tilde_path(&path, home.as_deref())),
    };
    let opened = path.clone();
    let open_tab = known.then(|| {
        let path = path.clone();
        move || shell.is_open(&path)
    });
    let kind = if known { "project" } else { "found" };
    row_box(name, shown_path, which, kind, move || {
        shell.open(opened.clone())
    })
    .child(known.then(|| waiting_badge(shell, &path)))
    .child(open_tab.map(|is_open| {
        when(is_open, || {
            text("Open")
                .text_size(px(11.0))
                .text_color(c("muted-foreground"))
        })
    }))
    .child(known.then(|| remove_button(shell, &path)))
}

/// A repository's row: its icon, its name over the folder it is in, and
/// room for more at its end.
fn row_box(
    name: String,
    place: String,
    which: Icon,
    kind: &'static str,
    open: impl Fn() + 'static,
) -> View {
    let test_id = format!("{kind}-{name}");
    view()
        .group()
        .flex_row()
        .flex_none()
        .items_center()
        .h(px(ROW))
        .px_2p5()
        .gap_2p5()
        .rounded(px(7.0))
        .hover(|s| s.bg(c("hover")))
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .label(name.clone())
        .test_id(&test_id)
        .on_press(open)
        .child(icon(which, 17.0, c("muted-foreground")))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    line(name)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c("foreground")),
                )
                .child(
                    line(place)
                        .text_size(px(11.5))
                        .text_color(c("muted-foreground")),
                ),
        )
}

/// Takes a project off the list, on hover of its row.
fn remove_button(shell: Shell, path: &Path) -> View {
    let path = path.to_path_buf();
    view()
        .flex_none()
        .size(px(22.0))
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .opacity(0.0)
        .group_hover(|s| s.opacity(1.0))
        .hover(|s| s.bg(c("hover")))
        .role(AccessibilityRole::Button)
        .label("Remove from List")
        .on_press(move || shell.remove_project(path.clone()))
        .child(icon(Icon::X, 13.0, c("muted-foreground")))
}

/// What one machine has waiting for a project's repositories, as last read.
#[derive(Debug, Clone, PartialEq)]
struct Waiting {
    machine: String,
    name: String,
    /// Commits its copies have that the repositories here lack.
    incoming: u32,
    /// Its copies' uncommitted files.
    changed: u32,
    /// When the oldest of it was read.
    at: i64,
    /// The repository with the most commits waiting: the one to show.
    repo: PathBuf,
}

/// The machines with commits waiting for a repository of `project`, most
/// first, from what the store keeps of the last reads (tracked). Never asks
/// a machine: the page must stay instant.
fn waiting_in(shell: Shell, project: &Path) -> Vec<Waiting> {
    let machines = shell.machines.get();
    let mut found: Vec<Waiting> = shell.machine_waiting.with(|all| {
        machines
            .iter()
            .filter_map(|machine| {
                let repos = all.get(&machine.id)?;
                let mut theirs: Vec<(&PathBuf, &crate::store::Waiting)> = repos
                    .iter()
                    .filter(|(repo, waiting)| project::holds(project, repo) && waiting.incoming > 0)
                    .collect();
                theirs.sort_by_key(|(repo, waiting)| (std::cmp::Reverse(waiting.incoming), *repo));
                let (repo, _) = theirs.first()?;
                Some(Waiting {
                    machine: machine.id.clone(),
                    name: machine.name.clone(),
                    incoming: theirs.iter().map(|(_, waiting)| waiting.incoming).sum(),
                    changed: theirs.iter().map(|(_, waiting)| waiting.changed).sum(),
                    at: theirs
                        .iter()
                        .map(|(_, waiting)| waiting.at)
                        .min()
                        .unwrap_or(0),
                    repo: (*repo).clone(),
                })
            })
            .collect()
    });
    found.sort_by_key(|waiting| std::cmp::Reverse(waiting.incoming));
    found
}

/// What a project's badge says: `mac ↓3`, `mac ↓3 · 2 changed`, or
/// `2 machines ↓`.
fn badge_text(waiting: &[Waiting]) -> String {
    match waiting {
        [] => String::new(),
        [one] if one.changed > 0 => {
            format!("{} ↓{} · {} changed", one.name, one.incoming, one.changed)
        }
        [one] => format!("{} ↓{}", one.name, one.incoming),
        several => format!("{} machines ↓", several.len()),
    }
}

/// The pill at a project's row's end while another machine has commits
/// its repositories lack: pressing it shows them in the project's
/// Machines tab. Dimmed once it was read a while ago.
fn waiting_badge(shell: Shell, project: &Path) -> AnyElement {
    let project = project.to_path_buf();
    let waiting = {
        let project = project.clone();
        computed(move || waiting_in(shell, &project))
    };
    dynamic(move || {
        let waiting = waiting.get();
        let first = waiting.first()?.clone();
        let now = crate::machine::now();
        let stale = waiting.iter().any(|waiting| now - waiting.at > STALE);
        let color = if stale { "muted-foreground" } else { "primary" };
        let hint = {
            let waiting = waiting.clone();
            move || -> SharedString {
                let now = crate::machine::now();
                waiting
                    .iter()
                    .map(|waiting| {
                        let mut line = format!(
                            "{} has {} this project lacks",
                            waiting.name,
                            commits_words(waiting.incoming)
                        );
                        if waiting.changed > 0 {
                            line.push_str(&format!(
                                ", and {} uncommitted",
                                match waiting.changed {
                                    1 => "1 file".to_string(),
                                    n => format!("{n} files"),
                                }
                            ));
                        }
                        line.push_str(&format!(" · as of {}", relative_time(waiting.at, now)));
                        line
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into()
            }
        };
        let opened = project.clone();
        let name = display_name(&project);
        Some(tip_live(
            view()
                .flex_row()
                .flex_none()
                .max_w(px(200.0))
                .items_center()
                .gap_1()
                .h(px(20.0))
                .px_2()
                .rounded_full()
                .bg(move || tok(color).opacity(0.12))
                .hover(move |s| s.bg(move || tok(color).opacity(0.22)))
                .cursor(Cursor::Pointer)
                .role(AccessibilityRole::Button)
                .label(format!("Show in Machines: {}", badge_text(&waiting)))
                .test_id(&format!("project-waiting-{name}"))
                .on_press(move || {
                    shell.open_machines(opened.clone(), first.machine.clone(), first.repo.clone())
                })
                .child(
                    text(badge_text(&waiting))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c(color))
                        .number_of_lines(1),
                ),
            hint,
            Placement::Bottom,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(name: &str, incoming: u32, changed: u32) -> Waiting {
        Waiting {
            machine: name.to_lowercase(),
            name: name.to_string(),
            incoming,
            changed,
            at: 0,
            repo: PathBuf::from("/p"),
        }
    }

    #[test]
    fn badges_say_what_waits_in_few_words() {
        assert_eq!(badge_text(&[]), "");
        assert_eq!(badge_text(&[waiting("mac", 3, 0)]), "mac ↓3");
        assert_eq!(badge_text(&[waiting("mac", 3, 2)]), "mac ↓3 · 2 changed");
        assert_eq!(
            badge_text(&[waiting("mac", 3, 2), waiting("pc", 1, 0)]),
            "2 machines ↓"
        );
    }
}
