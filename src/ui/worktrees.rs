//! The selected repository's worktrees: the bar's button that lists them
//! and opens one, and the Worktrees tab. Its sidebar part (`panel`) lists
//! them with their branches, changes and sizes; its page in the main pane
//! (`page`) shows the one picked, with what can be done to it: open,
//! merge into the main branch, update from it, lock, remove.
//!
//! A worktree is a folder of its own, so it opens in a tab of its own (or
//! the tab that already has it). What a worktree holds on disk is measured
//! off the engine's thread, one worktree at a time, and kept until asked
//! again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use nsh_core::prelude::*;

use super::history_panel::now;
use super::icons::Icon;
use super::kit::{
    Clickable as _, Entry, Size, Tone, btn, c, chip, choose, dropdown, empty_state, icon,
    icon_button, item, line, list_row, row_icon, tip,
};
use super::shortcuts::Command;
use super::state::{Dialog, Tab, Ws};
use super::workspace::{menu_trigger_with, reveal, reveal_label};
use crate::app::{Repo, relative_time, tilde_path};
use crate::disk::{self, Usage};
use crate::git;
use crate::git::worktree::{Unmerged, Worktree};

/// What was learned about a worktree besides what `git worktree list` says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Info {
    /// Its uncommitted changes.
    pub changes: Option<usize>,
    /// Commits its branch has that the main branch lacks, and the other way.
    pub ahead_behind: Option<(u32, u32)>,
    pub usage: Option<Usage>,
}

/// The Worktrees tab's state, part of a project's [`Ws`].
#[derive(Clone, Copy)]
pub struct WorktreesState {
    /// The worktree picked in the list, by folder; the one this tab shows
    /// when none.
    pub picked: Signal<Option<PathBuf>>,
    pub info: Signal<HashMap<PathBuf, Info>>,
    /// The size of each repository's shared git folder, by the folder git
    /// is run in for it ([`admin_of`]).
    pub shared: Signal<HashMap<PathBuf, u64>>,
    /// Sizes are being measured.
    pub measuring: Signal<bool>,
    /// The picked worktree's commits the main branch lacks.
    pub unmerged: Signal<Option<(PathBuf, Vec<Unmerged>)>>,
    /// A read of changes and counts is running, and another was asked for
    /// meanwhile.
    loading: Stored<(bool, bool)>,
    unmerged_reads: Stored<u64>,
    cancel: Stored<Arc<AtomicBool>>,
}

impl WorktreesState {
    /// Made under the tab's owner: a measure running stops with the tab.
    pub fn new() -> Self {
        let state = Self {
            picked: signal(None),
            info: signal(HashMap::new()),
            shared: signal(HashMap::new()),
            measuring: signal(false),
            unmerged: signal(None),
            loading: stored((false, false)),
            unmerged_reads: stored(0),
            cancel: stored(Arc::new(AtomicBool::new(false))),
        };
        let cancel = state.cancel;
        cleanup(move || {
            cancel.try_with(|cancel| cancel.store(true, Ordering::Relaxed));
        });
        state
    }
}

impl Default for WorktreesState {
    fn default() -> Self {
        Self::new()
    }
}

/// How many of a branch's commits not in main are listed.
const UNMERGED_LISTED: usize = 50;

// --- What there is ---------------------------------------------------------------

/// The worktrees of `repo`'s repository that have files, the main one
/// first: only itself when it has no others. A bare repository's own entry
/// is left out: there is nothing in it to open or measure.
pub fn worktrees_of(repo: &Repo) -> Vec<Worktree> {
    let list: Vec<Worktree> = repo
        .worktrees
        .iter()
        .filter(|worktree| !worktree.bare)
        .cloned()
        .collect();
    if !list.is_empty() {
        return list;
    }
    vec![Worktree {
        path: repo.path.clone(),
        head: repo.status.head.clone(),
        branch: repo.status.branch.clone(),
        main: true,
        bare: false,
        locked: None,
        prunable: None,
    }]
}

/// The main worktree: the repository's own folder; none for a bare one.
fn main_of(list: &[Worktree]) -> Option<&Worktree> {
    list.iter().find(|worktree| worktree.main)
}

/// The branch worktrees merge into: the main worktree's.
fn base_branch(list: &[Worktree]) -> Option<String> {
    main_of(list).and_then(|main| main.branch.clone())
}

/// Where git is run to add, remove or lock a worktree: the main worktree,
/// else the bare repository, else the repository itself.
fn admin_of(repo: &Repo) -> PathBuf {
    repo.worktrees
        .iter()
        .find(|worktree| worktree.main)
        .map(|main| main.path.clone())
        .unwrap_or_else(|| repo.path.clone())
}

/// The worktree the page shows: the one picked, else this tab's own.
fn picked(ws: Ws, repo: &Repo, list: &[Worktree]) -> Option<Worktree> {
    let picked = ws.worktrees.picked.get();
    picked
        .and_then(|path| list.iter().find(|worktree| worktree.path == path))
        .or_else(|| list.iter().find(|worktree| worktree.path == repo.path))
        .or(list.first())
        .cloned()
}

/// "4.2 GB": sizes in powers of ten, as file managers show them.
pub fn size_label(bytes: u64) -> String {
    let bytes = bytes as f64;
    if bytes < 1e3 {
        format!("{bytes} B")
    } else if bytes < 1e6 {
        format!("{:.0} KB", bytes / 1e3)
    } else if bytes < 1e9 {
        format!("{:.0} MB", bytes / 1e6)
    } else {
        format!("{:.1} GB", bytes / 1e9)
    }
}

fn target_with(remote: Option<&crate::machine::Machine>, path: &Path) -> git::Target {
    match remote {
        Some(machine) => git::Target::remote(machine.clone(), path.to_string_lossy().into_owned()),
        None => git::Target::local(path),
    }
}

fn home_of(remote: Option<&crate::machine::Machine>) -> Option<PathBuf> {
    match remote {
        Some(machine) => machine.home.as_deref().map(PathBuf::from),
        None => dirs::home_dir(),
    }
}

