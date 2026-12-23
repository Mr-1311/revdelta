//! The Machines tab: its sidebar part (`panel`) lists the machines added,
//! each with the branch of its copy of the selected repository, the
//! commits it has that this one lacks and its uncommitted changes; its page
//! in the main pane (`page`) shows the machine picked: how its copy stands
//! with this one, what can be done (pull, push there and pull here, fetch),
//! its commits and its uncommitted files, which open in a diff over the
//! page. With no machine yet, the page is where one is added.

use std::path::{Path, PathBuf};

use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{
    Entry, Size, Tone, btn, c, chip, divider, dropdown, empty_block, empty_state, field, icon,
    icon_button, item, line, list_row, mono, row_icon, status_badge, tip, tok, toolbar,
    toolbar_end, toolbar_start,
};
use super::machines::{
    self, How, Inspect, Known, Reach, ago, commits_words, known, os_icon, picked, reach, seen,
    status_dot,
};
use super::state::Ws;
use crate::app::relative_time;
use crate::git::log::Commit;
use crate::git::status::{ChangeKind, FileEntry};
use crate::machine::discover::{Candidate, Source};
use crate::machine::{ErrorKind, Machine, MachineError};

// --- The sidebar ----------------------------------------------------------------

/// The Machines tab's sidebar: every machine added, then this machine.
pub fn panel(ws: Ws) -> AnyElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .test_id("machines-panel")
        .child(
            view()
                .flex_row()
                .flex_none()
                .items_center()
                .h(px(34.0))
                .pl_3()
                .pr_2()
                .gap_1()
                .child(
                    text("Machines")
                        .flex_1()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c("foreground")),
                )
                .child(
                    icon_button(Icon::RefreshCw, "Ask every machine again", move || {
                        machines::probe(ws, How::FORCED)
                    })
                    .test_id("machines-refresh"),
                )
                .child(
                    icon_button(Icon::Plus, "Add Machine…", move || {
                        machines::add_machine(ws, String::new(), String::new())
                    })
                    .test_id("machines-add"),
                ),
        )
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .child(view().px_1p5().pb_2().gap_0p5().child(dynamic(move || {
                    let list = ws.shell.machines.get();
                    if list.is_empty() {
                        return text("No machines yet. Add one you reach over ssh to see this project's copy on it.")
                            .px_2()
                            .py_2()
                            .text_xs()
                            .text_color(c("muted-foreground"))
                            .into_element();
                    }
                    view()
                        .gap_0p5()
                        .children(
                            list.into_iter()
                                .map(|machine| row(ws, machine).into_element())
                                .collect::<Vec<_>>(),
                        )
                        .into_element()
                }))),
        )
        .child(footer(ws))
        .into_element()
}

fn row(ws: Ws, machine: Machine) -> View {
    let id = machine.id.clone();
    let chosen = id.clone();
    let selected = move || picked(ws).is_some_and(|picked| picked.id == chosen);
    let pressed = id.clone();
    let shown = id.clone();
    let offline = {
        let id = id.clone();
        computed(move || matches!(reach(ws, &id), Some(Reach::Offline)))
    };
    list_row(selected)
        .h(auto())
        .py_1p5()
        .pl_2p5()
        .pr_2()
        .rounded(px(6.0))
        .gap_2()
        .test_id(&format!("machine-row-{id}"))
        .label(machine.name.clone())
        .style_when(move || offline.get(), |s| s.opacity(0.6))
        .on_press(move || {
            ws.machines.picked.set(Some(pressed.clone()));
            machines::close_inspect(ws);
        })
        .child(row_icon(os_icon(&machine), c("muted-foreground")))
        .child(dynamic(move || {
            let repo = ws.anchor()?.path;
            Some(row_text(ws, &repo, &shown))
        }))
}

/// A machine's row's two lines: its name and what its copy has, then its
/// branch or how it stands.
fn row_text(ws: Ws, repo: &Path, id: &str) -> View {
    let machine = machines::machine_of(ws.shell, id);
    let name = machine.as_ref().map(|m| m.name.clone()).unwrap_or_default();
    let known = known(ws, repo, id);
    let reach = reach(ws, id);
    let probing = ws
        .machines
        .probing
        .with(|probing| probing.contains(&(repo.to_path_buf(), id.to_string())));
    let now = ws.machines.clock.get();
    let small = |label: String, color: &'static str| {
        text(label)
            .flex_none()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(c(color))
    };
    let mut top = view()
        .flex_row()
        .items_center()
        .gap_1p5()
        .child(status_dot(reach.as_ref(), probing))
        .child(
            line(name.clone())
                .flex_1()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c("foreground")),
        );
    let answered = !matches!(reach, Some(Reach::Offline | Reach::Failed(_)));
    if let Some(apart) = known.apart.filter(|apart| apart.theirs > 0) {
        top = top.child(tip(
            small(
                format!("↓{}", apart.theirs),
                if apart.stale || !answered {
                    "muted-foreground"
                } else {
                    "primary"
                },
            )
            .test_id(&format!("machine-incoming-{id}")),
            if apart.stale {
                format!(
                    "{} {name} has that this repository lacks, as last fetched: it has moved on since",
                    commits_words(apart.theirs)
                )
            } else {
                format!("{} {name} has that this repository lacks", commits_words(apart.theirs))
            },
        ));
    }
    if !known.changes().is_empty() {
        top = top.child(small(
            format!("{} changed", known.changes().len()),
            "yellow",
        ));
    }
    let (which, second, color): (Icon, String, &'static str) = match &reach {
        Some(Reach::Offline) => (
            Icon::Clock,
            match seen(ws, id) {
                Some(at) => format!("offline · {}", relative_time(at, now)),
                None => "offline".to_string(),
            },
            "muted-foreground",
        ),
        Some(Reach::Failed(err)) => (
            Icon::TriangleAlert,
            match err.kind {
                ErrorKind::Auth => "can't sign in".to_string(),
                ErrorKind::HostKey => "host key not trusted".to_string(),
                ErrorKind::GitMissing => "git not found".to_string(),
                _ => "can't be read".to_string(),
            },
            "yellow",
        ),
        _ if known.not_there() => (Icon::SearchX, format!("Not on {name}"), "muted-foreground"),
        _ if known
            .error
            .as_ref()
            .is_some_and(|err| err.kind == ErrorKind::NoRepository) =>
        {
            (Icon::SearchX, "copy not found".to_string(), "yellow")
        }
        _ => match known.branch() {
            Some(branch) => (Icon::GitBranch, branch, "muted-foreground"),
            None if probing || known.tried_at.is_none() => (
                Icon::LoaderCircle,
                "Looking…".to_string(),
                "muted-foreground",
            ),
            None => (
                Icon::GitBranch,
                "no commits".to_string(),
                "muted-foreground",
            ),
        },
    };
    view().flex_1().min_w(px(0.0)).gap_0p5().child(top).child(
        view()
            .flex_row()
            .items_center()
            .gap_1p5()
            .pl(px(14.0))
            .child(icon(which, 11.0, c(color)))
            .child(line(second).flex_1().text_xs().text_color(c(color))),
    )
}

