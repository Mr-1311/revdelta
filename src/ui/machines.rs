//! The user's other machines and their copies of the selected repository:
//! what each copy is up to, read over ssh ([`crate::machine`]), and what
//! can be done with it: pull its commits here, have it push to its own
//! remote and pull from there, or only fetch. The Machines tab draws it
//! ([`super::machines_page`]); the bar's button and the rail's badge sum
//! it up.
//!
//! Machines are never asked per file-watcher event: they are asked when
//! the tab or the window comes into view, when the selected repository
//! changes, when the user asks, after an action, and on a slow timer while
//! the window has the focus. One read runs per machine and repository at a
//! time; one asked for meanwhile runs once it is done. A machine that
//! cannot be reached keeps what was known of it, dimmed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{
    Entry, c, choose, confirm, dropdown, icon, item, line, row_icon, tell, tip_live, tok,
};
use super::shell::Shell;
use super::shortcuts::Command;
use super::state::{Dialog, SyncKind, Tab, Ws};
use crate::app::relative_time;
use crate::git;
use crate::git::log::{Commit, CommitFile};
use crate::git::status::{ChangeKind, FileEntry};
use crate::machine::discover::Candidate;
use crate::machine::fetch::{self, PullOutcome};
use crate::machine::remote::{self, Identity, RemoteRepo, RemoteStatus};
use crate::machine::{self, ErrorKind, Machine, MachineError, RemoteOs};
use crate::project::{self, RemoteProject};
use crate::store::Waiting;

/// How many commits each list shows.
pub const LISTED: usize = 50;
/// How often "seen 12s ago" moves on, and the timer that asks again ticks.
const CLOCK: Duration = Duration::from_secs(30);
/// Machines are asked again every this many ticks while the window has
/// the focus: two and a half minutes.
const PROBE_TICKS: u32 = 5;
/// A machine asked less than this long ago (seconds) is not asked again
/// unless the user asks.
const FRESH: i64 = 20;
/// An offline machine is not automatically probed again across tabs or
/// repositories for this many seconds (explicit Retry/Refresh bypasses it).
const OFFLINE_BACKOFF: i64 = 60;

/// Whether a machine answered the last call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    Online,
    /// It could not be reached: asleep, off, or off the network. Not an
    /// error: what was known of it still shows.
    Offline,
    /// It answered, but would not let us in, or its host key is not
    /// trusted, or it has no git: the user has something to do.
    Failed(MachineError),
}

/// How a copy's HEAD stands with this repository's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Apart {
    /// Commits the copy has that this repository lacks.
    pub theirs: u32,
    /// Commits this repository has that the copy lacks.
    pub ours: u32,
    /// Counted from the commits fetched last, which the copy has moved on
    /// from since: the fetch that would bring its new ones failed.
    pub stale: bool,
}

/// What is known of one machine's copy of one repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    /// Where the machine has copies of the repository, the one the user
    /// chose first; `None` before they were looked for.
    pub copies: Option<Vec<String>>,
    /// The folders the last search in this run of the app looked through,
    /// as the machine names them.
    pub searched: Option<Vec<String>>,
    /// The copy shown: the one picked among several, else the main one.
    pub copy: Option<String>,
    /// The copy's state, as last read.
    pub status: Option<RemoteStatus>,
    /// When it was read (Unix seconds).
    pub read_at: Option<i64>,
    /// When the machine was last asked, whatever it answered.
    pub tried_at: Option<i64>,
    pub apart: Option<Apart>,
    /// Up to [`LISTED`] commits the copy has that this repository lacks,
    /// newest first.
    pub theirs: Vec<Commit>,
    /// And those this repository has that the copy lacks.
    pub ours: Vec<Commit>,
    /// When its commits were last fetched, in this run of the app.
    pub fetched_at: Option<i64>,
    /// Whether its commits were ever fetched into this repository.
    pub fetched: bool,
    /// Why the copy could not be read though the machine answered: it is
    /// gone ([`ErrorKind::NoRepository`]), or git failed there.
    pub error: Option<MachineError>,
}

impl Known {
    /// Commits the copy has that this repository lacks, as counted.
    pub fn incoming(&self) -> u32 {
        self.apart.map_or(0, |apart| apart.theirs)
    }

    /// The copy's uncommitted files.
    pub fn changes(&self) -> &[FileEntry] {
        self.status
            .as_ref()
            .map(|status| status.status.entries.as_slice())
            .unwrap_or_default()
    }

    /// The copy's branch, or "detached a1b2c3d".
    pub fn branch(&self) -> Option<String> {
        let status = &self.status.as_ref()?.status;
        match (&status.branch, &status.head) {
            (Some(branch), _) => Some(branch.clone()),
            (None, Some(head)) => Some(format!("detached {}", super::short(head))),
            (None, None) => None,
        }
    }

    /// Whether the machine was looked through and has no copy.
    pub fn not_there(&self) -> bool {
        self.copies.as_ref().is_some_and(Vec::is_empty)
    }

    /// Whether the copy shown is gone, or is no repository any more, as
    /// the last read found: nothing can be pulled from it.
    pub fn copy_gone(&self) -> bool {
        self.error
            .as_ref()
            .is_some_and(|err| err.kind == ErrorKind::NoRepository)
    }
}

/// What the Machines tab's page inspects in place of the machine's page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inspect {
    /// A commit the machine has (fetched here, so read here), with the one
    /// of its files whose changes show.
    Commit {
        machine: String,
        repo: PathBuf,
        hash: String,
        subject: String,
        file: Option<String>,
    },
    /// A file the copy on the machine has uncommitted changes to.
    Change {
        machine: String,
        copy: String,
        entry: FileEntry,
    },
}

/// What one read asks for besides the copy's state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct How {
    /// Even though the machine was asked a moment ago.
    pub force: bool,
    /// Looks through the machine for the repository's copies again.
    pub find: bool,
}

impl How {
    pub const FORCED: How = How {
        force: true,
        find: false,
    };

    fn and(self, other: How) -> How {
        How {
            force: self.force || other.force,
            find: self.find || other.find,
        }
    }
}

type Key = (PathBuf, String);

/// The Machines tab's state and what is known of the machines, part of a
/// project's [`Ws`].
#[derive(Clone, Copy)]
pub struct MachinesState {
    /// The machine picked in the list, by id; the first when none.
    pub picked: Signal<Option<String>>,
    /// By repository and machine id.
    pub known: Signal<HashMap<Key, Known>>,
    /// Whether each machine (by id) answered the last call.
    pub reach: Signal<HashMap<String, Reach>>,
    /// The reads running.
    pub probing: Signal<HashSet<Key>>,
    /// Reads asked for while one ran, to run once it is done.
    again: Stored<HashMap<Key, How>>,
    /// What the page inspects in place of the machine's own page.
    pub inspect: Signal<Option<Inspect>>,
    /// The inspected patch: `None` while it is read; `Err` says why it
    /// cannot show.
    pub inspect_diff: Signal<Option<Result<SharedString, String>>>,
    /// The inspected commit's files, once read.
    pub inspect_files: Signal<Option<Vec<CommitFile>>>,
    inspect_reads: Stored<u64>,
    /// The raw message under an error's calm words shows.
    pub details: Signal<bool>,
    /// The commits here the machine lacks are listed.
    pub ours_open: Signal<bool>,
    /// The machines `~/.ssh/config` and Tailscale suggest, once read.
    pub candidates: Signal<Option<Vec<Candidate>>>,
    /// This machine's name on the tailnet, once read, when it is on one.
    pub here: Signal<Option<String>>,
    /// Suggestions being connected to, by ssh destination, and why those
    /// that failed did.
    pub connecting: Signal<HashSet<String>>,
    pub connect_errors: Signal<HashMap<String, MachineError>>,
    /// The git path typed for a machine where git was not found.
    pub git_path: Signal<String>,
    /// Now, moved on every [`CLOCK`]: "seen 12s ago" reads it.
    pub clock: Signal<i64>,
}

impl MachinesState {
    pub fn new(reach: Signal<HashMap<String, Reach>>) -> Self {
        Self {
            picked: signal(None),
            known: signal(HashMap::new()),
            reach,
            probing: signal(HashSet::new()),
            again: stored(HashMap::new()),
            inspect: signal(None),
            inspect_diff: signal(None),
            inspect_files: signal(None),
            inspect_reads: stored(0),
            details: signal(false),
            ours_open: signal(false),
            candidates: signal(None),
            here: signal(None),
            connecting: signal(HashSet::new()),
            connect_errors: signal(HashMap::new()),
            git_path: signal(String::new()),
            clock: signal(machine::now()),
        }
    }
}

impl Default for MachinesState {
    fn default() -> Self {
        Self::new(signal(HashMap::new()))
    }
}

// --- What is known --------------------------------------------------------------

/// The machine with id `id`, as the store has it.
pub fn machine_of(shell: Shell, id: &str) -> Option<Machine> {
    shell
        .machines
        .with_untracked(|all| all.iter().find(|machine| machine.id == id).cloned())
}

/// What is known of machine `id`'s copy of `repo` (tracked).
pub fn known(ws: Ws, repo: &Path, id: &str) -> Known {
    ws.machines.known.with(|known| {
        known
            .get(&(repo.to_path_buf(), id.to_string()))
            .cloned()
            .unwrap_or_default()
    })
}

/// Whether machine `id` answered the last call (tracked); `None` before
/// it was asked.
pub fn reach(ws: Ws, id: &str) -> Option<Reach> {
    reach_of(ws.shell, id)
}

/// [`reach`], for a page that is no project's (tracked).
pub fn reach_of(shell: Shell, id: &str) -> Option<Reach> {
    shell.machine_reach.with(|reach| reach.get(id).cloned())
}

/// When machine `id` last answered, in Unix seconds (tracked).
pub fn seen(ws: Ws, id: &str) -> Option<i64> {
    ws.shell.machine_seen.with(|seen| seen.get(id).copied())
}

/// The machine picked in the Machines tab: the one picked, else the first
/// (tracked).
pub fn picked(ws: Ws) -> Option<Machine> {
    let picked = ws.machines.picked.get();
    ws.shell.machines.with(|all| {
        picked
            .and_then(|id| all.iter().find(|machine| machine.id == id))
            .or(all.first())
            .cloned()
    })
}

/// Each machine with commits the selected repository lacks, and how many
/// (tracked).
pub fn incoming(ws: Ws) -> Vec<(Machine, u32)> {
    let Some(repo) = ws.local_active().map(|repo| repo.path) else {
        return Vec::new();
    };
    let machines = ws.shell.machines.get();
    machines
        .into_iter()
        .filter_map(|machine| {
            let count = known(ws, &repo, &machine.id).incoming();
            (count > 0).then_some((machine, count))
        })
        .collect()
}

/// Whether a machine has commits another repository of the project lacks
/// than the selected one (tracked).
pub fn incoming_elsewhere(ws: Ws) -> bool {
    let chosen = ws.local_active().map(|repo| repo.path);
    let repos: Vec<PathBuf> = ws
        .repos
        .with(|repos| repos.iter().map(|repo| repo.path.clone()).collect());
    let ids: Vec<String> = ws
        .shell
        .machines
        .with(|all| all.iter().map(|machine| machine.id.clone()).collect());
    ws.machines.known.with(|known| {
        known.iter().any(|((repo, id), known)| {
            Some(repo) != chosen.as_ref()
                && repos.contains(repo)
                && ids.contains(id)
                && known.incoming() > 0
        })
    })
}