fn tilde_for(path: &Path, remote: Option<&crate::machine::Machine>) -> String {
    tilde_path(path, home_of(remote).as_deref())
}

// --- Reading -------------------------------------------------------------------

/// Reads each worktree's changes and how it stands with the main branch,
/// then measures those not measured yet. One read runs at a time: one asked
/// for meanwhile runs once it is done.
pub fn load(ws: Ws) {
    let state = ws.worktrees;
    let start = state.loading.with(|(running, again)| {
        if *running {
            *again = true;
            false
        } else {
            *running = true;
            true
        }
    });
    if !start {
        return;
    }
    let Some(repo) = untracked(|| ws.active()) else {
        state.loading.with(|loading| *loading = (false, false));
        return;
    };
    let remote = ws.active_machine_untracked();
    let list = worktrees_of(&repo);
    let base = base_branch(&list);
    let main = main_of(&list).map(|main| main.path.clone());
    let own = (repo.path.clone(), repo.status.entries.len());
    ws.task(async move {
        let machine_id = remote.as_ref().map(|m| m.id.clone());
        let quick = blocking(move || {
            read_quick(
                &list,
                base.as_deref(),
                main.as_deref(),
                own,
                remote.as_ref(),
            )
        })
        .await
        .expect("background work panicked");
        if ws.active_machine.get_untracked() == machine_id {
            state.info.update(|info| {
                for (path, (changes, ahead_behind)) in quick {
                    let entry = info.entry(path).or_default();
                    entry.changes = changes;
                    entry.ahead_behind = ahead_behind;
                }
            });
            load_unmerged(ws);
            measure(ws, false);
        }
        let again = state.loading.with(|loading| {
            let again = loading.1;
            *loading = (false, false);
            again
        });
        if again {
            load(ws);
        }
    });
}

type Quick = Vec<(PathBuf, (Option<usize>, Option<(u32, u32)>))>;

fn read_quick(
    list: &[Worktree],
    base: Option<&str>,
    main: Option<&Path>,
    own: (PathBuf, usize),
    remote: Option<&crate::machine::Machine>,
) -> Quick {
    list.iter()
        .filter(|worktree| worktree.prunable.is_none())
        .map(|worktree| {
            let changes = if worktree.path == own.0 {
                Some(own.1)
            } else {
                let target = target_with(remote, &worktree.path);
                git::status::status(&target)
                    .ok()
                    .map(|status| status.entries.len())
            };
            let ahead_behind = match (base, &worktree.branch, main) {
                (Some(base), Some(branch), Some(main)) if !worktree.main => {
                    let target = target_with(remote, main);
                    git::worktree::ahead_behind(&target, base, branch).ok()
                }
                _ => None,
            };
            (worktree.path.clone(), (changes, ahead_behind))
        })
        .collect()
}

/// Lists the picked worktree's commits the main branch lacks. A list read
/// for a worktree picked before is dropped.
pub fn load_unmerged(ws: Ws) {
    let Some(repo) = untracked(|| ws.active()) else {
        return;
    };
    let state = ws.worktrees;
    let read = state.unmerged_reads.with(|reads| {
        *reads += 1;
        *reads
    });
    let list = worktrees_of(&repo);
    let Some(worktree) = untracked(|| picked(ws, &repo, &list)) else {
        return;
    };
    let (Some(base), Some(branch), Some(main)) = (
        base_branch(&list),
        worktree.branch.clone(),
        main_of(&list).map(|main| main.path.clone()),
    ) else {
        state.unmerged.set(None);
        return;
    };
    if worktree.main || worktree.prunable.is_some() {
        state.unmerged.set(None);
        return;
    }
    let path = worktree.path.clone();
    let main_target = ws.target_for(&main);
    ws.task(async move {
        let commits = blocking(move || {
            git::worktree::unmerged(&main_target, &base, &branch, UNMERGED_LISTED)
                .unwrap_or_default()
        })
        .await
        .expect("background work panicked");
        if state.unmerged_reads.with(|reads| *reads) == read {
            state.unmerged.set(Some((path, commits)));
        }
    });
}

/// Measures the worktrees of the selected repository not measured yet,
/// one at a time, then the git folder they share. A measure running goes
/// on, and takes in worktrees that came meanwhile; `again` starts over and
/// measures every one.
pub fn measure(ws: Ws, again: bool) {
    if ws.is_remote_untracked() {
        return;
    }
    let state = ws.worktrees;
    if state.measuring.get_untracked() && !again {
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    state.cancel.with(|old| {
        old.store(true, Ordering::Relaxed);
        *old = cancel.clone();
    });
    if again {
        state.info.update(|info| {
            for entry in info.values_mut() {
                entry.usage = None;
            }
        });
        state.shared.set(HashMap::new());
    }
    state.measuring.set(true);
    ws.task(async move {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let Some(repo) = untracked(|| ws.active()) else {
                break;
            };
            let list = worktrees_of(&repo);
            let next = state.info.with_untracked(|info| {
                list.iter()
                    .filter(|worktree| worktree.prunable.is_none())
                    .find(|worktree| {
                        info.get(&worktree.path)
                            .is_none_or(|info| info.usage.is_none())
                    })
                    .map(|worktree| worktree.path.clone())
            });
            if let Some(path) = next {
                let (folder, stop) = (path.clone(), cancel.clone());
                let usage = blocking(move || disk::measure(&folder, &stop))
                    .await
                    .expect("background work panicked");
                let Some(usage) = usage else {
                    return;
                };
                state.info.update(|info| {
                    info.entry(path).or_default().usage = Some(usage);
                });
                continue;
            }
            let admin = admin_of(&repo);
            if state
                .shared
                .with_untracked(|shared| shared.contains_key(&admin))
            {
                break;
            }
            let (from, stop) = (repo.path.clone(), cancel.clone());
            let size = blocking(move || {
                let common = git::worktree::common_dir(&from).ok()?;
                disk::shared_size(&common, &stop)
            })
            .await
            .expect("background work panicked");
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            state.shared.update(|shared| {
                shared.insert(admin, size.unwrap_or(0));
            });
            break;
        }
        state.measuring.set(false);
    });
}

