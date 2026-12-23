//! Debug builds only: replays the steps in `REVDELTA_DEMO` after startup, so
//! a given screen can be reached (and captured) without touching the mouse.
//!
//! Steps are separated by `;`, for example
//! `REVDELTA_DEMO="change 1; edit; type hello"`.

use std::time::Duration;

use nsh_core::prelude::*;

use super::shell::Shell;
use super::state::{BranchPromptKind, Dialog, RemoteFormKind, Tab};
use crate::app::Shown;
use crate::store::Appearance;

const STEP_DELAY: Duration = Duration::from_millis(600);

pub fn run(shell: Shell) {
    let Ok(script) = std::env::var("REVDELTA_DEMO") else {
        return;
    };
    shell.task(async move {
        for step in script.split(';') {
            timer(STEP_DELAY).await;
            step_once(shell, step.trim());
        }
    });
}

fn step_once(shell: Shell, step: &str) {
    let (name, argument) = step.split_once(' ').unwrap_or((step, ""));
    match name {
        "new-tab" => return shell.new_tab(),
        "tab" => return shell.go_to_tab(argument.parse().unwrap_or(0)),
        "open" => return shell.open(argument.into()),
        "close-tab" => {
            if let Some(page) = shell.page() {
                shell.close(page.id);
            }
            return;
        }
        // `source 0`: the New Tab page lists the first machine's
        // repositories (`source`: this one's); `offer app` opens that one
        // of them; `browse` chooses a folder where it looks.
        "source" => {
            let id = argument.parse::<usize>().ok().and_then(|index| {
                shell
                    .machines
                    .with_untracked(|all| all.get(index).map(|machine| machine.id.clone()))
            });
            return shell.source.set(id);
        }
        "offer" => {
            let Some(id) = shell.source.get_untracked() else {
                return log::warn!("demo step needs a source: {step}");
            };
            let offer = shell.listings.with_untracked(|all| {
                let offers = &all.get(&id)?.listed.as_ref()?.offers;
                offers
                    .iter()
                    .find(|offer| crate::app::display_name(offer.repo.path.as_ref()) == argument)
                    .cloned()
            });
            if let Some(offer) = offer {
                super::remote_repos::open(shell, &id, offer);
            }
            return;
        }
        "browse" => return shell.add_project(),
        "wait" => return,
        "wrap" => return shell.toggle_soft_wrap(),
        "light" => return shell.set_appearance(Appearance::Light),
        "dark" => return shell.set_appearance(Appearance::Dark),
        "system" => return shell.set_appearance(Appearance::System),
        _ => {}
    }
    let Some(ws) = shell.current() else {
        return log::warn!("demo step needs a project: {step}");
    };
    let project = ws.project.get_untracked();
    match name {
        "changes" => ws.set_tab(Tab::Changes),
        "files" => ws.set_tab(Tab::Files),
        "history" => ws.set_tab(Tab::History),
        "stats" => ws.set_tab(Tab::Stats),
        "worktrees" => ws.set_tab(Tab::Worktrees),
        "new-worktree" => ws.dialog.set(Some(Dialog::NewWorktree { start: None })),
        "pick-worktree" => {
            let index = argument.parse().unwrap_or(0);
            let picked = ws.active().and_then(|repo| {
                super::worktrees::worktrees_of(&repo)
                    .get(index)
                    .map(|worktree| worktree.path.clone())
            });
            ws.worktrees.picked.set(picked);
            super::worktrees::load_unmerged(ws);
        }
        "machines" => ws.set_tab(Tab::Machines),
        // `pick-machine 1`: the second machine shows in the Machines tab.
        "pick-machine" => {
            let index = argument.parse().unwrap_or(0);
            let id = shell
                .machines
                .with_untracked(|all| all.get(index).map(|machine| machine.id.clone()));
            ws.machines.picked.set(id);
            super::machines::close_inspect(ws);
        }
        // `inspect-commit 0`, `inspect-change 1`: the picked machine's
        // commit or uncommitted file opens over its page.
        "inspect-commit" | "inspect-change" => {
            let index = argument.parse().unwrap_or(0);
            let (Some(repo), Some(machine)) = (ws.active(), super::machines::picked(ws)) else {
                return;
            };
            let known = super::machines::known(ws, &repo.path, &machine.id);
            let inspect = if name == "inspect-commit" {
                known
                    .theirs
                    .get(index)
                    .map(|commit| super::machines::Inspect::Commit {
                        machine: machine.id.clone(),
                        repo: repo.path.clone(),
                        hash: commit.hash.clone(),
                        subject: commit.subject.clone(),
                        file: None,
                    })
            } else {
                known
                    .changes()
                    .get(index)
                    .zip(known.copy.clone())
                    .map(|(entry, copy)| super::machines::Inspect::Change {
                        machine: machine.id.clone(),
                        copy,
                        entry: entry.clone(),
                    })
            };
            if let Some(inspect) = inspect {
                super::machines::open_inspect(ws, inspect);
            }
        }
        "machine-ours" => ws.machines.ours_open.set(true),
        "machine-details" => ws.machines.details.set(true),
        "add-machine" => super::machines::add_machine(ws, String::new(), String::new()),
        // The Add Machine dialog for `<target>`, connected to once: what
        // it asks of the user shows.
        "set-up-machine" => {
            let target = argument.to_string();
            ws.task(async move {
                let asked = crate::machine::Machine::new("Demo", &target, &[]);
                let connected = blocking(move || crate::machine::remote::connect(&asked))
                    .await
                    .expect("background work panicked");
                match connected {
                    Err(err) => super::machines::set_up_machine(ws, String::new(), target, err),
                    Ok(_) => super::machines::add_machine(ws, String::new(), target),
                }
            });
        }
        "change" => {
            let index = argument.parse().unwrap_or(0);
            if let Some(selection) = ws.change_selections().into_iter().nth(index) {
                ws.open(Shown::Change(selection));
            }
        }
        // Adds change N to the picked rows, as ⌘-click does.
        "pick" => {
            let index = argument.parse().unwrap_or(0);
            if let Some(selection) = ws.change_selections().into_iter().nth(index) {
                ws.picked.update(|picked| {
                    if !picked.contains(&selection) {
                        picked.push(selection);
                    }
                });
            }
        }
        // Adds a project-relative path to the picked tree rows.
        "pick-file" => {
            if let Some(project) = project {
                ws.tree_picked
                    .update(|picked| picked.push(project.join(argument)));
            }
        }
        "add-remote" => ws.dialog.set(Some(Dialog::Remote(RemoteFormKind::Add))),
        "github" => ws.dialog.set(Some(Dialog::Github)),
        "terminal" => ws.toggle_terminal(),
        // Runs a command in the open terminal.
        "term" => super::terminal_view::run_command(ws, argument),
        // `machine-terminal 0`: a terminal on the first machine, beside the
        // shell here.
        "machine-terminal" => {
            let index = argument.parse().unwrap_or(0);
            let id = shell
                .machines
                .with_untracked(|all| all.get(index).map(|machine| machine.id.clone()));
            if let Some(id) = id {
                super::terminal_view::open_on_machine(ws, &id);
            }
        }
        // `edit-machine 0`, `choose-folder 0`: the first machine's Edit
        // dialog, or the chooser of the selected repository's folder on it.
        "edit-machine" | "choose-folder" => {
            let index = argument.parse().unwrap_or(0);
            let id = shell
                .machines
                .with_untracked(|all| all.get(index).map(|machine| machine.id.clone()));
            if let Some(id) = id {
                if name == "edit-machine" {
                    super::machines::edit_machine(ws, &id, false);
                } else if let Some(repo) = untracked(|| ws.local_active()) {
                    super::machines::choose_folder(ws, &id, &repo.path);
                }
            }
        }
        // `terminal-tab local`, `terminal-tab mac`: that session shows.
        "terminal-tab" => ws.terminal.shown.set(match argument {
            "local" | "" => super::terminal_view::SessionKey::LOCAL,
            id => super::terminal_view::SessionKey::on(id),
        }),
        // `new-terminal`, `new-terminal 0`: another session here, or on
        // the first machine.
        "new-terminal" => {
            let id = argument.parse::<usize>().ok().and_then(|index| {
                shell
                    .machines
                    .with_untracked(|all| all.get(index).map(|machine| machine.id.clone()))
            });
            // This machine's folder: a machine in a demo is this one.
            let dir = id
                .as_ref()
                .and(project.as_ref())
                .map(|dir| dir.to_string_lossy().into_owned());
            super::terminal_view::new_session(ws, id.as_deref(), dir);
        }
        "file" => {
            if let Some(project) = project {
                ws.open(Shown::File(project.join(argument)));
            }
        }
        // `range`: the Stats tab's calendar opens; `custom 2026-11-01
        // 2026-11-20`: that range is the span.
        "range" => ws.stats.range_open.set(true),
        "custom" => {
            let mut dates = argument
                .split_whitespace()
                .filter_map(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
            if let (Some(from), Some(to)) = (dates.next(), dates.next()) {
                ws.stats
                    .span
                    .set(crate::git::stats::Span::Custom { from, to });
            }
        }
        // `line 12`: the caret goes to line 12 of the open file.
        "line" => {
            let line = argument.parse::<u32>().unwrap_or(1).saturating_sub(1);
            if let Some(api) = ws.editor.api::<nsh_base::EditorApi>() {
                let at = nsh_base::EditorPosition::new(line, 0);
                api.set_selections(vec![nsh_base::EditorSelection::caret(at)]);
                api.reveal_position(at, true);
            }
        }
        // `lines 10 20`: lines 10 to 20 of the open file are selected.
        "lines" => {
            let mut lines = argument
                .split_whitespace()
                .filter_map(|n| n.parse::<u32>().ok());
            if let (Some(a), Some(b), Some(api)) = (
                lines.next(),
                lines.next(),
                ws.editor.api::<nsh_base::EditorApi>(),
            ) {
                let (a, b) = (a.saturating_sub(1), b.saturating_sub(1));
                api.set_selections(vec![nsh_base::EditorSelection::new(
                    nsh_base::EditorPosition::new(a, 0),
                    nsh_base::EditorPosition::new(b, 4),
                )]);
                api.reveal_position(nsh_base::EditorPosition::new(a, 0), true);
            }
        }
        "line-age" => shell.toggle_line_age(),
        "line-history" => {
            if let Some(Shown::File(path)) = ws.shown.get_untracked() {
                let (a, b) = ws.blame.selected.get_untracked();
                ws.show_line_history(path, (a + 1, b + 1));
            }
        }
        "file-history" => {
            if let Some(Shown::File(path)) = ws.shown.get_untracked() {
                ws.show_file_history(path);
            }
        }
        "expand" => {
            if let Some(project) = project {
                ws.tree.update(|tree| tree.toggle(&project.join(argument)));
            }
        }
        "commit" => {
            let index: usize = argument.parse().unwrap_or(0);
            let repo = ws.active().map(|repo| repo.path.clone());
            let commit = ws
                .history
                .with_untracked(|history| history.get(index).cloned());
            if let (Some(repo), Some(commit)) = (repo, commit) {
                ws.open_commit(repo, commit.hash, commit.subject);
            }
        }
        // Steps through the open commit's files.
        "commit-next" => ws.step_file(true),
        // `merge feature`: feature is merged into the current branch.
        "merge" => {
            if let Some(repo) = ws.active() {
                ws.merge_into_current(repo.path, argument.to_string());
            }
        }
        "edit" => ws.edit_shown(),
        "save" => ws.save(),
        // Types a query into the Search tab.
        "search" => {
            ws.focus_search();
            ws.search.query.set(argument.to_string());
            ws.schedule_search(false);
        }
        "search-next" => ws.step_search(true),
        // Opens the find bar over the shown file with a query; with
        // `find-replace`, its replace field too.
        "find" | "find-replace" => {
            super::find_bar::open(ws, name == "find-replace");
            ws.find.query.set(argument.to_string());
        }
        "find-next" => super::find_bar::step(ws, true),
        "mode" => ws.toggle_diff_mode(),
        "whole" => ws.toggle_whole_file(),
        "branch" => ws.begin_branch_prompt(BranchPromptKind::Create { start: None }),
        "tag" => ws.begin_branch_prompt(BranchPromptKind::Tag { start: None }),
        "message" => ws.commit_message.set(argument.replace("\\n", "\n")),
        "fetch-all" => ws.fetch_all(),
        // The bar's menus, the overview of repositories, stepping them.
        "repo-menu" => ws.open_repo_menu(),
        "branch-menu" => ws.open_branch_menu(),
        "overview" => ws.show_overview(true),
        "next-repo" => ws.step_repo(true),
        "search-scope" => {
            ws.search.this_repo.set(argument == "this");
            ws.schedule_search(false);
        }
        // Selects the repository of that name.
        "select" => {
            let repo = ws.repos.with_untracked(|repos| {
                repos
                    .iter()
                    .find(|repo| repo.name == argument)
                    .map(|repo| repo.path.clone())
            });
            if let Some(repo) = repo {
                ws.set_active_repo(repo);
            }
        }
        _ => log::warn!("unknown demo step: {step}"),
    }
}