/// This machine, for comparing: its ssh destination (as the others would
/// reach it), branch and changes.
fn footer(ws: Ws) -> View {
    // Its name on the tailnet comes with the suggestions.
    machines::load_candidates(ws);
    view()
        .flex_none()
        .flex_row()
        .items_center()
        .gap_2()
        .border_t_1()
        .border_color(c("border"))
        .px_3()
        .py_2p5()
        .child(icon(Icon::HardDrive, 13.0, c("muted-foreground")))
        .child(
            line(move || {
                let host = machines::this_destination(ws);
                if ws.home().is_some() {
                    return format!("This machine: {host} · no copy");
                }
                let Some(repo) = ws.local_active() else {
                    return format!("This machine: {host}");
                };
                let branch = repo
                    .status
                    .branch
                    .clone()
                    .unwrap_or_else(|| "detached".to_string());
                let changes = match repo.status.entries.len() {
                    0 => "clean".to_string(),
                    n => format!("{n} changed"),
                };
                format!("This machine: {host} · {branch} · {changes}")
            })
            .flex_1()
            .text_xs()
            .text_color(c("muted-foreground"))
            .test_id("machines-here"),
        )
}

// --- The page ---------------------------------------------------------------------

/// The Machines tab's page in the main pane.
pub fn page(ws: Ws) -> AnyElement {
    // Only what decides the page's shape: reading the repositories again
    // does not make it anew (its scroll stays).
    let shape = computed(move || {
        (
            ws.shell.machines.with(Vec::is_empty),
            ws.anchor().map(|repo| repo.path),
            // Edited (renamed, moved), the page is made anew.
            picked(ws).map(|machine| (machine.id, machine.name, machine.target, machine.roots)),
            ws.machines.inspect.with(Option::is_some),
        )
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(c("background"))
        .test_id("machines-page")
        .child(dynamic(move || {
            let (none, repo, picked, inspecting) = shape.get();
            let id = picked.map(|(id, ..)| id);
            if none {
                return untracked(|| setup(ws)).into_element();
            }
            let Some(repo) = repo else {
                return empty_state(Icon::Laptop, "No repository", None).into_element();
            };
            let Some(machine) = id.and_then(|id| machines::machine_of(ws.shell, &id)) else {
                return empty_state(Icon::Laptop, "No machine", None).into_element();
            };
            if inspecting {
                return untracked(|| inspector(ws, &machine)).into_element();
            }
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .child(untracked(|| details(ws, repo, machine)))
                .into_element()
        }))
        .into_element()
}

fn details(ws: Ws, repo: PathBuf, machine: Machine) -> View {
    let id = machine.id.clone();
    let known = {
        let (repo, id) = (repo.clone(), id.clone());
        computed(move || known(ws, &repo, &id))
    };
    view()
        .px_5()
        .py_4()
        .gap_4()
        .child(header(ws, &repo, &machine, known))
        .child(actions(ws, &repo, &machine, known))
        .child(banner(ws, &repo, &machine, known))
        .child(cards(ws, &machine, known))
        .child(their_commits(ws, &repo, &machine, known))
        .child(changes(ws, &machine, known))
        .child(our_commits(ws, &repo, &machine, known))
}

/// The machine's name and system, how it answers, and where its copy is.
fn header(ws: Ws, repo: &Path, machine: &Machine, known: Memo<Known>) -> View {
    let id = machine.id.clone();
    let system = machine.system_name();
    let state =
        {
            let (id, repo) = (id.clone(), repo.to_path_buf());
            move || {
                let probing = ws
                    .machines
                    .probing
                    .with(|probing| probing.contains(&(repo.clone(), id.clone())));
                let now = ws.machines.clock.get();
                let seen = seen(ws, &id);
                let reach = reach(ws, &id);
                let words = match (&reach, seen) {
                    (Some(Reach::Offline), Some(at)) => {
                        format!("offline · last seen {}", relative_time(at, now))
                    }
                    (Some(Reach::Offline), None) => "offline".to_string(),
                    (Some(Reach::Failed(_)), _) => "can't be read".to_string(),
                    (_, _) if probing && reach.is_none() => "asking…".to_string(),
                    (_, Some(at)) => format!("online · seen {}", ago(at, now)),
                    (_, None) => "not asked yet".to_string(),
                };
                view()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(status_dot(reach.as_ref(), probing))
                    .child(
                        text(words)
                            .text_sm()
                            .text_color(c("muted-foreground"))
                            .test_id("machine-state"),
                    )
                    .child(probing.then(|| {
                        icon(Icon::LoaderCircle, 12.0, c("muted-foreground")).animate_spin()
                    }))
            }
        };
    let target = machine.target.clone();
    let (line_id, line_repo) = (id.clone(), repo.to_path_buf());
    let copy_line = move || {
        let known = known.get();
        let place = match &known.copy {
            Some(copy) => format!("{target}:{copy}"),
            None => target.clone(),
        };
        let chosen =
            known.copy.is_some() && machines::chosen_copy(ws, &line_repo, &line_id) == known.copy;
        // Another folder can be chosen once the copy is known.
        let change = known.copy.is_some().then(|| {
            let (id, repo) = (line_id.clone(), line_repo.clone());
            tip(
                view()
                    .flex_none()
                    .px_1()
                    .rounded(px(4.0))
                    .hover(|s| s.bg(c("hover")))
                    .cursor(Cursor::Pointer)
                    .role(AccessibilityRole::Button)
                    .label("Change Folder")
                    .test_id("machine-change-folder")
                    .on_press(move || machines::choose_folder(ws, &id, &repo))
                    .child(text("Change…").text_size(px(12.0)).text_color(c("primary"))),
                "Choose another folder for this repository's copy",
            )
        });
        let chosen_chip = chosen.then(|| {
            tip(
                text("chosen")
                    .flex_none()
                    .text_size(px(11.0))
                    .text_color(c("muted-foreground"))
                    .test_id("machine-chosen"),
                "You chose this folder: searches don't change it",
            )
        });
        let branch = known.branch().map(|branch| {
            view()
                .flex_row()
                .flex_none()
                .items_center()
                .gap_1p5()
                .child(row_icon(Icon::GitBranch, c("muted-foreground")))
                .child(text(branch).text_sm().text_color(c("muted-foreground")))
                .child(text("·").text_sm().text_color(c("muted-foreground")))
        });
        view()
            .flex_row()
            .items_center()
            .gap_1p5()
            .child(branch)
            .child(
                line(place)
                    .font_family(mono())
                    .text_size(px(12.0))
                    .text_color(c("muted-foreground")),
            )
            .child(chosen_chip)
            .child(change)
    };
    view()
        .gap_1()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(icon(os_icon(machine), 20.0, c("foreground")))
                .child(
                    line(machine.name.clone())
                        .text_size(px(20.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(c("foreground")),
                )
                .child(system.map(|system| chip(system, "muted-foreground")))
                .child(copy_picker(ws, id.clone(), known)),
        )
        .child(dynamic(state))
        .child(dynamic(copy_line))
}

/// When the machine has several copies of the repository: which one shows,
/// and a menu to pick another.
fn copy_picker(ws: Ws, id: String, known: Memo<Known>) -> AnyElement {
    dynamic(move || {
        let known = known.get();
        let copies = known.copies.clone().filter(|copies| copies.len() > 1)?;
        let shown = known.copy.clone().unwrap_or_default();
        let at = copies.iter().position(|copy| *copy == shown).unwrap_or(0);
        let trigger = view()
            .flex_row()
            .flex_none()
            .items_center()
            .gap_1()
            .px_1p5()
            .py(px(1.0))
            .rounded(px(4.0))
            .bg(move || tok("primary").opacity(0.12))
            .cursor(Cursor::Pointer)
            .test_id("machine-copy")
            .child(
                text(format!("copy {} of {}", at + 1, copies.len()))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c("primary")),
            )
            .child(icon(Icon::ChevronDown, 11.0, c("primary")));
        let id = id.clone();
        let repo = ws.anchor_untracked()?.path;
        Some(tip(
            view().child(dropdown(trigger, move || {
                let mut entries = vec![Entry::Label("Copies of this repository".into())];
                for copy in &copies {
                    let (id, picked) = (id.clone(), copy.clone());
                    entries.push(
                        item(copy.clone(), move || {
                            machines::pick_copy(ws, &id, picked.clone())
                        })
                        .checked(*copy == shown),
                    );
                }
                entries.push(Entry::Separator);
                let (chooser, chooser_repo) = (id.clone(), repo.clone());
                entries.push(
                    item("Choose Another Folder…", move || {
                        machines::choose_folder(ws, &chooser, &chooser_repo)
                    })
                    .icon(Icon::FolderOpen),
                );
                if machines::chosen_copy(ws, &repo, &id).is_some() {
                    let (forgot, forgot_repo) = (id.clone(), repo.clone());
                    entries.push(
                        item("Forget the Chosen Folder", move || {
                            machines::forget_choice(ws, &forgot, &forgot_repo)
                        })
                        .icon(Icon::Undo2),
                    );
                }
                entries
            })),
            "This machine has several copies of the repository",
        ))
    })
}

/// Why a remote action cannot run now, if it cannot.
fn blocked(ws: Ws, repo: &Path, machine: &Machine, known: &Known) -> Option<String> {
    match reach(ws, &machine.id) {
        Some(Reach::Offline) => return Some(format!("{} is offline", machine.name)),
        Some(Reach::Failed(err)) => return Some(machines::explain(machine, &err, None).0),
        _ => {}
    }
    if known.copy.is_none() {
        return Some(if known.not_there() {
            format!("No copy found on {}", machine.name)
        } else {
            format!("{} has not been read yet", machine.name)
        });
    }
    if known.copy_gone() {
        return Some(format!("The copy on {} is gone", machine.name));
    }
    if ws.local_sync_state(repo).is_some() {
        return Some("Busy syncing".to_string());
    }
    None
}

fn actions(ws: Ws, repo: &Path, machine: &Machine, known: Memo<Known>) -> AnyElement {
    let (repo, machine) = (repo.to_path_buf(), machine.clone());
    let (repo_more, machine_more) = (repo.clone(), machine.clone());
    let row = dynamic(move || {
        let known = known.get();
        let blocked = blocked(ws, &repo, &machine, &known);
        let name = machine.name.clone();
        let count = known.incoming();
        let id = machine.id.clone();
        let here = ws.home().is_none();
        let has_remote = ws
            .local_active()
            .is_some_and(|repo| !repo.remotes.is_empty());
        let browse_id = id.clone();
        let browse_copy = known.copy.clone();
        let browse = tip(
            btn(
                Tone::Primary,
                Size::Small,
                Some(os_icon(&machine)),
                Some(format!("Browse {name}").into()),
                move || {
                    ws.set_active_machine(Some(browse_id.clone()), browse_copy.clone());
                    ws.set_tab(super::state::Tab::Changes);
                },
            )
            .disabled(known.copy.is_none() || known.copy_gone())
            .test_id("machine-browse"),
            format!("Switch the top bar to {name} and navigate its changes, files, and history"),
        );
        let pull_label = if count > 0 {
            format!("Pull {count} from {name}")
        } else {
            format!("Pull from {name}")
        };
        let pull_hint = blocked.clone().unwrap_or_else(|| {
            format!("Fetch {name}'s commits and fast-forward this branch to them")
        });
        let pulled = id.clone();
        let pull = tip(
            btn(
                if count > 0 {
                    Tone::Primary
                } else {
                    Tone::Outline
                },
                Size::Small,
                Some(Icon::ArrowDownToLine),
                Some(pull_label.into()),
                move || machines::pull(ws, pulled.clone()),
            )
            .disabled(blocked.is_some())
            .test_id("machine-pull"),
            pull_hint,
        );
        let push_hint = match (&blocked, has_remote) {
            (Some(why), _) => why.clone(),
            (None, false) => "This repository has no remote to pull from".to_string(),
            (None, true) => {
                format!("{name} pushes its branch to its remote, then this repository pulls it")
            }
        };
        let pushed = id.clone();
        let push = tip(
            btn(
                Tone::Outline,
                Size::Small,
                Some(Icon::ArrowUpFromLine),
                Some(format!("Push on {name} → Pull Here").into()),
                move || machines::push_then_pull(ws, pushed.clone()),
            )
            .disabled(blocked.is_some() || !has_remote)
            .test_id("machine-push-pull"),
            push_hint,
        );
        let terminal_hint = machines::terminal_blocked(ws, &id).unwrap_or_else(|| {
            format!(
                "A shell on {name}, in its copy of the repository, in the terminal under this page"
            )
        });
        let typed = id.clone();
        let terminal = tip(
            btn(
                Tone::Outline,
                Size::Small,
                Some(Icon::SquareTerminal),
                Some(format!("Terminal on {name}").into()),
                move || super::terminal_view::open_on_machine(ws, &typed),
            )
            .disabled(machines::terminal_blocked(ws, &id).is_some())
            .test_id("machine-terminal"),
            terminal_hint,
        );
        let asked = id.clone();
        let refresh = icon_button(Icon::RefreshCw, format!("Ask {name} again"), move || {
            machines::probe_machine(ws, &asked, How::FORCED)
        })
        .test_id("machine-refresh");
        Some(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(browse)
                // With no copy here there is nothing to pull into.
                .children(
                    here.then(|| [pull.into_element(), push.into_element()])
                        .into_iter()
                        .flatten(),
                )
                .child(terminal)
                .child(view().flex_1())
                .child(refresh),
        )
    });
    // Made once, not with the row: a read ending while the menu is open
    // would close it.
    view()
        .flex_row()
        .items_center()
        .gap_1p5()
        .child(view().flex_1().child(row))
        .child(more_menu(ws, repo_more, machine_more))
        .into_element()
}

/// The ⋯ menu of the machine's page, its entries made as it opens.
fn more_menu(ws: Ws, repo: PathBuf, machine: Machine) -> View {
    let id = machine.id.clone();
    let more_trigger = btn(Tone::Ghost, Size::Small, Some(Icon::Ellipsis), None, || {})
        .label("More")
        .test_id("machine-more");
    let (fetched, looked, removed) = (id.clone(), id.clone(), id.clone());
    let (menu_id, menu_repo) = (id.clone(), repo.clone());
    let repo_name = crate::app::display_name(&repo);
    tip(
        view().child(dropdown(more_trigger, move || {
            let (id, repo) = (menu_id.clone(), menu_repo.clone());
            let known = untracked(|| machines::known(ws, &repo, &id));
            let can_fetch = untracked(|| blocked(ws, &repo, &machine, &known)).is_none();
            let chosen = machines::chosen_copy(ws, &repo, &id).is_some();
            let mut entries = Vec::new();
            if ws.home().is_none() {
                entries.push(
                    item("Fetch Only", {
                        let id = fetched.clone();
                        move || machines::fetch_only(ws, id.clone())
                    })
                    .icon(Icon::RefreshCw)
                    .disabled(!can_fetch),
                );
            }
            entries.extend([
                item("Look for the Repository Again", {
                    let id = looked.clone();
                    move || machines::look_again(ws, &id)
                })
                .icon(Icon::Search),
                item(format!("Choose {repo_name}'s Folder…"), {
                    let (id, repo) = (id.clone(), repo.clone());
                    move || machines::choose_folder(ws, &id, &repo)
                })
                .icon(Icon::FolderOpen)
                .id("machine-menu-choose-folder"),
            ]);
            if chosen {
                entries.push(
                    item("Forget the Chosen Folder", {
                        let (id, repo) = (id.clone(), repo.clone());
                        move || machines::forget_choice(ws, &id, &repo)
                    })
                    .icon(Icon::Undo2)
                    .id("machine-menu-forget-folder"),
                );
            }
            entries.extend([
                Entry::Separator,
                item("Edit Machine…", {
                    let id = id.clone();
                    move || machines::edit_machine(ws, &id, false)
                })
                .icon(Icon::Pencil)
                .id("machine-edit"),
                item("Remove Machine…", {
                    let id = removed.clone();
                    move || machines::remove(ws.shell, id.clone())
                })
                .icon(Icon::Trash)
                .id("machine-remove"),
            ]);
            entries
        })),
        "More",
    )
}

/// A calm box over the page: the machine is offline, refused us, or has no
/// copy; with what can be done about it.
fn banner(ws: Ws, repo: &Path, machine: &Machine, known: Memo<Known>) -> AnyElement {
    let (repo, machine) = (repo.to_path_buf(), machine.clone());
    dynamic(move || {
        let known = known.get();
        let id = machine.id.clone();
        let name = machine.name.clone();
        let retry = {
            let id = id.clone();
            move || {
                btn(
                    Tone::Secondary,
                    Size::Tiny,
                    Some(Icon::RefreshCw),
                    Some("Retry".into()),
                    {
                        let id = id.clone();
                        move || machines::retry(ws, &id, None)
                    },
                )
                .test_id("machine-retry")
            }
        };
        let look_again = {
            let id = id.clone();
            move || {
                btn(
                    Tone::Secondary,
                    Size::Tiny,
                    Some(Icon::Search),
                    Some("Look Again".into()),
                    {
                        let id = id.clone();
                        move || machines::look_again(ws, &id)
                    },
                )
                .test_id("machine-look-again")
            }
        };
        match reach(ws, &id) {
            Some(Reach::Offline) => {
                let now = ws.machines.clock.get();
                let when = match (known.read_at, seen(ws, &id)) {
                    (Some(at), _) => {
                        format!(" · showing what was known {}", relative_time(at, now))
                    }
                    (None, Some(at)) => format!(" · last seen {}", relative_time(at, now)),
                    (None, None) => String::new(),
                };
                return Some(note_box(
                    Icon::Clock,
                    "muted-foreground",
                    format!("{name} is offline{when}"),
                    Some(
                        "RevDelta looks again when you come back to this window, or when you press Retry."
                            .to_string(),
                    ),
                    None,
                    view().child(retry()),
                ));
            }
            Some(Reach::Failed(err)) => {
                let (title, detail) = machines::explain(&machine, &err, None);
                let which = match err.kind {
                    ErrorKind::Auth => Icon::KeyRound,
                    ErrorKind::HostKey => Icon::ShieldAlert,
                    _ => Icon::TriangleAlert,
                };
                let mut buttons = view().flex_row().flex_wrap().items_center().gap_1p5();
                if err.kind == ErrorKind::GitMissing {
                    let git = ws.machines.git_path;
                    let set = id.clone();
                    buttons = buttons
                        .child(
                            field(git, "/usr/local/bin/git")
                                .w(px(220.0))
                                .h(px(24.0))
                                .test_id("machine-git-path")
                                .label("Path of git"),
                        )
                        .child(
                            btn(
                                Tone::Secondary,
                                Size::Tiny,
                                Some(Icon::RefreshCw),
                                Some("Retry".into()),
                                move || {
                                    let typed = git.get_untracked().trim().to_string();
                                    machines::retry(ws, &set, Some(typed).filter(|t| !t.is_empty()))
                                },
                            )
                            .test_id("machine-retry"),
                        );
                } else {
                    buttons = buttons.child(retry());
                }
                // Asked in the app: a host key to trust, a key to put
                // there with the machine's password.
                let changed = crate::machine::access::host_key_changed(&err);
                if super::machine_access::offers(&err) && !changed {
                    let opened = id.clone();
                    buttons = buttons.child(
                        btn(
                            Tone::Primary,
                            Size::Tiny,
                            Some(Icon::KeyRound),
                            Some("Set Up Access…".into()),
                            move || machines::set_up_access(ws, &opened),
                        )
                        .test_id("machine-set-up-access"),
                    );
                }
                // The terminal's ssh, for what is left: a host key that
                // changed, or signing in by hand.
                let fix = match err.kind {
                    ErrorKind::Auth => Some(("Open SSH in Terminal", "machine-open-ssh")),
                    ErrorKind::HostKey if changed => {
                        Some(("Verify in Terminal", "machine-verify-host"))
                    }
                    _ => None,
                };
                if let Some((label, test_id)) = fix {
                    let typed = id.clone();
                    buttons = buttons.child(
                        btn(
                            Tone::Secondary,
                            Size::Tiny,
                            Some(Icon::SquareTerminal),
                            Some(label.into()),
                            move || super::terminal_view::open_on_machine(ws, &typed),
                        )
                        .test_id(test_id),
                    );
                }
                return Some(note_box(
                    which,
                    "yellow",
                    title,
                    Some(detail),
                    Some((ws, err)),
                    buttons,
                ));
            }
            _ => {}
        }
        let choose = {
            let (id, repo) = (id.clone(), repo.clone());
            move || {
                let (id, repo) = (id.clone(), repo.clone());
                btn(
                    Tone::Secondary,
                    Size::Tiny,
                    Some(Icon::FolderOpen),
                    Some("Choose Folder…".into()),
                    move || machines::choose_folder(ws, &id, &repo),
                )
                .test_id("machine-choose-folder")
            }
        };
        if known.not_there() {
            let where_ = searched_words(&machine, known.searched.as_deref());
            let repo_name = crate::app::display_name(&repo);
            let edited = id.clone();
            return Some(note_box(
                Icon::SearchX,
                "muted-foreground",
                format!("Not on {name}"),
                Some(format!(
                    "No copy of {repo_name} was found in {where_}: none has the same remote or \
                     first commit. If it is somewhere else on {name}, choose its folder, or add \
                     the folder it is in to the folders searched."
                )),
                None,
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_1p5()
                    .child(choose())
                    .child(
                        btn(
                            Tone::Secondary,
                            Size::Tiny,
                            Some(Icon::Search),
                            Some("Search Other Folders…".into()),
                            move || machines::edit_machine(ws, &edited, true),
                        )
                        .test_id("machine-search-folders"),
                    )
                    .child(look_again()),
            ));
        }
        if let Some(err) = known.error.clone() {
            let (title, detail) = machines::explain(&machine, &err, known.copy.as_deref());
            let buttons = if err.kind == ErrorKind::NoRepository {
                // A folder chosen that is gone is forgotten as the
                // repository is looked for again.
                let chosen = known.copy.as_ref().is_some_and(|copy| {
                    machines::chosen_copy(ws, &repo, &id).as_ref() == Some(copy)
                });
                let (forgot, forgot_repo) = (id.clone(), repo.clone());
                let again = btn(
                    Tone::Secondary,
                    Size::Tiny,
                    Some(Icon::Search),
                    Some("Look Again".into()),
                    move || {
                        if chosen {
                            machines::forget_choice(ws, &forgot, &forgot_repo);
                        } else {
                            machines::look_again(ws, &forgot);
                        }
                    },
                )
                .test_id("machine-look-again");
                view().flex_row().gap_1p5().child(choose()).child(again)
            } else {
                view().child(retry())
            };
            return Some(note_box(
                Icon::TriangleAlert,
                "yellow",
                title,
                Some(detail).filter(|detail| !detail.is_empty()),
                Some((ws, err)),
                buttons,
            ));
        }
        None
    })
}

/// Where a search looked on `machine`, as words: the folders it named
/// (`searched`), else the ones it is set to look in.
pub(super) fn searched_words(machine: &Machine, searched: Option<&[String]>) -> String {
    let name = &machine.name;
    let folders = match searched {
        Some(folders) if !folders.is_empty() => folders.to_vec(),
        _ if !machine.roots.is_empty() => machine.roots.clone(),
        _ => {
            return if machine.os() == crate::machine::RemoteOs::Windows {
                format!("{name}'s home folder and drives")
            } else {
                format!("{name}'s home folder")
            };
        }
    };
    let listed = match folders.as_slice() {
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        [] => String::new(),
    };
    format!("{listed} on {name}")
}

/// A tinted box with an icon, a title, what to do, the raw message behind
/// "Show details", and buttons.
fn note_box(
    which: Icon,
    color: &'static str,
    title: String,
    detail: Option<String>,
    raw: Option<(Ws, MachineError)>,
    buttons: View,
) -> View {
    let details = raw.map(|(ws, err)| {
        let open = ws.machines.details;
        view()
            .gap_1()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .cursor(Cursor::Pointer)
                    .role(AccessibilityRole::Button)
                    .test_id("machine-show-details")
                    .on_press(move || open.update(|open| *open = !*open))
                    .child(dynamic(move || {
                        let which = if open.get() {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        };
                        icon(which, 12.0, c("muted-foreground"))
                    }))
                    .child(
                        text(move || {
                            if open.get() {
                                "Hide details"
                            } else {
                                "Show details"
                            }
                        })
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c("muted-foreground")),
                    ),
            )
            .child(dynamic(move || {
                open.get().then(|| {
                    text(err.message.clone())
                        .selectable(true)
                        .font_family(mono())
                        .text_size(px(11.5))
                        .text_color(c("foreground"))
                        .p_2()
                        .rounded(px(5.0))
                        .bg(c("muted"))
                })
            }))
    });
    view()
        .flex_row()
        .items_start()
        .gap_2p5()
        .px_3p5()
        .py_3()
        .rounded(px(10.0))
        .bg(move || tok(color).opacity(0.08))
        .border_1()
        .border_color(move || tok(color).opacity(0.3))
        .test_id("machine-banner")
        .child(view().pt(px(1.0)).child(icon(which, 16.0, c(color))))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_1p5()
                .child(
                    text(title)
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c("foreground")),
                )
                .child(
                    detail.map(|detail| text(detail).text_sm().text_color(c("muted-foreground"))),
                )
                .child(details)
                .child(view().flex_row().child(buttons)),
        )
}