// --- Acting --------------------------------------------------------------------

/// Shows the worktree at `path`: on a remote machine switches this tab to
/// that copy; locally opens it in its own tab or the one that has it.
pub fn open(ws: Ws, path: PathBuf) {
    if ws.is_remote_untracked() {
        ws.set_remote_copy(path.to_string_lossy().into_owned());
    } else {
        ws.shell.open_checkout(path);
    }
}

/// Opens the New Worktree dialog, its branch starting at `start` (the
/// current branch when none).
pub fn new_worktree(ws: Ws, start: Option<String>) {
    ws.dialog.set(Some(Dialog::NewWorktree { start }));
}

/// The open tabs that show a worktree of the repository git is run in at
/// `admin`: their worktree lists and statuses change with it. The tab that
/// shows when none has it read yet.
fn tabs_of(shell: super::shell::Shell, admin: &Path) -> Vec<Ws> {
    let same = crate::app::same_folder;
    let tabs: Vec<Ws> = shell
        .workspaces()
        .into_iter()
        .filter(|ws| {
            ws.repos.with_untracked(|repos| {
                repos.iter().any(|repo| {
                    same(&repo.path, admin)
                        || repo
                            .worktrees
                            .iter()
                            .any(|worktree| same(&worktree.path, admin))
                })
            })
        })
        .collect();
    if tabs.is_empty() {
        shell.current().into_iter().collect()
    } else {
        tabs
    }
}

/// Runs `action` where git manages the selected repository's worktrees,
/// then reads everything again.
fn in_main(ws: Ws, action: impl FnOnce(&git::Target) -> git::Result<()> + Send + 'static) {
    let Some(repo) = untracked(|| ws.active()) else {
        return;
    };
    let admin = admin_of(&repo);
    let target = ws.target_for(&admin);
    ws.task(async move {
        let result = blocking(move || action(&target))
            .await
            .expect("background work panicked");
        ws.error.set(result.err().map(|err| err.message.into()));
        // Reading the repositories again reads the Worktrees tab again.
        ws.refresh();
    });
}

pub fn prune(ws: Ws) {
    in_main(ws, |main| git::worktree::prune(main));
}

pub fn set_locked(ws: Ws, path: PathBuf, locked: bool) {
    in_main(ws, move |main| {
        if locked {
            git::worktree::lock(main, &path)
        } else {
            git::worktree::unlock(main, &path)
        }
    });
}

/// What "N uncommitted changes" reads as.
fn changes_words(count: usize) -> String {
    match count {
        1 => "1 uncommitted change".to_string(),
        n => format!("{n} uncommitted changes"),
    }
}

fn commits_words(count: u32) -> String {
    match count {
        1 => "1 commit".to_string(),
        n => format!("{n} commits"),
    }
}

/// What a flow on a worktree needs to know of its repository, read before
/// it starts: the tab that started it may close on the way.
#[derive(Clone)]
struct Context {
    shell: super::shell::Shell,
    tab: Ws,
    machine: Option<crate::machine::Machine>,
    /// Where git manages the worktrees.
    admin: PathBuf,
    main: Option<PathBuf>,
    base: Option<String>,
    /// The folder of the tab the flow started in.
    here: Option<PathBuf>,
    /// What the worktree was measured to hold.
    size: Option<u64>,
}

impl Context {
    fn target(&self, path: &Path) -> git::Target {
        target_with(self.machine.as_ref(), path)
    }

    fn tabs(&self) -> Vec<Ws> {
        if self.machine.is_some() {
            vec![self.tab]
        } else {
            tabs_of(self.shell, &self.admin)
        }
    }

    fn same_path(&self, a: &Path, b: &Path) -> bool {
        if self.machine.is_some() {
            a == b
        } else {
            crate::app::same_folder(a, b)
        }
    }
}

fn context(ws: Ws, worktree: &Worktree) -> Option<Context> {
    let repo = untracked(|| ws.active())?;
    let machine = ws.active_machine_untracked();
    let list = worktrees_of(&repo);
    Some(Context {
        shell: ws.shell,
        tab: ws,
        here: if machine.is_some() {
            Some(repo.path.clone())
        } else {
            ws.project.get_untracked()
        },
        machine,
        admin: admin_of(&repo),
        main: main_of(&list).map(|main| main.path.clone()),
        base: base_branch(&list),
        size: ws.worktrees.info.with_untracked(|info| {
            info.get(&worktree.path)?
                .usage
                .as_ref()
                .map(|usage| usage.total)
        }),
    })
}

/// A worktree as it is now, not as the tab last read it.
#[derive(Default)]
struct Now {
    changes: usize,
    /// Commits on its branch the main branch lacks.
    ahead: u32,
    locked: bool,
}

fn read_now(context: &Context, worktree: &Worktree) -> Now {
    let wt_target = context.target(&worktree.path);
    let admin_target = context.target(&context.admin);
    let changes = git::status::status(&wt_target)
        .map(|status| status.entries.len())
        .unwrap_or(0);
    let ahead = match (&context.base, &worktree.branch) {
        (Some(base), Some(branch)) if !worktree.main => {
            git::worktree::ahead_behind(&admin_target, base, branch).map_or(0, |(ahead, _)| ahead)
        }
        _ => 0,
    };
    let locked = git::worktree::list(&admin_target)
        .unwrap_or_default()
        .iter()
        .any(|listed| context.same_path(&listed.path, &worktree.path) && listed.locked.is_some());
    Now {
        changes,
        ahead,
        locked,
    }
}

/// Removes the worktree once the user confirms, and its branch too if
/// they ask. What would be lost is said first. A tab showing it closes
/// first.
pub fn remove(ws: Ws, worktree: Worktree) {
    let Some(context) = context(ws, &worktree) else {
        return;
    };
    let shell = ws.shell;
    shell.task(async move {
        remove_after_asking(context, worktree).await;
    });
}

