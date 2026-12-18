//! The New Tab page: the repositories found under the home folder on one
//! side, the projects added before on the other. Picking one turns the tab
//! into that project.

use std::path::{Path, PathBuf};
use std::time::Duration;

use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{
    Size, Tone, btn, c, count_pill, empty_block, field, icon, line, tip, tip_live, tok,
};
use super::machines::commits_words;
use super::shell::Shell;
use crate::app::{display_name, matches_filter, relative_time, tilde_path};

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
    shell.projects.with(|known| {
        known
            .iter()
            .filter(|path| matches_filter(path, query))
            .cloned()
            .collect()
    })
}

/// The page of the tab `id`. Each time it shows, it looks again and takes
/// the keyboard.
pub fn page(shell: Shell, id: u64) -> View {
    let query = signal(String::new());
    let field_ref = element_ref();
    effect(move || {
        if shell.active.get() == id {
            shell.scan();
            set_timeout(Duration::from_millis(30), move || field_ref.focus());
        }
    });
    // ↵ in the field opens the first row, added projects first.
    let open_first = move || {
        let query = query.get_untracked();
        let first = untracked(|| {
            known_rows(shell, &query)
                .into_iter()
                .next()
                .or_else(|| found_rows(shell, &query).and_then(|rows| rows.into_iter().next()))
        });
        if let Some(path) = first {
            shell.open(path);
        }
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
                        .child(tip(
                            btn(
                                Tone::Outline,
                                Size::Medium,
                                Some(Icon::FolderOpen),
                                Some("Browse…".into()),
                                move || shell.add_project(),
                            ),
                            super::shortcuts::Command::AddProject.hint("Open any folder"),
                        )),
                )
                .child(
                    view()
                        .flex_row()
                        .flex_1()
                        .min_h(px(0.0))
                        .gap_6()
                        .child(found_column(shell, query))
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

fn column(
    title: &'static str,
    count: impl Fn() -> String + 'static,
    body: impl IntoElement,
) -> View {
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
                .gap_2()
                .px_2p5()
                .child(
                    text(title)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c("muted-foreground")),
                )
                .child(count_pill(move || SharedString::from(count()))),
        )
        .child(view().flex_1().min_h(px(0.0)).child(body))
}

fn placeholder(which: Icon, title: &'static str, detail: Option<String>) -> AnyElement {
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
    let shown_path = shell.home.with(|home| tilde_path(&path, home.as_deref()));
    let opened = path.clone();
    let open_tab = known.then(|| {
        let path = path.clone();
        move || shell.is_open(&path)
    });
    let test_id = format!("{}-{name}", if known { "project" } else { "found" });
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
        .on_press(move || shell.open(opened.clone()))
        .child(icon(Icon::FolderGit2, 17.0, c("muted-foreground")))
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
                    line(shown_path)
                        .text_size(px(11.5))
                        .text_color(c("muted-foreground")),
                ),
        )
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
                    .filter(|(repo, waiting)| repo.starts_with(project) && waiting.incoming > 0)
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