/// A box with a quiet heading, sharing a row with others.
fn card(title: impl Into<SharedString>) -> View {
    card_box(title).flex_1().min_w(px(220.0))
}

/// A box with a quiet heading, as tall as what it holds.
fn card_box(title: impl Into<SharedString>) -> View {
    view()
        .gap_2()
        .px_3p5()
        .py_3()
        .rounded(px(10.0))
        .border_1()
        .border_color(c("border"))
        .child(
            line(title.into())
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c("muted-foreground")),
        )
}

fn figure(value: String, color: &'static str, label: String) -> View {
    view()
        .flex_row()
        .items_baseline()
        .gap_2()
        .child(
            text(value)
                .text_size(px(18.0))
                .font_weight(FontWeight::BOLD)
                .text_color(c(color)),
        )
        .child(line(label).text_sm().text_color(c("muted-foreground")))
}

/// How the copy stands with this repository, and its working tree.
fn cards(ws: Ws, machine: &Machine, known: Memo<Known>) -> AnyElement {
    let name = machine.name.clone();
    dynamic(move || {
        let known = known.get();
        let status = known.status.clone()?;
        let now = ws.machines.clock.get();
        let here = ws.home().is_none();
        let mut versus = card("VS THIS MACHINE").test_id("machine-versus");
        match known.apart {
            Some(apart) => {
                versus = versus
                    .child(figure(
                        format!("↓{}", apart.theirs),
                        if apart.theirs > 0 {
                            "primary"
                        } else {
                            "muted-foreground"
                        },
                        format!("on {name}, not here"),
                    ))
                    .child(figure(
                        format!("↑{}", apart.ours),
                        if apart.ours > 0 {
                            "green"
                        } else {
                            "muted-foreground"
                        },
                        format!("here, not on {name}"),
                    ));
                if apart.stale {
                    versus = versus.child(
                        text(format!(
                            "Counted from the last fetch: {name} has moved on since, and fetching failed."
                        ))
                        .text_xs()
                        .text_color(c("yellow")),
                    );
                }
            }
            None if status.status.head.is_none() => {
                versus = versus.child(
                    text(format!("{name}'s copy has no commits yet."))
                        .text_sm()
                        .text_color(c("muted-foreground")),
                );
            }
            None => {
                versus = versus.child(
                    text("Not counted: its commits could not be fetched.")
                        .text_sm()
                        .text_color(c("muted-foreground")),
                );
            }
        }
        let fetched = match (known.fetched_at, known.fetched) {
            (Some(at), _) => format!("Fetched {}", ago(at, now)),
            (None, true) => "Already fetched".to_string(),
            (None, false) => "Not fetched yet".to_string(),
        };
        versus = versus.child(text(fetched).text_xs().text_color(c("muted-foreground")));
        let entries = &status.status.entries;
        let count = |test: fn(&FileEntry) -> bool| entries.iter().filter(|e| test(e)).count();
        let untracked = count(|e| e.unstaged == Some(ChangeKind::Untracked));
        let staged = count(|e| e.staged.is_some());
        let modified = count(|e| e.unstaged.is_some() && e.unstaged != Some(ChangeKind::Untracked));
        let mut tree = card(format!("WORKING TREE ON {}", name.to_uppercase()))
            .test_id("machine-tree")
            .child(figure(
                entries.len().to_string(),
                if entries.is_empty() {
                    "muted-foreground"
                } else {
                    "foreground"
                },
                if entries.len() == 1 {
                    "uncommitted change".into()
                } else {
                    "uncommitted changes".into()
                },
            ));
        if !entries.is_empty() {
            tree = tree.child(
                text(format!(
                    "{modified} modified · {staged} staged · {untracked} untracked"
                ))
                .text_xs()
                .text_color(c("foreground")),
            );
        }
        if let Some(operation) = status.operation {
            tree = tree.child(chip(format!("{} in progress", operation.noun()), "yellow"));
        }
        tree = tree.child(
            text("Browse to stage, edit, or commit")
                .text_xs()
                .text_color(c("muted-foreground")),
        );
        Some(
            view()
                .flex_row()
                .flex_wrap()
                .gap_3()
                .items_start()
                .child(here.then_some(versus))
                .child(tree),
        )
    })
}