async fn remove_after_asking(context: Context, worktree: Worktree) {
    let shell = context.shell;
    let (asked, target) = (context.clone(), worktree.clone());
    let now = blocking(move || read_now(&asked, &target))
        .await
        .expect("background work panicked");
    let tell_error = |message: String| {
        for ws in context.tabs() {
            ws.error.set(Some(message.clone().into()));
        }
    };
    if now.locked {
        tell_error(format!(
            "The worktree “{}” is locked: unlock it to remove it.",
            worktree.name()
        ));
        return;
    }
    let mut detail = vec![format!(
        "The folder {} is deleted.",
        tilde_for(&worktree.path, context.machine.as_ref())
    )];
    if let Some(size) = context.size {
        detail.push(format!("It frees {}.", size_label(size)));
    }
    if now.changes > 0 {
        detail.push(format!("Its {} are lost.", changes_words(now.changes)));
    }
    let mut actions = vec!["Remove Worktree"];
    if let Some(branch) = &worktree.branch {
        if now.ahead > 0 {
            let base = context.base.as_deref().unwrap_or("the main branch");
            detail.push(format!(
                "{} on {branch} are not in {base}: they stay on the branch unless it is deleted too.",
                commits_words(now.ahead)
            ));
        }
        actions.push("Remove and Delete Branch");
    }
    let title = format!("Remove the worktree “{}”?", worktree.name());
    let Some(answer) = choose(title, detail.join("\n\n"), &actions).await else {
        return;
    };
    let delete_branch = answer.as_ref() == "Remove and Delete Branch";
    let closes_this = context
        .here
        .as_deref()
        .is_some_and(|here| context.same_path(here, &worktree.path));
    if context.machine.is_none() {
        // Its tab goes first: the folder is about to.
        if closes_this {
            shell.open_checkout(context.main.clone().unwrap_or(context.admin.clone()));
        }
        if !shell.close_checkout(&worktree.path).await {
            return;
        }
        // The closed tab lets go of the folder (its watcher, its shell) once
        // its views have gone.
        timer(std::time::Duration::from_millis(100)).await;
    } else if closes_this && !context.tab.settle_unsaved().await {
        return;
    }
    let (path, branch, admin_target) = (
        worktree.path.clone(),
        worktree.branch.clone(),
        context.target(&context.admin),
    );
    let (force, ahead) = (now.changes > 0, now.ahead);
    let result = blocking(move || {
        git::worktree::remove(&admin_target, &path, force)?;
        match branch.filter(|_| delete_branch) {
            Some(branch) if ahead > 0 => git::branch::force_delete(&admin_target, &branch),
            Some(branch) => git::branch::delete(&admin_target, &branch),
            None => Ok(()),
        }
    })
    .await
    .expect("background work panicked");
    // Gone from the New Tab page's projects too.
    if context.machine.is_none() && !worktree.path.exists() {
        shell.update_store(|store| store.forget(&worktree.path));
    }
    if context.machine.is_some() && closes_this && result.is_ok() {
        let fallback = context
            .main
            .clone()
            .unwrap_or_else(|| context.admin.clone());
        context
            .tab
            .set_remote_copy(fallback.to_string_lossy().into_owned());
    }
    for ws in context.tabs() {
        match &result {
            Ok(()) => ws
                .toasts
                .push(format!("Removed the worktree “{}”", worktree.name())),
            Err(err) => ws.error.set(Some(err.message.clone().into())),
        }
        ws.worktrees.picked.set(None);
        ws.refresh();
    }
}

/// Merges the worktree's branch into the main branch, in the main
/// worktree, once the user confirms; then, if asked, removes the worktree.
/// Conflicts show in the main worktree's Changes.
pub fn merge_into_main(ws: Ws, worktree: Worktree) {
    let Some(context) = context(ws, &worktree) else {
        return;
    };
    let (Some(main), Some(base), Some(branch)) = (
        context.main.clone(),
        context.base.clone(),
        worktree.branch.clone(),
    ) else {
        return;
    };
    let shell = ws.shell;
    shell.task(async move {
        let (asked, target, main_target) = (context.clone(), worktree.clone(), context.target(&main));
        let (now, main_changes) = blocking(move || {
            let main_changes = git::status::status(&main_target)
                .map(|status| status.entries.len())
                .unwrap_or(0);
            (read_now(&asked, &target), main_changes)
        })
        .await
        .expect("background work panicked");
        let mut detail = vec![format!(
            "{} from {branch} go into {base}, in {}.",
            commits_words(now.ahead),
            tilde_for(&main, context.machine.as_ref())
        )];
        if now.changes > 0 {
            detail.push(format!(
                "{branch} has {}: they are not merged. Commit them first to take them along.",
                changes_words(now.changes)
            ));
        }
        if main_changes > 0 {
            detail.push(format!(
                "The main worktree has {}; git stops if the merge touches them.",
                changes_words(main_changes)
            ));
        }
        // A locked worktree cannot be removed: only merging is offered.
        let actions: &[&'static str] = if now.locked {
            &["Merge"]
        } else {
            &["Merge", "Merge and Remove Worktree"]
        };
        let title = format!("Merge {branch} into {base}?");
        let Some(answer) = choose(title, detail.join("\n\n"), actions).await else {
            return;
        };
        let and_remove = answer.as_ref() == "Merge and Remove Worktree";
        // Edits not saved in the main worktree's tab would undo the merge
        // when saved: they are settled first.
        if context.machine.is_some() {
            if context
                .here
                .as_deref()
                .is_some_and(|here| context.same_path(here, &main))
                && !context.tab.settle_unsaved().await
            {
                return;
            }
        } else {
            for tab in tabs_of(shell, &context.admin) {
                let path = tab.repos.with_untracked(|repos| {
                    repos
                        .iter()
                        .find(|repo| crate::app::same_folder(&repo.path, &main))
                        .map(|repo| repo.path.clone())
                });
                if let Some(path) = path
                    && !tab.settle_unsaved_in(&path).await
                {
                    return;
                }
            }
        }
        let (main_target, source) = (context.target(&main), branch.clone());
        let result = blocking(move || git::merge::merge(&main_target, &source))
            .await
            .expect("background work panicked");
        use git::merge::Outcome;
        match result {
            Ok(Outcome::Conflicts) => {
                // Resolving happens where the merge is.
                if context.machine.is_some() {
                    context
                        .tab
                        .set_remote_copy(main.to_string_lossy().into_owned());
                    context.tab.set_tab(Tab::Changes);
                    context.tab.error.set(Some(
                        format!("Merging {branch} into {base} stopped on conflicts: resolve them in Changes.")
                            .into(),
                    ));
                    context.tab.refresh();
                } else if let Some(target) = shell.open_checkout(main.clone()) {
                    target.refresh();
                    target.set_tab(Tab::Changes);
                    target.error.set(Some(
                        format!("Merging {branch} into {base} stopped on conflicts: resolve them in Changes.")
                            .into(),
                    ));
                }
            }
            Ok(outcome) => {
                let note = match outcome {
                    Outcome::UpToDate => format!("{base} already has everything in {branch}"),
                    Outcome::FastForward => format!("Fast-forwarded {base} to {branch}"),
                    _ => format!("Merged {branch} into {base}"),
                };
                for tab in context.tabs() {
                    tab.toasts.push(note.clone());
                    tab.refresh();
                }
                if and_remove {
                    // Merged now: the removal reads the worktree again, so
                    // it only warns of what merging left behind.
                    remove_after_asking(context, worktree).await;
                }
            }
            Err(err) => {
                for tab in context.tabs() {
                    tab.error.set(Some(err.message.clone().into()));
                }
            }
        }
    });
}