/// The icon a machine's system goes with.
pub fn os_icon(machine: &Machine) -> Icon {
    match (machine.os, machine.system.as_deref()) {
        (Some(RemoteOs::Windows), _) => Icon::Monitor,
        (_, Some("Darwin")) => Icon::Laptop,
        (_, Some(_)) => Icon::Server,
        _ => Icon::Monitor,
    }
}

/// "1 commit", "3 commits".
pub fn commits_words(count: u32) -> String {
    match count {
        1 => "1 commit".to_string(),
        n => format!("{n} commits"),
    }
}

/// "12s ago", "3m ago": how long ago `at` was, now being `now`.
pub fn ago(at: i64, now: i64) -> String {
    let age = (now - at).max(0);
    if age < 60 {
        return format!("{age}s ago");
    }
    relative_time(at, now)
}

/// This machine's name, as the network knows it: how another machine
/// would reach it over ssh, without a tailnet.
pub fn this_host() -> String {
    static HOST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOST.get_or_init(|| {
        // A Mac's `hostname` is often only its address on the network
        // (192.168.1.6); the name its local network knows it by is its
        // LocalHostName, under `.local`.
        let from_mac = || {
            if !cfg!(target_os = "macos") {
                return None;
            }
            std::process::Command::new("scutil")
                .args(["--get", "LocalHostName"])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .filter(|name| !name.is_empty())
                .map(|name| format!("{name}.local"))
        };
        if let Some(name) = from_mac() {
            return name;
        }
        let from_env = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .ok();
        let from_file = || {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|name| name.trim().to_string())
        };
        let from_command = || {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        from_env
            .or_else(from_file)
            .or_else(from_command)
            .filter(|name| !name.is_empty())
            .map(|name| name_from_target(&name))
            .unwrap_or_else(|| "this machine".to_string())
    })
    .clone()
}

/// The user signed in here, which ssh signs in as on another machine
/// unless told otherwise.
pub fn this_user() -> String {
    static USER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    USER.get_or_init(|| {
        std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_default()
    })
    .clone()
}

/// This machine's ssh destination, as another machine would give it: its
/// user, at its tailnet name when it has one (`me@mac`).
pub fn this_destination(ws: Ws) -> String {
    let host = ws.machines.here.get().unwrap_or_else(this_host);
    join_target(&this_user(), &host)
}

/// The user and the host of an ssh destination (`me@mac`, `ssh://me@mac:22`),
/// the user empty when it names none. A URL's scheme stays with the host.
pub fn split_target(target: &str) -> (String, String) {
    let target = target.trim();
    let (scheme, rest) = match target.strip_prefix("ssh://") {
        Some(rest) => ("ssh://", rest),
        None => ("", target),
    };
    // ssh takes the user up to the last `@` before the host.
    let end = rest.find('/').unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => (
            rest[..at].to_string(),
            format!("{scheme}{}", &rest[at + 1..]),
        ),
        None => (String::new(), target.to_string()),
    }
}

/// The ssh destination for `user` on `host` (as [`split_target`] splits
/// it): the host alone when no user is given. A user typed into the host
/// stays when `user` is empty, and gives way to it otherwise.
pub fn join_target(user: &str, host: &str) -> String {
    let (typed, host) = split_target(host);
    let user = match user.trim() {
        "" => typed,
        user => user.to_string(),
    };
    if user.is_empty() {
        return host;
    }
    match host.strip_prefix("ssh://") {
        Some(rest) => format!("ssh://{user}@{rest}"),
        None => format!("{user}@{host}"),
    }
}

/// What to call a machine reached at `target` when the user named it not:
/// its host, without the user, port or domain (an address stays whole).
pub fn name_from_target(target: &str) -> String {
    let target = target.trim();
    let rest = target.strip_prefix("ssh://").unwrap_or(target);
    let host = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    let host = host.split(['/', ':']).next().unwrap_or(host);
    if host.parse::<std::net::IpAddr>().is_ok()
        || host.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
    {
        return host.to_string();
    }
    host.split('.').next().unwrap_or(host).to_string()
}

// --- Reading --------------------------------------------------------------------

/// Starts keeping the tab's machines read: when the tab comes into view,
/// when another repository is selected (or the repositories are first
/// read, which a selection made before waits for), when a machine is
/// added, and on a slow timer, while the window has the focus. Made with
/// the tab.
pub fn follow(ws: Ws) {
    // Only a change of the path counts: every refresh reads the
    // repositories anew.
    let repo = computed(move || ws.anchor().map(|repo| repo.path));
    effect(move || {
        let shown = ws.on_screen.get();
        let repo = repo.get();
        let count = ws.shell.machines.with(Vec::len);
        if shown && repo.is_some() && count > 0 && ws.shell.focused.get_untracked() {
            untracked(|| probe(ws, How::default()));
        }
    });
    let ticks = stored(0u32);
    set_interval(CLOCK, move || {
        ws.machines.clock.set(machine::now());
        let tick = ticks.with(|ticks| {
            *ticks += 1;
            *ticks
        });
        if tick.is_multiple_of(PROBE_TICKS)
            && ws.on_screen.get_untracked()
            && ws.shell.focused.get_untracked()
        {
            probe(ws, How::default());
            if ws.is_remote_untracked() {
                ws.refresh_remote(false);
            }
        }
    });
}

/// Follows the window's focus: coming back to it asks the machines of the
/// tab that shows again.
pub fn watch_focus(shell: Shell) {
    let window = nsh_core::element::desktop::current_window();
    let last_remote = stored(0i64);
    window.on_focus_change(move |focused| {
        shell.focused.set(focused);
        if focused && let Some(ws) = shell.current() {
            probe(ws, How::default());
            if ws.is_remote_untracked() {
                let now = machine::now();
                let should = last_remote.with(|at| {
                    if now - *at >= FRESH {
                        *at = now;
                        true
                    } else {
                        false
                    }
                });
                if should {
                    ws.refresh_remote(false);
                }
            }
        }
    });
}

/// Asks every machine about the selected repository's copies.
pub fn probe(ws: Ws, how: How) {
    let ids: Vec<String> = ws
        .shell
        .machines
        .with_untracked(|all| all.iter().map(|machine| machine.id.clone()).collect());
    for id in ids {
        probe_machine(ws, &id, how);
    }
}

/// Asks machine `id` about its copy of the selected repository: connects
/// first if it never did, looks for its copies if they are not known, reads
/// the copy's state, fetches its commits when its HEAD is not here, and
/// counts the commits each side lacks.
pub fn probe_machine(ws: Ws, id: &str, how: How) {
    if let Some(repo) = untracked(|| ws.anchor()) {
        probe_machine_in(ws, &repo.path, id, how);
    }
}

/// [`probe_machine`] for the copy of `repo`, one of the tab's repositories
/// (after an action on it, the selection may have moved on).
pub fn probe_machine_in(ws: Ws, repo: &Path, id: &str, how: How) {
    let state = ws.machines;
    let Some(machine) = machine_of(ws.shell, id) else {
        return;
    };
    let key: Key = (repo.to_path_buf(), id.to_string());
    if state
        .probing
        .with_untracked(|probing| probing.contains(&key))
    {
        state.again.with(|again| {
            let next = again.entry(key).or_default();
            *next = next.and(how);
        });
        return;
    }
    let known = state
        .known
        .with_untracked(|known| known.get(&key).cloned())
        .unwrap_or_default();
    let now = machine::now();
    if !how.force && known.tried_at.is_some_and(|at| now - at < FRESH) {
        return;
    }
    if !how.force
        && ws
            .shell
            .machine_offline_at
            .with(|all| all.get(id).copied())
            .is_some_and(|at| now - at < OFFLINE_BACKOFF)
    {
        return;
    }
    let copies = if how.find {
        None
    } else {
        known
            .copies
            .clone()
            .or_else(|| ws.shell.read_store(|store| store.machine_copies(id, repo)))
    };
    let chosen = ws
        .shell
        .read_store(|store| store.chosen_copy(id, repo).map(str::to_string));
    let copy = known.copy.clone();
    state.probing.update(|probing| {
        probing.insert(key.clone());
    });
    let wanted = Wanted::of(ws.shell, repo);
    let asked = copy.clone();
    let force_find = how.find;
    ws.task(async move {
        let (learned, result) =
            blocking(move || read(&wanted, machine, copies, chosen, asked, force_find))
                .await
                .expect("background work panicked");
        if !forget_if_removed(ws.shell, &key.0, &key.1).await {
            apply(ws, &key, copy, learned, result);
        }
        state.probing.update(|probing| {
            probing.remove(&key);
        });
        // One asked for meanwhile runs now, if its repository still shows.
        let next = state.again.with(|again| again.remove(&key));
        if let Some(next) = next
            && untracked(|| ws.anchor()).is_some_and(|repo| repo.path == key.0)
        {
            probe_machine(ws, &key.1, next.and(How::FORCED));
        }
    });
}

/// Whether machine `id` was removed while something ran on it, deleting
/// then the refs a fetch of that run may have brought into `repo` after
/// the removal deleted the machine's.
async fn forget_if_removed(shell: Shell, repo: &Path, id: &str) -> bool {
    if machine_of(shell, id).is_some() {
        return false;
    }
    // A project that is not here has none.
    if project::is_remote(repo) {
        return true;
    }
    let (repo, id) = (repo.to_path_buf(), id.to_string());
    blocking(move || {
        let _ = fetch::remove_refs(&repo, &id, None);
    })
    .await
    .expect("background work panicked");
    true
}

/// The repository whose copies are looked for on a machine: one here, or
/// a project that is only on another machine, which is told by what was
/// learned of it there.
#[derive(Debug, Clone)]
pub(crate) struct Wanted {
    /// The repository here, or the project's address: what its copies are
    /// kept by.
    key: PathBuf,
    /// Where the project is, when it is not here, and what tells its
    /// copies.
    remote: Option<(RemoteProject, Identity)>,
}

impl Wanted {
    pub fn of(shell: Shell, repo: &Path) -> Self {
        Self {
            key: repo.to_path_buf(),
            remote: RemoteProject::parse(repo).map(|project| {
                let identity = shell.read_store(|store| store.remote_identity.get(repo).cloned());
                (project, identity.unwrap_or_default())
            }),
        }
    }

    /// The repository here; none for a project that is not.
    fn local(&self) -> Option<&Path> {
        self.remote.is_none().then_some(self.key.as_path())
    }

    /// Whether the project was added from `machine`: it is there, and
    /// nowhere it must be looked for.
    fn is_home(&self, machine: &Machine) -> bool {
        self.remote
            .as_ref()
            .is_some_and(|(project, _)| project.machine == machine.id)
    }

    fn identity(&self) -> machine::Result<Identity> {
        match &self.remote {
            Some((_, identity)) => Ok(identity.clone()),
            None => remote::identity(&self.key),
        }
    }
}

/// What one read of a machine found.
#[derive(Default)]
struct Read {
    copies: Vec<String>,
    /// What looking for the copies found, when they were looked for now:
    /// the copies, and the folders looked through.
    found: Option<(Vec<String>, Vec<String>)>,
    copy: Option<String>,
    status: Option<RemoteStatus>,
    apart: Option<Apart>,
    theirs: Vec<Commit>,
    ours: Vec<Commit>,
    /// Its commits were fetched now.
    fetched_now: bool,
    /// Its commits were ever fetched.
    fetched: bool,
    /// What tells the project's copies, read from the machine it is on.
    identity: Option<Identity>,
}