/// A commit's row: its short hash, subject, author and age; pressing it
/// opens it over the page.
fn commit_row(ws: Ws, repo: &Path, machine: &Machine, commit: Commit, now: i64) -> View {
    let inspect = Inspect::Commit {
        machine: machine.id.clone(),
        repo: repo.to_path_buf(),
        hash: commit.hash.clone(),
        subject: commit.subject.clone(),
        file: None,
    };
    view()
        .flex_row()
        .items_center()
        .gap_2p5()
        .h(px(26.0))
        .px_1()
        .rounded(px(4.0))
        .hover(|s| s.bg(c("hover")))
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .test_id(&format!("machine-commit-{}", commit.short_hash))
        .label(commit.subject.clone())
        .on_press(move || machines::open_inspect(ws, inspect.clone()))
        .child(
            text(commit.short_hash.clone())
                .flex_none()
                .font_family(mono())
                .text_size(px(12.0))
                .text_color(c("primary")),
        )
        .child(
            line(commit.subject.clone())
                .flex_1()
                .text_sm()
                .text_color(c("foreground")),
        )
        .child(
            line(commit.author.clone())
                .flex_shrink(2.0)
                .max_w(px(120.0))
                .text_xs()
                .text_color(c("muted-foreground")),
        )
        .child(
            text(relative_time(commit.timestamp, now))
                .flex_none()
                .text_xs()
                .text_color(c("muted-foreground")),
        )
        .child(icon(Icon::ChevronRight, 12.0, c("muted-foreground")))
}