// --- The bar --------------------------------------------------------------------

/// The bar's worktree button, between the repository and the branch: the
/// selected repository's worktrees, this one checked. Only for a
/// repository with linked worktrees.
pub fn bar_button(ws: Ws) -> AnyElement {
    let label = computed(move || {
        ws.active()
            .and_then(|repo| repo.this_worktree().map(Worktree::name))
            .unwrap_or_default()
    });
    let trigger = menu_trigger_with(Icon::GitFork, move || SharedString::from(label.get()))
        .test_id("worktree-button")
        .label("Worktree");
    view()
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .child(dropdown(trigger, move || menu_entries(ws)))
        .into_element()
}

fn menu_entries(ws: Ws) -> Vec<Entry> {
    let Some(repo) = ws.active() else {
        return Vec::new();
    };
    let mut entries = vec![Entry::Label("Worktrees".into())];
    for worktree in worktrees_of(&repo) {
        let path = worktree.path.clone();
        let here = path == repo.path;
        let branch = match (&worktree.branch, &worktree.head) {
            (Some(branch), _) => branch.clone(),
            (None, Some(head)) => format!("detached {}", super::short(head)),
            (None, None) => String::new(),
        };
        let gone = worktree.prunable.is_some();
        entries.push(
            item(worktree.name(), move || {
                if !here {
                    open(ws, path.clone());
                }
            })
            .icon(if worktree.main {
                Icon::FolderGit2
            } else {
                Icon::GitFork
            })
            .checked(here)
            .disabled(gone)
            .id(format!("worktree-item-{}", worktree.name()))
            .detail(move || {
                text(if gone {
                    "folder missing".to_string()
                } else {
                    branch.clone()
                })
                .flex_none()
                .pl_3()
                .text_size(px(12.0))
                .text_color(c("muted-foreground"))
                .into_element()
            }),
        );
    }
    entries.extend([
        Entry::Separator,
        item("New Worktree…", move || new_worktree(ws, None)).icon(Icon::Plus),
        item("Manage Worktrees…", move || ws.set_tab(Tab::Worktrees))
            .icon(Icon::GitFork)
            .keys(Command::ShowWorktrees.key_label()),
    ]);
    entries
}

// --- The sidebar ----------------------------------------------------------------

/// The Worktrees tab's sidebar: every worktree of the selected repository,
/// then their total size and the button that makes a new one.
pub fn panel(ws: Ws) -> AnyElement {
    let list = computed(move || {
        ws.active()
            .map(|repo| worktrees_of(&repo))
            .unwrap_or_default()
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .test_id("worktrees-panel")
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
                    text("Worktrees")
                        .flex_1()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c("foreground")),
                )
                .child(dynamic(move || {
                    let gone = list.with(|list| list.iter().any(|w| w.prunable.is_some()));
                    gone.then(|| {
                        icon_button(
                            Icon::Trash,
                            "Forget the worktrees whose folders are gone (prune)",
                            move || prune(ws),
                        )
                        .test_id("worktrees-prune")
                    })
                }))
                .child(
                    icon_button(Icon::RefreshCw, "Read and measure again", move || {
                        ws.refresh();
                        measure(ws, true);
                    })
                    .test_id("worktrees-refresh"),
                )
                .child(
                    icon_button(Icon::Plus, "New Worktree…", move || {
                        new_worktree(ws, None)
                    })
                    .test_id("worktrees-new"),
                ),
        )
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .child(view().px_1p5().pb_2().gap_0p5().child(dynamic(move || {
                    let repo = ws.active()?;
                    Some(
                        view().gap_0p5().children(
                            list.get()
                                .into_iter()
                                .map(|worktree| row(ws, &repo, worktree).into_element())
                                .collect::<Vec<_>>(),
                        ),
                    )
                }))),
        )
        .child(footer(ws, list))
        .into_element()
}