/// Reads machine `machine`'s copy of `repo`, off the engine's thread. What
/// connecting learned comes back even when what follows fails.
fn read(
    repo: &Wanted,
    mut machine: Machine,
    copies: Option<Vec<String>>,
    chosen: Option<String>,
    copy: Option<String>,
    force_find: bool,
) -> (Option<remote::Probe>, machine::Result<Read>) {
    let mut learned = None;
    if machine.git.is_none() {
        match remote::connect(&machine) {
            Ok(probe) => {
                machine.learn(&probe);
                let missing = probe.git.is_none();
                learned = Some(probe);
                if missing {
                    return (learned, Err(git_missing()));
                }
            }
            Err(err) => return (None, Err(err)),
        }
    }
    (
        learned,
        read_copy(repo, &machine, copies, chosen, copy, force_find),
    )
}

pub(super) fn git_missing() -> MachineError {
    MachineError {
        kind: ErrorKind::GitMissing,
        message: "git was not found on the machine's PATH or where package managers put it".into(),
    }
}

fn read_copy(
    wanted: &Wanted,
    machine: &Machine,
    copies: Option<Vec<String>>,
    chosen: Option<String>,
    copy: Option<String>,
    force_find: bool,
) -> machine::Result<Read> {
    let mut read = Read::default();
    let located = locate(wanted, machine, copies, chosen, force_find)?;
    read.copies = located.copies;
    read.found = located.found;
    read.copy = copy
        .filter(|copy| read.copies.contains(copy))
        .or_else(|| read.copies.first().cloned());
    let Some(copy) = read.copy.clone() else {
        return Ok(read);
    };
    let status = remote::status(machine, &copy)?;
    if let Some((_, identity)) = &wanted.remote
        && wanted.is_home(machine)
        && (force_find || identity.roots.is_empty())
    {
        read.identity = remote::find_repos_in(machine, std::slice::from_ref(&copy))
            .ok()
            .and_then(|found| found.repos.first().map(Identity::of));
    }
    // Only a repository here has commits to count against.
    let Some(repo) = wanted.local() else {
        read.status = Some(status);
        return Ok(read);
    };
    let head_ref = fetch::head_ref(&machine.id, &copy);
    read.fetched = has_commit(repo, &head_ref);
    // Their HEAD counts as it is when it is here already (fetched before,
    // or pushed to a remote both share); otherwise it is fetched.
    let theirs = match status.status.head.clone() {
        None => None,
        Some(head) if has_commit(repo, &head) => Some(head),
        Some(_) => match fetch::fetch(repo, machine, &copy, |_| {}) {
            // What was fetched, which may be newer than the state read
            // (the copy committed or amended meanwhile).
            Ok(()) => {
                read.fetched_now = true;
                read.fetched = true;
                Some(head_ref)
            }
            // What was fetched before still counts, marked as old.
            Err(_) if read.fetched => {
                read.apart = Some(Apart {
                    stale: true,
                    ..Apart::default()
                });
                Some(head_ref)
            }
            Err(_) => None,
        },
    };
    if let Some(theirs) = theirs
        && let Ok(divergence) = fetch::compare(repo, &theirs, "HEAD")
    {
        read.apart = Some(Apart {
            theirs: divergence.theirs,
            ours: divergence.ours,
            stale: read.apart.is_some_and(|apart| apart.stale),
        });
        read.theirs = fetch::their_commits(repo, &theirs, "HEAD", LISTED).unwrap_or_default();
        read.ours = fetch::our_commits(repo, &theirs, "HEAD", LISTED).unwrap_or_default();
    }
    read.status = Some(status);
    Ok(read)
}

/// Where a repository's copies on a machine are.
pub(crate) struct Located {
    /// The copies, the one the user chose first.
    pub copies: Vec<String>,
    /// When they were looked for now: the copies found (the one chosen
    /// left out unless found too), and the folders looked through.
    pub found: Option<(Vec<String>, Vec<String>)>,
}

/// The copies of `wanted` on `machine`: `known` (from earlier), else those
/// found by looking through its folders, which `force` does whatever is
/// known; `chosen`, the one the user chose, comes first, and is enough
/// without looking. A project added from this machine whose folder is gone
/// is where it was found instead.
/// Blocking: run on a background thread.
pub(crate) fn locate(
    wanted: &Wanted,
    machine: &Machine,
    known: Option<Vec<String>>,
    chosen: Option<String>,
    force: bool,
) -> machine::Result<Located> {
    let first = |mut copies: Vec<String>, chosen: Option<&String>| {
        if let Some(chosen) = chosen {
            copies.retain(|copy| copy != chosen);
            copies.insert(0, chosen.clone());
        }
        copies
    };
    if !force {
        if let Some(known) = known {
            return Ok(Located {
                copies: first(known, chosen.as_ref()),
                found: None,
            });
        }
        if chosen.is_some() {
            return Ok(Located {
                copies: first(Vec::new(), chosen.as_ref()),
                found: None,
            });
        }
    }
    let (found, searched) = find_copies(wanted, machine, force)?;
    let added_at = |path: &String| {
        wanted
            .remote
            .as_ref()
            .is_some_and(|(project, _)| project.machine == machine.id && project.path == *path)
    };
    let chosen =
        chosen.filter(|chosen| !added_at(chosen) || found.is_empty() || found.contains(chosen));
    Ok(Located {
        copies: first(found.clone(), chosen.as_ref()),
        found: Some((found, searched)),
    })
}

/// What a folder the user chose on a machine holds, for a repository here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// A copy of the repository: the folder, as the machine names it.
    Same(String),
    /// A repository, but no copy of this one: no remote or first commit
    /// in common.
    Other(String),
    /// No repository, but copies of the repository are inside it.
    Inside(Vec<String>),
    /// No copy of the repository anywhere in it; `others` repositories
    /// of other projects are.
    Nothing { others: usize },
}

/// What `folder` on `machine` holds, for `repo`: itself a copy of it, or
/// another repository, or copies inside it (three folders deep), or none.
/// A folder given as `~/…` is in the machine's home.
/// Blocking: run on a background thread.
pub(crate) fn check_folder(
    wanted: &Wanted,
    machine: &Machine,
    folder: &str,
) -> machine::Result<Verdict> {
    let identity = wanted.identity()?;
    let held = look_in(machine, folder)?;
    if let Some(itself) = held.itself {
        let same = !remote::matching(&identity, std::slice::from_ref(&itself)).is_empty();
        return Ok(if same {
            Verdict::Same(itself.path)
        } else {
            Verdict::Other(itself.path)
        });
    }
    let inside: Vec<String> = remote::matching(&identity, &held.inside)
        .into_iter()
        .map(|copy| copy.path.clone())
        .collect();
    Ok(if inside.is_empty() {
        Verdict::Nothing {
            others: held.inside.len(),
        }
    } else {
        Verdict::Inside(inside)
    })
}

/// The repositories a folder on a machine holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// The folder itself, when it is one.
    pub itself: Option<RemoteRepo>,
    /// Those in it, three folders deep, when it is not.
    pub inside: Vec<RemoteRepo>,
}