/// "+ 12 more" under a list cut short.
fn more_line(total: u32, listed: usize) -> Option<Text> {
    (total as usize > listed).then(|| {
        text(format!("+ {} more", total as usize - listed))
            .text_xs()
            .text_color(c("muted-foreground"))
    })
}

/// The commits the machine's copy has that this repository lacks.
fn their_commits(ws: Ws, repo: &Path, machine: &Machine, known: Memo<Known>) -> AnyElement {
    let (repo, machine) = (repo.to_path_buf(), machine.clone());
    dynamic(move || {
        let known = known.get();
        let total = known.apart?.theirs;
        if known.theirs.is_empty() {
            return None;
        }
        let now = ws.machines.clock.get();
        let title = format!(
            "{} ON {} NOT HERE",
            commits_words(total).to_uppercase(),
            machine.name.to_uppercase()
        );
        let listed = known.theirs.len();
        Some(
            card_box(title)
                .test_id("machine-theirs")
                .children(
                    known
                        .theirs
                        .into_iter()
                        .map(|commit| commit_row(ws, &repo, &machine, commit, now).into_element())
                        .collect::<Vec<_>>(),
                )
                .child(more_line(total, listed)),
        )
    })
}

/// The letter and color of a remote uncommitted file: `?` untracked, `S`
/// staged only, else how the working tree changed it.
fn badge(entry: &FileEntry) -> (&'static str, &'static str) {
    match (entry.staged, entry.unstaged) {
        (_, Some(ChangeKind::Untracked)) => ("?", "muted-foreground"),
        (Some(_), None) => ("S", "green"),
        (_, Some(ChangeKind::Deleted)) => ("D", "red"),
        (_, Some(ChangeKind::Added)) => ("A", "green"),
        (_, Some(kind)) => (kind.letter(), "yellow"),
        (None, None) => ("?", "muted-foreground"),
    }
}