fn row(ws: Ws, repo: &Repo, worktree: Worktree) -> View {
    let path = worktree.path.clone();
    let here = path == repo.path;
    let chosen = path.clone();
    let shown = repo.path.clone();
    let selected = move || {
        let picked = ws.worktrees.picked.get();
        picked.as_ref() == Some(&chosen) || (picked.is_none() && chosen == shown)
    };
    let info = computed({
        let path = path.clone();
        move || ws.worktrees.info.with(|info| info.get(&path).cloned())
    });
    let gone = worktree.prunable.is_some();
    let branch = match (&worktree.branch, &worktree.head) {
        (Some(branch), _) => branch.clone(),
        (None, Some(head)) => format!("detached {}", super::short(head)),
        (None, None) => "no commits".to_string(),
    };
    let pressed = path.clone();
    let opened = path.clone();
    let name = worktree.name();
    list_row(selected)
        .h(auto())
        .py_1p5()
        .pl_2p5()
        .pr_2()
        .rounded(px(6.0))
        .gap_2()
        .test_id(&format!("worktree-row-{name}"))
        .label(name.clone())
        // A press picks it; a double press opens it.
        .on_click(move |press| {
            if press.clicks >= 2 {
                open(ws, opened.clone());
            } else {
                ws.worktrees.picked.set(Some(pressed.clone()));
                load_unmerged(ws);
            }
        })
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(
                            line(name)
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if gone {
                                    c("muted-foreground")
                                } else {
                                    c("foreground")
                                }),
                        )
                        .child(worktree.main.then(|| chip("main", "muted-foreground")))
                        .child(here.then(|| chip("this tab", "primary")))
                        .child(
                            worktree
                                .locked
                                .is_some()
                                .then(|| icon(Icon::Lock, 11.0, c("muted-foreground"))),
                        )
                        .child(gone.then(|| chip("folder missing", "yellow")))
                        .child(view().flex_1())
                        .child(dynamic(move || {
                            let usage = info.get()?.usage?;
                            Some(
                                text(size_label(usage.total))
                                    .flex_none()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c("foreground")),
                            )
                        })),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(icon(
                            if worktree.branch.is_some() {
                                Icon::GitBranch
                            } else {
                                Icon::GitCommitHorizontal
                            },
                            11.0,
                            c("muted-foreground"),
                        ))
                        .child(
                            line(branch)
                                .flex_1()
                                .text_xs()
                                .text_color(c("muted-foreground")),
                        )
                        .child(dynamic(move || {
                            let info = info.get()?;
                            Some(standing(&info))
                        })),
                ),
        )
}

/// "2 changes ↑4 ↓1", or "clean".
fn standing(info: &Info) -> View {
    let mut row = view().flex_row().flex_none().items_center().gap_1();
    let small = |label: String, color: &'static str| {
        text(label)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(c(color))
    };
    match info.changes {
        Some(0) => row = row.child(small("clean".into(), "muted-foreground")),
        Some(1) => row = row.child(small("1 change".into(), "muted-foreground")),
        Some(n) => row = row.child(small(format!("{n} changes"), "muted-foreground")),
        None => {}
    }
    if let Some((ahead, behind)) = info.ahead_behind {
        if ahead > 0 {
            row = row.child(small(format!("↑{ahead}"), "green"));
        }
        if behind > 0 {
            row = row.child(small(format!("↓{behind}"), "red"));
        }
    }
    row
}

/// The total size of the worktrees, the shared git folder, and New
/// Worktree.
fn footer(ws: Ws, list: Memo<Vec<Worktree>>) -> View {
    let totals = computed(move || {
        let list = list.get();
        let main = main_of(&list).map(|main| main.path.clone());
        let shared = main.and_then(|main| {
            ws.worktrees
                .shared
                .with(|shared| shared.get(&main).copied())
        });
        ws.worktrees.info.with(|info| {
            let sizes: Vec<u64> = list
                .iter()
                .filter_map(|worktree| info.get(&worktree.path)?.usage.as_ref().map(|u| u.total))
                .collect();
            (list.len(), sizes.iter().sum::<u64>(), sizes.len(), shared)
        })
    });
    view()
        .flex_none()
        .border_t_1()
        .border_color(c("border"))
        .px_3()
        .py_2p5()
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    text(move || {
                        let (count, ..) = totals.get();
                        if count == 1 {
                            "1 worktree".to_string()
                        } else {
                            format!("{count} worktrees")
                        }
                    })
                    .flex_1()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c("foreground")),
                )
                .child(dynamic(move || {
                    ws.worktrees.measuring.get().then(|| {
                        text("Measuring…")
                            .text_xs()
                            .text_color(c("muted-foreground"))
                    })
                }))
                .child(
                    text(move || {
                        let (_, total, measured, _) = totals.get();
                        if measured == 0 {
                            String::new()
                        } else {
                            size_label(total)
                        }
                    })
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(c("foreground"))
                    .test_id("worktrees-total"),
                ),
        )
        .child(dynamic(move || {
            let (.., shared) = totals.get();
            shared.map(|shared| {
                text(format!(
                    "+ {} in the git folder they share",
                    size_label(shared)
                ))
                .text_xs()
                .text_color(c("muted-foreground"))
            })
        }))
        .child(
            btn(
                Tone::Primary,
                Size::Small,
                Some(Icon::Plus),
                Some("New Worktree".into()),
                move || new_worktree(ws, None),
            )
            .w_full()
            .test_id("worktrees-new-button"),
        )
}

// --- The page ---------------------------------------------------------------------

/// The Worktrees tab's page in the main pane: the picked worktree.
pub fn page(ws: Ws) -> AnyElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(c("background"))
        .test_id("worktree-page")
        .child(dynamic(move || {
            let Some(repo) = ws.active() else {
                return empty_state(Icon::GitFork, "No repository", None).into_element();
            };
            let list = worktrees_of(&repo);
            let Some(worktree) = picked(ws, &repo, &list) else {
                return empty_state(Icon::GitFork, "No worktrees", None).into_element();
            };
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .child(details(ws, &repo, &list, worktree))
                .into_element()
        }))
        .into_element()
}