/// The repositories `folder` on `machine` holds. A folder given as `~/…`
/// is in the machine's home; one that is not there is an error.
/// Blocking: run on a background thread.
pub fn look_in(machine: &Machine, folder: &str) -> machine::Result<Held> {
    // Without a separator at its end, unless it is a top (`/`, `D:\`).
    let folder = folder.trim();
    let trimmed = folder.trim_end_matches(['/', '\\']);
    let folder = if trimmed.is_empty() || trimmed.ends_with(':') {
        folder.to_string()
    } else {
        trimmed.to_string()
    };
    let found = remote::find_repos_in(machine, std::slice::from_ref(&folder))?;
    let Some(looked) = found.searched.first().cloned() else {
        return Err(MachineError::new(
            ErrorKind::NoRepository,
            format!("There is no folder at {folder} on {}.", machine.name),
        ));
    };
    let windows = machine.os() == machine::RemoteOs::Windows;
    let same_path = |a: &str, b: &str| {
        let (a, b) = (
            a.trim_end_matches(['/', '\\']),
            b.trim_end_matches(['/', '\\']),
        );
        if windows {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    let itself = found
        .repos
        .iter()
        .find(|found| same_path(&found.path, &looked))
        .cloned();
    Ok(Held {
        inside: if itself.is_some() {
            Vec::new()
        } else {
            found.repos
        },
        itself,
    })
}

/// The copies of `wanted` on `machine`, the likeliest main one first: in a
/// folder of the same name, then the shortest path; and the folders looked
/// through.
pub(crate) fn find_copies(
    wanted: &Wanted,
    machine: &Machine,
    force: bool,
) -> machine::Result<(Vec<String>, Vec<String>)> {
    let found = remote::find_repos_cached(machine, force)?;
    let identity = wanted.identity()?;
    let name = crate::app::display_name(&wanted.key);
    let mut copies: Vec<String> = remote::matching(&identity, &found.repos)
        .into_iter()
        .map(|copy| copy.path.clone())
        .collect();
    let base = |path: &str| {
        path.trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_string()
    };
    copies.sort_by_key(|path| (base(path) != name, path.len(), path.clone()));
    Ok((copies, found.searched))
}

/// Whether `rev` names a commit this repository has.
fn has_commit(repo: &Path, rev: &str) -> bool {
    git::run(
        repo,
        &["rev-parse", "-q", "--verify", &format!("{rev}^{{commit}}")],
    )
    .is_ok()
}

/// Takes in what a read found, on the engine's thread. `asked` is the copy
/// that was shown when the read started: one picked since stays, and is
/// read next.
fn apply(
    ws: Ws,
    key: &Key,
    asked: Option<String>,
    learned: Option<remote::Probe>,
    result: machine::Result<Read>,
) {
    let (repo, id) = key;
    let now = machine::now();
    let state = ws.machines;
    let answered = match &result {
        Ok(_) => true,
        Err(err) => !matches!(err.kind, ErrorKind::Offline),
    };
    let found = result.as_ref().ok().and_then(|read| read.found.clone());
    let searched = found.as_ref().map(|(copies, _)| copies.clone());
    if learned.is_some() || answered || searched.is_some() {
        ws.shell.update_store(|store| {
            if let Some(probe) = &learned
                && let Some(machine) = store.machine_mut(id)
            {
                machine.learn(probe);
            }
            if answered && store.machine(id).is_some() {
                store.saw_machine(id, now);
            }
            if let Some(copies) = searched {
                store.set_machine_copies(id, repo, copies);
            }
            if let Ok(read) = &result
                && let Some(identity) = read.identity.clone()
                && store.projects.contains(repo)
            {
                store.remote_identity.insert(repo.clone(), identity);
            }
            // For the New Tab page, which never asks a machine.
            if store.machine(id).is_some() {
                match &result {
                    Ok(read) => store.set_machine_waiting(
                        id,
                        repo,
                        read.apart.map(|apart| Waiting {
                            incoming: apart.theirs,
                            changed: read
                                .status
                                .as_ref()
                                .map_or(0, |status| status.status.entries.len() as u32),
                            at: now,
                        }),
                    ),
                    Err(err) if err.kind == ErrorKind::NoRepository => {
                        store.set_machine_waiting(id, repo, None)
                    }
                    Err(_) => {}
                }
            }
        });
    }
    note_reach(ws.shell, id, result.as_ref().err());
    state.known.update(|known| {
        let entry = known.entry(key.clone()).or_default();
        entry.tried_at = Some(now);
        match result {
            Ok(read) if entry.copy != asked => {
                entry.copies = Some(read.copies);
                if let Some((_, folders)) = read.found {
                    entry.searched = Some(folders);
                }
            }
            Ok(read) => {
                entry.copies = Some(read.copies);
                if let Some((_, folders)) = read.found {
                    entry.searched = Some(folders);
                }
                entry.copy = read.copy;
                entry.status = read.status;
                entry.apart = read.apart;
                entry.theirs = read.theirs;
                entry.ours = read.ours;
                entry.fetched = read.fetched;
                if read.fetched_now {
                    entry.fetched_at = Some(now);
                }
                entry.read_at = Some(now);
                entry.error = None;
            }
            Err(err) if answered && !concerns_machine(&err) => {
                // A copy gone has nothing to pull or count any more.
                if err.kind == ErrorKind::NoRepository {
                    entry.status = None;
                    entry.apart = None;
                    entry.theirs.clear();
                    entry.ours.clear();
                }
                entry.error = Some(err);
            }
            Err(_) => {}
        }
    });
}

/// Notes how machine `id` answered, for every tab: `err` is why a call to
/// it failed, if it did.
pub fn note_reach(shell: Shell, id: &str, err: Option<&MachineError>) {
    let reach = match err {
        Some(err) if err.kind == ErrorKind::Offline => Reach::Offline,
        Some(err) if concerns_machine(err) => Reach::Failed(err.clone()),
        _ => Reach::Online,
    };
    shell.machine_offline_at.with(|all| match &reach {
        Reach::Offline => {
            all.insert(id.to_string(), machine::now());
        }
        _ => {
            all.remove(id);
        }
    });
    if shell
        .machine_reach
        .with_untracked(|all| all.get(id) != Some(&reach))
    {
        shell.machine_reach.update(|all| {
            all.insert(id.to_string(), reach);
        });
    }
}

/// Whether `err` concerns the whole machine, not one copy.
fn concerns_machine(err: &MachineError) -> bool {
    matches!(
        err.kind,
        ErrorKind::Offline | ErrorKind::Auth | ErrorKind::HostKey | ErrorKind::GitMissing
    )
}

/// Counts again how far each machine's copy of `repos` and this repository
/// are apart, these repositories' HEADs having moved here (a commit, a
/// pull, another branch checked out). Against the commits fetched already:
/// no machine is asked, so the counts of one that is offline come right
/// too. A copy being read is left to that read.
pub fn recount(ws: Ws, repos: Vec<PathBuf>) {
    let state = ws.machines;
    let probing = state.probing.get_untracked();
    let ids: Vec<String> = ws
        .shell
        .machines
        .with_untracked(|all| all.iter().map(|machine| machine.id.clone()).collect());
    // Each copy, and where its HEAD may be here: its commit, else the ref
    // it was fetched into.
    let jobs: Vec<(Key, String, String)> = state.known.with_untracked(|known| {
        known
            .iter()
            .filter(|(key, known)| {
                repos.contains(&key.0)
                    && ids.contains(&key.1)
                    && !probing.contains(key)
                    && known.apart.is_some()
            })
            .filter_map(|(key, known)| {
                let head = known.status.as_ref()?.status.head.clone()?;
                let copy = known.copy.as_deref()?;
                Some((key.clone(), head, fetch::head_ref(&key.1, copy)))
            })
            .collect()
    });
    if jobs.is_empty() {
        return;
    }
    ws.task(async move {
        let counted = blocking(move || {
            jobs.into_iter()
                .filter_map(|(key, head, fetched)| {
                    let theirs = [head.as_str(), fetched.as_str()]
                        .into_iter()
                        .find(|rev| has_commit(&key.0, rev))?
                        .to_string();
                    let apart = fetch::compare(&key.0, &theirs, "HEAD").ok()?;
                    let theirs_listed =
                        fetch::their_commits(&key.0, &theirs, "HEAD", LISTED).unwrap_or_default();
                    let ours_listed =
                        fetch::our_commits(&key.0, &theirs, "HEAD", LISTED).unwrap_or_default();
                    Some((key, head, apart, theirs_listed, ours_listed))
                })
                .collect::<Vec<_>>()
        })
        .await
        .expect("background work panicked");
        let probing = state.probing.get_untracked();
        let mut waiting = Vec::new();
        state.known.update(|known| {
            for (key, head, apart, theirs, ours) in counted {
                let Some(entry) = known.get_mut(&key) else {
                    continue;
                };
                // Read again meanwhile: that read counted.
                let same = entry
                    .status
                    .as_ref()
                    .is_some_and(|status| status.status.head.as_ref() == Some(&head));
                if !same || probing.contains(&key) {
                    continue;
                }
                let stale = entry.apart.is_some_and(|apart| apart.stale);
                entry.apart = Some(Apart {
                    theirs: apart.theirs,
                    ours: apart.ours,
                    stale,
                });
                entry.theirs = theirs;
                entry.ours = ours;
                waiting.push((key, apart.theirs, entry.changes().len() as u32));
            }
        });
        if waiting.is_empty() {
            return;
        }
        let now = machine::now();
        ws.shell.update_store(|store| {
            for ((repo, id), incoming, changed) in waiting {
                if store.machine(&id).is_none() {
                    continue;
                }
                let at = store
                    .machine_waiting
                    .get(&id)
                    .and_then(|all| all.get(&repo))
                    .map_or(now, |waiting| waiting.at);
                store.set_machine_waiting(
                    &id,
                    &repo,
                    Some(Waiting {
                        incoming,
                        changed,
                        at,
                    }),
                );
            }
        });
    });
}

/// Shows copy `copy` of machine `id`, one of those found, in place of the
/// one shown, remembered as the user's choice, and reads it.
pub fn pick_copy(ws: Ws, id: &str, copy: String) {
    let Some(repo) = untracked(|| ws.anchor()) else {
        return;
    };
    choose_copy(ws, id, &repo.path, copy);
}

/// Remembers `copy` as machine `id`'s copy of `repo`, the user's choice,
/// which no search changes: every tab shows it, and this one reads it.
pub fn choose_copy(ws: Ws, id: &str, repo: &Path, copy: String) {
    ws.shell
        .update_store(|store| store.set_chosen_copy(id, repo, Some(copy.clone())));
    let key: Key = (repo.to_path_buf(), id.to_string());
    for tab in ws.shell.workspaces() {
        tab.machines.known.update(|known| {
            let Some(entry) = known.get_mut(&key) else {
                return;
            };
            let mut copies = entry.copies.take().unwrap_or_default();
            copies.retain(|known| *known != copy);
            copies.insert(0, copy.clone());
            entry.copies = Some(copies);
            if entry.copy.as_ref() != Some(&copy) {
                show_copy(entry, copy.clone());
            }
        });
        if tab.active_machine.get_untracked().as_deref() == Some(id)
            && untracked(|| tab.anchor()).is_some_and(|shown| shown.path == repo)
        {
            let shown = tab
                .remote_copy
                .with_untracked(|all| all.get(&(id.to_string(), repo.to_path_buf())).cloned());
            if shown.as_ref() == Some(&copy) {
                // There again, perhaps, after it was gone.
                tab.refresh_remote(false);
            } else {
                tab.set_remote_copy(copy.clone());
            }
        }
    }
    probe_machine_in(ws, repo, id, How::FORCED);
}

/// Shows `copy` in `entry` in place of the copy shown, nothing of which
/// holds for it.
fn show_copy(entry: &mut Known, copy: String) {
    entry.copy = Some(copy);
    entry.status = None;
    entry.apart = None;
    entry.theirs.clear();
    entry.ours.clear();
    entry.read_at = None;
    entry.error = None;
}

/// The copy of `repo` the user chose on machine `id` (tracked: the store
/// is read again as it changes).
pub fn chosen_copy(ws: Ws, repo: &Path, id: &str) -> Option<String> {
    ws.shell
        .machine_chosen
        .with(|chosen| chosen.get(id).and_then(|all| all.get(repo)).cloned())
}

/// Forgets the copy of `repo` the user chose on machine `id`, and looks
/// for the repository's copies there again.
pub fn forget_choice(ws: Ws, id: &str, repo: &Path) {
    ws.shell
        .update_store(|store| store.set_chosen_copy(id, repo, None));
    let key: Key = (repo.to_path_buf(), id.to_string());
    for tab in ws.shell.workspaces() {
        tab.machines.known.update(|known| {
            if let Some(entry) = known.get_mut(&key) {
                entry.copies = None;
                show_copy(entry, String::new());
                entry.copy = None;
            }
        });
    }
    probe_machine_in(
        ws,
        repo,
        id,
        How {
            force: true,
            find: true,
        },
    );
}

/// Opens the dialog that edits machine `id`: its name, where it is
/// reached, and where its repositories are looked for, the field the
/// keyboard starts in when `folders_first`.
pub fn edit_machine(ws: Ws, id: &str, folders_first: bool) {
    ws.dialog.set(Some(Dialog::EditMachine {
        id: id.to_string(),
        folders_first,
    }));
}

/// Opens the dialog that chooses the folder of `repo`'s copy on machine
/// `id`.
pub fn choose_folder(ws: Ws, id: &str, repo: &Path) {
    ws.dialog.set(Some(Dialog::ChooseCopy {
        id: id.to_string(),
        repo: repo.to_path_buf(),
    }));
}

/// Saves machine `id` as edited: called `name` (its host when empty),
/// reached at `target`, its repositories looked for in `roots` (its
/// default places when none). A new destination is connected to first, and
/// kept only once it answers. What was known of the machine stays: its
/// commits fetched, the copies chosen; those found are looked for again
/// when the folders changed.
pub async fn save_machine(
    shell: Shell,
    id: String,
    name: String,
    target: String,
    roots: Vec<String>,
) -> Result<(), MachineError> {
    let Some(old) = machine_of(shell, &id) else {
        return Err(MachineError::new(
            ErrorKind::Other,
            "This machine was removed.",
        ));
    };
    let target = target.trim().to_string();
    let name = match name.trim() {
        "" => name_from_target(&target),
        name => name.to_string(),
    };
    if shell.machines.with_untracked(|all| {
        all.iter()
            .any(|machine| machine.id != id && (machine.target == target || machine.name == name))
    }) {
        return Err(MachineError::new(
            ErrorKind::Other,
            format!("Another machine is called {name}, or reached at {target}."),
        ));
    }
    let moved = target != old.target;
    let probe = if moved {
        let mut asked = old.clone();
        asked.target = target.clone();
        Some(
            blocking(move || {
                crate::machine::ssh::check_target(&asked.target)?;
                remote::connect(&asked)
            })
            .await
            .expect("background work panicked")?,
        )
    } else {
        None
    };
    let refolded = roots != old.roots;
    shell.update_store(|store| {
        if let Some(machine) = store.machine_mut(&id) {
            machine.name = name.clone();
            machine.target = target.clone();
            machine.roots = roots.clone();
            if let Some(probe) = &probe {
                machine.learn(probe);
            }
        }
        if refolded {
            store.forget_found_copies(&id);
        }
        if moved {
            store.saw_machine(&id, machine::now());
        }
    });
    if moved {
        shell.machine_offline_at.with(|all| {
            all.remove(&id);
        });
        shell.machine_reach.update(|reach| {
            reach.remove(&id);
        });
    }
    if moved || refolded {
        // The New Tab page looks through it again.
        shell.listings.update(|all| {
            all.remove(&id);
        });
        for tab in shell.workspaces() {
            tab.machines.known.update(|known| {
                for ((_, of), entry) in known.iter_mut() {
                    if *of != id {
                        continue;
                    }
                    if refolded {
                        entry.copies = None;
                        entry.searched = None;
                    }
                    entry.tried_at = None;
                }
            });
            probe_machine(
                tab,
                &id,
                How {
                    force: true,
                    find: refolded,
                },
            );
            if tab.active_machine.get_untracked().as_deref() == Some(id.as_str()) {
                tab.refresh_remote(refolded);
            }
        }
    }
    Ok(())
}

/// Reads the suggestions for machines to add, once per tab.
pub fn load_candidates(ws: Ws) {
    if ws.machines.candidates.with_untracked(Option::is_some) {
        return;
    }
    ws.machines.candidates.set(Some(Vec::new()));
    ws.task(async move {
        let found = blocking(crate::machine::discover::candidates)
            .await
            .expect("background work panicked");
        ws.machines.candidates.set(Some(found.candidates));
        ws.machines.here.set(found.here);
    });
}

// --- Acting --------------------------------------------------------------------

/// What a flow on a machine needs, read before it starts.
struct Target {
    repo: PathBuf,
    machine: Machine,
    copy: String,
    known: Known,
    /// This repository's branch.
    branch: Option<String>,
}

fn target(ws: Ws, id: &str) -> Option<Target> {
    let repo = untracked(|| ws.local_active())?;
    target_in(ws, &repo.path, id)
}

/// [`target`] for `repo`, one of the tab's repositories.
fn target_in(ws: Ws, repo: &Path, id: &str) -> Option<Target> {
    let repo = ws
        .repos
        .with_untracked(|repos| repos.iter().find(|r| r.path == repo).cloned())?;
    let machine = machine_of(ws.shell, id)?;
    let known = untracked(|| known(ws, &repo.path, id));
    let Some(copy) = known.copy.clone() else {
        ws.error.set(Some(
            format!("No copy of {} was found on {}.", repo.name, machine.name).into(),
        ));
        return None;
    };
    Some(Target {
        repo: repo.path.clone(),
        machine,
        copy,
        known,
        branch: repo.status.branch.clone(),
    })
}

/// Runs `work` off the engine's thread as `repo`'s sync, said as `verb` in
/// the bar with git's progress; `None` when the repository is busy.
async fn as_sync<R: Send + 'static>(
    ws: Ws,
    repo: &Path,
    kind: SyncKind,
    verb: String,
    work: impl FnOnce(&dyn Fn(git::Progress)) -> R + Send + 'static,
) -> Option<R> {
    if !ws.start_sync(repo, kind, verb) {
        return None;
    }
    let (sender, steps) = async_channel::unbounded::<git::Progress>();
    let running = blocking(move || {
        let progress = move |step| {
            sender.send_blocking(step).ok();
        };
        work(&progress)
    });
    // The steps end when the work does.
    while let Ok(step) = steps.recv().await {
        ws.sync_progressed(repo, step);
    }
    let result = running.await.expect("background work panicked");
    ws.finish_sync(repo);
    Some(result)
}

/// Pulls machine `id`'s commits into the selected repository: fetches them
/// and fast-forwards this branch when it can; asks what to do when the two
/// have both moved on, or are on different branches. Never merges on its
/// own.
pub fn pull(ws: Ws, id: String) {
    if let Some(repo) = untracked(|| ws.local_active()) {
        pull_in(ws, repo.path, id);
    }
}

/// [`pull`] into `repo`, one of the tab's repositories.
pub fn pull_in(ws: Ws, repo: PathBuf, id: String) {
    let Some(target) = target_in(ws, &repo, &id) else {
        return;
    };
    ws.task(async move {
        if !ws.settle_unsaved_in(&target.repo).await {
            return;
        }
        let name = target.machine.name.clone();
        let (repo, machine, copy) = (
            target.repo.clone(),
            target.machine.clone(),
            target.copy.clone(),
        );
        let result = as_sync(
            ws,
            &target.repo,
            SyncKind::Pull,
            format!("Pulling from {name}…"),
            move |progress| {
                // The branch it is on now, not as last read.
                let status = remote::status(&machine, &copy)?;
                let branch = status.status.branch;
                fetch::pull(&repo, &machine, &copy, branch.as_deref(), progress)
            },
        )
        .await;
        let Some(result) = result else {
            return;
        };
        if forget_if_removed(ws.shell, &target.repo, &id).await {
            return;
        }
        ws.refresh_repo(&target.repo);
        match result {
            Ok(outcome) => {
                ws.error.set(None);
                after_pull(ws, &target, outcome).await;
            }
            Err(err) => show_error(ws, &target.machine, &err),
        }
        probe_machine_in(ws, &target.repo, &id, How::FORCED);
    });
}

async fn after_pull(ws: Ws, target: &Target, outcome: PullOutcome) {
    let name = &target.machine.name;
    match outcome {
        PullOutcome::FastForwarded { commits } => {
            ws.toasts.push(ws.about(
                &target.repo,
                format!("Pulled {} from {name}", commits_words(commits)),
            ));
        }
        PullOutcome::UpToDate { ours: 0 } => {
            ws.toasts
                .push(ws.about(&target.repo, format!("Up to date with {name}")));
        }
        PullOutcome::UpToDate { ours } => {
            ws.toasts.push(ws.about(
                &target.repo,
                format!(
                    "{name} has nothing new; {} here aren't on {name}",
                    commits_words(ours)
                ),
            ));
        }
        PullOutcome::Diverged {
            branch,
            ours,
            theirs,
        } => {
            let merge = format!("Merge into {branch}");
            let title = format!("{branch} here and on {name} have both moved on");
            let detail = format!(
                "{name} has {} this branch lacks, and this branch has {} {name} lacks. \
                 {name}'s commits are fetched; nothing was merged.\n\n\
                 Merging makes a merge commit here, which {name} gets when it pulls.",
                commits_words(theirs),
                commits_words(ours),
            );
            let answer = choose(title, detail, &[merge.as_str(), "Keep Them Fetched"]).await;
            if answer.as_deref() == Some(merge.as_str()) {
                merge_theirs(ws, target, branch).await;
            }
        }
        PullOutcome::DifferentBranch {
            ours: Some(ours),
            theirs: Some(theirs),
        } => {
            let check_out = format!("Check Out {theirs} Here");
            let title = format!("{name} is on {theirs}, not {ours}");
            let detail = format!(
                "Its commits are fetched; nothing was merged into {ours}.\n\n\
                 Check out {theirs} here to take them up, or keep them fetched and \
                 look at them in Machines."
            );
            let answer = choose(title, detail, &[check_out.as_str(), "Keep Them Fetched"]).await;
            if answer.as_deref() == Some(check_out.as_str()) {
                check_out_theirs(ws, target, theirs).await;
            }
        }
        PullOutcome::DifferentBranch { ours, theirs } => {
            let detail = match (ours, theirs) {
                (_, None) => format!(
                    "{name}'s copy has a detached HEAD, so there is no branch to pull. \
                     Its commits are fetched; check out a branch on {name} to pull it."
                ),
                _ => "HEAD is detached here: check out a branch to pull into. \
                      The machine's commits are fetched."
                    .to_string(),
            };
            tell(format!("Nothing was pulled from {name}"), detail).await;
        }
    }
}

/// Merges the copy's `branch`, fetched, into the same branch here, with a
/// message that names the machine: as the repository's sync, and only if
/// that branch is still the one checked out (the user may have switched
/// while being asked).
async fn merge_theirs(ws: Ws, target: &Target, branch: String) {
    if !ws.settle_unsaved_in(&target.repo).await {
        return;
    }
    let name = target.machine.name.clone();
    let their_ref = fetch::branch_ref(&target.machine.id, &target.copy, &branch);
    let message = format!("Merge branch '{branch}' of {name}");
    let (repo, ours) = (target.repo.clone(), branch.clone());
    let result = as_sync(
        ws,
        &target.repo,
        SyncKind::Pull,
        format!("Merging {name}'s {branch}…"),
        move |_| -> machine::Result<git::merge::Outcome> {
            fetch::check_branch(&repo, &ours)?;
            Ok(git::merge::merge_with_message(
                &repo,
                &their_ref,
                Some(&message),
            )?)
        },
    )
    .await;
    let Some(result) = result else {
        ws.error.set(Some(
            ws.about(
                &target.repo,
                "The repository is busy syncing: nothing was merged.",
            )
            .into(),
        ));
        return;
    };
    use git::merge::Outcome;
    match result {
        Ok(Outcome::Conflicts) => {
            ws.set_tab(Tab::Changes);
            ws.error.set(Some(
                ws.about(
                    &target.repo,
                    format!(
                        "Merging {name}'s {branch} into {branch} stopped on conflicts: resolve them in Changes."
                    ),
                )
                .into(),
            ));
        }
        Ok(_) => ws.toasts.push(ws.about(
            &target.repo,
            format!("Merged {name}'s {branch} into {branch}"),
        )),
        Err(err) => ws
            .error
            .set(Some(ws.about(&target.repo, err.message).into())),
    }
    ws.refresh_repo(&target.repo);
}

/// How checking out a machine's branch here went.
enum CheckedOut {
    /// At the machine's commit: made from it, or moved forward to it.
    AsTheirs,
    /// The branch here has commits the machine's lacks, so it stayed.
    Ahead,
}

/// Checks out the copy's branch here, as the repository's sync: made from
/// the fetched commits (tracking nothing) when this repository has no such
/// branch, else fast-forwarded to them when it can be.
async fn check_out_theirs(ws: Ws, target: &Target, theirs: String) {
    if !ws.settle_unsaved_in(&target.repo).await {
        return;
    }
    let name = target.machine.name.clone();
    let their_ref = fetch::branch_ref(&target.machine.id, &target.copy, &theirs);
    let (repo, branch) = (target.repo.clone(), theirs.clone());
    let result = as_sync(
        ws,
        &target.repo,
        SyncKind::Pull,
        format!("Checking out {theirs} from {name}…"),
        move |_| -> git::Result<CheckedOut> {
            let exists = git::run(
                &repo,
                &[
                    "rev-parse",
                    "-q",
                    "--verify",
                    &format!("refs/heads/{branch}"),
                ],
            )
            .is_ok();
            if !exists {
                // Not tracking the machine's ref, whatever
                // `branch.autoSetupMerge` says.
                git::run(
                    &repo,
                    &["switch", "-q", "--no-track", "-c", &branch, &their_ref],
                )?;
                return Ok(CheckedOut::AsTheirs);
            }
            git::branch::switch(&repo, &branch)?;
            let behind = git::run(&repo, &["merge-base", "--is-ancestor", "HEAD", &their_ref]);
            if behind.is_err() {
                return Ok(CheckedOut::Ahead);
            }
            // What stops it now (a file changed here that it changes too)
            // is git's to say.
            git::run(&repo, &["merge", "--ff-only", "-q", &their_ref])?;
            Ok(CheckedOut::AsTheirs)
        },
    )
    .await;
    let Some(result) = result else {
        ws.error.set(Some(
            ws.about(
                &target.repo,
                "The repository is busy syncing: nothing was checked out.",
            )
            .into(),
        ));
        return;
    };
    match result {
        Ok(CheckedOut::AsTheirs) => ws.toasts.push(ws.about(
            &target.repo,
            format!("Checked out {theirs} as it is on {name}"),
        )),
        Ok(CheckedOut::Ahead) => ws.error.set(Some(
            ws.about(
                &target.repo,
                format!(
                    "Checked out {theirs}. It has commits {name} lacks, so it could not move to {name}'s: pull again to merge."
                ),
            )
            .into(),
        )),
        Err(err) => ws
            .error
            .set(Some(ws.about(&target.repo, err.message).into())),
    }
    ws.refresh();
}

/// Has machine `id` push its branch to its own remote, then pulls here
/// from this repository's remote, after asking: it acts on another
/// machine. When the machine cannot push, offers pulling straight from it.
pub fn push_then_pull(ws: Ws, id: String) {
    let Some(target) = target(ws, &id) else {
        return;
    };
    let has_remote = untracked(|| ws.local_active()).is_some_and(|repo| !repo.remotes.is_empty());
    if !has_remote {
        ws.error.set(Some(
            "This repository has no remote to pull from: pull from the machine directly.".into(),
        ));
        return;
    }
    ws.task(async move {
        let name = target.machine.name.clone();
        let their_branch = target
            .known
            .branch()
            .unwrap_or_else(|| "its branch".to_string());
        let ours = target
            .branch
            .clone()
            .unwrap_or_else(|| "this branch".to_string());
        let detail = format!(
            "{name} pushes {their_branch} to its own remote, signing in as it does there. \
             Then this repository pulls {ours} from its remote, fast-forward only."
        );
        let asked = confirm(
            format!("Push on {name}, then pull here?"),
            detail,
            "Push and Pull",
            false,
        )
        .await;
        if !asked {
            return;
        }
        let (machine, copy) = (target.machine.clone(), target.copy.clone());
        let result = as_sync(
            ws,
            &target.repo,
            SyncKind::Push,
            format!("Pushing on {name}…"),
            move |_| remote::push(&machine, &copy),
        )
        .await;
        let Some(result) = result else {
            return;
        };
        let failed = match result {
            Ok(()) => {
                ws.toasts.push(format!("{name} pushed {their_branch}"));
                pull_from_remote(ws, &target).await.err()
            }
            Err(err) => {
                let (title, detail) = explain(&target.machine, &err, Some(&target.copy));
                Some((
                    format!("{name} couldn't push: {title}"),
                    format!("{detail}\n\n{}", err.message),
                ))
            }
        };
        let Some((title, detail)) = failed else {
            probe_machine_in(ws, &target.repo, &id, How::FORCED);
            return;
        };
        let directly = format!("Pull from {name} Directly");
        let answer = choose(title, detail, &[directly.as_str()]).await;
        if answer.is_some() {
            pull_in(ws, target.repo.clone(), id.clone());
        } else {
            probe_machine_in(ws, &target.repo, &id, How::FORCED);
        }
    });
}

/// Pulls `target`'s repository from its remote, once its machine pushed:
/// as any pull when the branch tracks one; else (a branch never published
/// from here) the branch the remote has of that name becomes its upstream
/// first, the machine having published it. Why it could not, as a title
/// and a detail for a dialog offering to pull from the machine instead.
async fn pull_from_remote(ws: Ws, target: &Target) -> Result<(), (String, String)> {
    let Some(repo) = ws
        .repos
        .with_untracked(|repos| repos.iter().find(|r| r.path == target.repo).cloned())
    else {
        return Ok(());
    };
    let name = target.machine.name.clone();
    let branch = repo.status.branch.clone();
    let remote = repo.push_remote().map(|remote| remote.name.clone());
    let (Some(branch), Some(remote), None) = (branch, remote, &repo.status.upstream) else {
        ws.sync_local_repo(&target.repo, SyncKind::Pull);
        // Done once the pull here is.
        while untracked(|| ws.local_sync_state(&target.repo)).is_some() {
            timer(Duration::from_millis(100)).await;
        }
        return Ok(());
    };
    let path = target.repo.clone();
    let (tracked, upstream) = (branch.clone(), format!("{remote}/{branch}"));
    let result = as_sync(
        ws,
        &target.repo,
        SyncKind::Pull,
        format!("Pulling {branch} from {remote}…"),
        move |_| -> Result<bool, git::GitError> {
            git::run(&path, &["fetch", "-q", "--prune", &remote])?;
            let there = git::run(
                &path,
                &[
                    "rev-parse",
                    "-q",
                    "--verify",
                    &format!("refs/remotes/{upstream}"),
                ],
            );
            if there.is_err() {
                return Ok(false);
            }
            git::run(
                &path,
                &["branch", &format!("--set-upstream-to={upstream}"), &tracked],
            )?;
            git::run(&path, &["merge", "--ff-only", "-q", &upstream])?;
            Ok(true)
        },
    )
    .await;
    ws.refresh_repo(&target.repo);
    match result {
        None => Ok(()),
        Some(Ok(true)) => {
            ws.error.set(None);
            ws.fetched_now(&target.repo);
            ws.toasts
                .push(ws.about(&target.repo, format!("Pulled {branch}")));
            Ok(())
        }
        Some(Ok(false)) => Err((
            format!("{branch} isn't on this repository's remote"),
            format!(
                "{branch} was never published from here, and its remote has no {branch} \
                 for it to follow, so nothing was pulled. {name} pushed a branch of \
                 another name, or to another remote."
            ),
        )),
        Some(Err(err)) => Err((format!("Couldn't pull {branch} here"), err.message)),
    }
}

/// Fetches machine `id`'s commits without touching this branch.
pub fn fetch_only(ws: Ws, id: String) {
    let Some(target) = target(ws, &id) else {
        return;
    };
    ws.task(async move {
        let name = target.machine.name.clone();
        let (repo, machine, copy) = (
            target.repo.clone(),
            target.machine.clone(),
            target.copy.clone(),
        );
        let result = as_sync(
            ws,
            &target.repo,
            SyncKind::Fetch,
            format!("Fetching from {name}…"),
            move |progress| fetch::fetch(&repo, &machine, &copy, progress),
        )
        .await;
        let Some(result) = result else {
            return;
        };
        if forget_if_removed(ws.shell, &target.repo, &id).await {
            return;
        }
        match result {
            Ok(()) => {
                ws.machines.known.update(|known| {
                    let entry = known.entry((target.repo.clone(), id.clone())).or_default();
                    entry.fetched_at = Some(machine::now());
                    entry.fetched = true;
                });
                ws.toasts
                    .push(ws.about(&target.repo, format!("Fetched from {name}")));
            }
            Err(err) => show_error(ws, &target.machine, &err),
        }
        probe_machine_in(ws, &target.repo, &id, How::FORCED);
    });
}

/// Looks through machine `id` for the repository's copies again.
pub fn look_again(ws: Ws, id: &str) {
    probe_machine(
        ws,
        id,
        How {
            force: true,
            find: true,
        },
    );
}

/// Asks machine `id` again, with `git` as its git when given (none: learn
/// it by connecting again).
pub fn retry(ws: Ws, id: &str, git: Option<String>) {
    let relearn = matches!(
        untracked(|| reach(ws, id)),
        Some(Reach::Failed(MachineError {
            kind: ErrorKind::GitMissing,
            ..
        }))
    );
    if git.is_some() || relearn {
        ws.shell.update_store(|store| {
            if let Some(machine) = store.machine_mut(id) {
                machine.git = git.clone();
            }
        });
    }
    probe_machine(ws, id, How::FORCED);
    if ws.active_machine.get_untracked().as_deref() == Some(id) {
        ws.refresh_remote(false);
    }
}

/// Forgets machine `id` once the user confirms, with the commits fetched
/// from it into the open projects' repositories. The projects that are
/// only on it leave the list, which the user is told first.
pub fn remove(shell: Shell, id: String) {
    let Some(machine) = machine_of(shell, &id) else {
        return;
    };
    shell.task(async move {
        let only_there = shell.read_store(|store| store.projects_on(&id));
        let mut detail = format!(
            "RevDelta forgets {} and deletes the commits it fetched from it. Nothing on {} changes.",
            machine.name, machine.name
        );
        if !only_there.is_empty() {
            let names: Vec<String> = only_there
                .iter()
                .map(|project| crate::app::display_name(project))
                .collect();
            detail.push_str(&format!(
                "\n\n{} only there, and {} your projects: {}.",
                if names.len() == 1 {
                    "This project is"
                } else {
                    "These projects are"
                },
                if names.len() == 1 { "leaves" } else { "leave" },
                names.join(", ")
            ));
        }
        let asked = confirm(
            format!("Remove {}?", machine.name),
            detail,
            "Remove Machine",
            true,
        )
        .await;
        if !asked || !shell.close_projects(&only_there).await {
            return;
        }
        let mut repos: HashSet<PathBuf> = shell.read_store(|store| {
            store
                .machine_repos
                .get(&id)
                .map(|copies| copies.keys().cloned().collect())
                .unwrap_or_default()
        });
        for tab in shell.workspaces() {
            tab.repos.with_untracked(|all| {
                repos.extend(all.iter().map(|repo| repo.path.clone()));
            });
        }
        shell.update_store(|store| store.remove_machine(&id));
        let gone = id.clone();
        blocking(move || {
            for repo in repos.iter().filter(|repo| repo.is_dir()) {
                let _ = fetch::remove_refs(repo, &gone, None);
            }
        })
        .await
        .expect("background work panicked");
        shell.machine_offline_at.with(|all| {
            all.remove(&id);
        });
        shell.machine_reach.update(|reach| {
            reach.remove(&id);
        });
        shell.forget_listing(&id);
        for tab in shell.workspaces() {
            if tab.active_machine.get_untracked().as_deref() == Some(id.as_str()) {
                tab.set_active_machine(None, None);
            }
            tab.remote_copy.update(|m| m.retain(|(of, _), _| *of != id));
            tab.remote_repos.update(|m| m.retain(|(of, _), _| *of != id));
            super::terminal_view::close_on_machine(tab, &id);
            let state = tab.machines;
            state.known.update(|known| known.retain(|(_, of), _| *of != id));
            if state.picked.get_untracked().as_deref() == Some(id.as_str()) {
                state.picked.set(None);
            }
            if state
                .inspect
                .with_untracked(|inspect| inspect_machine(inspect.as_ref()) == Some(id.as_str()))
            {
                close_inspect(tab);
            }
        }
        // In the tab that shows now: the one asked from may be closed.
        shell.toast(format!("Removed {}", machine.name));
    });
}

/// The machine `inspect` is of.
fn inspect_machine(inspect: Option<&Inspect>) -> Option<&str> {
    match inspect? {
        Inspect::Commit { machine, .. } | Inspect::Change { machine, .. } => Some(machine),
    }
}

/// Opens the Add Machine dialog, its fields filled in with `name` and
/// `target`.
pub fn add_machine(ws: Ws, name: String, target: String) {
    ws.dialog.set(Some(Dialog::AddMachine {
        name,
        target,
        error: None,
    }));
}

/// Opens the Add Machine dialog for the machine at `target`, which failed
/// to connect with `error`, showing what the user can do about it there.
pub fn set_up_machine(ws: Ws, name: String, target: String, error: MachineError) {
    ws.dialog.set(Some(Dialog::AddMachine {
        name,
        target,
        error: Some(error),
    }));
}

/// Opens the dialog that gets RevDelta into machine `id`, added already.
pub fn set_up_access(ws: Ws, id: &str) {
    ws.dialog
        .set(Some(Dialog::MachineAccess { id: id.to_string() }));
}

/// Connects to the machine at `target`, called `name` (its host when
/// empty), looking for repositories in `roots` (its home when none), and
/// adds it once it answers. Its id, or why it could not be added.
pub async fn connect_and_add(
    shell: Shell,
    name: String,
    target: String,
    roots: Vec<String>,
) -> Result<String, MachineError> {
    let target = target.trim().to_string();
    let name = match name.trim() {
        "" => name_from_target(&target),
        name => name.to_string(),
    };
    if shell.machines.with_untracked(|all| {
        all.iter()
            .any(|machine| machine.target == target || machine.name == name)
    }) {
        return Err(MachineError {
            kind: ErrorKind::Other,
            message: format!("A machine called {name}, or reached at {target}, is added already."),
        });
    }
    let mut machine = Machine::new(&name, &target, &[]);
    machine.roots = roots;
    let asked = machine.clone();
    let probe = blocking(move || {
        crate::machine::ssh::check_target(&asked.target)?;
        remote::connect(&asked)
    })
    .await
    .expect("background work panicked")?;
    machine.learn(&probe);
    let id = shell.read_store(|store| machine::unique_id(&name, &store.machines));
    machine.id = id.clone();
    let now = machine::now();
    shell.update_store(|store| {
        store.machines.push(machine);
        store.saw_machine(&id, now);
    });
    Ok(id)
}

/// Connects to a suggested machine and adds it, saying in its card why it
/// could not be.
pub fn connect_candidate(ws: Ws, candidate: Candidate) {
    let state = ws.machines;
    let target = candidate.target.clone();
    if state.connecting.with_untracked(|all| all.contains(&target)) {
        return;
    }
    state.connecting.update(|all| {
        all.insert(target.clone());
    });
    state.connect_errors.update(|all| {
        all.remove(&target);
    });
    ws.task(async move {
        let result =
            connect_and_add(ws.shell, candidate.name.clone(), target.clone(), Vec::new()).await;
        state.connecting.update(|all| {
            all.remove(&target);
        });
        match result {
            Ok(id) => added(ws, &id),
            Err(err) => state.connect_errors.update(|all| {
                all.insert(target, err);
            }),
        }
    });
}

/// Shows a machine just added. The tab that shows reads it as it follows
/// the machines ([`follow`]); the others do once they show.
pub fn added(ws: Ws, id: &str) {
    if let Some(machine) = machine_of(ws.shell, id) {
        ws.toasts.push(format!("Added {}", machine.name));
    }
    ws.machines.picked.set(Some(id.to_string()));
}

/// Shows `err` from machine `machine` in calm words in the error banner,
/// git's or ssh's own message under them.
pub fn show_error(ws: Ws, machine: &Machine, err: &MachineError) {
    let (title, detail) = explain(machine, err, None);
    let text = if detail.is_empty() {
        format!("{title}.\n{}", err.message)
    } else {
        format!("{title}. {detail}\n\n{}", err.message)
    };
    ws.error.set(Some(text.into()));
    if err.kind == ErrorKind::Offline {
        ws.shell.machine_offline_at.with(|all| {
            all.insert(machine.id.clone(), machine::now());
        });
        ws.machines.reach.update(|reach| {
            reach.insert(machine.id.clone(), Reach::Offline);
        });
    }
}

/// What `err` from `machine` means, as a title and what to do about it.
pub fn explain(machine: &Machine, err: &MachineError, copy: Option<&str>) -> (String, String) {
    let name = &machine.name;
    let target = &machine.target;
    let user = match split_target(target).0 {
        user if user.is_empty() => this_user(),
        user => user,
    };
    match err.kind {
        ErrorKind::Offline => (
            format!("{name} is offline"),
            "It may be asleep, off, or off the network. What was known of it still shows."
                .to_string(),
        ),
        ErrorKind::Auth => (
            format!("{name} didn't accept your ssh key"),
            format!(
                "It signs in as “{user}”: that must be your user name on {name}. Set Up Access \
                 puts your key on {name} with its password, once (as “ssh-copy-id {target}” \
                 does)."
            ),
        ),
        ErrorKind::HostKey if crate::machine::access::host_key_changed(err) => (
            format!("{name}'s host key changed"),
            format!(
                "It isn't the key {name} showed before, so RevDelta won't trust it for you. If \
                 you know why (it was reinstalled), check it with “ssh {target}” in a terminal."
            ),
        ),
        ErrorKind::HostKey => (
            format!("{name}'s host key isn't trusted yet"),
            "Set Up Access shows its fingerprint, for you to trust it.".to_string(),
        ),
        ErrorKind::GitMissing => (
            format!("Connected to {name}, but git wasn't found"),
            format!("Install git on {name}, or give the full path of its git below."),
        ),
        ErrorKind::NoRepository => (
            format!("Not found on {name}"),
            match copy {
                Some(copy) => format!(
                    "The copy at {copy} is gone, or is no repository any more. Choose its folder, or look for it again."
                ),
                None => {
                    "The copy is gone, or is no repository any more. Choose its folder, or look for it again.".to_string()
                }
            },
        ),
        ErrorKind::RemoteAuth => (
            format!("{name}'s git couldn't sign in to its remote"),
            format!(
                "Pushing runs on {name} with its own credentials, and they were refused or would \
                 have to be typed there."
            ),
        ),
        ErrorKind::Other => (format!("Something went wrong on {name}"), String::new()),
    }
}

// --- Inspecting -----------------------------------------------------------------

/// Opens `inspect` in the Machines tab's page, and reads what it shows.
pub fn open_inspect(ws: Ws, inspect: Inspect) {
    let same_commit = match (&inspect, ws.machines.inspect.get_untracked()) {
        (
            Inspect::Commit { repo, hash, .. },
            Some(Inspect::Commit {
                repo: was_repo,
                hash: was_hash,
                ..
            }),
        ) => *repo == was_repo && *hash == was_hash,
        _ => false,
    };
    if !same_commit {
        ws.machines.inspect_files.set(None);
    }
    ws.machines.inspect.set(Some(inspect));
    load_inspected(ws);
}

/// Back to the machine's page. A read still running for what was
/// inspected is dropped when it ends.
pub fn close_inspect(ws: Ws) {
    ws.machines.inspect_reads.with(|reads| *reads += 1);
    ws.machines.inspect.set(None);
    ws.machines.inspect_diff.set(None);
    ws.machines.inspect_files.set(None);
}

/// Reads what is inspected: a commit's files and the one shown's changes,
/// or an uncommitted file's changes on the machine. A read for what was
/// inspected before is dropped.
pub fn load_inspected(ws: Ws) {
    let state = ws.machines;
    let Some(inspect) = state.inspect.get_untracked() else {
        return;
    };
    let read = state.inspect_reads.with(|reads| {
        *reads += 1;
        *reads
    });
    let context = if ws.whole_file.get_untracked() {
        git::diff::Context::WholeFile
    } else {
        git::diff::Context::Hunks
    };
    state.inspect_diff.set(None);
    let current = move || state.inspect_reads.with(|reads| *reads) == read;
    match inspect {
        Inspect::Commit {
            machine,
            repo,
            hash,
            subject,
            file,
        } => {
            let files = state.inspect_files.get_untracked();
            ws.task(async move {
                let files = match files {
                    Some(files) => files,
                    None => {
                        let (at, of) = (repo.clone(), hash.clone());
                        let read = blocking(move || git::log::commit_files(&at, &of))
                            .await
                            .expect("background work panicked");
                        if !current() {
                            return;
                        }
                        match read {
                            Ok(files) => {
                                state.inspect_files.set(Some(files.clone()));
                                files
                            }
                            Err(err) => {
                                state.inspect_diff.set(Some(Err(err.message)));
                                return;
                            }
                        }
                    }
                };
                let Some(shown) = file
                    .clone()
                    .or_else(|| files.first().map(|file| file.path.clone()))
                else {
                    state
                        .inspect_diff
                        .set(Some(Err("This commit changed no files.".into())));
                    return;
                };
                if file.is_none() {
                    // The first file shows, as in the History.
                    state.inspect.set(Some(Inspect::Commit {
                        machine,
                        repo: repo.clone(),
                        hash: hash.clone(),
                        subject,
                        file: Some(shown.clone()),
                    }));
                }
                let orig = files
                    .iter()
                    .find(|f| f.path == shown)
                    .and_then(|f| f.orig_path.clone());
                let patch = blocking(move || {
                    git::diff::commit_file(&repo, &hash, &shown, orig.as_deref(), context)
                })
                .await
                .expect("background work panicked");
                if current() {
                    state
                        .inspect_diff
                        .set(Some(patch.map(Into::into).map_err(|err| err.message)));
                }
            });
        }
        Inspect::Change {
            machine,
            copy,
            entry,
        } => {
            let Some(machine) = machine_of(ws.shell, &machine) else {
                return;
            };
            let named = machine.clone();
            ws.task(async move {
                let patch = blocking(move || remote_patch(&machine, &copy, &entry, context))
                    .await
                    .expect("background work panicked");
                if current() {
                    state
                        .inspect_diff
                        .set(Some(patch.map(Into::into).map_err(|err| {
                            let (title, detail) = explain(&named, &err, None);
                            if err.kind == ErrorKind::Other {
                                err.message
                            } else {
                                format!("{title}. {detail}")
                            }
                        })));
                }
            });
        }
    }
}

/// The uncommitted changes of `entry` in the copy at `copy` on `machine`:
/// what is staged, then what is not.
fn remote_patch(
    machine: &Machine,
    copy: &str,
    entry: &FileEntry,
    context: git::diff::Context,
) -> machine::Result<String> {
    if entry.unstaged == Some(ChangeKind::Untracked) {
        return remote::diff(
            machine,
            copy,
            &entry.path,
            remote::Change::Untracked,
            context,
        );
    }
    let mut patch = String::new();
    if entry.staged.is_some() {
        patch.push_str(&remote::diff(
            machine,
            copy,
            &entry.path,
            remote::Change::Staged {
                orig_path: entry.orig_path.as_deref(),
            },
            context,
        )?);
    }
    if entry.unstaged.is_some() {
        patch.push_str(&remote::diff(
            machine,
            copy,
            &entry.path,
            remote::Change::Unstaged,
            context,
        )?);
    }
    Ok(patch)
}

// --- The bar and the rail -------------------------------------------------------

/// What machine `id` sums up as in a menu or a hint: "main · ↓3 · 2
/// changed", "offline · 2h ago", "no copy" (tracked).
pub fn summary(ws: Ws, repo: &Path, id: &str) -> String {
    let known = known(ws, repo, id);
    let now = ws.machines.clock.get();
    match reach(ws, id) {
        Some(Reach::Offline) => {
            return match seen(ws, id) {
                Some(at) => format!("offline · {}", relative_time(at, now)),
                None => "offline".to_string(),
            };
        }
        Some(Reach::Failed(err)) => {
            return match err.kind {
                ErrorKind::Auth => "can't sign in".to_string(),
                ErrorKind::HostKey => "host key not trusted".to_string(),
                ErrorKind::GitMissing => "no git found".to_string(),
                _ => "can't read".to_string(),
            };
        }
        _ => {}
    }
    if known.not_there() {
        return "no copy".to_string();
    }
    if known.copy_gone() {
        return "copy gone".to_string();
    }
    let Some(branch) = known.branch() else {
        return "…".to_string();
    };
    let mut parts = vec![branch];
    if known.incoming() > 0 {
        parts.push(format!("↓{}", known.incoming()));
    }
    match known.changes().len() {
        0 => {}
        n => parts.push(format!("{n} changed")),
    }
    parts.join(" · ")
}

/// Why a terminal on machine `id` cannot open now: it is offline
/// (tracked). One that refused the key or the host key still can, as it
/// is where the user fixes that.
pub fn terminal_blocked(ws: Ws, id: &str) -> Option<String> {
    match reach(ws, id) {
        Some(Reach::Offline) => {
            let name = machine_of(ws.shell, id).map_or_else(|| id.to_string(), |m| m.name);
            Some(format!("{name} is offline"))
        }
        _ => None,
    }
}

/// The top-bar Machine switcher on the left of the breadcrumb: selects
/// whether every pane shows This Machine or one of the user's other machines.
/// Shows an accent tint when viewing a remote machine, and a `↓N` badge when
/// other machines have incoming commits. Only appears once a machine is added.
pub fn bar_button(ws: Ws) -> AnyElement {
    dynamic(move || {
        if ws.shell.machines.with(Vec::is_empty) {
            return None;
        }
        let incoming = computed(move || incoming(ws));
        let active_machine = computed(move || ws.active_machine_info());
        let trigger = view()
            .flex_row()
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .items_center()
            .gap_1p5()
            .h(px(26.0))
            .px_2()
            .rounded(px(5.0))
            .border_1()
            .border_color(move || {
                if active_machine.with(Option::is_some) {
                    tok("primary").opacity(0.35)
                } else {
                    tok("background").opacity(0.0)
                }
            })
            .bg(move || {
                if active_machine.with(Option::is_some) {
                    tok("primary").opacity(0.12)
                } else {
                    tok("background").opacity(0.0)
                }
            })
            .hover(|s| s.bg(c("hover")))
            .cursor(Cursor::Pointer)
            .test_id("machines-button")
            .label(move || {
                active_machine
                    .get()
                    .map(|m| m.name)
                    .unwrap_or_else(|| "This Machine".to_string())
            })
            .child(dynamic(move || {
                let active = active_machine.get();
                let which = active.as_ref().map(os_icon).unwrap_or(Icon::HardDrive);
                let color = if active.is_some() {
                    c("primary")
                } else {
                    c("muted-foreground")
                };
                row_icon(which, color)
            }))
            .child(
                line(move || {
                    active_machine
                        .get()
                        .map(|m| m.name)
                        .unwrap_or_else(|| "This Machine".to_string())
                })
                .max_w(px(160.0))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if active_machine.with(Option::is_some) {
                        tok("primary")
                    } else {
                        tok("foreground")
                    }
                }),
            )
            .child(dynamic(move || {
                // Show incoming badge when viewing This Machine and another
                // machine has commits waiting.
                if active_machine.with(Option::is_some) {
                    return None;
                }
                let incoming = incoming.get();
                match incoming.as_slice() {
                    [] => None,
                    [(_, count)] => Some(
                        text(format!("↓{count}"))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c("primary"))
                            .test_id("machines-incoming")
                            .into_element(),
                    ),
                    _ => Some(
                        view()
                            .size(px(7.0))
                            .rounded_full()
                            .bg(c("primary"))
                            .test_id("machines-incoming")
                            .into_element(),
                    ),
                }
            }))
            .child(icon(Icon::ChevronDown, 12.0, move || {
                if active_machine.with(Option::is_some) {
                    tok("primary")
                } else {
                    tok("muted-foreground")
                }
            }));
        let hint = move || -> SharedString {
            if let Some(m) = active_machine.get() {
                let copy = ws
                    .active()
                    .map(|r| format!(" · {}", r.path.display()))
                    .unwrap_or_default();
                return format!("Viewing {}{copy}\nClick to switch machine", m.name).into();
            }
            let incoming = incoming.get();
            if incoming.is_empty() {
                return format!("Switch Machine\nThis machine: {}", this_destination(ws)).into();
            }
            incoming
                .iter()
                .map(|(machine, count)| {
                    format!(
                        "{} has {} this repository lacks",
                        machine.name,
                        commits_words(*count)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
                .into()
        };
        Some(tip_live(
            view()
                .flex_row()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .items_center()
                .gap_0p5()
                .child(dropdown(trigger, move || menu_entries(ws)))
                .child(icon(Icon::ChevronRight, 12.0, c("muted-foreground")).opacity(0.7)),
            hint,
            Placement::Bottom,
        ))
    })
    .into_element()
}

fn menu_entries(ws: Ws) -> Vec<Entry> {
    let local_repo = ws.anchor();
    let active_id = ws.active_machine.get();
    let not_here = ws.home().is_some();
    let local_detail = if not_here {
        Some("no copy".to_string())
    } else {
        ws.local_active().map(|repo| {
            let mut parts = vec![super::repos::branch_name(&repo)];
            let changed = repo.status.entries.len();
            if changed > 0 {
                parts.push(format!("{changed} changed"));
            }
            parts.join(" · ")
        })
    };
    let mut entries = vec![
        Entry::Label("Switch Machine".into()),
        item("This Machine", move || ws.set_active_machine(None, None))
            .icon(Icon::HardDrive)
            .checked(active_id.is_none())
            .disabled(not_here)
            .id("machine-menu-local")
            .detail(move || {
                let label = local_detail.clone().unwrap_or_default();
                text(label)
                    .flex_none()
                    .pl_3()
                    .text_size(px(12.0))
                    .text_color(c("muted-foreground"))
                    .into_element()
            }),
        Entry::Separator,
    ];
    for machine in ws.shell.machines.get() {
        let id = machine.id.clone();
        let selected = active_id.as_deref() == Some(id.as_str());
        let picked_id = id.clone();
        let detail_id = id.clone();
        let detail_repo = local_repo.as_ref().map(|r| r.path.clone());
        entries.push(
            item(machine.name.clone(), move || {
                ws.set_active_machine(Some(picked_id.clone()), None)
            })
            .icon(os_icon(&machine))
            .checked(selected)
            .id(format!("machine-menu-{id}"))
            .detail(move || {
                let detail_id = detail_id.clone();
                let detail_repo = detail_repo.clone();
                text(move || {
                    detail_repo
                        .as_deref()
                        .map(|repo| summary(ws, repo, &detail_id))
                        .unwrap_or_default()
                })
                .flex_none()
                .pl_3()
                .text_size(px(12.0))
                .text_color(c("muted-foreground"))
                .into_element()
            }),
        );
    }
    // If the selected remote machine has multiple discovered copies (clones),
    // let the user switch between them right from the Machine menu too.
    if let (Some(id), Some(local)) = (&active_id, &local_repo) {
        let known = known(ws, &local.path, id);
        if let Some(copies) = known.copies.filter(|c| c.len() > 1) {
            let active_copy = ws
                .remote_copy
                .with(|m| m.get(&(id.clone(), local.path.clone())).cloned())
                .or(known.copy);
            entries.push(Entry::Separator);
            entries.push(Entry::Label("Copies on this machine".into()));
            for copy in copies {
                let checked = active_copy.as_deref() == Some(copy.as_str());
                let switch_to = copy.clone();
                entries.push(
                    item(copy, move || ws.set_remote_copy(switch_to.clone()))
                        .icon(Icon::FolderGit2)
                        .checked(checked),
                );
            }
        }
    }
    entries.push(Entry::Separator);
    if let Some(machine) = ws.active_machine_untracked() {
        let term_id = machine.id.clone();
        let term_dir = ws
            .active()
            .map(|r| r.path.to_string_lossy().into_owned())
            .or_else(|| {
                local_repo
                    .as_ref()
                    .and_then(|repo| untracked(|| known(ws, &repo.path, &machine.id)).copy)
            });
        entries.push(
            item(format!("Open Terminal on {}", machine.name), move || {
                super::terminal_view::open_on_machine_in(ws, &term_id, term_dir.clone());
            })
            .icon(Icon::SquareTerminal)
            .id(format!("machine-menu-terminal-{}", machine.id)),
        );
    }
    entries.extend([
        item("Show Machines", move || ws.set_tab(Tab::Machines))
            .icon(Icon::Monitor)
            .keys(Command::ShowMachines.key_label()),
        item("Refresh All Machines", move || {
            probe(ws, How::FORCED);
            if ws.is_remote_untracked() {
                ws.refresh_remote(false);
            }
        })
        .icon(Icon::RefreshCw),
        item("Add Machine…", move || {
            add_machine(ws, String::new(), String::new())
        })
        .icon(Icon::Plus),
    ]);
    entries
}

/// The dot on the Machines icon's corner while a machine has commits the
/// selected repository lacks; a muted one while one has commits another
/// repository of the project lacks.
pub fn rail_dot(ws: Ws) -> AnyElement {
    let here = computed(move || !incoming(ws).is_empty());
    let elsewhere = computed(move || incoming_elsewhere(ws));
    dynamic(move || {
        let (here, elsewhere) = (here.get(), elsewhere.get());
        if !here && !elsewhere {
            return None;
        }
        let dot = view()
            .absolute()
            .size(px(8.0))
            .rounded_full()
            .border(px(1.5))
            .border_color(c("rail"))
            .pointer_events(PointerEvents::None);
        Some(if here {
            dot.top(px(3.0))
                .right(px(2.0))
                .bg(c("primary"))
                .test_id("machines-dot")
        } else {
            dot.bottom(px(3.0))
                .right(px(2.0))
                .bg(c("muted-foreground"))
                .test_id("machines-elsewhere")
        })
    })
    .into_element()
}

/// What the rail's Machines icon says on hover, past its name.
pub fn rail_hint(ws: Ws) -> Option<String> {
    let mut lines: Vec<String> = incoming(ws)
        .iter()
        .map(|(machine, count)| {
            format!(
                "{} has {} this repository lacks",
                machine.name,
                commits_words(*count)
            )
        })
        .collect();
    if incoming_elsewhere(ws) {
        lines.push("Machines have commits other repositories lack".to_string());
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A small round mark of how a machine stands: filled green when it
/// answered, hollow when offline, yellow when it refused us.
pub fn status_dot(reach: Option<&Reach>, probing: bool) -> View {
    let dot = view().flex_none().size(px(8.0)).rounded_full();
    match reach {
        Some(Reach::Online) => dot.bg(c("green")),
        Some(Reach::Offline) => dot.border(px(1.5)).border_color(c("muted-foreground")),
        Some(Reach::Failed(_)) => dot.bg(c("yellow")),
        None if probing => dot
            .bg(move || tok("muted-foreground").opacity(0.5))
            .animate_pulse(),
        None => dot.bg(move || tok("muted-foreground").opacity(0.5)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_destination_splits_into_its_user_and_host_and_joins_again() {
        let split = |target: &str| {
            let (user, host) = split_target(target);
            (user, host)
        };
        assert_eq!(split("me@mac"), ("me".into(), "mac".into()));
        assert_eq!(split("mac.local"), (String::new(), "mac.local".into()));
        assert_eq!(split("a@b@host"), ("a@b".into(), "host".into()));
        assert_eq!(
            split("ssh://me@mac:2222/"),
            ("me".into(), "ssh://mac:2222/".into())
        );
        assert_eq!(split(" ssh://mac "), (String::new(), "ssh://mac".into()));

        assert_eq!(join_target("me", "mac"), "me@mac");
        assert_eq!(join_target("", "mac"), "mac");
        assert_eq!(join_target(" ", "you@mac"), "you@mac");
        assert_eq!(join_target("me", "you@mac"), "me@mac");
        assert_eq!(join_target("me", "ssh://mac:2222"), "ssh://me@mac:2222");
    }
}