/// The copy's uncommitted files; pressing one opens its diff over the
/// page, read from the machine.
fn changes(ws: Ws, machine: &Machine, known: Memo<Known>) -> AnyElement {
    let machine = machine.clone();
    dynamic(move || {
        let known = known.get();
        let copy = known.copy.clone()?;
        let entries = known.changes().to_vec();
        if entries.is_empty() {
            return None;
        }
        let name = machine.name.clone();
        let title = format!(
            "{} UNCOMMITTED {} ON {}",
            entries.len(),
            if entries.len() == 1 {
                "CHANGE"
            } else {
                "CHANGES"
            },
            name.to_uppercase()
        );
        let rows: Vec<AnyElement> = entries
            .into_iter()
            .map(|entry| {
                let (letter, color) = badge(&entry);
                let inspect = Inspect::Change {
                    machine: machine.id.clone(),
                    copy: copy.clone(),
                    entry: entry.clone(),
                };
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .h(px(26.0))
                    .px_1()
                    .rounded(px(4.0))
                    .hover(|s| s.bg(c("hover")))
                    .cursor(Cursor::Pointer)
                    .role(AccessibilityRole::Button)
                    .test_id(&format!("machine-change-{}", entry.path))
                    .label(entry.path.clone())
                    .on_press(move || machines::open_inspect(ws, inspect.clone()))
                    .child(status_badge(letter, color))
                    .child(
                        line(entry.path.clone())
                            .flex_1()
                            .text_sm()
                            .text_color(c("foreground")),
                    )
                    .child(icon(Icon::ChevronRight, 12.0, c("muted-foreground")))
                    .into_element()
            })
            .collect();
        let blocked = machines::terminal_blocked(ws, &machine.id);
        let typed = machine.id.clone();
        let open = tip(
            btn(
                Tone::Ghost,
                Size::Tiny,
                Some(Icon::SquareTerminal),
                Some(format!("Terminal on {name}").into()),
                move || super::terminal_view::open_on_machine(ws, &typed),
            )
            .disabled(blocked.is_some())
            .test_id("machine-changes-terminal"),
            blocked.unwrap_or_else(|| format!("Commit or stash them in a shell on {name}")),
        );
        Some(
            card_box(title)
                .test_id("machine-changes")
                .children(rows)
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .pt_1()
                        .child(
                            text(format!(
                                "Browse {name} to stage, edit, or commit, or open a terminal."
                            ))
                            .text_xs()
                            .text_color(c("muted-foreground")),
                        )
                        .child(open),
                ),
        )
    })
}