fn details(ws: Ws, repo: &Repo, list: &[Worktree], worktree: Worktree) -> View {
    let here = worktree.path == repo.path;
    let base = base_branch(list);
    let path = worktree.path.clone();
    let info = computed({
        let path = path.clone();
        move || {
            ws.worktrees
                .info
                .with(|info| info.get(&path).cloned())
                .unwrap_or_default()
        }
    });
    let gone = worktree.prunable.is_some();
    let branch = worktree.branch.clone();
    view()
        .px_5()
        .py_4()
        .gap_4()
        // The name, its kind and where it is.
        .child(
            view()
                .gap_1()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            line(worktree.name())
                                .text_size(px(20.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(c("foreground")),
                        )
                        .child(if worktree.main {
                            chip("main worktree", "muted-foreground")
                        } else {
                            chip("worktree", "magenta")
                        })
                        .child(here.then(|| chip("this tab", "primary")))
                        .child(worktree.locked.is_some().then(|| chip("locked", "yellow")))
                        .child(gone.then(|| chip("folder missing", "yellow"))),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(row_icon(Icon::GitBranch, c("muted-foreground")))
                        .child(
                            text(branch.clone().unwrap_or_else(|| "detached".into()))
                                .flex_none()
                                .text_sm()
                                .text_color(c("muted-foreground")),
                        )
                        .child(text("·").text_sm().text_color(c("muted-foreground")))
                        .child(
                            line(tilde_for(&worktree.path, ws.active_machine_info().as_ref()))
                                .font_family(super::kit::mono())
                                .text_size(px(12.0))
                                .text_color(c("muted-foreground")),
                        ),
                ),
        )
        .child(actions(ws, &worktree, here, base.clone()))
        .child((!gone).then(|| {
            let remote = ws.is_remote();
            view()
                .flex_row()
                .gap_3()
                .items_start()
                .child(status_card(info, base.clone(), worktree.main))
                .child((!remote).then(|| disk_card(ws, list, info)))
        }))
        .child(unmerged_card(ws, repo.path.clone(), path, base))
}

/// What can be done to the worktree.
fn actions(ws: Ws, worktree: &Worktree, here: bool, base: Option<String>) -> View {
    let gone = worktree.prunable.is_some();
    let mut row = view().flex_row().items_center().gap_1p5().flex_wrap();
    if gone {
        return row.child(btn(
            Tone::Outline,
            Size::Small,
            Some(Icon::Trash),
            Some("Forget It (Prune)".into()),
            move || prune(ws),
        ));
    }
    if !here {
        let path = worktree.path.clone();
        row = row.child(
            btn(
                Tone::Primary,
                Size::Small,
                Some(Icon::ExternalLink),
                Some("Open".into()),
                move || open(ws, path.clone()),
            )
            .test_id("worktree-open"),
        );
    }
    if let (Some(base), Some(branch)) = (base.clone(), worktree.branch.clone())
        && !worktree.main
    {
        let target = worktree.clone();
        row = row.child(
            btn(
                if here { Tone::Primary } else { Tone::Outline },
                Size::Small,
                Some(Icon::GitMerge),
                Some(format!("Merge into {base}…").into()),
                move || merge_into_main(ws, target.clone()),
            )
            .test_id("worktree-merge"),
        );
        // Updating merges in this tab's own checkout, where its conflicts
        // can be resolved.
        if here {
            let path = worktree.path.clone();
            let hint = format!("Merge {base} into {branch}");
            row = row.child(tip(
                btn(
                    Tone::Outline,
                    Size::Small,
                    Some(Icon::ArrowDownToLine),
                    Some(format!("Update from {base}").into()),
                    move || ws.merge_into_current(path.clone(), base.clone()),
                )
                .test_id("worktree-update"),
                hint,
            ));
        }
    }
    if !ws.is_remote() {
        let revealed = worktree.path.clone();
        row = row.child(icon_button(Icon::FolderOpen, reveal_label(), move || {
            reveal(&revealed)
        }));
    }
    row = row.child(view().flex_1());
    if !worktree.main {
        let (path, locked) = (worktree.path.clone(), worktree.locked.is_some());
        row = row.child(btn(
            Tone::Ghost,
            Size::Small,
            Some(Icon::Lock),
            Some(if locked { "Unlock" } else { "Lock" }.into()),
            move || set_locked(ws, path.clone(), !locked),
        ));
        let target = worktree.clone();
        row = row.child(
            btn(
                Tone::DangerOutline,
                Size::Small,
                Some(Icon::Trash),
                Some("Remove…".into()),
                move || remove(ws, target.clone()),
            )
            .disabled(locked)
            .test_id("worktree-remove"),
        );
    }
    row
}

/// A box with a quiet heading, sharing a row with others.
fn card(title: impl Into<SharedString>) -> View {
    card_box(title).flex_1().min_w(px(0.0))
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
            text(title.into())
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
        .child(text(label).text_sm().text_color(c("muted-foreground")))
}

fn status_card(info: Memo<Info>, base: Option<String>, main: bool) -> View {
    card("STATUS").child(dynamic(move || {
        let info = info.get();
        let mut col = view().gap_1();
        match info.changes {
            Some(changes) => {
                col = col.child(figure(
                    changes.to_string(),
                    "foreground",
                    if changes == 1 {
                        "uncommitted change".into()
                    } else {
                        "uncommitted changes".into()
                    },
                ))
            }
            None => col = col.child(text("Reading…").text_sm().text_color(c("muted-foreground"))),
        }
        if let (Some((ahead, behind)), Some(base)) = (info.ahead_behind, base.clone())
            && !main
        {
            col = col
                .child(figure(
                    format!("↑{ahead}"),
                    "green",
                    format!("not in {base}"),
                ))
                .child(figure(
                    format!("↓{behind}"),
                    "red",
                    format!("behind {base}"),
                ));
        }
        Some(col)
    }))
}