/// The commits here the copy lacks, folded away until asked for.
fn our_commits(ws: Ws, repo: &Path, machine: &Machine, known: Memo<Known>) -> AnyElement {
    let (repo, machine) = (repo.to_path_buf(), machine.clone());
    dynamic(move || {
        let known = known.get();
        let total = known.apart?.ours;
        if known.ours.is_empty() {
            return None;
        }
        let open = ws.machines.ours_open.get();
        let now = ws.machines.clock.get();
        let title = format!(
            "{} HERE NOT ON {}",
            commits_words(total).to_uppercase(),
            machine.name.to_uppercase()
        );
        let heading = view()
            .flex_row()
            .items_center()
            .gap_1()
            .cursor(Cursor::Pointer)
            .role(AccessibilityRole::Button)
            .test_id("machine-ours-toggle")
            .on_press(move || ws.machines.ours_open.update(|open| *open = !*open))
            .child(icon(
                if open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                12.0,
                c("muted-foreground"),
            ))
            .child(
                line(title)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c("muted-foreground")),
            );
        let mut box_ = view()
            .gap_2()
            .px_3p5()
            .py_3()
            .rounded(px(10.0))
            .border_1()
            .border_color(c("border"))
            .child(heading);
        if open {
            let listed = known.ours.len();
            box_ = box_
                .children(
                    known
                        .ours
                        .into_iter()
                        .map(|commit| commit_row(ws, &repo, &machine, commit, now).into_element())
                        .collect::<Vec<_>>(),
                )
                .child(more_line(total, listed));
        }
        Some(box_)
    })
}

// --- The inspector --------------------------------------------------------------

/// A commit or an uncommitted file of the machine, over its page: its
/// changes in the app's diff view, a commit's files above them.
fn inspector(ws: Ws, machine: &Machine) -> View {
    let name = machine.name.clone();
    // Showing the whole file or only the changes reads the diff again.
    let whole = stored(ws.whole_file.get_untracked());
    effect(move || {
        let now = ws.whole_file.get();
        if whole.replace(now) != now {
            untracked(|| machines::load_inspected(ws));
        }
    });
    let title = dynamic(move || {
        let inspect = ws.machines.inspect.get()?;
        Some(match inspect {
            Inspect::Commit { hash, subject, .. } => view()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(0.0))
                .gap_2()
                .child(
                    text(super::short(&hash).to_string())
                        .flex_none()
                        .font_family(mono())
                        .text_size(px(12.0))
                        .text_color(c("primary")),
                )
                .child(
                    line(subject)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c("foreground")),
                ),
            Inspect::Change { entry, .. } => {
                let (letter, color) = badge(&entry);
                view()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap_2()
                    .child(status_badge(letter, color))
                    .child(
                        line(entry.path.clone())
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c("foreground")),
                    )
                    .child(chip("read-only", "muted-foreground"))
            }
        })
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .test_id("machine-inspector")
        .child(
            toolbar()
                .child(
                    toolbar_start()
                        .child(tip(
                            btn(
                                Tone::Ghost,
                                Size::Tiny,
                                Some(Icon::ArrowLeft),
                                Some(format!("Back to {name}").into()),
                                move || machines::close_inspect(ws),
                            )
                            .test_id("machine-back"),
                            "Back (Esc)",
                        ))
                        .child(divider())
                        .child(title),
                )
                .child(toolbar_end().child(super::workspace::view_toggles(ws, true))),
        )
        .child(dynamic(move || commit_files(ws)))
        .child(dynamic(move || {
            Some(match ws.machines.inspect_diff.get() {
                None => view()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(icon(Icon::LoaderCircle, 18.0, c("muted-foreground")).animate_spin())
                    .child(text("Reading…").text_sm().text_color(c("muted-foreground")))
                    .into_element(),
                Some(Err(why)) => {
                    empty_state(Icon::TriangleAlert, "Can't show this", Some(why)).into_element()
                }
                Some(Ok(patch)) if patch.trim().is_empty() => {
                    empty_state(Icon::GitCompare, "No changes to show", None).into_element()
                }
                Some(Ok(patch)) => super::workspace::patch_view(ws, patch).into_element(),
            })
        }))
}

/// The inspected commit's files, the shown one marked; pressing one shows
/// its changes.
fn commit_files(ws: Ws) -> Option<Scroll> {
    let Some(Inspect::Commit {
        machine,
        repo,
        hash,
        subject,
        file,
    }) = ws.machines.inspect.get()
    else {
        return None;
    };
    let files = ws.machines.inspect_files.get()?;
    if files.len() < 2 {
        return None;
    }
    let rows: Vec<AnyElement> = files
        .into_iter()
        .map(|f| {
            let selected = file.as_deref() == Some(f.path.as_str());
            let (letter, color) = match f.kind {
                kind @ ChangeKind::Added => (kind.letter(), "green"),
                kind @ ChangeKind::Deleted => (kind.letter(), "red"),
                kind => (kind.letter(), "yellow"),
            };
            let inspect = Inspect::Commit {
                machine: machine.clone(),
                repo: repo.clone(),
                hash: hash.clone(),
                subject: subject.clone(),
                file: Some(f.path.clone()),
            };
            let counts = f.added.zip(f.deleted).map(|(added, deleted)| {
                view()
                    .flex_row()
                    .flex_none()
                    .gap_1()
                    .child(
                        (added > 0)
                            .then(|| text(format!("+{added}")).text_xs().text_color(c("green"))),
                    )
                    .child(
                        (deleted > 0)
                            .then(|| text(format!("−{deleted}")).text_xs().text_color(c("red"))),
                    )
            });
            list_row(move || selected)
                .h(px(24.0))
                .pl_3()
                .pr_3()
                .gap_2()
                .test_id(&format!("machine-commit-file-{}", f.path))
                .label(f.path.clone())
                .on_press(move || machines::open_inspect(ws, inspect.clone()))
                .child(status_badge(letter, color))
                .child(
                    line(f.path.clone())
                        .flex_1()
                        .text_sm()
                        .text_color(c("foreground")),
                )
                .child(counts)
                .into_element()
        })
        .collect();
    Some(
        scroll()
            .flex_none()
            .max_h(px(150.0))
            .border_b_1()
            .border_color(c("border"))
            .child(view().py_1().children(rows)),
    )
}

// --- Adding the first machine ---------------------------------------------------

/// The page with no machine yet: what this is for, the machines
/// `~/.ssh/config` and Tailscale suggest (nothing is contacted until
/// Connect is pressed), and Add Machine.
fn setup(ws: Ws) -> Scroll {
    machines::load_candidates(ws);
    scroll().flex_1().min_h(px(0.0)).child(
        view()
            .px_6()
            .py_6()
            .gap_5()
            .max_w(px(720.0))
            .test_id("machines-setup")
            .child(
                view()
                    .gap_2()
                    .child(icon(Icon::Laptop, 26.0, c("muted-foreground")))
                    .child(
                        text("This project on your other machines")
                            .text_size(px(20.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(c("foreground")),
                    )
                    .child(
                        text(
                            "Add a machine you reach over ssh, and RevDelta shows its copy of each \
                             repository here: its branch, its uncommitted changes and the commits \
                             this one lacks, which you can pull without pushing anywhere first. \
                             It signs in with your ssh keys only.",
                        )
                        .text_sm()
                        .text_color(c("muted-foreground")),
                    ),
            )
            .child(
                view()
                    .gap_2()
                    .child(
                        text("SUGGESTED")
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c("muted-foreground")),
                    )
                    .child(
                        text("From your ssh config and Tailscale. Nothing is contacted until you press Connect.")
                            .text_xs()
                            .text_color(c("muted-foreground")),
                    )
                    .child(dynamic(move || suggestions(ws))),
            )
            .child(
                view().flex_row().child(
                    btn(
                        Tone::Primary,
                        Size::Medium,
                        Some(Icon::Plus),
                        Some("Add Machine…".into()),
                        move || machines::add_machine(ws, String::new(), String::new()),
                    )
                    .test_id("machines-add-button"),
                ),
            ),
    )
}

fn suggestions(ws: Ws) -> AnyElement {
    let Some(found) = ws.machines.candidates.get() else {
        return text("Looking…")
            .text_sm()
            .text_color(c("muted-foreground"))
            .into_element();
    };
    let added: Vec<String> = ws
        .shell
        .machines
        .with(|all| all.iter().map(|machine| machine.target.clone()).collect());
    let found: Vec<Candidate> = found
        .into_iter()
        .filter(|candidate| !added.contains(&candidate.target))
        .collect();
    if found.is_empty() {
        return empty_block(
            Icon::SearchX,
            "No machines found to suggest",
            Some("Nothing in ~/.ssh/config or Tailscale. Add one by its ssh destination.".into()),
        )
        .into_element();
    }
    view()
        .flex_row()
        .flex_wrap()
        .gap_2p5()
        .children(
            found
                .into_iter()
                .map(|candidate| suggestion(ws, candidate).into_element())
                .collect::<Vec<_>>(),
        )
        .into_element()
}

fn suggestion(ws: Ws, candidate: Candidate) -> View {
    let target = candidate.target.clone();
    let which = match candidate.os.as_deref().map(str::to_lowercase).as_deref() {
        Some("macos") => Icon::Laptop,
        Some("windows") => Icon::Monitor,
        Some("linux") => Icon::Server,
        _ => Icon::Monitor,
    };
    let source = match candidate.source {
        Source::SshConfig => "ssh config",
        Source::Tailscale => "Tailscale",
    };
    let host = candidate
        .host
        .clone()
        .filter(|host| *host != candidate.name);
    let connecting = {
        let target = target.clone();
        computed(move || ws.machines.connecting.with(|all| all.contains(&target)))
    };
    let error = {
        let target = target.clone();
        move || {
            ws.machines
                .connect_errors
                .with(|all| all.get(&target).cloned())
        }
    };
    let pressed = candidate.clone();
    let edited = candidate.clone();
    view()
        .w(px(300.0))
        .flex_grow(1.0)
        .gap_2()
        .px_3p5()
        .py_3()
        .rounded(px(10.0))
        .border_1()
        .border_color(c("border"))
        .test_id(&format!("machine-suggestion-{}", candidate.target))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(icon(which, 16.0, c("foreground")))
                .child(
                    line(candidate.name.clone())
                        .flex_1()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c("foreground")),
                )
                .child(chip(source, "muted-foreground"))
                .child(
                    (candidate.online == Some(false)).then(|| chip("offline", "muted-foreground")),
                ),
        )
        .child(
            line(host.unwrap_or_else(|| candidate.target.clone()))
                .font_family(mono())
                .text_size(px(12.0))
                .text_color(c("muted-foreground")),
        )
        .child(dynamic(move || {
            let err = error()?;
            let machine = Machine::new(&edited.name, &edited.target, &[]);
            let (title, detail) = machines::explain(&machine, &err, None);
            let candidate = edited.clone();
            Some(
                view()
                    .gap_1()
                    .child(
                        text(format!("{title}. {detail}"))
                            .text_xs()
                            .text_color(c("yellow")),
                    )
                    .child(view().flex_row().child({
                        // What the machine asks of the user is asked in
                        // the dialog.
                        let set_up = super::machine_access::offers(&err)
                            && !crate::machine::access::host_key_changed(&err);
                        let (which, label) = if set_up {
                            (Icon::KeyRound, "Set Up Access…")
                        } else {
                            (Icon::Pencil, "Edit…")
                        };
                        btn(
                            Tone::Ghost,
                            Size::Tiny,
                            Some(which),
                            Some(label.into()),
                            move || {
                                let (name, target) =
                                    (candidate.name.clone(), candidate.target.clone());
                                if set_up {
                                    machines::set_up_machine(ws, name, target, err.clone());
                                } else {
                                    machines::add_machine(ws, name, target);
                                }
                            },
                        )
                    })),
            )
        }))
        .child(
            view().flex_row().child(
                btn(
                    Tone::Secondary,
                    Size::Small,
                    None,
                    Some(SharedString::from("Connect")),
                    move || machines::connect_candidate(ws, pressed.clone()),
                )
                .disabled(move || connecting.get())
                .child(dynamic(move || {
                    connecting.get().then(|| {
                        icon(Icon::LoaderCircle, 13.0, c("muted-foreground")).animate_spin()
                    })
                }))
                .test_id(&format!("machine-connect-{target}")),
            ),
        )
}