fn disk_card(ws: Ws, list: &[Worktree], info: Memo<Info>) -> View {
    let main = main_of(list).map(|main| main.path.clone());
    let shared = computed(move || {
        let main = main.clone()?;
        ws.worktrees
            .shared
            .with(|shared| shared.get(&main).copied())
    });
    card("DISK SPACE").flex_grow(1.4).child(dynamic(move || {
        let Some(usage) = info.get().usage else {
            return Some(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(icon(Icon::LoaderCircle, 14.0, c("muted-foreground")))
                    .child(
                        text("Measuring…")
                            .text_sm()
                            .text_color(c("muted-foreground")),
                    )
                    .into_element(),
            );
        };
        let total = usage.total.max(1) as f32;
        let files = usage.files();
        let ignored_list = usage
            .largest_ignored
            .iter()
            .map(|(name, size)| format!("{name} {}", size_label(*size)))
            .collect::<Vec<_>>()
            .join(", ");
        let key = |color: &'static str, label: String, value: String| {
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(view().size(px(9.0)).rounded(px(2.0)).bg(c(color)))
                .child(line(label).flex_1().text_xs().text_color(c("foreground")))
                .child(
                    text(value)
                        .flex_none()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c("foreground")),
                )
        };
        Some(
            view()
                .gap_2()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .child(
                            text(size_label(usage.total))
                                .flex_1()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(c("foreground"))
                                .test_id("worktree-size"),
                        )
                        .child(
                            btn(
                                Tone::Secondary,
                                Size::Tiny,
                                Some(Icon::RefreshCw),
                                Some("Measure Again".into()),
                                move || measure(ws, true),
                            )
                            .disabled(move || ws.worktrees.measuring.get()),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .h(px(10.0))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(c("muted"))
                        .child(
                            view()
                                .h_full()
                                .w(relative(files as f32 / total))
                                .bg(c("blue")),
                        )
                        .child(
                            view()
                                .h_full()
                                .w(relative(usage.ignored as f32 / total))
                                .bg(c("cyan")),
                        ),
                )
                .child(key("blue", "Project files".into(), size_label(files)))
                .child(key(
                    "cyan",
                    if ignored_list.is_empty() {
                        "Ignored by git".to_string()
                    } else {
                        format!("Ignored: {ignored_list}")
                    },
                    size_label(usage.ignored),
                ))
                .child(dynamic(move || {
                    let shared = shared.get()?;
                    Some(key(
                        "magenta",
                        "Shared git folder (not freed by removing)".into(),
                        size_label(shared),
                    ))
                }))
                .into_element(),
        )
    }))
}

/// The branch's commits the main branch lacks; pressing one opens it in
/// the History.
fn unmerged_card(ws: Ws, repo: PathBuf, path: PathBuf, base: Option<String>) -> AnyElement {
    dynamic(move || {
        let (of, commits) = ws.worktrees.unmerged.get()?;
        if of != path || commits.is_empty() {
            return None;
        }
        let base = base.clone().unwrap_or_default();
        let more = if commits.len() >= UNMERGED_LISTED {
            "+"
        } else {
            ""
        };
        let title = format!(
            "{}{more} NOT IN {}",
            commits_words(commits.len() as u32).to_uppercase(),
            base.to_uppercase()
        );
        let at = now();
        let mut box_ = card_box(title);
        for commit in commits {
            let (repo, hash, subject) = (repo.clone(), commit.hash.clone(), commit.subject.clone());
            box_ = box_.child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .py_0p5()
                    .rounded(px(4.0))
                    .hover(|s| s.bg(c("hover")))
                    .cursor(Cursor::Pointer)
                    .on_press(move || {
                        ws.set_tab(Tab::History);
                        ws.open_commit(repo.clone(), hash.clone(), subject.clone());
                    })
                    .child(
                        text(super::short(&commit.hash).to_string())
                            .flex_none()
                            .font_family(super::kit::mono())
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
                        text(relative_time(commit.time, at))
                            .flex_none()
                            .text_xs()
                            .text_color(c("muted-foreground")),
                    ),
            );
        }
        Some(box_)
    })
}

/// The name a folder for a new worktree of `branch` gets by default.
pub fn default_folder(ws: Ws, branch: &str) -> String {
    let Some(repo) = untracked(|| ws.active()) else {
        return String::new();
    };
    let list = worktrees_of(&repo);
    let main = main_of(&list)
        .map(|main| main.path.clone())
        .unwrap_or(repo.path);
    if branch.trim().is_empty() {
        return String::new();
    }
    let remote = ws.active_machine_untracked();
    tilde_for(
        &git::worktree::default_folder(&main, branch),
        remote.as_ref(),
    )
}

/// A folder as typed on a remote machine, `~` meaning the remote home folder;
/// one not absolute is joined onto `base`.
pub fn typed_remote_folder(
    typed: &str,
    base: &Path,
    machine: Option<&crate::machine::Machine>,
) -> PathBuf {
    let typed = typed.trim();
    let home = machine.and_then(|m| m.home.as_deref());
    let expanded = match (
        typed
            .strip_prefix("~/")
            .or_else(|| typed.strip_prefix("~\\")),
        home,
    ) {
        (Some(rest), Some(home)) => match machine {
            Some(m) => m.join_path(home, rest),
            None => format!("{home}/{rest}"),
        },
        _ if typed == "~" => home.unwrap_or_default().to_string(),
        _ => typed.to_string(),
    };
    let is_abs = expanded.starts_with('/')
        || expanded.starts_with('\\')
        || (expanded.len() >= 3
            && expanded.as_bytes()[0].is_ascii_alphabetic()
            && expanded.as_bytes()[1] == b':'
            && matches!(expanded.as_bytes()[2], b'\\' | b'/'));
    if is_abs {
        PathBuf::from(expanded)
    } else if let Some(m) = machine {
        PathBuf::from(m.join_path(&base.to_string_lossy(), &expanded))
    } else {
        base.join(expanded)
    }
}

/// A folder as typed, `~` meaning the home folder; one not absolute is in
/// `base`, as git takes it when run there.
pub fn typed_folder(typed: &str, base: &Path) -> PathBuf {
    let typed = typed.trim();
    let folder = match (
        typed
            .strip_prefix("~/")
            .or_else(|| typed.strip_prefix("~\\")),
        dirs::home_dir(),
    ) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if typed == "~" => dirs::home_dir().unwrap_or_default(),
        _ => PathBuf::from(typed),
    };
    if folder.is_absolute() {
        folder
    } else {
        base.join(folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_folder_not_absolute_is_where_git_runs() {
        let base = Path::new("/work/app");
        assert_eq!(typed_folder("../fix", base), base.join("../fix"));
        #[cfg(unix)]
        assert_eq!(typed_folder(" /tmp/fix ", base), PathBuf::from("/tmp/fix"));
        if let Some(home) = dirs::home_dir() {
            assert_eq!(typed_folder("~/w/fix", base), home.join("w/fix"));
        }
    }

    #[test]
    fn sizes_read_as_file_managers_show_them() {
        assert_eq!(size_label(999), "999 B");
        assert_eq!(size_label(4_200_000_000), "4.2 GB");
        assert_eq!(size_label(65_000_000), "65 MB");
    }
}
