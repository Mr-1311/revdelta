//! The window's state and what can be done with it. Every field is a
//! signal (or a stored value the UI does not draw), so the state is one
//! `Copy` handle the views and handlers share; the views bind what they
//! show to the signals they read.
//!
//! Git, the file system and searches run off the engine thread (`blocking`)
//! in tasks made under the root, so a row that goes away while its action
//! runs does not take the action with it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use nsh_base::rich_editor::view::{EditorSession, RichEditor, RichEditorApi};
use nsh_base::{DiffView, DiffViewApi, Editor, EditorApi, EditorPosition, EditorSelection};
use nsh_core::prelude::*;

use super::kit::{Toasts, choose, confirm};
use super::markdown_view::RichDoc;
use super::shell::Shell;
use crate::app::{
    Repo, Selection, Shown, display_name, is_markdown, known, load_repos, reload_repos,
};
use crate::git;
use crate::git::branch::ResetMode;
use crate::git::log::{Commit, CommitFile, FileCommit};
use crate::git::status::ChangeKind;
use crate::media::{self, MediaKind};
use crate::project::RemoteProject;
use crate::search::{self, Options, Results};
use crate::tree::{FileTree, read_text};
use crate::watcher::{Changes, ProjectWatcher};

/// How often file-system changes are folded into one refresh.
const WATCH_INTERVAL: Duration = Duration::from_millis(300);
/// Commits fetched per page of history.
pub const HISTORY_PAGE: usize = 200;
/// Typing settles for this long before a search starts.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(140);
/// How many repositories Fetch All fetches at once.
pub const FETCH_ALL_AT_ONCE: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Changes,
    Files,
    History,
    Search,
    Stats,
    Worktrees,
    Machines,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    Fetch,
    Pull,
    Push,
}

/// What a refresh reads again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshScope {
    /// Looks for the project's repositories again, then reads each.
    Discover,
    /// Reads every known repository again.
    All,
    /// Reads these repositories again.
    Repos(HashSet<PathBuf>),
}

impl RefreshScope {
    /// One refresh that does what both would.
    fn merge(self, other: RefreshScope) -> RefreshScope {
        use RefreshScope::*;
        match (self, other) {
            (Discover, _) | (_, Discover) => Discover,
            (All, _) | (_, All) => All,
            (Repos(mut a), Repos(b)) => {
                a.extend(b);
                Repos(a)
            }
        }
    }
}

/// What the watcher's `changes` call for reading again, given the
/// project's repositories: the repositories the paths are in, everything
/// when a repository may have come or gone (or the watcher lost track),
/// nothing when only files outside every repository changed.
pub fn changed_scope(project: &Path, repos: &[PathBuf], changes: &Changes) -> Option<RefreshScope> {
    if changes.rescan {
        return Some(RefreshScope::Discover);
    }
    let mut hit: HashSet<PathBuf> = HashSet::new();
    for path in &changes.paths {
        if !path.starts_with(project) {
            return Some(RefreshScope::Discover);
        }
        // A `.git` that appeared or went is a repository that did.
        if path.file_name().is_some_and(|name| name == ".git") {
            let known = path
                .parent()
                .is_some_and(|parent| repos.iter().any(|repo| repo == parent));
            if known != path.exists() {
                return Some(RefreshScope::Discover);
            }
        }
        // The deepest repository holds it.
        let owner = repos
            .iter()
            .filter(|repo| path.starts_with(repo))
            .max_by_key(|repo| repo.as_os_str().len());
        match owner {
            Some(repo) => {
                hit.insert(repo.clone());
            }
            None if path == project => {}
            // A folder that went with repositories in it, or a new folder
            // that may hold one.
            None if path.is_dir() => return Some(RefreshScope::Discover),
            None if !path.exists() && repos.iter().any(|repo| repo.starts_with(path)) => {
                return Some(RefreshScope::Discover);
            }
            // A file outside every repository.
            None => {}
        }
    }
    if hit.iter().any(|repo| !repo.join(".git").exists()) {
        return Some(RefreshScope::Discover);
    }
    (!hit.is_empty()).then_some(RefreshScope::Repos(hit))
}

/// The one refresh that runs at a time, and what to read once it is done.
#[derive(Default)]
struct Refreshing {
    running: bool,
    pending: Option<RefreshScope>,
}

/// A branch operation waiting for the user to type a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchPrompt {
    pub repo: PathBuf,
    pub kind: BranchPromptKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchPromptKind {
    /// Create a branch at this commit; at HEAD when `None`.
    Create {
        start: Option<String>,
    },
    Rename {
        old: String,
    },
    /// Tag this commit; HEAD when `None`.
    Tag {
        start: Option<String>,
    },
}

/// The file open in the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Editing {
    pub path: PathBuf,
    /// The text last read from or written to disk.
    pub saved: SharedString,
    pub dirty: bool,
    /// The file changed on disk while it had unsaved edits.
    pub stale: bool,
    /// Bumped when the editor should start over with what it holds.
    pub load: u64,
    /// How the file shows.
    pub look: Look,
}

/// How an open file shows: as its text in the code editor, or, for
/// Markdown, in the rich editor, or rendered and read-only when the rich
/// editor could not keep all of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Text,
    Rich,
    Preview,
}

/// The diff the main pane shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffShown {
    pub patch: SharedString,
    pub files: usize,
    pub additions: usize,
    pub deletions: usize,
    /// Bumped per load, so the view starts at the top of a new diff.
    pub load: u64,
}

impl DiffShown {
    pub(crate) fn new(patch: String, load: u64) -> Self {
        let (mut files, mut additions, mut deletions) = (0, 0, 0);
        for line in patch.lines() {
            if line.starts_with("diff --git ") {
                files += 1;
            } else if line.starts_with('+') && !line.starts_with("+++") {
                additions += 1;
            } else if line.starts_with('-') && !line.starts_with("---") {
                deletions += 1;
            }
        }
        Self {
            patch: patch.into(),
            files,
            additions,
            deletions,
            load,
        }
    }
}

/// A picture, or a changed picture as before and after.
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub before: Option<PreviewSide>,
    pub after: Option<PreviewSide>,
    /// A change, shown as before and after; otherwise one file.
    pub compare: bool,
}

/// One picture: what the image view loads, and what to say about it.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewSide {
    pub uri: SharedString,
    pub size: Option<(u32, u32)>,
    pub bytes: usize,
}

impl PreviewSide {
    fn new(format: media::ImageFormat, bytes: Vec<u8>) -> Self {
        use base64::Engine as _;
        let size = media::image_size(format, &bytes);
        let len = bytes.len();
        // Formats the system cannot draw are turned into PNG.
        let (mime, bytes) = match format {
            media::ImageFormat::Pnm => match image::load_from_memory(&bytes) {
                Ok(picture) => {
                    let mut png = Vec::new();
                    picture
                        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                        .ok();
                    ("image/png", png)
                }
                Err(_) => (format.mime(), bytes),
            },
            _ => (format.mime(), bytes),
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Self {
            uri: format!("data:{mime};base64,{encoded}").into(),
            size,
            bytes: len,
        }
    }

    /// e.g. "1920 × 1080 · 240 KB".
    pub fn info(&self) -> String {
        let bytes = human_bytes(self.bytes);
        match self.size {
            Some((width, height)) => format!("{width} × {height} · {bytes}"),
            None => bytes,
        }
    }
}

pub fn human_bytes(bytes: usize) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} KB", bytes as f64 / 1e3),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}

/// A search result that can be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    Name(PathBuf),
    Line {
        path: PathBuf,
        /// 0-based line number.
        line: usize,
        /// Byte range of the match within that line.
        first: std::ops::Range<usize>,
    },
}

/// Where to put the editor's selection once a file has loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reveal {
    pub path: PathBuf,
    pub line: usize,
    pub first: std::ops::Range<usize>,
    /// Move focus into the editor, to start editing there.
    pub focus: bool,
}

/// The Search tab's state.
#[derive(Clone, Copy)]
pub struct SearchState {
    pub query: Signal<String>,
    pub options: Signal<Options>,
    pub results: Signal<Results>,
    /// The query and options `results` answer.
    pub searched: Signal<Option<(String, Options)>>,
    pub error: Signal<Option<SharedString>>,
    pub running: Signal<bool>,
    /// The result the keyboard is on; shown in the main pane.
    pub active: Signal<Option<Hit>>,
    /// Files whose matching lines are hidden.
    pub collapsed: Signal<HashSet<PathBuf>>,
    /// Every kept file name is listed, not only the first few.
    pub all_names: Signal<bool>,
    /// In a project of several repositories: only the selected one's files
    /// are searched, not the whole project's.
    pub this_repo: Signal<bool>,
    /// Bumped to scroll the results back to the top.
    pub scroll_top: Signal<u64>,
    /// The field, for ⇧⌘F.
    pub field: ElementRef,
    cancel: Stored<Arc<AtomicBool>>,
    generation: Stored<u64>,
    /// Files changed while the search ran: it runs again once it is done.
    stale: Stored<bool>,
}

/// A dialog over the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dialog {
    Remote(RemoteFormKind),
    Github,
    /// A worktree for the selected repository, its new branch starting at
    /// this commit or branch (HEAD when none).
    NewWorktree {
        start: Option<String>,
    },
    /// A machine to add, its fields filled in as given (a suggestion's, or
    /// what was typed before).
    AddMachine {
        name: String,
        target: String,
        /// Why connecting to it failed already, when it asks the user
        /// something (a host key to trust, a key to put there).
        error: Option<crate::machine::MachineError>,
    },
    /// Getting into machine `id`, added already, which will not let
    /// RevDelta in yet ([`super::machine_access`]).
    MachineAccess {
        id: String,
    },
    /// Edits an added machine: its name, user and host, and folders.
    EditMachine {
        id: String,
        /// The Folders field takes the keyboard first.
        folders_first: bool,
    },
    /// Chooses the folder of `repo`'s copy on machine `id`.
    ChooseCopy {
        id: String,
        repo: PathBuf,
    },
    /// Chooses a repository's folder on machine `id`, to add as a project.
    BrowseMachine {
        id: String,
    },
}

/// The selected repository, whichever machine's copy shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    /// What its copies are kept by: its folder here, or the project's
    /// address when it is only on another machine.
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteFormKind {
    Add,
    ChangeUrl { name: String },
    Rename { name: String },
}

/// Lines of a file whose history is listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineScope {
    /// As the editor numbers them, from 1, both counted.
    pub shown: (u32, u32),
    /// As HEAD's copy numbers them; `None` when every one is new since.
    pub head: Option<(u32, u32)>,
}

/// Counters that tell a slow, superseded result to drop itself.
#[derive(Default)]
struct Generations {
    diff: u64,
    history: u64,
    load: u64,
    commit_files: u64,
    /// Which file (and lines) the history is of.
    scope: u64,
}

/// The files a commit changed, as the history lists them under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFiles {
    pub repo: PathBuf,
    pub hash: String,
    pub files: Vec<CommitFile>,
}

impl CommitFiles {
    fn of(&self, repo: &Path, hash: &str) -> bool {
        self.repo == repo && self.hash == hash
    }
}

/// Why the selected remote machine's copy cannot currently show (or is stale).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteViewIssue {
    /// The machine answered and was searched, and has no copy of this repository.
    NotFound {
        machine_name: String,
        repo_name: String,
    },
    /// The machine is offline (any cached snapshot may still show).
    Offline { machine_name: String },
    /// Auth, host key, missing git, removed copy, or other error.
    Error {
        machine: crate::machine::Machine,
        error: crate::machine::MachineError,
    },
}

/// Identifies a repository on a specific machine (`None` = This Machine,
/// `Some(id)` = remote machine), preventing collisions when two machines share
/// identical paths.
pub type RepoKey = (Option<String>, PathBuf);

/// One tab's state: its project and everything shown of it.
#[derive(Clone, Copy)]
pub struct Ws {
    pub shell: Shell,
    root: Stored<Owner>,
    gens: Stored<Generations>,
    remote_gen: Stored<u64>,
    tree_gen: Stored<u64>,
    /// The ticker that polls the project's watcher.
    watcher: Stored<Option<Spawned<()>>>,
    /// The project's watcher, told which repositories there are.
    project_watcher: Stored<Option<Rc<ProjectWatcher>>>,
    refreshing: Stored<Refreshing>,
    /// This tab is the one that shows.
    pub on_screen: Signal<bool>,
    /// The project: its folder here, or its address when it is only on
    /// another machine ([`Ws::home`]).
    pub project: Signal<Option<PathBuf>>,
    home: Stored<Option<RemoteProject>>,
    pub repos: Signal<Vec<Repo>>,
    /// Which machine the workspace is currently viewing: `None` = This Machine,
    /// `Some(id)` = browsing that remote machine's copy of the active repo.
    pub active_machine: Signal<Option<String>>,
    /// Selected remote copy/worktree path per `(machine_id, local_repo_path)`.
    pub remote_copy: Signal<HashMap<(String, PathBuf), String>>,
    /// Cached remote `Repo` snapshots per `(machine_id, remote_copy_path)`.
    pub remote_repos: Signal<HashMap<(String, String), Repo>>,
    /// True while loading the active remote copy for the first time.
    pub remote_loading: Signal<bool>,
    /// Issue preventing (or dimming) the active remote view.
    pub remote_issue: Signal<Option<RemoteViewIssue>>,
    /// Counts the reads of repositories done: one more after each, though
    /// their status read the same (a changed file stays "modified").
    pub refreshes: Signal<u64>,
    pub loading: Signal<bool>,
    pub tab: Signal<Tab>,
    pub shown: Signal<Option<Shown>>,
    /// Changed files picked for a bulk action, all from one section of one
    /// repository. The anchor is where a shift-click range starts.
    pub picked: Signal<Vec<Selection>>,
    picked_anchor: Stored<Option<Selection>>,
    /// Files and folders picked in the file tree.
    pub tree_picked: Signal<Vec<PathBuf>>,
    tree_anchor: Stored<Option<PathBuf>>,
    pub tree: Signal<FileTree>,
    pub diff: Signal<Option<DiffShown>>,
    pub diff_view: ComponentRef<DiffView>,
    pub editing: Signal<Option<Editing>>,
    /// What the editor holds now (the rich editor's Markdown, for it).
    editor_text: Stored<SharedString>,
    pub editor: ComponentRef<Editor>,
    /// The document of a Markdown file in the rich editor.
    rich: Stored<Option<RichDoc>>,
    pub rich_editor: ComponentRef<RichEditor>,
    /// The search the editor marks (a file opened from the Search tab).
    pub editor_search: Signal<Option<nsh_base::EditorSearch>>,
    pub preview: Signal<Option<Preview>>,
    /// A PDF, sound or video file shown instead of text.
    pub media: Signal<Option<(PathBuf, MediaKind)>>,
    /// Pictures at their own size instead of fitted to the pane.
    pub actual_size: Signal<bool>,
    /// Long lines wrap instead of scrolling sideways.
    pub soft_wrap: Signal<bool>,
    /// The user's choice of split over unified diffs.
    pub split: Signal<bool>,
    /// The diff shows every line of its files, not only the changed parts.
    pub whole_file: Signal<bool>,
    /// Why the shown file could not be displayed.
    pub diff_error: Signal<Option<SharedString>>,
    /// Git's message from the last failed action.
    pub error: Signal<Option<SharedString>>,
    /// The selected repository: the one the commit box targets, the
    /// Changes tab and the history show, and syncing acts on. Only
    /// [`Ws::set_active_repo`] changes it; see [`active_index`] when unset.
    pub active_repo: Signal<Option<PathBuf>>,
    /// The commit message being written, for the selected repository.
    pub commit_message: Signal<String>,
    /// The messages being written for the other repositories/machines, kept
    /// while another is selected.
    drafts: Stored<HashMap<RepoKey, String>>,
    pub amend: Signal<bool>,
    /// The last commit's message, put in the empty box by turning amend on.
    amend_prefill: Stored<Option<String>>,
    /// History of the active repository, newest first.
    pub history: Signal<Vec<Commit>>,
    /// Whether older commits remain to be loaded.
    pub history_more: Signal<bool>,
    /// The file whose history the History tab lists in place of the
    /// repository's: its repository, and its path in it.
    pub history_file: Signal<Option<(PathBuf, String)>>,
    /// The lines of that file whose history is listed, when not all of it.
    pub history_lines: Signal<Option<LineScope>>,
    /// What each commit of that history did to the file, by hash.
    pub history_changes: Signal<HashMap<String, FileCommit>>,
    /// The file (and line) a commit was opened from, its blame or its
    /// history: Back to File goes there again.
    pub return_to: Signal<Option<(PathBuf, Option<usize>)>>,
    /// Who last changed the open file's lines.
    pub blame: super::blame_bar::BlameState,
    /// The files of the commit last opened from the history.
    pub commit_files: Signal<Option<CommitFiles>>,
    /// Whether the open commit's files are folded away under its row: it
    /// stays shown, and the list past it is in reach again.
    pub commit_files_folded: Signal<bool>,
    pub branch_prompt: Signal<Option<BranchPrompt>>,
    pub branch_name: Signal<String>,
    /// Whether the tag being named is pushed once it is made.
    pub tag_push: Signal<bool>,
    /// Whether the next commit gets `commit_tag`.
    pub commit_tag_on: Signal<bool>,
    pub commit_tag: Signal<String>,
    /// The remote operation in flight in each repository (per machine).
    pub syncing: Signal<HashMap<RepoKey, SyncKind>>,
    /// How far each repository's fetch, pull or push has got, as git last
    /// said; none until git says anything (while it connects).
    pub sync_progress: Signal<HashMap<RepoKey, git::Progress>>,
    /// What a sync that is not the remote's own says it is doing
    /// ("Pulling from mac…"), by repository.
    pub sync_verb: Signal<HashMap<RepoKey, SharedString>>,
    /// Fetch All is running.
    pub fetching_all: Signal<bool>,
    /// How many of the repositories Fetch All set out to fetch are done,
    /// and of how many.
    pub fetch_all_count: Signal<(usize, usize)>,
    /// When each repository last fetched, pulled or pushed: from here, or
    /// from git's `FETCH_HEAD`.
    pub last_fetch: Signal<HashMap<RepoKey, SystemTime>>,
    pub terminal_open: Signal<bool>,
    pub terminal_height: Signal<f32>,
    /// The folder the terminal's shell runs in; a new project starts a new one.
    pub terminal_cwd: Signal<Option<PathBuf>>,
    /// The terminal's sessions on other machines, and the one shown.
    pub terminal: super::terminal_view::TerminalState,
    pub search: SearchState,
    /// The find bar over the main pane's file.
    pub find: super::find_bar::FindState,
    /// The Stats tab's filters, history and numbers.
    pub stats: super::stats_panel::StatsState,
    /// The Worktrees tab's pick and what it measured.
    pub worktrees: super::worktrees::WorktreesState,
    /// What is known of the other machines' copies, and the Machines tab's
    /// pick.
    pub machines: super::machines::MachinesState,
    reveal: Stored<Option<Reveal>>,
    pub dialog: Signal<Option<Dialog>>,
    pub toasts: Toasts,
    /// The main pane shows every repository of the project, in place of
    /// what it shows otherwise.
    pub overview: Signal<bool>,
    /// The bar's machine, repository and branch menus are open.
    pub machine_menu: Signal<bool>,
    pub repo_menu: Signal<bool>,
    pub branch_menu: Signal<bool>,
}

impl Ws {
    /// The state of a tab showing `project`, which it starts reading: one
    /// that is only on another machine once the tab shows, so that opening
    /// the app asks no machine for tabs nobody looks at.
    pub fn new(shell: Shell, project: PathBuf) -> Self {
        let home = RemoteProject::parse(&project);
        let first_terminal = match &home {
            Some(home) => super::terminal_view::Opened {
                key: super::terminal_view::SessionKey::on(&home.machine),
                dir: shell.read_store(|store| {
                    store
                        .chosen_copy(&home.machine, &project)
                        .map(str::to_string)
                }),
            },
            None => super::terminal_view::Opened::here(),
        };
        let (terminal_open, terminal_height) =
            shell.read_store(|store| (store.terminal_open, store.terminal_height));
        let ws = Self {
            soft_wrap: shell.soft_wrap,
            terminal_open: signal(terminal_open),
            terminal_height: signal(terminal_height),
            shell,
            root: stored(Owner::current()),
            gens: stored(Generations::default()),
            remote_gen: stored(0),
            tree_gen: stored(0),
            watcher: stored(None),
            project_watcher: stored(None),
            refreshing: stored(Refreshing::default()),
            on_screen: signal(false),
            project: signal(None),
            home: stored(home.clone()),
            repos: signal(Vec::new()),
            active_machine: signal(None),
            remote_copy: signal(HashMap::new()),
            remote_repos: signal(HashMap::new()),
            remote_loading: signal(false),
            remote_issue: signal(None),
            refreshes: signal(0),
            loading: signal(false),
            tab: signal(Tab::Changes),
            shown: signal(None),
            picked: signal(Vec::new()),
            picked_anchor: stored(None),
            tree_picked: signal(Vec::new()),
            tree_anchor: stored(None),
            tree: signal(FileTree::default()),
            diff: signal(None),
            diff_view: component_ref::<DiffView>(),
            editing: signal(None),
            editor_text: stored(SharedString::default()),
            editor: component_ref::<Editor>(),
            rich: stored(None),
            rich_editor: component_ref::<RichEditor>(),
            editor_search: signal(None),
            preview: signal(None),
            media: signal(None),
            actual_size: signal(false),
            split: signal(true),
            whole_file: signal(false),
            diff_error: signal(None),
            error: signal(None),
            active_repo: signal(None),
            commit_message: signal(String::new()),
            drafts: stored(HashMap::new()),
            amend: signal(false),
            amend_prefill: stored(None),
            history: signal(Vec::new()),
            history_more: signal(false),
            history_file: signal(None),
            history_lines: signal(None),
            history_changes: signal(HashMap::new()),
            return_to: signal(None),
            blame: super::blame_bar::BlameState::new(),
            commit_files: signal(None),
            commit_files_folded: signal(false),
            branch_prompt: signal(None),
            branch_name: signal(String::new()),
            tag_push: signal(true),
            commit_tag_on: signal(false),
            commit_tag: signal(String::new()),
            syncing: signal(HashMap::new()),
            sync_progress: signal(HashMap::new()),
            sync_verb: signal(HashMap::new()),
            fetching_all: signal(false),
            fetch_all_count: signal((0, 0)),
            last_fetch: signal(HashMap::new()),
            terminal_cwd: signal(None),
            terminal: super::terminal_view::TerminalState::new(first_terminal),
            search: SearchState {
                query: signal(String::new()),
                options: signal(Options::default()),
                results: signal(Results::default()),
                searched: signal(None),
                error: signal(None),
                running: signal(false),
                active: signal(None),
                collapsed: signal(HashSet::new()),
                all_names: signal(false),
                this_repo: signal(false),
                scroll_top: signal(0),
                field: element_ref(),
                cancel: stored(Arc::new(AtomicBool::new(false))),
                generation: stored(0),
                stale: stored(false),
            },
            find: super::find_bar::FindState::new(),
            stats: super::stats_panel::StatsState::new(),
            worktrees: super::worktrees::WorktreesState::new(),
            machines: super::machines::MachinesState::new(shell.machine_reach),
            reveal: stored(None),
            dialog: signal(None),
            toasts: Toasts::new(),
            overview: signal(false),
            machine_menu: signal(false),
            repo_menu: signal(false),
            branch_menu: signal(false),
        };
        // The Stats tab's range, as the project last had it.
        let span = shell.read_store(|store| store.stats_span.get(&project).cloned());
        if let Some(span) = span.as_deref().and_then(crate::git::stats::Span::from_key) {
            ws.stats.span.set(span);
        }
        match home {
            Some(home) => ws.open_remote_project(project, home),
            None => ws.open_project(project),
        }
        super::machines::follow(ws);
        ws
    }

    /// Runs `future` as a task of the window, not of whatever started it.
    pub fn task(self, future: impl Future<Output = ()> + 'static) {
        let root = self.root.with(|root| *root);
        root.run(move || {
            spawn(future);
        });
    }

    /// `work` off the engine thread; its result.
    async fn off<R: Send + 'static>(work: impl FnOnce() -> R + Send + 'static) -> R {
        blocking(work).await.expect("background work panicked")
    }

    // --- Project -------------------------------------------------------------

    fn open_project(self, project: PathBuf) {
        self.tree.update(|tree| tree.reset(&project));
        self.watch_project(&project);
        self.project.set(Some(project));
        self.loading.set(true);
        self.refresh();
        self.schedule_search(false);
    }

    /// Opens the project at `address`, which is only on another machine:
    /// every pane shows that machine's copy, read once the tab shows.
    fn open_remote_project(self, address: PathBuf, home: RemoteProject) {
        self.project.set(Some(address));
        self.active_machine.set(Some(home.machine));
        self.remote_loading.set(true);
        if self.terminal_open.get_untracked() {
            self.terminal_cwd.set(self.terminal_start());
        }
        let read = stored(false);
        effect(move || {
            if self.on_screen.get() && !read.replace(true) {
                untracked(|| self.refresh_remote(false));
            }
        });
    }

    /// Where the project is, when it is only on another machine.
    pub fn home(self) -> Option<RemoteProject> {
        self.home.with(|home| home.clone())
    }

    /// Refreshes whenever files under `project` change: the repositories
    /// the changed files are in. Without a watcher (it can fail on exotic
    /// file systems) the app still refreshes on demand.
    fn watch_project(self, project: &Path) {
        self.stop_watching();
        if !self.shell.watches() {
            return;
        }
        let Ok(watcher) = ProjectWatcher::new(project) else {
            return;
        };
        let watcher = Rc::new(watcher);
        self.project_watcher
            .with(|slot| *slot = Some(watcher.clone()));
        let root = self.root.with(|root| *root);
        let ticker = root.run(|| {
            set_interval(WATCH_INTERVAL, move || {
                if let Some(changes) = watcher.take() {
                    self.files_changed(&changes);
                }
            })
        });
        self.watcher.with(|slot| *slot = Some(ticker));
    }

    fn stop_watching(self) {
        if let Some(ticker) = self.watcher.with(Option::take) {
            ticker.cancel();
        }
        self.project_watcher.with(|slot| *slot = None);
    }

    /// Follows files that changed on disk: reads again the repositories
    /// they are in (all of them, and looks for new ones, when unsure).
    /// Always local-only: never fires SSH calls when browsing another machine.
    pub fn files_changed(self, changes: &Changes) {
        let Some(project) = self.project.get_untracked() else {
            return;
        };
        let repos: Vec<PathBuf> = self
            .repos
            .with_untracked(|repos| repos.iter().map(|repo| repo.path.clone()).collect());
        let scope = changed_scope(&project, &repos, changes);
        self.request_local_refresh(scope);
    }

    /// Looks for the project's repositories again and re-reads each one's
    /// status, the file tree, then the shown file (⌘R).
    pub fn refresh(self) {
        if self.is_remote_untracked() {
            self.refresh_remote(false);
        } else {
            self.request_local_refresh(Some(RefreshScope::Discover));
        }
    }

    /// Re-reads the status of every known repository, after an action
    /// that may have changed any of them.
    pub fn refresh_status(self) {
        if self.is_remote_untracked() {
            self.refresh_remote(false);
        } else {
            self.request_local_refresh(Some(RefreshScope::All));
        }
    }

    /// Re-reads `repo`'s status, after an action on it.
    pub fn refresh_repo(self, repo: &Path) {
        if self.is_remote_untracked() {
            self.refresh_remote(false);
        } else {
            self.request_local_refresh(Some(RefreshScope::Repos(HashSet::from([
                repo.to_path_buf()
            ]))));
        }
    }

    /// Refreshes the specific `target` an async operation acted on (even if the
    /// user switched machines while it ran).
    pub fn refresh_target(self, target: &git::Target) {
        match target {
            git::Target::Local(path) => {
                self.request_local_refresh(Some(RefreshScope::Repos(HashSet::from(
                    [path.clone()],
                ))));
            }
            git::Target::Remote { machine, path } => {
                if self.active_machine.get_untracked().as_deref() == Some(machine.id.as_str()) {
                    self.refresh_remote(false);
                } else {
                    // Refresh cached snapshot quietly in background.
                    let machine = machine.clone();
                    let copy = path.clone();
                    let name = self
                        .anchor_untracked()
                        .map(|r| r.name)
                        .unwrap_or_else(|| display_name(Path::new(&copy)));
                    self.task(async move {
                        let id = machine.id.clone();
                        let loaded = Self::off(move || {
                            crate::machine::remote::load_repo(&machine, &copy, name)
                        })
                        .await;
                        if let Ok(repo) = loaded {
                            self.remote_repos.update(|all| {
                                all.insert((id, repo.path.to_string_lossy().into_owned()), repo);
                            });
                        }
                    });
                }
            }
        }
    }

    /// Reloads the local file tree and, for `scope`, local repositories.
    pub fn request_refresh(self, scope: Option<RefreshScope>) {
        self.request_local_refresh(scope);
    }

    fn request_local_refresh(self, scope: Option<RefreshScope>) {
        // A project that is only on another machine has nothing here to read.
        if self.project.with_untracked(Option::is_none) || self.home().is_some() {
            return;
        }
        let local_view = !self.is_remote_untracked();
        if local_view {
            self.tree.update(FileTree::reload);
            // Saved edits and new files show up in the results. A search
            // running is not started over, or files changing faster than it
            // ends would keep it from ever ending: it runs again after.
            if self.tab.get_untracked() == Tab::Search
                && self.search.searched.with_untracked(Option::is_some)
            {
                if self.search.running.get_untracked() {
                    self.search.stale.with(|stale| *stale = true);
                } else {
                    self.schedule_search(false);
                }
            }
        }
        let Some(scope) = scope else {
            return;
        };
        let start = self.refreshing.with(|refreshing| {
            if refreshing.running {
                refreshing.pending = Some(match refreshing.pending.take() {
                    Some(pending) => pending.merge(scope.clone()),
                    None => scope.clone(),
                });
                false
            } else {
                refreshing.running = true;
                true
            }
        });
        if start {
            self.run_refresh(scope);
        }
    }

    /// Whether a read of repositories is running or waiting to.
    pub fn is_refreshing(self) -> bool {
        self.refreshing.with(|refreshing| refreshing.running)
    }

    fn run_refresh(self, scope: RefreshScope) {
        let Some(project) = self.project.get_untracked() else {
            self.refreshing
                .with(|refreshing| *refreshing = Refreshing::default());
            return;
        };
        let (known, paths) = self.repos.with_untracked(|repos| {
            (
                known(repos),
                repos
                    .iter()
                    .map(|repo| repo.path.clone())
                    .collect::<Vec<_>>(),
            )
        });
        let discover = scope == RefreshScope::Discover;
        self.task(async move {
            let loaded = Self::off(move || match scope {
                RefreshScope::Discover => (load_repos(&project, &known), true),
                RefreshScope::All => (reload_repos(&project, &paths, &known), true),
                RefreshScope::Repos(only) => {
                    let paths: Vec<PathBuf> = paths
                        .into_iter()
                        .filter(|path| only.contains(path))
                        .collect();
                    (reload_repos(&project, &paths, &known), false)
                }
            })
            .await;
            self.apply_repos(loaded.0, loaded.1, discover);
            // What the Worktrees tab shows follows the files.
            if self.tab.get_untracked() == Tab::Worktrees && self.on_screen.get_untracked() {
                super::worktrees::load(self);
            }
            let next = self.refreshing.with(|refreshing| {
                let next = refreshing.pending.take();
                refreshing.running = next.is_some();
                next
            });
            if let Some(next) = next {
                self.run_refresh(next);
            }
        });
    }

    /// Takes what a refresh read: every repository when `whole`, otherwise
    /// some of them, each in its place.
    fn apply_repos(self, loaded: Vec<Repo>, whole: bool, discovered: bool) {
        // Repositories whose HEAD moved: what the machines' copies have
        // that they lack is counted again.
        let moved: Vec<PathBuf> = self.repos.with_untracked(|repos| {
            loaded
                .iter()
                .filter(|new| {
                    repos.iter().any(|old| {
                        old.path == new.path
                            && (old.status.head != new.status.head
                                || old.status.branch != new.status.branch)
                    })
                })
                .map(|repo| repo.path.clone())
                .collect()
        });
        let active = self.active_repo.get_untracked();
        let touched_active = whole
            || loaded
                .iter()
                .any(|repo| Some(&repo.path) == active.as_ref());
        batch(|| {
            let changed = self.repos.with_untracked(|repos| {
                if whole {
                    *repos != loaded
                } else {
                    loaded
                        .iter()
                        .any(|new| repos.iter().any(|old| old.path == new.path && old != new))
                }
            });
            if changed {
                self.repos.update(|repos| {
                    if whole {
                        *repos = loaded.clone();
                    } else {
                        for new in &loaded {
                            if let Some(slot) = repos.iter_mut().find(|old| old.path == new.path) {
                                *slot = new.clone();
                            }
                        }
                    }
                });
            }
            // git's own record of the last fetch counts too.
            let newer: Vec<(RepoKey, SystemTime)> = self.last_fetch.with_untracked(|last| {
                loaded
                    .iter()
                    .filter_map(|repo| Some(((None, repo.path.clone()), repo.fetch_head?)))
                    .filter(|(key, at)| last.get(key).is_none_or(|known| known < at))
                    .collect()
            });
            if !newer.is_empty() {
                self.last_fetch.update(|last| last.extend(newer));
            }
            let first = self.loading.get_untracked();
            if first {
                self.loading.set(false);
            }
            self.refreshes.update(|n| *n += 1);
            self.reconcile_active();
            // Another machine picked before there was a repository to show
            // its copy of.
            if first && self.is_remote_untracked() && !self.remote_loading.get_untracked() {
                self.refresh_remote(false);
            }
            if !self.is_remote_untracked() {
                self.reconcile_shown();
                self.reconcile_picks();
            }
            // A terminal open since launch starts once the repository it
            // starts in is known.
            if self.terminal_open.get_untracked()
                && self.terminal_cwd.with_untracked(Option::is_none)
            {
                self.terminal_cwd.set(self.terminal_start());
            }
        });
        if discovered {
            let paths: Vec<PathBuf> = self
                .repos
                .with_untracked(|repos| repos.iter().map(|repo| repo.path.clone()).collect());
            self.project_watcher.with(|watcher| {
                if let Some(watcher) = watcher {
                    watcher.set_repos(&paths);
                }
            });
        }
        if !self.is_remote_untracked() {
            self.load_shown();
            if touched_active && self.tab.get_untracked() == Tab::History {
                self.load_history(false);
            }
        }
        if !moved.is_empty() {
            super::machines::recount(self, moved);
        }
    }

    /// Selects a repository once there are some: the one selected when the
    /// project was last open, else the first with changes, else the first.
    /// It stays selected (clean or not, whatever the others do) until the
    /// user picks another or it goes away.
    fn reconcile_active(self) {
        let chosen = self.active_repo.get_untracked();
        let project = self.project.get_untracked();
        let remembered = project.and_then(|project| {
            self.shell
                .read_store(|store| store.selected_repo.get(&project).cloned())
        });
        let pick = self.repos.with_untracked(|repos| {
            let known = |path: &PathBuf| repos.iter().any(|repo| repo.path == *path);
            if chosen.as_ref().is_some_and(known) {
                return None;
            }
            remembered
                .filter(known)
                .or_else(|| Some(repos[active_index(repos, None)?].path.clone()))
        });
        if let Some(path) = pick {
            self.set_active_repo(path);
        }
    }

    /// Stops showing a change that no longer exists or a file that is gone.
    fn reconcile_shown(self) {
        let remote = self.is_remote_untracked();
        let still_there = match self.shown.get_untracked() {
            None => return,
            // Unsaved edits outlive the file; saving writes it again.
            // Remote paths cannot be stat'd locally; load_file reports if gone.
            Some(Shown::File(path)) => remote || path.is_file() || self.is_dirty(),
            // A commit stays valid whatever the worktree does.
            Some(Shown::Commit { .. }) => return,
            Some(Shown::Change(selection)) => self.find_repo(&selection.repo).is_some_and(|repo| {
                repo.status.entries.iter().any(|entry| {
                    entry.path == selection.path
                        && if selection.staged {
                            entry.staged.is_some()
                        } else {
                            entry.unstaged.is_some()
                        }
                })
            }),
        };
        if !still_there {
            self.shown.set(None);
            self.editing.set(None);
        }
    }

    /// Forgets picked rows whose change or file is gone.
    fn reconcile_picks(self) {
        let changes = self.change_selections();
        self.picked
            .update(|picked| picked.retain(|selection| changes.contains(selection)));
        self.picked_anchor.with(|anchor| {
            if anchor
                .as_ref()
                .is_some_and(|anchor| !changes.contains(anchor))
            {
                *anchor = None;
            }
        });
        if !self.is_remote_untracked() {
            self.tree_picked
                .update(|picked| picked.retain(|path| path.exists()));
            self.tree_anchor.with(|anchor| {
                if anchor.as_ref().is_some_and(|path| !path.exists()) {
                    *anchor = None;
                }
            });
        }
    }

    /// Narrows the picks back to what is shown (Esc).
    pub fn clear_extra_picks(self) {
        let shown = self.shown.get_untracked();
        self.picked.update(|picked| {
            picked.retain(
                |selection| matches!(&shown, Some(Shown::Change(open)) if open == selection),
            )
        });
        self.tree_picked.update(|picked| {
            picked.retain(|path| matches!(&shown, Some(Shown::File(open)) if open == path))
        });
    }

    pub fn clear_picks(self) {
        self.picked.set(Vec::new());
        self.picked_anchor.with(|anchor| *anchor = None);
        self.tree_picked.set(Vec::new());
        self.tree_anchor.with(|anchor| *anchor = None);
    }

    /// Whether the workspace is currently viewing another machine (tracked).
    pub fn is_remote(self) -> bool {
        self.active_machine.with(Option::is_some)
    }

    /// Whether the workspace is currently viewing another machine (untracked).
    pub fn is_remote_untracked(self) -> bool {
        self.active_machine.with_untracked(Option::is_some)
    }

    /// The selected remote machine, if viewing one (tracked).
    pub fn active_machine_info(self) -> Option<crate::machine::Machine> {
        let id = self.active_machine.get()?;
        self.shell
            .machines
            .with(|all| all.iter().find(|m| m.id == id).cloned())
    }

    /// The selected remote machine, if viewing one (untracked).
    pub fn active_machine_untracked(self) -> Option<crate::machine::Machine> {
        let id = self.active_machine.get_untracked()?;
        super::machines::machine_of(self.shell, &id)
    }

    /// The selected local repository (tracked): always This Machine's copy.
    pub fn local_active(self) -> Option<Repo> {
        let chosen = self.active_repo.get();
        self.repos
            .with(|repos| Some(repos[active_index(repos, chosen.as_deref())?].clone()))
    }

    pub fn local_active_untracked(self) -> Option<Repo> {
        untracked(|| self.local_active())
    }

    /// The selected repository, whichever machine's copy shows (tracked):
    /// what its copies on every machine are kept by. The one here, or the
    /// project itself when it is only on another machine.
    pub fn anchor(self) -> Option<Anchor> {
        if self.home().is_some() {
            let path = self.project.get()?;
            return Some(Anchor {
                name: display_name(&path),
                path,
            });
        }
        self.local_active().map(|repo| Anchor {
            path: repo.path,
            name: repo.name,
        })
    }

    pub fn anchor_untracked(self) -> Option<Anchor> {
        untracked(|| self.anchor())
    }

    /// The active repository (tracked): This Machine's copy when local, or the
    /// selected remote machine's loaded copy when viewing a remote machine.
    pub fn active(self) -> Option<Repo> {
        let Some(machine_id) = self.active_machine.get() else {
            return self.local_active();
        };
        let anchor = self.anchor()?;
        let copy = self
            .remote_copy
            .with(|map| map.get(&(machine_id.clone(), anchor.path.clone())).cloned())?;
        self.remote_repos
            .with(|map| map.get(&(machine_id, copy)).cloned())
    }

    fn active_untracked(self) -> Option<Repo> {
        untracked(|| self.active())
    }

    /// Finds `repo` in the active machine's repositories (untracked).
    pub fn find_repo(self, path: &Path) -> Option<Repo> {
        if self.is_remote_untracked() {
            return self.active_untracked().filter(|repo| repo.path == path);
        }
        self.repos
            .with_untracked(|repos| repos.iter().find(|r| r.path == path).cloned())
    }

    /// Builds a [`git::Target`] for `repo` on the currently active machine.
    pub fn target_for(self, repo: &Path) -> git::Target {
        if let Some(machine) = self.active_machine_untracked() {
            git::Target::remote(machine, repo.to_string_lossy().into_owned())
        } else {
            git::Target::local(repo)
        }
    }

    /// The [`git::Target`] of the currently active repository.
    pub fn active_target(self) -> Option<git::Target> {
        self.active_untracked()
            .map(|repo| self.target_for(&repo.path))
    }

    /// Key for per-repository maps (`syncing`, `last_fetch`, `drafts`) on the
    /// active machine.
    pub fn repo_key(self, repo: &Path) -> RepoKey {
        (self.active_machine.get_untracked(), repo.to_path_buf())
    }

    /// The root folder shown in the Files tab (tracked): local project folder
    /// when on This Machine, or the active remote copy folder when remote.
    pub fn tree_root(self) -> Option<PathBuf> {
        if self.is_remote() {
            self.active().map(|repo| repo.path)
        } else {
            self.project.get()
        }
    }

    /// Joins `rel` (slash-separated) onto `repo`, using the remote machine's
    /// path separator when viewing a remote machine.
    pub fn join_repo_file(self, repo: &Path, rel: &str) -> PathBuf {
        if let Some(machine) = self.active_machine_untracked() {
            PathBuf::from(machine.join_path(&repo.to_string_lossy(), rel))
        } else {
            repo.join(rel)
        }
    }

    /// Relative slash-separated path of `full` inside `root` (works across Unix
    /// and Windows remote paths).
    pub fn relative_in(self, root: &Path, full: &Path) -> Option<String> {
        if !self.is_remote_untracked() {
            let rel = full.strip_prefix(root).ok()?;
            let parts: Vec<String> = rel
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            return (!parts.is_empty()).then(|| parts.join("/"));
        }
        let root_s = root.to_string_lossy();
        let root_s = root_s.trim_end_matches(['/', '\\']);
        let full_s = full.to_string_lossy();
        let rest = full_s.strip_prefix(root_s)?;
        let rest = rest.strip_prefix('/').or_else(|| rest.strip_prefix('\\'))?;
        let norm = rest.replace('\\', "/");
        (!norm.is_empty()).then_some(norm)
    }

    /// Switches the workspace to `machine_id` (`None` = This Machine,
    /// `Some(id)` = remote machine), optionally picking a specific `copy` path.
    /// Settles unsaved edits first. A project that is only on another machine
    /// goes back to that one instead of This Machine.
    pub fn set_active_machine(self, machine_id: Option<String>, copy: Option<String>) {
        let machine_id = machine_id.or_else(|| self.home().map(|home| home.machine));
        self.task(async move {
            let current_machine = self.active_machine.get_untracked();
            let local_path = self.anchor_untracked().map(|r| r.path);
            let current_copy = match (&current_machine, &local_path) {
                (Some(id), Some(lp)) => self
                    .remote_copy
                    .with_untracked(|m| m.get(&(id.clone(), lp.clone())).cloned()),
                _ => None,
            };
            if current_machine == machine_id && (copy.is_none() || copy == current_copy) {
                return;
            }
            if !self.settle_unsaved().await {
                return;
            }
            // Save current commit draft under old (machine, repo) key.
            let old_key = self
                .active_untracked()
                .map(|r| (current_machine.clone(), r.path));
            let old_message = self.commit_message.get_untracked();
            let prefilled = self
                .amend_prefill
                .with(|p| p.take())
                .is_some_and(|p| self.amend.get_untracked() && p == old_message);
            if let Some(old_key) = old_key {
                self.drafts.with(|drafts| {
                    if !prefilled && !old_message.trim().is_empty() {
                        drafts.insert(old_key, old_message);
                    } else {
                        drafts.remove(&old_key);
                    }
                });
            }

            // Drop any in-flight reads from the previous machine.
            self.gens.with(|g| {
                g.diff += 1;
                g.history += 1;
                g.commit_files += 1;
                g.scope += 1;
            });
            self.remote_gen.with(|g| *g += 1);
            self.tree_gen.with(|g| *g += 1);
            self.search.generation.with(|g| *g += 1);
            self.search
                .cancel
                .with(|c| c.store(true, Ordering::Relaxed));

            batch(|| {
                self.active_machine.set(machine_id.clone());
                if let (Some(id), Some(lp), Some(c)) = (&machine_id, &local_path, &copy) {
                    self.remote_copy.update(|map| {
                        map.insert((id.clone(), lp.clone()), c.clone());
                    });
                }
                self.remote_issue.set(None);
                self.remote_loading.set(false);
                self.shown.set(None);
                self.editing.set(None);
                self.diff.set(None);
                self.preview.set(None);
                self.media.set(None);
                self.diff_error.set(None);
                self.error.set(None);
                self.picked.set(Vec::new());
                self.picked_anchor.with(|a| *a = None);
                self.tree_picked.set(Vec::new());
                self.tree_anchor.with(|a| *a = None);
                self.history.set(Vec::new());
                self.history_more.set(false);
                self.history_file.set(None);
                self.history_lines.set(None);
                self.history_changes.set(HashMap::new());
                self.commit_files.set(None);
                self.commit_files_folded.set(false);
                self.return_to.set(None);
                self.branch_prompt.set(None);
                self.amend.set(false);
                self.commit_tag_on.set(false);
                self.commit_tag.set(String::new());
                self.overview.set(false);
                self.worktrees.picked.set(None);
                self.worktrees.info.set(HashMap::new());
                self.worktrees.shared.set(HashMap::new());
                self.worktrees.unmerged.set(None);
                self.search.results.set(Results::default());
                self.search.searched.set(None);
                self.search.running.set(false);
                self.search.error.set(None);
                self.search.active.set(None);
            });

            // Restore draft commit message for the new (machine, repo).
            let new_draft = self
                .active_untracked()
                .and_then(|r| {
                    self.drafts
                        .with(|d| d.remove(&(machine_id.clone(), r.path)))
                })
                .unwrap_or_default();
            self.commit_message.set(new_draft);

            match machine_id {
                Some(id) => {
                    // Sync open terminal drawer to this machine.
                    if self.terminal_open.get_untracked() {
                        let dir = copy.or_else(|| {
                            local_path.as_ref().and_then(|lp| {
                                self.remote_copy
                                    .with_untracked(|m| m.get(&(id.clone(), lp.clone())).cloned())
                            })
                        });
                        super::terminal_view::open_on_machine_in(self, &id, dir);
                    }
                    self.tree.set(FileTree::default());
                    self.refresh_remote(false);
                }
                None => {
                    if let Some(project) = self.project.get_untracked() {
                        self.tree.update(|tree| tree.reset(&project));
                    }
                    if self.terminal_open.get_untracked() {
                        self.terminal
                            .shown
                            .set(super::terminal_view::SessionKey::LOCAL);
                    }
                    if self.tab.get_untracked() == Tab::History {
                        self.load_history(false);
                    }
                    if self.tab.get_untracked() == Tab::Worktrees {
                        super::worktrees::load(self);
                    }
                    if self.tab.get_untracked() == Tab::Search
                        && !self.search.query.get_untracked().trim().is_empty()
                    {
                        self.schedule_search(false);
                    }
                }
            }
        });
    }

    /// Switches to another copy or worktree on the currently selected remote
    /// machine in-place.
    pub fn set_remote_copy(self, copy: String) {
        let Some(id) = self.active_machine.get_untracked() else {
            return;
        };
        self.set_active_machine(Some(id), Some(copy));
    }

    /// Refreshes the currently selected remote machine's copy in a single SSH
    /// call (`remote::load_repo`), connecting or finding copies first if needed.
    pub fn refresh_remote(self, force_find: bool) {
        let Some(machine_id) = self.active_machine.get_untracked() else {
            return;
        };
        let Some(machine) = super::machines::machine_of(self.shell, &machine_id) else {
            if self.home().is_none_or(|home| home.machine != machine_id) {
                self.set_active_machine(None, None);
            }
            return;
        };
        let Some(local_repo) = self.anchor_untracked() else {
            return;
        };
        let wanted = super::machines::Wanted::of(self.shell, &local_repo.path);
        let generation = self.remote_gen.with(|g| {
            *g += 1;
            *g
        });
        let known_copy = self
            .remote_copy
            .with_untracked(|m| {
                m.get(&(machine_id.clone(), local_repo.path.clone()))
                    .cloned()
            })
            .or_else(|| {
                untracked(|| super::machines::known(self, &local_repo.path, &machine_id).copy)
            });
        let cached_copies = if force_find {
            None
        } else {
            untracked(|| super::machines::known(self, &local_repo.path, &machine_id).copies)
                .or_else(|| {
                    self.shell
                        .read_store(|store| store.machine_copies(&machine_id, &local_repo.path))
                })
        };
        let chosen = self.shell.read_store(|store| {
            store
                .chosen_copy(&machine_id, &local_repo.path)
                .map(str::to_string)
        });
        let has_cached_repo = known_copy.as_ref().is_some_and(|c| {
            self.remote_repos
                .with_untracked(|m| m.contains_key(&(machine_id.clone(), c.clone())))
        });
        if !has_cached_repo {
            self.remote_loading.set(true);
        }

        let repo_name = local_repo.name.clone();
        let m_name = machine.name.clone();
        let m_id = machine_id.clone();

        self.task(async move {
            let outcome = Self::off(move || {
                let mut m = machine;
                let mut learned = None;
                if m.git.is_none() {
                    match crate::machine::remote::connect(&m) {
                        Ok(probe) => {
                            m.learn(&probe);
                            let missing = probe.git.is_none();
                            learned = Some(probe);
                            if missing {
                                return (
                                    m,
                                    learned,
                                    None,
                                    Err(crate::machine::MachineError {
                                        kind: crate::machine::ErrorKind::GitMissing,
                                        message: "git was not found on the machine's PATH or where package managers put it".into(),
                                    }),
                                );
                            }
                        }
                        Err(err) => return (m, None, None, Err(err)),
                    }
                }
                let located = match super::machines::locate(
                    &wanted,
                    &m,
                    cached_copies,
                    chosen,
                    force_find,
                ) {
                    Ok(located) => located,
                    Err(err) => return (m, learned, None, Err(err)),
                };
                let copies = located.copies;
                let searched_copies = located.found.map(|(found, _)| found);
                // Pick the explicit copy if present (including a linked worktree),
                // else the first discovered copy.
                let copy = known_copy
                    .filter(|c| !force_find || copies.contains(c))
                    .or_else(|| copies.first().cloned());
                let Some(copy) = copy else {
                    return (m, learned, searched_copies, Ok(None));
                };
                let loaded = crate::machine::remote::load_repo(&m, &copy, repo_name);
                (m, learned, searched_copies, loaded.map(Some))
            })
            .await;

            if self.remote_gen.with(|g| *g) != generation {
                return;
            }
            if self.active_machine.get_untracked().as_deref() != Some(m_id.as_str()) {
                return;
            }
            let (m, learned, searched_copies, result) = outcome;
            let now = crate::machine::now();
            let answered = match &result {
                Ok(_) => true,
                Err(err) => err.kind != crate::machine::ErrorKind::Offline,
            };
            // A project that is not here is told by its remotes there: one
            // added since counts from now on.
            let urls: Option<Vec<String>> = match &result {
                Ok(Some(repo)) if self.home().is_some_and(|home| home.machine == m_id) => Some(
                    repo.remotes
                        .iter()
                        .filter_map(|remote| crate::machine::remote::normalize_url(&remote.url))
                        .collect(),
                ),
                _ => None,
            };
            if let Some(urls) = urls
                && self.shell.read_store(|store| {
                    store.projects.contains(&local_repo.path)
                        && store
                            .remote_identity
                            .get(&local_repo.path)
                            .is_none_or(|identity| urls.iter().any(|u| !identity.urls.contains(u)))
                })
            {
                self.shell.update_store(|store| {
                    let identity = store
                        .remote_identity
                        .entry(local_repo.path.clone())
                        .or_default();
                    identity.urls = urls;
                });
            }
            if learned.is_some() || answered || searched_copies.is_some() {
                self.shell.update_store(|store| {
                    if let Some(probe) = &learned
                        && let Some(slot) = store.machine_mut(&m_id)
                    {
                        slot.learn(probe);
                    }
                    if answered && store.machine(&m_id).is_some() {
                        store.saw_machine(&m_id, now);
                    }
                    if let Some(copies) = &searched_copies {
                        store.set_machine_copies(&m_id, &local_repo.path, copies.clone());
                    }
                });
            }
            super::machines::note_reach(self.shell, &m_id, result.as_ref().err());

            self.remote_loading.set(false);
            match result {
                Ok(Some(repo)) => {
                    let copy_str = repo.path.to_string_lossy().into_owned();
                    let copy_path = repo.path.clone();
                    let tree_needs_init = self.tree.with_untracked(|t| {
                        !t.expanded_dirs().contains(&copy_path)
                    });
                    batch(|| {
                        self.remote_issue.set(None);
                        self.remote_copy.update(|map| {
                            map.insert((m_id.clone(), local_repo.path.clone()), copy_str.clone());
                        });
                        self.remote_repos.update(|map| {
                            map.insert((m_id.clone(), copy_str.clone()), repo.clone());
                        });
                        if let Some(fh) = repo.fetch_head {
                            let key = (Some(m_id.clone()), copy_path.clone());
                            let newer = self
                                .last_fetch
                                .with_untracked(|last| last.get(&key).is_none_or(|k| *k < fh));
                            if newer {
                                self.last_fetch.update(|last| {
                                    last.insert(key, fh);
                                });
                            }
                        }
                        self.refreshes.update(|n| *n += 1);
                        self.reconcile_shown();
                        self.reconcile_picks();
                    });
                    // Restore draft if box is empty and we didn't have one yet.
                    if self.commit_message.get_untracked().is_empty()
                        && let Some(draft) = self
                            .drafts
                            .with(|d| d.remove(&(Some(m_id.clone()), copy_path.clone())))
                    {
                        self.commit_message.set(draft);
                    }
                    if tree_needs_init {
                        self.tree.update(|t| t.reset_remote(&copy_path));
                        self.load_remote_dir(m, copy_path);
                    }
                    self.load_shown();
                    if self.tab.get_untracked() == Tab::History {
                        self.load_history(false);
                    }
                    if self.tab.get_untracked() == Tab::Worktrees {
                        super::worktrees::load(self);
                    }
                    if self.tab.get_untracked() == Tab::Search
                        && !self.search.query.get_untracked().trim().is_empty()
                    {
                        self.schedule_search(false);
                    }
                }
                Ok(None) => {
                    self.remote_issue.set(Some(RemoteViewIssue::NotFound {
                        machine_name: m_name,
                        repo_name: local_repo.name,
                    }));
                }
                Err(err) if err.kind == crate::machine::ErrorKind::Offline => {
                    self.remote_issue
                        .set(Some(RemoteViewIssue::Offline { machine_name: m_name }));
                }
                Err(err) => {
                    self.remote_issue
                        .set(Some(RemoteViewIssue::Error { machine: m, error: err }));
                }
            }
        });
    }

    /// Loads children of a remote directory into `self.tree`.
    pub fn load_remote_dir(self, machine: crate::machine::Machine, dir: PathBuf) {
        let generation = self.tree_gen.with(|g| *g);
        let dir_s = dir.to_string_lossy().into_owned();
        let expected_id = machine.id.clone();
        self.task(async move {
            let m = machine.clone();
            let listed = Self::off(move || crate::machine::remote::read_dir(&m, &dir_s)).await;
            if self.tree_gen.with(|g| *g) != generation {
                return;
            }
            if self.active_machine.get_untracked().as_deref() != Some(expected_id.as_str()) {
                return;
            }
            match listed {
                Ok(entries) => {
                    let root_s = dir.to_string_lossy();
                    let mapped: Vec<(PathBuf, String, bool)> = entries
                        .into_iter()
                        .map(|e| {
                            let child = PathBuf::from(machine.join_path(&root_s, &e.name));
                            (child, e.name, e.is_dir)
                        })
                        .collect();
                    self.tree.update(|t| t.set_children(&dir, mapped));
                }
                Err(_) => {
                    self.tree.update(|t| t.finish_loading(&dir));
                }
            }
        });
    }

    /// What the editor holds now.
    pub fn editor_value(self) -> SharedString {
        self.editor_text.with(|text| text.clone())
    }

    /// The rich editor's session, while a Markdown file shows in it.
    pub fn rich_session(self) -> Option<EditorSession> {
        self.rich
            .with(|rich| rich.as_ref().map(|rich| rich.session.clone()))
    }

    /// What the find bar has the rich editor's document mark, while a
    /// Markdown file shows in it.
    pub fn rich_marks(self) -> Option<super::find_bar::RichMarks> {
        self.rich
            .with(|rich| rich.as_ref().map(|rich| rich.marks.clone()))
    }

    fn shows_rich(self) -> bool {
        self.look() == Some(Look::Rich)
    }

    /// How the open file shows, if one is open.
    fn look(self) -> Option<Look> {
        self.editing
            .with_untracked(|editing| editing.as_ref().map(|e| e.look))
    }

    pub fn is_dirty(self) -> bool {
        self.editing
            .with_untracked(|editing| editing.as_ref().is_some_and(|editing| editing.dirty))
    }

    /// Settles unsaved edits: true when it is fine to go on (saved,
    /// dropped, or none), false when the user cancelled or saving failed.
    pub async fn settle_unsaved(self) -> bool {
        let Some(path) = self
            .editing
            .with_untracked(|editing| editing.as_ref().filter(|e| e.dirty).map(|e| e.path.clone()))
        else {
            return true;
        };
        let answer = choose(
            format!("Save changes to “{}”?", display_name(&path)),
            "Your edits are lost if you don't save them.".into(),
            &["Save", "Don't Save"],
        )
        .await;
        match answer.as_deref() {
            Some("Save") => self.save_edits().await,
            Some(_) => {
                self.editing.set(None);
                true
            }
            None => false,
        }
    }

    /// Shows `shown`, first settling any unsaved edits.
    pub fn open(self, shown: Shown) {
        if self.shown.get_untracked().as_ref() == Some(&shown) {
            return;
        }
        if !self.is_dirty() {
            self.show(shown);
            return;
        }
        self.task(async move {
            if self.settle_unsaved().await {
                self.show(shown);
            }
        });
    }

    /// Updates the dirty mark from the editor's text.
    pub fn editor_changed(self, value: &SharedString) {
        self.follow_editor(value, false);
        self.blame.edited(self);
    }

    /// Takes the editor's text; `unwritten`: it has edits the text does
    /// not show, which leave it unsaved too.
    fn follow_editor(self, value: &SharedString, unwritten: bool) {
        self.editor_text.with(|text| *text = value.clone());
        let flips = self.editing.with_untracked(|editing| {
            editing
                .as_ref()
                .is_some_and(|editing| (*value != editing.saved || unwritten) != editing.dirty)
        });
        if flips {
            self.editing.update(|editing| {
                if let Some(editing) = editing {
                    editing.dirty = !editing.dirty;
                }
            });
        }
    }

    /// Follows an edit in the rich editor: its Markdown is the file's text.
    pub fn rich_changed(self) {
        let changed = self
            .rich
            .with(|rich| rich.as_ref().map(|doc| (doc.text(), doc.has_unwritable())));
        if let Some((text, unwritable)) = changed {
            self.follow_editor(&text, unwritable);
        }
        super::find_bar::rich_edited(self);
    }

    /// Switches a Markdown file between its text and the rich editor (or
    /// the preview, when the rich editor would drop part of the text),
    /// unsaved edits and all.
    pub fn toggle_raw(self) {
        let look = self.editing.with_untracked(|editing| {
            editing
                .as_ref()
                .filter(|e| is_markdown(&e.path))
                .map(|e| e.look)
        });
        match look {
            Some(Look::Rich | Look::Preview) => self.show_raw(),
            Some(Look::Text) => match self.markdown_look(&self.editor_value()) {
                Look::Text => self
                    .error
                    .set(Some("This file could not be read as Markdown.".into())),
                look => self.restart_editor(look),
            },
            None => {}
        }
    }

    /// Shows the open file as its text, in the code editor.
    pub fn show_raw(self) {
        self.rich.with(|rich| *rich = None);
        self.restart_editor(Look::Text);
    }

    /// How Markdown `text` shows: in the rich editor, read into it, unless
    /// the editor would drop part of it (front matter, HTML, ...): then
    /// rendered, read-only. As text when it cannot be read.
    fn markdown_look(self, text: &SharedString) -> Look {
        if !super::markdown_view::source_losses(text).is_empty() {
            self.rich.with(|rich| *rich = None);
            return Look::Preview;
        }
        if self.read_rich(text) {
            Look::Rich
        } else {
            Look::Text
        }
    }

    /// Reads `text` into the rich editor's document: false when it cannot
    /// be read as Markdown.
    fn read_rich(self, text: &SharedString) -> bool {
        let doc = RichDoc::read(text);
        let read = doc.is_some();
        self.rich.with(|rich| *rich = doc);
        read
    }

    /// Starts the editor over with what it holds, shown as `look`.
    fn restart_editor(self, look: Look) {
        let load = self.gens.with(|gens| {
            gens.load += 1;
            gens.load
        });
        self.editing.update(|editing| {
            if let Some(editing) = editing {
                editing.look = look;
                editing.load = load;
            }
        });
    }

    /// Saves the open file (⌘S).
    pub fn save(self) {
        self.task(async move {
            self.save_edits().await;
        });
    }

    /// Saves the open file, first asking when the rich editor's Markdown
    /// would drop part of what the file had. False when the user cancelled
    /// or went to the text instead, or saving failed.
    pub async fn save_edits(self) -> bool {
        let losses = if self.shows_rich() {
            self.rich
                .with(|rich| rich.as_ref().map(RichDoc::losses))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if !losses.is_empty() {
            let name = self
                .editing
                .with_untracked(|editing| editing.as_ref().map(|e| display_name(&e.path)))
                .unwrap_or_default();
            let answer = choose(
                format!("Save “{name}” from the rich editor?"),
                format!(
                    "The rich editor writes the file without its {}. To keep them, switch to Raw and edit the text instead.",
                    in_words(&losses)
                ),
                &["Save Anyway", "Switch to Raw"],
            )
            .await;
            match answer.as_deref() {
                Some("Save Anyway") => {}
                Some(_) => {
                    self.show_raw();
                    return false;
                }
                None => return false,
            }
        }
        self.save_file().await
    }

    /// Writes the editor's text to its file (locally or over SSH). False when
    /// that failed.
    async fn save_file(self) -> bool {
        let Some(path) = self
            .editing
            .with_untracked(|editing| editing.as_ref().map(|e| e.path.clone()))
        else {
            return true;
        };
        let text = self.editor_text.with(|text| text.clone());
        let write_result = if let Some(machine) = self.active_machine_untracked() {
            let full = path.to_string_lossy().into_owned();
            let bytes = text.as_bytes().to_vec();
            Self::off(move || crate::machine::remote::write_file(&machine, &full, &bytes))
                .await
                .map_err(|err| err.message)
        } else {
            std::fs::write(&path, text.as_bytes()).map_err(|err| err.to_string())
        };
        if let Err(err) = write_result {
            self.error.set(Some(
                format!("Could not save {}: {err}", path.display()).into(),
            ));
            return false;
        }
        self.editing.update(|editing| {
            if let Some(editing) = editing {
                editing.saved = text;
                editing.dirty = false;
                editing.stale = false;
            }
        });
        self.refresh_status();
        true
    }

    /// Drops unsaved edits and loads the file from disk again.
    pub fn revert_file(self) {
        if let Some(editing) = self.editing.get_untracked() {
            self.editing.set(None);
            self.shown.set(Some(Shown::File(editing.path)));
            self.load_shown();
        }
    }

    /// The change, if any, that the file at `path` has; unstaged first.
    pub fn change_for(self, path: &Path) -> Option<Selection> {
        let mut selections = self.change_selections();
        selections.sort_by_key(|selection| selection.staged);
        selections
            .into_iter()
            .find(|selection| self.join_repo_file(&selection.repo, &selection.path) == path)
    }

    /// Switches between a change's diff and its working-tree file in the
    /// editor.
    pub fn edit_shown(self) {
        let remote = self.is_remote_untracked();
        let target = match self.shown.get_untracked() {
            Some(Shown::Change(selection)) => {
                let path = self.join_repo_file(&selection.repo, &selection.path);
                let deleted = self.find_repo(&selection.repo).is_some_and(|repo| {
                    repo.status.entries.iter().any(|e| {
                        e.path == selection.path
                            && (e.unstaged == Some(ChangeKind::Deleted)
                                || (e.staged == Some(ChangeKind::Deleted) && e.unstaged.is_none()))
                    })
                });
                let exists = if remote { !deleted } else { path.is_file() };
                exists.then_some(Shown::File(path))
            }
            Some(Shown::File(path)) => self.change_for(&path).map(Shown::Change),
            _ => None,
        };
        if let Some(target) = target {
            self.open(target);
        }
    }

    /// Opens the working-tree file of the shown change at `line` (from 0).
    pub fn edit_at_line(self, line: usize) {
        let Some(Shown::Change(selection)) = self.shown.get_untracked() else {
            return;
        };
        let path = self.join_repo_file(&selection.repo, &selection.path);
        if !self.is_remote_untracked() && !path.is_file() {
            return;
        }
        self.reveal.with(|reveal| {
            *reveal = Some(Reveal {
                path: path.clone(),
                line,
                first: 0..0,
                focus: true,
            })
        });
        self.open(Shown::File(path));
    }

    /// Where a new terminal's program starts here: the selected local
    /// repository's folder, else the project's; the home folder for a
    /// project that is only on another machine, whose terminals are ssh.
    fn terminal_start(self) -> Option<PathBuf> {
        if self.home().is_some() {
            return Some(dirs::home_dir().unwrap_or_else(std::env::temp_dir));
        }
        self.local_active_untracked()
            .map(|repo| repo.path)
            .or_else(|| self.project.get_untracked())
    }

    /// Shows the terminal (starting a shell on the active machine), or hides it.
    pub fn toggle_terminal(self) {
        if self.project.with_untracked(Option::is_none) {
            self.error.set(Some(
                "Add a project first: the terminal opens in its folder.".into(),
            ));
            return;
        }
        let open = !self.terminal_open.get_untracked();
        if open {
            if let Some(id) = self.active_machine.get_untracked() {
                let dir = self
                    .active_untracked()
                    .map(|r| r.path.to_string_lossy().into_owned());
                super::terminal_view::open_on_machine_in(self, &id, dir);
                return;
            }
            if self.terminal_cwd.get_untracked().is_none() {
                self.terminal_cwd.set(self.terminal_start());
            }
        } else {
            super::terminal_view::release_keyboard(self);
        }
        self.terminal_open.set(open);
        self.shell.update_store(|store| store.terminal_open = open);
    }

    /// Shows the terminal if it is hidden, starting the shell here the
    /// first time.
    pub fn show_terminal(self) {
        if self.terminal_cwd.get_untracked().is_none() {
            self.terminal_cwd.set(self.terminal_start());
        }
        if !self.terminal_open.get_untracked() {
            self.terminal_open.set(true);
            self.shell.update_store(|store| store.terminal_open = true);
        }
    }

    /// Remembers a dragged terminal height.
    pub fn terminal_resized(self, height: f32) {
        if (height - self.terminal_height.get_untracked()).abs() < 1.0 {
            return;
        }
        self.terminal_height.set(height);
        self.shell
            .update_store(|store| store.terminal_height = height);
    }

    fn show(self, shown: Shown) {
        // A change of another repository selects it first (local multi-repo).
        if !self.is_remote_untracked()
            && let Shown::Change(selection) = &shown
            && self.active_untracked().map(|repo| repo.path).as_ref() != Some(&selection.repo)
        {
            self.set_active_repo(selection.repo.clone());
        }
        batch(|| {
            self.overview.set(false);
            self.whole_file.set(false);
            // The old picture would linger until the new one is read.
            self.preview.set(None);
            if !matches!(&shown, Shown::File(path) if self.editing.with_untracked(|e| e.as_ref().is_some_and(|e| e.path == *path)))
            {
                self.editing.set(None);
            }
            // What is shown counts as picked, so ⌘ and shift extend from it.
            if let Shown::Change(selection) = &shown {
                if !self
                    .picked
                    .with_untracked(|picked| picked.contains(selection))
                {
                    self.picked.set(vec![selection.clone()]);
                    self.picked_anchor
                        .with(|anchor| *anchor = Some(selection.clone()));
                }
            } else {
                self.picked.set(Vec::new());
            }
            if let Shown::File(path) = &shown {
                if !self
                    .tree_picked
                    .with_untracked(|picked| picked.contains(path))
                {
                    self.tree_picked.set(vec![path.clone()]);
                    self.tree_anchor.with(|anchor| *anchor = Some(path.clone()));
                }
            } else {
                self.tree_picked.set(Vec::new());
            }
            // Back to File is a commit's way back, and only a commit's.
            if !matches!(&shown, Shown::Commit { .. })
                && self.return_to.with_untracked(Option::is_some)
            {
                self.return_to.set(None);
            }
            self.shown.set(Some(shown));
        });
        self.load_shown();
    }

    /// The file to open in a viewer, for what `shown` is about: the file
    /// itself, or the working-tree copy of a changed one. A deleted file has
    /// none and falls back to its diff.
    fn shown_media(self, shown: &Shown) -> Option<(PathBuf, MediaKind)> {
        let path = match shown {
            Shown::File(path) => path.clone(),
            Shown::Change(selection) => self.join_repo_file(&selection.repo, &selection.path),
            Shown::Commit { .. } => return None,
        };
        let kind = media::media_kind(&path).filter(|kind| !matches!(kind, MediaKind::Image(_)))?;
        if self.is_remote_untracked() {
            return Some((path, kind));
        }
        path.is_file().then_some((path, kind))
    }

    /// The picture format of what `shown` is about, if it is a picture.
    fn shown_image(shown: &Shown) -> Option<media::ImageFormat> {
        match shown {
            Shown::File(path) => media::image_format(path),
            Shown::Change(selection) => media::image_format(Path::new(&selection.path)),
            Shown::Commit { file, .. } => file
                .as_deref()
                .and_then(|path| media::image_format(Path::new(path))),
        }
    }

    /// Loads what `shown` names into the main pane, off the engine thread.
    pub fn load_shown(self) {
        let (generation, load) = self.gens.with(|gens| {
            gens.diff += 1;
            gens.load += 1;
            (gens.diff, gens.load)
        });
        let Some(shown) = self.shown.get_untracked() else {
            batch(|| {
                self.diff_error.set(None);
                self.preview.set(None);
                self.media.set(None);
                self.diff.set(None);
            });
            return;
        };
        if let Some((path, kind)) = self.shown_media(&shown) {
            if self.is_remote_untracked() && matches!(kind, MediaKind::Audio | MediaKind::Video) {
                batch(|| {
                    self.media.set(None);
                    self.preview.set(None);
                    self.diff.set(None);
                    self.diff_error.set(Some(
                        "Audio and video playback is not available over SSH.".into(),
                    ));
                });
                return;
            }
            let media = (path, kind);
            // A refresh keeps what is open (and playing).
            if self
                .media
                .with_untracked(|open| open.as_ref() != Some(&media))
            {
                self.media.set(Some(media));
            }
            self.diff_error.set(None);
            self.preview.set(None);
            return;
        }
        self.media.set(None);
        if let Some(format) = Self::shown_image(&shown) {
            self.load_preview(shown, format, generation);
            return;
        }
        self.preview.set(None);
        let untracked_file = matches!(&shown, Shown::Change(selection) if self
        .find_repo(&selection.repo)
        .is_some_and(|repo| {
            repo.status.entries.iter().any(|entry| {
                entry.path == selection.path && entry.unstaged == Some(ChangeKind::Untracked)
            })
        }));
        if let Shown::File(path) = shown {
            self.load_file(path, generation);
            return;
        }
        // The view shows every line of a patch, so the unchanged lines are
        // left out of it unless asked for.
        let context = if self.whole_file.get_untracked() {
            git::diff::Context::WholeFile
        } else {
            git::diff::Context::Hunks
        };
        let orig_path = match &shown {
            Shown::Commit {
                repo,
                hash,
                file: Some(path),
                ..
            } => self
                .commit_file(repo, hash, path)
                .and_then(|file| file.orig_path),
            // A file staged as renamed: its old path finds the rename.
            Shown::Change(selection) if selection.staged => {
                self.find_repo(&selection.repo).and_then(|repo| {
                    repo.status
                        .entries
                        .into_iter()
                        .find(|entry| entry.path == selection.path)
                        .and_then(|entry| entry.orig_path)
                })
            }
            // A commit shows nothing until one of its files is picked.
            Shown::Commit { file: None, .. } => {
                batch(|| {
                    self.diff_error.set(None);
                    self.diff.set(None);
                });
                return;
            }
            _ => None,
        };
        let target = match &shown {
            Shown::Change(selection) => Some(self.target_for(&selection.repo)),
            Shown::Commit { repo, .. } => Some(self.target_for(repo)),
            Shown::File(_) => None,
        };
        self.task(async move {
            let result: Result<String, String> = Self::off(move || match (shown, target) {
                (Shown::Change(selection), Some(target)) => if selection.staged {
                    git::diff::staged(&target, &selection.path, orig_path.as_deref(), context)
                } else if untracked_file {
                    git::diff::untracked(&target, &selection.path)
                } else {
                    git::diff::unstaged(&target, &selection.path, context)
                }
                .map_err(|err| err.message),
                (Shown::Commit { hash, file, .. }, Some(target)) => git::diff::commit_file(
                    &target,
                    &hash,
                    file.as_deref().unwrap_or_default(),
                    orig_path.as_deref(),
                    context,
                )
                .map_err(|err| err.message),
                _ => Ok(String::new()),
            })
            .await;
            if self.gens.with(|gens| gens.diff) != generation {
                return;
            }
            batch(|| match result {
                Ok(patch) => {
                    self.diff_error.set(None);
                    // A refresh with the same diff keeps the view where it is.
                    let same = self.diff.with_untracked(|diff| {
                        diff.as_ref().is_some_and(|d| d.patch == patch.as_str())
                    });
                    if !same {
                        self.diff.set(Some(DiffShown::new(patch, load)));
                    }
                }
                Err(message) => {
                    self.diff.set(None);
                    self.diff_error.set(Some(message.into()));
                }
            });
        });
    }

    /// Loads the picture(s) for `shown` in the background.
    fn load_preview(self, shown: Shown, format: media::ImageFormat, generation: u64) {
        let compare = !matches!(shown, Shown::File(_));
        let orig_path = match &shown {
            Shown::Commit {
                repo,
                hash,
                file: Some(path),
                ..
            } => self
                .commit_file(repo, hash, path)
                .and_then(|file| file.orig_path),
            _ => None,
        };
        let remote_machine = self.active_machine_untracked();
        let target = match &shown {
            Shown::Change(selection) => Some(self.target_for(&selection.repo)),
            Shown::Commit { repo, .. } => Some(self.target_for(repo)),
            Shown::File(_) => None,
        };
        self.task(async move {
            let loaded = Self::off(
                move || -> Result<(Option<PreviewSide>, Option<PreviewSide>), String> {
                    let (before, after) = match (&shown, &target) {
                        (Shown::File(path), _) => {
                            let bytes = if let Some(machine) = &remote_machine {
                                let full = path.to_string_lossy();
                                crate::machine::remote::read_file(machine, &full, 32 * 1024 * 1024)
                                    .map_err(|err| err.message)?
                            } else {
                                std::fs::read(path).map_err(|err| {
                                    format!("Could not read {}: {err}", path.display())
                                })?
                            };
                            (None, Some(bytes))
                        }
                        (Shown::Change(selection), Some(target)) => {
                            let path = selection.path.as_str();
                            let (before, after) = if selection.staged {
                                (media::Version::Commit("HEAD"), media::Version::Index)
                            } else {
                                (media::Version::Index, media::Version::WorkTree)
                            };
                            (
                                media::read_version(target, path, before)?,
                                media::read_version(target, path, after)?,
                            )
                        }
                        // The parent's copy (none for a root commit), then
                        // the commit's.
                        (Shown::Commit { hash, file, .. }, Some(target)) => {
                            let path = file.as_deref().unwrap_or_default();
                            let parent = format!("{hash}^");
                            (
                                media::read_version(
                                    target,
                                    orig_path.as_deref().unwrap_or(path),
                                    media::Version::Commit(&parent),
                                )?,
                                media::read_version(target, path, media::Version::Commit(hash))?,
                            )
                        }
                        _ => (None, None),
                    };
                    Ok((
                        before.map(|bytes| PreviewSide::new(format, bytes)),
                        after.map(|bytes| PreviewSide::new(format, bytes)),
                    ))
                },
            )
            .await;
            if self.gens.with(|gens| gens.diff) != generation {
                return;
            }
            batch(|| match loaded {
                Ok((before, after)) => {
                    self.diff_error.set(None);
                    self.preview.set(Some(Preview {
                        before,
                        after,
                        compare,
                    }));
                }
                Err(message) => {
                    self.preview.set(None);
                    self.diff_error.set(Some(message.into()));
                }
            });
        });
    }

    /// Reads `path` into the editor (locally or over SSH). A file already open
    /// keeps its unsaved edits; without any, it follows what is on disk.
    fn load_file(self, path: PathBuf, generation: u64) {
        let remote_machine = self.active_machine_untracked();
        self.task(async move {
            let read = path.clone();
            let result = Self::off(move || match remote_machine {
                Some(machine) => crate::machine::remote::read_text(
                    &machine,
                    &read.to_string_lossy(),
                    crate::tree::MAX_VIEW_BYTES,
                )
                .map_err(|err| err.message),
                None => read_text(&read),
            })
            .await;
            if self.gens.with(|gens| gens.diff) != generation {
                return;
            }
            let text: SharedString = match result {
                Ok(text) => text.into(),
                Err(message) => {
                    if !self.is_dirty() {
                        self.editing.set(None);
                        self.diff_error.set(Some(message.into()));
                    }
                    self.reveal.with(|reveal| *reveal = None);
                    return;
                }
            };
            self.diff_error.set(None);
            let load = self.gens.with(|gens| {
                gens.load += 1;
                gens.load
            });
            let current = self.editing.get_untracked();
            match current {
                Some(editing) if editing.path == path => {
                    if editing.dirty {
                        if editing.saved != text {
                            self.editing.update(|e| {
                                if let Some(e) = e {
                                    e.stale = true;
                                }
                            });
                        }
                    } else if editing.saved != text {
                        self.editor_text.with(|t| *t = text.clone());
                        // The rich editor and the preview start over on the
                        // new text; the code editor takes it in place.
                        let look = (editing.look != Look::Text).then(|| self.markdown_look(&text));
                        self.editing.update(|e| {
                            if let Some(e) = e {
                                e.saved = text.clone();
                                if let Some(look) = look {
                                    e.look = look;
                                    e.load = load;
                                }
                            }
                        });
                        if let Some(api) = self.editor.api::<EditorApi>() {
                            api.set_value(text.to_string());
                        }
                    }
                }
                _ => {
                    // Matches stay marked only for a file opened from the
                    // search.
                    let from_search = self.reveal.with(|reveal| {
                        reveal
                            .as_ref()
                            .is_some_and(|r| r.path == path && !r.first.is_empty())
                    });
                    if !from_search {
                        self.editor_search.set(None);
                    }
                    // Markdown reads in the rich editor (or the preview),
                    // unless a line of it is to be shown: lines are the
                    // code editor's.
                    let to_line = self
                        .reveal
                        .with(|reveal| reveal.as_ref().is_some_and(|r| r.path == path));
                    // Conflict markers are resolved in the text.
                    let look = if is_markdown(&path) && !to_line && !git::merge::has_markers(&text)
                    {
                        self.markdown_look(&text)
                    } else {
                        Look::Text
                    };
                    if look != Look::Rich {
                        self.rich.with(|r| *r = None);
                    }
                    self.editor_text.with(|t| *t = text.clone());
                    self.editing.set(Some(Editing {
                        path: path.clone(),
                        saved: text,
                        dirty: false,
                        stale: false,
                        load,
                        look,
                    }));
                }
            }
            if self
                .reveal
                .with(|reveal| reveal.as_ref().is_some_and(|r| r.path == path))
            {
                // The editor mounts with the new text in the next frame.
                timer(Duration::from_millis(30)).await;
                self.apply_reveal();
            }
        });
    }

    /// Runs a git action in the background, then refreshes. A failure shows
    /// git's own message.
    /// Runs a git action in the background, then refreshes the active machine.
    /// A failure shows git's own message.
    pub fn run_git(self, action: impl FnOnce() -> git::Result<()> + Send + 'static) {
        let was_remote = self.active_machine.get_untracked();
        self.task(async move {
            let result = Self::off(action).await;
            self.error.set(result.err().map(|err| err.message.into()));
            if self.active_machine.get_untracked() == was_remote {
                self.refresh_status();
            } else if was_remote.is_none() {
                self.request_local_refresh(Some(RefreshScope::All));
            }
        });
    }

    /// Throws away the worktree changes of `files` (path, untracked) after
    /// the user confirms. Untracked files are deleted.
    pub fn discard(self, repo: PathBuf, files: Vec<(String, bool)>) {
        let target = self.target_for(&repo);
        let untracked_count = files.iter().filter(|(_, untracked)| *untracked).count();
        let (message, detail, confirm_label) = match files.as_slice() {
            [] => return,
            [(path, true)] => (
                format!("Delete “{path}”?"),
                "This cannot be undone.".to_string(),
                "Delete File",
            ),
            [(path, false)] => (
                format!("Discard changes to “{path}”?"),
                "This cannot be undone.".to_string(),
                "Discard Changes",
            ),
            _ if untracked_count > 0 => (
                format!("Discard changes to {} files?", files.len()),
                format!(
                    "{untracked_count} untracked {} deleted. This cannot be undone.",
                    if untracked_count == 1 {
                        "file is"
                    } else {
                        "files are"
                    }
                ),
                "Discard Changes",
            ),
            _ => (
                format!("Discard changes to {} files?", files.len()),
                "This cannot be undone.".to_string(),
                "Discard Changes",
            ),
        };
        self.task(async move {
            if !confirm(message, detail, confirm_label, true).await {
                return;
            }
            self.picked.set(Vec::new());
            let run_target = target.clone();
            let result = Self::off(move || {
                let (untracked, tracked): (Vec<_>, Vec<_>) =
                    files.into_iter().partition(|(_, untracked)| *untracked);
                let paths = |files: Vec<(String, bool)>| -> Vec<String> {
                    files.into_iter().map(|(path, _)| path).collect()
                };
                git::commit::discard(&run_target, &paths(tracked))?;
                git::commit::discard_untracked(&run_target, &paths(untracked))
            })
            .await;
            self.error.set(result.err().map(|err| err.message.into()));
            self.refresh_target(&target);
        });
    }

    /// Each row's path, and whether it is an untracked file.
    pub fn discard_list(self, rows: &[Selection]) -> Vec<(String, bool)> {
        rows.iter()
            .map(|row| {
                let untracked = self.find_repo(&row.repo).is_some_and(|repo| {
                    repo.status.entries.iter().any(|entry| {
                        entry.path == row.path && entry.unstaged == Some(ChangeKind::Untracked)
                    })
                });
                (row.path.clone(), untracked)
            })
            .collect()
    }

    pub fn discard_rows(self, rows: Vec<Selection>) {
        let Some(repo) = rows.first().map(|row| row.repo.clone()) else {
            return;
        };
        let files = self.discard_list(&rows);
        self.discard(repo, files);
    }

    /// Stages (or unstages) `rows`, which all belong to one repository.
    pub fn set_staged(self, rows: Vec<Selection>, stage: bool) {
        let Some(repo) = rows.first().map(|row| row.repo.clone()) else {
            return;
        };
        let target = self.target_for(&repo);
        let paths: Vec<String> = rows.into_iter().map(|row| row.path).collect();
        self.picked.set(Vec::new());
        let run_target = target.clone();
        self.task(async move {
            let result = Self::off(move || {
                if stage {
                    git::commit::stage(&run_target, &paths)
                } else {
                    git::commit::unstage(&run_target, &paths)
                }
            })
            .await;
            self.error.set(result.err().map(|err| err.message.into()));
            self.refresh_target(&target);
        });
    }

    /// The rows an action on `clicked` applies to: the whole selection
    /// when the row is part of one, otherwise the row alone.
    pub fn acted_on(self, clicked: &Selection) -> Vec<Selection> {
        let picked = self.picked.get_untracked();
        if picked.len() > 1 && picked.contains(clicked) {
            picked
        } else {
            vec![clicked.clone()]
        }
    }

    /// A click on a change row: plain opens it, shift and ⌘ pick several
    /// rows of the same section.
    pub fn click_change(self, selection: Selection, modifiers: nsh_core::keymap::Modifiers) {
        let section: Vec<Selection> = self
            .change_selections()
            .into_iter()
            .filter(|row| row.repo == selection.repo && row.staged == selection.staged)
            .collect();
        let mut picked = self.picked.get_untracked();
        let picked_now = self.picked_anchor.with(|anchor| {
            super::pick(&mut picked, anchor, &section, selection.clone(), modifiers)
        });
        self.picked.set(picked);
        if picked_now == super::Picked::One {
            self.open(Shown::Change(selection));
        }
    }

    /// Picks every row of the section the selection is in.
    pub fn pick_whole_section(self) {
        let Some(first) = self
            .picked_anchor
            .with(|anchor| anchor.clone())
            .or_else(|| self.picked.get_untracked().first().cloned())
        else {
            return;
        };
        self.picked.set(
            self.change_selections()
                .into_iter()
                .filter(|row| row.repo == first.repo && row.staged == first.staged)
                .collect(),
        );
    }

    /// A click on a tree row: plain opens a file or folder, shift and ⌘
    /// pick several rows.
    pub fn click_tree(self, path: PathBuf, is_dir: bool, modifiers: nsh_core::keymap::Modifiers) {
        let Some(root) = untracked(|| self.tree_root()) else {
            return;
        };
        let order: Vec<PathBuf> = self
            .tree
            .with_untracked(|tree| tree.rows(&root).into_iter().map(|row| row.path).collect());
        let mut picked = self.tree_picked.get_untracked();
        let result = self
            .tree_anchor
            .with(|anchor| super::pick(&mut picked, anchor, &order, path.clone(), modifiers));
        self.tree_picked.set(picked);
        if result == super::Picked::One {
            if is_dir {
                if let Some(machine) = self.active_machine_untracked() {
                    let mut should_load = false;
                    self.tree.update(|tree| {
                        should_load = tree.toggle_remote(&path);
                    });
                    if should_load {
                        self.load_remote_dir(machine, path);
                    }
                } else {
                    self.tree.update(|tree| tree.toggle(&path));
                }
            } else {
                self.open(Shown::File(path));
            }
        }
    }

    /// Picks every visible row of the tree.
    pub fn pick_whole_tree(self) {
        if let Some(root) = untracked(|| self.tree_root()) {
            self.tree_picked.set(
                self.tree.with_untracked(|tree| {
                    tree.rows(&root).into_iter().map(|row| row.path).collect()
                }),
            );
        }
    }

    /// The rows an action on `clicked` applies to: every picked row when the
    /// clicked one is among them, otherwise it alone.
    pub fn tree_acted_on(self, clicked: &Path) -> Vec<PathBuf> {
        let picked = self.tree_picked.get_untracked();
        if picked.len() > 1 && picked.iter().any(|path| path == clicked) {
            picked
        } else {
            vec![clicked.to_path_buf()]
        }
    }

    /// Moves `paths` to the Trash locally, or deletes them on a remote machine
    /// after confirmation.
    pub fn move_to_trash(self, mut paths: Vec<PathBuf>) {
        // A folder takes its picked contents with it.
        let all = paths.clone();
        paths.retain(|path| {
            !all.iter()
                .any(|other| other != path && path.starts_with(other))
        });
        if paths.is_empty() {
            return;
        }
        let remote_machine = self.active_machine_untracked();
        let loses_edits = self.editing.with_untracked(|editing| {
            editing.as_ref().is_some_and(|editing| {
                editing.dirty && paths.iter().any(|path| editing.path.starts_with(path))
            })
        });
        let (message, detail, confirm_label) = if let Some(machine) = &remote_machine {
            let message = match paths.as_slice() {
                [path] => format!("Delete “{}” on {}?", display_name(path), machine.name),
                _ => format!("Delete {} items on {}?", paths.len(), machine.name),
            };
            let detail = if loses_edits {
                "Unsaved edits are lost and the files are permanently deleted. This cannot be undone."
            } else {
                "Deleted permanently on the remote machine. This cannot be undone."
            };
            (message, detail, "Delete")
        } else {
            let message = match paths.as_slice() {
                [path] => format!("Move “{}” to the Trash?", display_name(path)),
                _ => format!("Move {} items to the Trash?", paths.len()),
            };
            let detail = if loses_edits {
                "Unsaved edits to the open file are lost."
            } else {
                "You can put them back from the Trash."
            };
            (message, detail, "Move to Trash")
        };
        self.task(async move {
            if !confirm(message, detail.into(), confirm_label, true).await {
                return;
            }
            if let Some(machine) = remote_machine {
                let raw: Vec<String> = paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let m = machine.clone();
                let result =
                    Self::off(move || crate::machine::remote::delete_paths(&m, &raw)).await;
                if result.is_ok()
                    && matches!(self.shown.get_untracked(), Some(Shown::File(open))
                        if paths.iter().any(|path| open.starts_with(path)))
                {
                    self.shown.set(None);
                    self.editing.set(None);
                }
                self.tree_picked.set(Vec::new());
                self.error.set(
                    result
                        .err()
                        .map(|err| format!("Could not delete on {}: {err}", machine.name).into()),
                );
                // Re-read expanded remote directories and status.
                for dir in self.tree.with_untracked(FileTree::expanded_dirs) {
                    self.load_remote_dir(machine.clone(), dir);
                }
                self.refresh_remote(false);
                return;
            }
            // NSH asks the platform (NSFileManager, GIO, the shell's file
            // operation): the first that cannot go stops the rest.
            let mut result = Ok(());
            for path in &paths {
                if let Err(err) = nsh_core::element::move_to_trash(path.clone()).await {
                    result = Err(err);
                    break;
                }
            }
            // Closed only once it is gone: a file the Trash refused keeps
            // its unsaved edits.
            if matches!(self.shown.get_untracked(), Some(Shown::File(open))
                if paths.iter().any(|path| open.starts_with(path)) && !open.exists())
            {
                self.shown.set(None);
                self.editing.set(None);
            }
            self.tree_picked.set(Vec::new());
            self.error.set(
                result
                    .err()
                    .map(|err| format!("Could not move to the Trash: {err}").into()),
            );
            self.refresh();
        });
    }

    pub fn commit(self) {
        let Some(repo) = self.active_untracked().map(|repo| repo.path) else {
            return;
        };
        let target = self.target_for(&repo);
        let key = self.repo_key(&repo);
        let message = self.commit_message.get_untracked().trim().to_string();
        if message.is_empty() {
            self.error.set(Some("Enter a commit message first.".into()));
            return;
        }
        let tag = self
            .commit_tag_on
            .get_untracked()
            .then(|| self.commit_tag.get_untracked().trim().to_string());
        if tag.as_deref() == Some("") {
            self.error.set(Some("Enter a tag name first.".into()));
            return;
        }
        let amend = self.amend.get_untracked();
        let (run_target, name) = (target.clone(), tag.clone());
        self.task(async move {
            let result = Self::off(move || {
                // A tag that cannot be made stops the commit it was meant for.
                if let Some(name) = name {
                    git::tag::check_name(&run_target, &name)?;
                }
                git::commit::commit(&run_target, &message, amend)
            })
            .await;
            match result {
                Ok(()) => {
                    self.error.set(None);
                    self.toasts.push(self.about(
                        &repo,
                        if amend {
                            "Amended the last commit"
                        } else {
                            "Committed"
                        },
                    ));
                    // The box empties if it still writes for this
                    // (machine, repository); otherwise its kept draft goes.
                    let still_here = self
                        .active_untracked()
                        .is_some_and(|r| self.repo_key(&r.path) == key);
                    if still_here {
                        self.amend.set(false);
                        self.commit_message.set(String::new());
                        self.commit_tag_on.set(false);
                        self.commit_tag.set(String::new());
                    } else {
                        self.drafts.with(|drafts| drafts.remove(&key));
                    }
                    if let Some(name) = tag {
                        self.create_tag_on(target.clone(), repo.clone(), name, None);
                    }
                }
                Err(err) => self.error.set(Some(self.about(&repo, err.message).into())),
            }
            self.refresh_target(&target);
        });
    }

    /// Turning amend on with an empty box pre-fills the last commit's message.
    pub fn toggle_amend(self) {
        let amend = !self.amend.get_untracked();
        self.amend.set(amend);
        let empty = self.commit_message.get_untracked().trim().is_empty();
        let Some(repo) = self.active_untracked().map(|repo| repo.path) else {
            return;
        };
        if !amend || !empty {
            return;
        }
        let target = self.target_for(&repo);
        let key = self.repo_key(&repo);
        self.task(async move {
            let message = Self::off(move || git::commit::last_message(&target)).await;
            let still = self.amend.get_untracked()
                && self
                    .active_untracked()
                    .is_some_and(|r| self.repo_key(&r.path) == key);
            match message {
                Ok(message) if still => {
                    self.amend_prefill
                        .with(|prefill| *prefill = Some(message.clone()));
                    self.commit_message.set(message);
                }
                Ok(_) => {}
                Err(err) => {
                    self.amend.set(false);
                    self.error.set(Some(err.message.into()));
                }
            }
        });
    }

    /// Selects `repo`: the target of the commit box, branch menu, syncing
    /// and history. The only way the selection changes. Switching keeps
    /// the message being written for the repository left (and brings back
    /// the one written for `repo`), turns amend and the commit's tag off,
    /// closes a branch or tag prompt, and stops showing what belonged to
    /// the repository left.
    pub fn set_active_repo(self, repo: PathBuf) {
        let previous = self.active_repo.get_untracked();
        if previous.as_ref() == Some(&repo) {
            return;
        }
        let several = self.repos.with_untracked(|repos| repos.len() > 1);
        let cleared = batch(|| {
            self.active_repo.set(Some(repo.clone()));
            self.overview.set(false);
            previous.is_some_and(|previous| self.switched_repo(previous, &repo))
        });
        if several && let Some(project) = self.project.get_untracked() {
            let stale = self
                .shell
                .read_store(|store| store.selected_repo.get(&project) != Some(&repo));
            if stale {
                self.shell.update_store(|store| {
                    store.selected_repo.insert(project, repo.clone());
                });
            }
        }
        if cleared {
            self.load_shown();
        }
        if self.is_remote_untracked() {
            // Switching project repo while on a remote machine loads that
            // machine's copy of the newly selected repo.
            self.remote_issue.set(None);
            self.tree.set(FileTree::default());
            self.refresh_remote(false);
        } else {
            if self.tab.get_untracked() == Tab::History {
                self.load_history(false);
            }
            if self.tab.get_untracked() == Tab::Worktrees {
                self.worktrees.picked.set(None);
                super::worktrees::load(self);
            }
            if self.search.this_repo.get_untracked()
                && self.search.searched.with_untracked(Option::is_some)
            {
                self.schedule_search(false);
            }
        }
        // What the Machines tab inspected was of the repository left.
        super::machines::close_inspect(self);
    }

    /// Selects the repository before (or after) the selected one in the
    /// list, wrapping.
    pub fn step_repo(self, forward: bool) {
        let chosen = self.active_repo.get_untracked();
        let next = self.repos.with_untracked(|repos| {
            let current = active_index(repos, chosen.as_deref());
            let next = step(current, repos.len(), forward)?;
            Some(repos[next].path.clone())
        });
        if let Some(next) = next {
            self.set_active_repo(next);
        }
    }

    /// Opens the bar's list of repositories, for a project of several.
    pub fn open_repo_menu(self) {
        if self.repos.with_untracked(|repos| repos.len() > 1) {
            self.branch_menu.set(false);
            self.repo_menu.set(true);
        }
    }

    /// Opens the bar's list of branches of the selected repository.
    pub fn open_branch_menu(self) {
        if self.active_untracked().is_some() {
            self.repo_menu.set(false);
            self.branch_menu.set(true);
        }
    }

    /// Shows every repository of the project in the main pane, or stops.
    pub fn show_overview(self, on: bool) {
        self.overview.set(on);
    }

    /// Resets what belonged to the repository `previous` once `repo` is
    /// selected instead. True when what showed was of `previous` and went.
    fn switched_repo(self, previous: PathBuf, repo: &Path) -> bool {
        let machine = self.active_machine.get_untracked();
        // The old commit's message that amend put in is not a draft; what
        // was written is, amend or not.
        let message = self.commit_message.get_untracked();
        let prefilled = self
            .amend_prefill
            .with(|prefill| prefill.take())
            .is_some_and(|prefill| self.amend.get_untracked() && prefill == message);
        let keep = !prefilled && !message.trim().is_empty();
        let prev_key = (machine.clone(), previous);
        let next_key = (machine, repo.to_path_buf());
        let draft = self.drafts.with(|drafts| {
            if keep {
                drafts.insert(prev_key, message);
            } else {
                drafts.remove(&prev_key);
            }
            drafts.remove(&next_key).unwrap_or_default()
        });
        self.commit_message.set(draft);
        self.amend.set(false);
        self.commit_tag_on.set(false);
        self.commit_tag.set(String::new());
        if self
            .branch_prompt
            .with_untracked(|prompt| prompt.as_ref().is_some_and(|p| p.repo != repo))
        {
            self.branch_prompt.set(None);
        }
        self.picked.set(Vec::new());
        self.picked_anchor.with(|anchor| *anchor = None);
        if self
            .commit_files
            .with_untracked(|files| files.as_ref().is_some_and(|files| files.repo != repo))
        {
            self.commit_files.set(None);
        }
        self.commit_files_folded.set(false);
        let elsewhere = match self.shown.get_untracked() {
            Some(Shown::Change(selection)) => selection.repo != repo,
            Some(Shown::Commit { repo: shown, .. }) => shown != repo,
            Some(Shown::File(_)) | None => false,
        };
        if elsewhere {
            self.shown.set(None);
            self.editing.set(None);
        }
        self.history.set(Vec::new());
        self.history_more.set(false);
        // A file's history is of the repository it is in.
        if self
            .history_file
            .with_untracked(|file| file.as_ref().is_some_and(|(of, _)| of != repo))
        {
            self.rescope();
            self.history_file.set(None);
            self.history_lines.set(None);
            self.history_changes.set(HashMap::new());
        }
        elsewhere
    }

    /// The draft commit message kept for `repo` while another is selected;
    /// the box's own for the selected one.
    pub fn draft_message(self, repo: &Path) -> String {
        if self.active_untracked().is_some_and(|r| r.path == repo) {
            return self.commit_message.get_untracked();
        }
        let key = self.repo_key(repo);
        self.drafts
            .with(|drafts| drafts.get(&key).cloned())
            .unwrap_or_default()
    }

    /// `message` about `repo`, named when the project has several.
    pub fn about(self, repo: &Path, message: impl Into<String>) -> String {
        let message = message.into();
        let name = if self.is_remote_untracked() {
            self.active_machine_untracked().map(|m| m.name)
        } else {
            self.repos.with_untracked(|repos| {
                (repos.len() > 1)
                    .then(|| {
                        repos
                            .iter()
                            .find(|r| r.path == repo)
                            .map(|r| r.name.clone())
                    })
                    .flatten()
            })
        };
        match name {
            Some(name) => format!("{name}: {message}"),
            None => message,
        }
    }

    /// The remote operation running in `repo` on the active machine, if any (tracked).
    pub fn sync_state(self, repo: &Path) -> Option<SyncKind> {
        let key = (self.active_machine.get(), repo.to_path_buf());
        self.syncing.with(|syncing| syncing.get(&key).copied())
    }

    /// The remote operation running in local `repo`, if any (tracked).
    pub fn local_sync_state(self, repo: &Path) -> Option<SyncKind> {
        let key = (None, repo.to_path_buf());
        self.syncing.with(|syncing| syncing.get(&key).copied())
    }

    /// What git last said of `repo`'s fetch, pull or push (tracked).
    pub fn sync_step(self, repo: &Path) -> Option<git::Progress> {
        let key = (self.active_machine.get(), repo.to_path_buf());
        self.sync_progress.with(|all| all.get(&key).cloned())
    }

    /// When `repo` last fetched, pulled or pushed (tracked).
    pub fn last_fetched(self, repo: &Path) -> Option<SystemTime> {
        let key = (self.active_machine.get(), repo.to_path_buf());
        self.last_fetch.with(|last| last.get(&key).copied())
    }

    /// What the sync running in `repo` says it is doing, when it is not
    /// the remote's own fetch, pull or push (tracked).
    pub fn sync_verb(self, repo: &Path) -> Option<SharedString> {
        let key = (self.active_machine.get(), repo.to_path_buf());
        self.sync_verb.with(|all| all.get(&key).cloned())
    }

    /// Marks local `repo` busy with a sync of `kind` that is said as `verb` in
    /// the bar ("Pulling from mac…"). False when it is busy already.
    pub fn start_sync(self, repo: &Path, kind: SyncKind, verb: impl Into<SharedString>) -> bool {
        let key = (None, repo.to_path_buf());
        if self
            .syncing
            .with_untracked(|syncing| syncing.contains_key(&key))
        {
            return false;
        }
        let verb = verb.into();
        self.sync_verb.update(|all| {
            all.insert(key.clone(), verb);
        });
        self.set_syncing_key(key, Some(kind));
        true
    }

    /// Tells how far the sync running in local `repo` has got.
    pub fn sync_progressed(self, repo: &Path, step: git::Progress) {
        self.sync_progress.update(|all| {
            all.insert((None, repo.to_path_buf()), step);
        });
    }

    /// Ends the sync [`Ws::start_sync`] started.
    pub fn finish_sync(self, repo: &Path) {
        self.set_syncing_key((None, repo.to_path_buf()), None);
    }

    fn set_syncing_key(self, key: RepoKey, kind: Option<SyncKind>) {
        // A new sync starts with nothing said; a finished one has no more.
        if self
            .sync_progress
            .with_untracked(|all| all.contains_key(&key))
        {
            self.sync_progress.update(|all| {
                all.remove(&key);
            });
        }
        if kind.is_none() && self.sync_verb.with_untracked(|all| all.contains_key(&key)) {
            self.sync_verb.update(|all| {
                all.remove(&key);
            });
        }
        self.syncing.update(|syncing| match kind {
            Some(kind) => {
                syncing.insert(key, kind);
            }
            None => {
                syncing.remove(&key);
            }
        });
    }

    pub fn fetched_now(self, repo: &Path) {
        self.fetched_now_key(self.repo_key(repo));
    }

    fn fetched_now_key(self, key: RepoKey) {
        self.last_fetch.update(|last| {
            last.insert(key, SystemTime::now());
        });
    }

    pub fn set_tab(self, tab: Tab) {
        let switched = self.tab.get_untracked() != tab;
        if switched {
            self.overview.set(false);
        }
        self.tab.set(tab);
        if tab == Tab::History {
            self.load_history(false);
        }
        if switched && tab == Tab::Worktrees {
            super::worktrees::load(self);
        }
        if switched && tab == Tab::Machines {
            super::machines::probe(self, super::machines::How::default());
        }
        if switched && tab == Tab::Search && self.search.searched.with_untracked(Option::is_some) {
            self.schedule_search(false);
        }
    }

    /// Loads the active repository's history: the next page when `more`,
    /// otherwise everything shown so far again.
    pub fn load_history(self, more: bool) {
        let generation = self.gens.with(|gens| {
            gens.history += 1;
            gens.history
        });
        let Some(repo) = self.active_untracked().map(|repo| repo.path) else {
            self.history.set(Vec::new());
            self.history_more.set(false);
            return;
        };
        let target = self.target_for(&repo);
        let shown = self.history.with_untracked(Vec::len);
        let (skip, limit) = if more {
            (shown, HISTORY_PAGE)
        } else {
            (0, shown.max(HISTORY_PAGE))
        };
        // One file's history, while one is asked for in this repository.
        let file = self
            .history_file
            .get_untracked()
            .filter(|(of, _)| *of == repo)
            .map(|(_, path)| path);
        let lines = self.history_lines.get_untracked();
        self.task(async move {
            let result = Self::off(move || {
                let changes = match (file, lines) {
                    (None, _) => {
                        return git::log::log(&target, skip, limit).map(|commits| (commits, None));
                    }
                    (Some(path), None) => git::log::file_log(&target, &path, skip, limit),
                    (Some(path), Some(lines)) => match lines.head {
                        Some(head) => git::log::line_log(&target, &path, head, skip, limit),
                        // Lines new since HEAD: no commit has them yet.
                        None => Ok(Vec::new()),
                    },
                }?;
                let commits = changes.iter().map(|c| c.commit.clone()).collect();
                Ok((commits, Some(changes)))
            })
            .await;
            if self.gens.with(|gens| gens.history) != generation {
                return;
            }
            match result {
                Ok((commits, changes)) => batch(|| {
                    self.history_more.set(commits.len() == limit);
                    let changes: HashMap<String, FileCommit> = changes
                        .unwrap_or_default()
                        .into_iter()
                        .map(|c| (c.commit.hash.clone(), c))
                        .collect();
                    if more {
                        self.history_changes.update(|known| known.extend(changes));
                        self.history.update(|history| history.extend(commits));
                    } else {
                        if self
                            .history_changes
                            .with_untracked(|known| *known != changes)
                        {
                            self.history_changes.set(changes);
                        }
                        if self.history.with_untracked(|history| *history != commits) {
                            self.history.set(commits);
                        }
                    }
                }),
                Err(err) => self.error.set(Some(err.message.into())),
            }
        });
    }

    /// The repository `path` is in (the innermost, when nested) and its
    /// path there, with `/` between folders as git writes it.
    pub fn repo_of(self, path: &Path) -> Option<(PathBuf, String)> {
        if self.is_remote_untracked() {
            let repo = self.active_untracked()?;
            let rel = self.relative_in(&repo.path, path)?;
            return Some((repo.path, rel));
        }
        self.repos.with_untracked(|repos| {
            repos
                .iter()
                .filter(|repo| path.starts_with(&repo.path))
                .max_by_key(|repo| repo.path.components().count())
                .and_then(|repo| {
                    let rel = path.strip_prefix(&repo.path).ok()?;
                    let rel: Vec<String> = rel
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy().into_owned())
                        .collect();
                    (!rel.is_empty()).then(|| (repo.path.clone(), rel.join("/")))
                })
        })
    }

    /// Whether git tracks nothing of `path` yet (a new file), as the
    /// status of its repository says.
    pub fn is_untracked(self, repo: &Path, rel: &str) -> bool {
        self.find_repo(repo).is_some_and(|r| {
            r.status
                .entries
                .iter()
                .any(|e| e.path == rel && e.unstaged == Some(ChangeKind::Untracked))
        })
    }

    /// Lists the history of the file at `path` in the History tab.
    pub fn show_file_history(self, path: PathBuf) {
        let Some((repo, rel)) = self.repo_of(&path) else {
            return;
        };
        if !self.is_remote_untracked() {
            self.set_active_repo(repo.clone());
        }
        self.scope_history(repo, rel, None);
    }

    /// Lists the history of lines `shown` (from 1, both counted, as the
    /// editor numbers them) of the file at `path` in the History tab.
    pub fn show_line_history(self, path: PathBuf, shown: (u32, u32)) {
        let Some((repo, rel)) = self.repo_of(&path) else {
            return;
        };
        if !self.is_remote_untracked() {
            self.set_active_repo(repo.clone());
        }
        let target = self.target_for(&repo);
        let generation = self.rescope();
        self.task(async move {
            let read_rel = rel.clone();
            let head = Self::off(move || {
                #[cfg(test)]
                if let Some(local) = target.local_path() {
                    super::workspace::test_hook::wait_while_held(local);
                }
                git::log::head_lines(&target, &read_rel, shown)
            })
            .await;
            // Another file's history, or none, was asked for meanwhile.
            if self.gens.with(|g| g.scope) != generation {
                return;
            }
            match head {
                Ok(head) => self.scope_history(repo, rel, Some(LineScope { shown, head })),
                Err(err) => self.error.set(Some(err.message.into())),
            }
        });
    }

    /// Lists the history of `rel` (of `lines` of it) in `repo`.
    fn scope_history(self, repo: PathBuf, rel: String, lines: Option<LineScope>) {
        self.rescope();
        batch(|| {
            self.history_lines.set(lines);
            self.history_file.set(Some((repo, rel)));
            self.history.set(Vec::new());
            self.history_changes.set(HashMap::new());
            self.history_more.set(false);
        });
        if self.tab.get_untracked() == Tab::History {
            self.load_history(false);
        } else {
            self.set_tab(Tab::History);
        }
    }

    /// Starts a new choice of what the history is of; work still running
    /// for an earlier one sees the generation it began with is gone.
    fn rescope(self) -> u64 {
        self.gens.with(|g| {
            g.scope += 1;
            g.scope
        })
    }

    /// Lists the whole repository's history again.
    pub fn clear_file_history(self) {
        self.rescope();
        if self.history_file.with_untracked(Option::is_none) {
            return;
        }
        batch(|| {
            self.history_file.set(None);
            self.history_lines.set(None);
            self.history_changes.set(HashMap::new());
            self.history.set(Vec::new());
            self.history_more.set(false);
        });
        self.load_history(false);
    }

    /// Shows what commit `hash` did to `file` (its path in that commit),
    /// from the blame or the history of the file `from` names, which Back
    /// to File opens again.
    pub fn open_file_commit(
        self,
        repo: PathBuf,
        hash: String,
        subject: String,
        file: String,
        from: Option<(PathBuf, Option<usize>)>,
    ) {
        self.commit_files_folded.set(false);
        let known = self
            .commit_files
            .with_untracked(|files| files.as_ref().is_some_and(|files| files.of(&repo, &hash)));
        if known {
            self.stop_loading_commit_files();
        } else {
            self.load_commit_files(repo.clone(), hash.clone());
        }
        if from.is_some() {
            self.return_to.set(from);
        }
        self.open(Shown::Commit {
            repo,
            hash,
            subject,
            file: Some(file),
        });
    }

    /// Opens the file a commit was opened from again, at its line.
    pub fn back_to_file(self) {
        let Some((path, line)) = self.return_to.get_untracked() else {
            return;
        };
        if !self.is_remote_untracked() && !path.is_file() {
            return;
        }
        if let Some(line) = line {
            self.reveal.with(|reveal| {
                *reveal = Some(Reveal {
                    path: path.clone(),
                    line,
                    first: 0..0,
                    focus: false,
                })
            });
        }
        self.open(Shown::File(path));
    }

    /// Opens the name field for a branch operation on the active repository.
    pub fn begin_branch_prompt(self, kind: BranchPromptKind) {
        let Some(repo) = self.active_untracked().map(|repo| repo.path) else {
            return;
        };
        let initial = match &kind {
            BranchPromptKind::Create { .. } | BranchPromptKind::Tag { .. } => String::new(),
            BranchPromptKind::Rename { old } => old.clone(),
        };
        self.branch_name.set(initial);
        self.branch_prompt.set(Some(BranchPrompt { repo, kind }));
    }

    pub fn submit_branch_prompt(self) {
        let Some(prompt) = self.branch_prompt.get_untracked() else {
            return;
        };
        let name = self.branch_name.get_untracked().trim().to_string();
        if name.is_empty() {
            return;
        }
        self.branch_prompt.set(None);
        let repo = prompt.repo;
        let target = self.target_for(&repo);
        match prompt.kind {
            BranchPromptKind::Create { start } => {
                self.run_git(move || git::branch::create(&target, &name, start.as_deref()));
            }
            BranchPromptKind::Rename { old } => {
                self.run_git(move || git::branch::rename(&target, &old, &name));
            }
            BranchPromptKind::Tag { start } => self.create_tag_on(target, repo, name, start),
        }
    }

    /// Tags `start` (HEAD when `None`), then pushes the tag if the prompt
    /// said so.
    fn create_tag_on(
        self,
        target: git::Target,
        repo: PathBuf,
        name: String,
        start: Option<String>,
    ) {
        let push = self.tag_push.get_untracked()
            && self.find_repo(&repo).is_some_and(|r| !r.remotes.is_empty());
        let (run_target, tag) = (target.clone(), name.clone());
        self.task(async move {
            let result =
                Self::off(move || git::tag::create(&run_target, &tag, start.as_deref())).await;
            match result {
                Ok(()) => {
                    self.error.set(None);
                    if push {
                        self.push_tag(repo.clone(), name);
                    } else {
                        self.toasts
                            .push(self.about(&repo, format!("Tagged {name}")));
                    }
                }
                Err(err) => self.error.set(Some(self.about(&repo, err.message).into())),
            }
            self.refresh_target(&target);
        });
    }

    /// Pushes tag `name`. A commit its branch has not brought to the remote
    /// yet would land there on no branch, so the branch goes along once the
    /// user agrees.
    pub fn push_tag(self, repo: PathBuf, name: String) {
        let Some(repo) = self.find_repo(&repo) else {
            return;
        };
        let Some(remote) = repo.push_remote().map(|remote| remote.name.clone()) else {
            self.error.set(Some(
                "This repository has no remote. Add one from the remote menu.".into(),
            ));
            return;
        };
        let upstream = repo.status.upstream.clone();
        let branch = repo
            .status
            .branch
            .clone()
            .filter(|branch| upstream.as_deref() == Some(&format!("{remote}/{branch}")));
        let path = repo.path;
        let target = self.target_for(&path);
        let key = self.repo_key(&path);
        // One remote operation at a time: its end would clear another's.
        let busy = {
            let key = key.clone();
            let path = path.clone();
            move || {
                let busy = self
                    .syncing
                    .with_untracked(|syncing| syncing.contains_key(&key));
                if busy {
                    self.error.set(Some(
                        self.about(&path, "Wait until the fetch, pull or push running ends.")
                            .into(),
                    ));
                }
                busy
            }
        };
        if busy() {
            return;
        }
        self.task(async move {
            let ahead = match upstream.filter(|_| branch.is_some()) {
                Some(upstream) => {
                    let (check_target, tag) = (target.clone(), name.clone());
                    Self::off(move || git::tag::ahead_of(&check_target, &tag, &upstream)).await
                }
                None => Ok(false),
            };
            let branch = match ahead {
                Ok(ahead) => branch.filter(|_| ahead),
                Err(err) => {
                    self.error.set(Some(err.message.into()));
                    return;
                }
            };
            if let Some(branch) = &branch
                && !confirm(
                    format!("Push {branch} too?"),
                    format!(
                        "The tagged commit is not on {remote} yet. Pushed alone, the tag would \
                         put it there on no branch."
                    ),
                    "Push Both",
                    false,
                )
                .await
            {
                self.toasts.push(format!("{name} was not pushed"));
                return;
            }
            if busy() {
                return;
            }
            let done = self.about(&path, format!("Pushed {name} to {remote}"));
            self.set_syncing_key(key.clone(), Some(SyncKind::Push));
            let push_target = target.clone();
            let result =
                Self::off(move || git::tag::push(&push_target, &remote, &name, branch.as_deref()))
                    .await;
            self.set_syncing_key(key.clone(), None);
            match result {
                Ok(()) => {
                    self.error.set(None);
                    self.fetched_now_key(key);
                    self.toasts.push(done);
                }
                Err(err) => self.error.set(Some(self.about(&path, err.message).into())),
            }
            self.refresh_target(&target);
        });
    }

    pub fn checkout_commit(self, repo: PathBuf, hash: String) {
        let target = self.target_for(&repo);
        self.run_git(move || git::branch::checkout_detached(&target, &hash));
    }

    pub fn branch_from_commit(self, repo: PathBuf, hash: String) {
        if !self.is_remote_untracked() {
            self.set_active_repo(repo);
        }
        self.begin_branch_prompt(BranchPromptKind::Create { start: Some(hash) });
    }

    pub fn tag_commit(self, repo: PathBuf, hash: String) {
        if !self.is_remote_untracked() {
            self.set_active_repo(repo);
        }
        self.begin_branch_prompt(BranchPromptKind::Tag { start: Some(hash) });
    }

    /// Every change row in sidebar order, for stepping through files.
    pub fn change_selections(self) -> Vec<Selection> {
        if self.is_remote_untracked() {
            let repos: Vec<Repo> = self.active_untracked().into_iter().collect();
            return change_selections(&repos);
        }
        self.repos.with_untracked(|repos| change_selections(repos))
    }

    /// Shows the changed file after (or before) the current one, wrapping.
    pub fn step_file(self, forward: bool) {
        if let Some(Shown::Commit {
            repo,
            hash,
            subject,
            file,
        }) = self.shown.get_untracked()
        {
            let paths: Vec<String> = self.commit_files.with_untracked(|files| {
                files
                    .iter()
                    .filter(|files| files.of(&repo, &hash))
                    .flat_map(|files| files.files.iter().map(|file| file.path.clone()))
                    .collect()
            });
            let current = file.and_then(|file| paths.iter().position(|path| *path == file));
            if let Some(next) = step(current, paths.len(), forward) {
                self.open(Shown::Commit {
                    repo,
                    hash,
                    subject,
                    file: Some(paths[next].clone()),
                });
            }
            return;
        }
        // Through the selected repository, the one the Changes tab shows.
        let Some(repo) = self.active_untracked().map(|repo| repo.path) else {
            return;
        };
        let shown = match self.shown.get_untracked() {
            Some(Shown::Change(shown)) if shown.repo == repo => Some(shown),
            _ => None,
        };
        let selections: Vec<Selection> = self
            .change_selections()
            .into_iter()
            .filter(|selection| selection.repo == repo)
            .collect();
        let current = shown.and_then(|shown| selections.iter().position(|s| *s == shown));
        if let Some(next) = step(current, selections.len(), forward) {
            self.open(Shown::Change(selections[next].clone()));
        }
    }

    /// A press on a commit of the history: the open one folds its files
    /// away or shows them again, another one opens with its files out.
    pub fn press_commit(self, repo: PathBuf, hash: String, subject: String) {
        if self.is_open_commit(&repo, &hash) {
            self.commit_files_folded.update(|folded| *folded = !*folded);
        } else {
            self.open_commit(repo, hash, subject);
        }
    }

    /// Whether commit `hash` of `repo` is the one shown.
    fn is_open_commit(self, repo: &Path, hash: &str) -> bool {
        matches!(
            self.shown.get_untracked(),
            Some(Shown::Commit { repo: r, hash: h, .. }) if r == repo && h == hash
        )
    }

    /// Opens a commit from the history, with its first file, reading its
    /// files first when they are not known yet.
    pub fn open_commit(self, repo: PathBuf, hash: String, subject: String) {
        if self.is_open_commit(&repo, &hash) {
            return;
        }
        self.commit_files_folded.set(false);
        let known = self.commit_files.with_untracked(|files| {
            files
                .as_ref()
                .filter(|files| files.of(&repo, &hash))
                .map(|files| files.files.first().map(|file| file.path.clone()))
        });
        if known.is_none() {
            self.load_commit_files(repo.clone(), hash.clone());
        } else {
            self.stop_loading_commit_files();
        }
        self.open(Shown::Commit {
            repo,
            hash,
            subject,
            file: known.flatten(),
        });
    }

    /// Drops the files of another commit still being read: a commit whose
    /// files are known opened meanwhile, and they would replace its own.
    fn stop_loading_commit_files(self) {
        self.gens.with(|gens| gens.commit_files += 1);
    }

    /// Reads the files `hash` changed, then shows the first one if the
    /// commit is still open without a file.
    fn load_commit_files(self, repo: PathBuf, hash: String) {
        let generation = self.gens.with(|gens| {
            gens.commit_files += 1;
            gens.commit_files
        });
        let target = self.target_for(&repo);
        let read_hash = hash.clone();
        self.task(async move {
            let result = Self::off(move || git::log::commit_files(&target, &read_hash)).await;
            if self.gens.with(|gens| gens.commit_files) != generation {
                return;
            }
            let files = match result {
                Ok(files) => files,
                Err(err) => {
                    self.error.set(Some(err.message.into()));
                    return;
                }
            };
            let first = files.first().map(|file| file.path.clone());
            // A renamed file shown before its old name was known showed as
            // added: its diff is read again with it.
            let renamed = match self.shown.get_untracked() {
                Some(Shown::Commit {
                    repo: r,
                    hash: h,
                    file: Some(shown),
                    ..
                }) if r == repo && h == hash => files
                    .iter()
                    .any(|file| file.path == shown && file.orig_path.is_some()),
                _ => false,
            };
            self.commit_files.set(Some(CommitFiles {
                repo: repo.clone(),
                hash: hash.clone(),
                files,
            }));
            if renamed {
                self.load_shown();
            }
            if let Some(Shown::Commit {
                repo: r,
                hash: h,
                subject,
                file: None,
            }) = self.shown.get_untracked()
                && r == repo
                && h == hash
                && first.is_some()
            {
                self.show(Shown::Commit {
                    repo,
                    hash,
                    subject,
                    file: first,
                });
            }
        });
    }

    /// What the history knows of `path` in commit `hash`.
    fn commit_file(self, repo: &Path, hash: &str, path: &str) -> Option<CommitFile> {
        self.commit_files.with_untracked(|files| {
            files
                .as_ref()
                .filter(|files| files.of(repo, hash))?
                .files
                .iter()
                .find(|file| file.path == path)
                .cloned()
        })
    }

    /// Moves the current branch to `hash`. A hard reset destroys uncommitted
    /// work, so it asks first.
    pub fn reset_to(self, repo: PathBuf, hash: String, mode: ResetMode) {
        let target = self.target_for(&repo);
        if mode == ResetMode::Soft {
            self.run_git(move || git::branch::reset(&target, mode, &hash));
            return;
        }
        let short = super::short(&hash).to_string();
        self.task(async move {
            if confirm(
                format!("Hard reset to {short}?"),
                "The branch moves to this commit and every uncommitted change is discarded. \
                 This cannot be undone."
                    .into(),
                "Hard Reset",
                true,
            )
            .await
            {
                self.run_git(move || git::branch::reset(&target, mode, &hash));
            }
        });
    }

    /// Settles unsaved edits to a file of `repo` (true: fine to go on).
    pub async fn settle_unsaved_in(self, repo: &Path) -> bool {
        let mine = self.editing.with_untracked(|editing| {
            editing.as_ref().is_some_and(|e| {
                e.dirty && (e.path.starts_with(repo) || self.relative_in(repo, &e.path).is_some())
            })
        });
        !mine || self.settle_unsaved().await
    }

    /// Merges `source` into `repo`'s current branch. Conflicts are a state
    /// to resolve, not an error: the Changes tab shows them.
    pub fn merge_into_current(self, repo: PathBuf, source: String) {
        use git::merge::Outcome;
        let target = self.target_for(&repo);
        self.task(async move {
            if !self.settle_unsaved_in(&repo).await {
                return;
            }
            let branch = self
                .find_repo(&repo)
                .and_then(|r| r.status.branch)
                .unwrap_or_default();
            let (run_target, other) = (target.clone(), source.clone());
            let result = Self::off(move || git::merge::merge(&run_target, &other)).await;
            match result {
                Ok(outcome) => {
                    self.error.set(None);
                    let note = match outcome {
                        Outcome::UpToDate => {
                            format!("{branch} is already up to date with {source}")
                        }
                        Outcome::FastForward => format!("Fast-forwarded {branch} to {source}"),
                        Outcome::Merged => format!("Merged {source} into {branch}"),
                        Outcome::Conflicts => String::new(),
                    };
                    if note.is_empty() {
                        self.set_tab(Tab::Changes);
                    } else {
                        self.toasts.push(self.about(&repo, note));
                    }
                }
                Err(err) => self.error.set(Some(self.about(&repo, err.message).into())),
            }
            self.refresh_target(&target);
        });
    }

    /// Gives up the merge (or cherry-pick, revert, rebase) `repo` is in the
    /// middle of, once the user confirms: it throws away what resolving it
    /// had done.
    pub fn abort_operation(self, repo: PathBuf) {
        let Some((operation, prepared)) = self
            .find_repo(&repo)
            .and_then(|r| Some((r.operation?, r.prepared_message)))
        else {
            return;
        };
        let target = self.target_for(&repo);
        let noun = operation.noun();
        self.task(async move {
            let confirmed = confirm(
                format!("Abort {}?", noun.to_lowercase()),
                format!(
                    "The branch and files go back to how they were before the {}. \
                     Conflicts you resolved and unsaved edits to its files are discarded.",
                    noun.to_lowercase()
                ),
                match operation {
                    git::merge::Operation::Merge => "Abort Merge",
                    git::merge::Operation::CherryPick => "Abort Cherry-Pick",
                    git::merge::Operation::Revert => "Abort Revert",
                    git::merge::Operation::Rebase => "Abort Rebase",
                },
                true,
            )
            .await;
            if !confirmed {
                return;
            }
            let run_target = target.clone();
            let result = Self::off(move || git::merge::abort(&run_target, operation)).await;
            match result {
                Ok(()) => {
                    self.error.set(None);
                    // The message git prepared goes with what it was for.
                    if self.active_repo_is(&repo)
                        && prepared.as_deref().map(str::trim)
                            == Some(self.commit_message.get_untracked().trim())
                    {
                        self.commit_message.set(String::new());
                    }
                    self.reload_open_file_in(&repo);
                }
                Err(err) => self.error.set(Some(self.about(&repo, err.message).into())),
            }
            self.refresh_target(&target);
        });
    }

    fn active_repo_is(self, repo: &Path) -> bool {
        self.active_untracked()
            .is_some_and(|active| active.path == repo)
    }

    /// The open file of `repo`, read again from disk with its unsaved edits
    /// dropped, after git rewrote it.
    fn reload_open_file_in(self, repo: &Path) {
        let mine = self.editing.with_untracked(|editing| {
            editing.as_ref().is_some_and(|e| {
                e.path.starts_with(repo) || self.relative_in(repo, &e.path).is_some()
            })
        });
        if mine {
            self.revert_file();
        }
    }

    /// The conflict of `path` in `repo`, while it has one.
    pub fn conflict_of(self, repo: &Path, path: &str) -> Option<git::status::Conflict> {
        self.find_repo(repo)?
            .status
            .entries
            .into_iter()
            .find(|entry| entry.path == path)?
            .conflict
    }

    /// Resolves conflicted `path` with one side's whole file.
    pub fn take_side(self, repo: PathBuf, path: String, side: git::merge::Side) {
        let Some(conflict) = self.conflict_of(&repo, &path) else {
            return;
        };
        let target = self.target_for(&repo);
        let deleted = match side {
            git::merge::Side::Ours => conflict.ours_deleted,
            git::merge::Side::Theirs => conflict.theirs_deleted,
        };
        let full = self.join_repo_file(&repo, &path);
        self.task(async move {
            if self.is_dirty_file(&full) && !self.settle_unsaved().await {
                return;
            }
            let run_target = target.clone();
            let result =
                Self::off(move || git::merge::take(&run_target, &path, side, deleted)).await;
            match result {
                Ok(()) => {
                    self.error.set(None);
                    if self.is_open_file(&full) {
                        self.revert_file();
                    }
                }
                Err(err) => self.error.set(Some(self.about(&repo, err.message).into())),
            }
            self.refresh_target(&target);
        });
    }

    /// Marks conflicted `path` resolved as it is: saved first when it is
    /// open with edits, and after asking when conflict markers are left.
    pub fn mark_resolved(self, repo: PathBuf, path: String) {
        let target = self.target_for(&repo);
        let remote_machine = self.active_machine_untracked();
        let full = self.join_repo_file(&repo, &path);
        self.task(async move {
            if self.is_dirty_file(&full) && !self.save_edits().await {
                return;
            }
            let read = full.clone();
            let markers = Self::off(move || match remote_machine {
                Some(machine) => crate::machine::remote::read_text(
                    &machine,
                    &read.to_string_lossy(),
                    crate::tree::MAX_VIEW_BYTES,
                )
                .is_ok_and(|text| git::merge::has_markers(&text)),
                None => {
                    std::fs::read_to_string(&read).is_ok_and(|text| git::merge::has_markers(&text))
                }
            })
            .await;
            if markers
                && !confirm(
                    format!("Conflict markers remain in “{}”", display_name(&full)),
                    "This file still has unresolved conflict markers. Mark it resolved anyway?"
                        .into(),
                    "Mark Resolved",
                    false,
                )
                .await
            {
                return;
            }
            let run_target = target.clone();
            let result = Self::off(move || git::merge::mark_resolved(&run_target, &path)).await;
            self.error.set(
                result
                    .err()
                    .map(|err| self.about(&repo, err.message).into()),
            );
            self.refresh_target(&target);
        });
    }

    fn is_open_file(self, path: &Path) -> bool {
        self.editing
            .with_untracked(|editing| editing.as_ref().is_some_and(|e| e.path == path))
    }

    fn is_dirty_file(self, path: &Path) -> bool {
        self.editing
            .with_untracked(|editing| editing.as_ref().is_some_and(|e| e.dirty && e.path == path))
    }

    /// Fetches, pulls or pushes the selected repository, unless it is busy
    /// with one already (another repository's sync does not hold it up).
    pub fn sync(self, kind: SyncKind) {
        if let Some(repo) = self.active_untracked() {
            self.sync_repo(&repo.path, kind);
        }
    }

    /// Fetches, pulls or pushes `repo` on the active machine, unless it is busy
    /// with one already.
    pub fn sync_repo(self, repo: &Path, kind: SyncKind) {
        self.sync_repo_on(repo, kind, self.active_machine_untracked());
    }

    /// Fetches, pulls or pushes local `repo`, regardless of which machine is
    /// currently viewed.
    pub fn sync_local_repo(self, repo: &Path, kind: SyncKind) {
        self.sync_repo_on(repo, kind, None);
    }

    fn sync_repo_on(self, repo: &Path, kind: SyncKind, machine: Option<crate::machine::Machine>) {
        let Some(repo) = (if machine.is_some() {
            self.find_repo(repo)
        } else {
            self.repos
                .with_untracked(|repos| repos.iter().find(|r| r.path == repo).cloned())
        }) else {
            return;
        };
        let path = repo.path.clone();
        let target = match &machine {
            Some(m) => git::Target::remote(m.clone(), path.to_string_lossy().into_owned()),
            None => git::Target::local(&path),
        };
        let key = (machine.as_ref().map(|m| m.id.clone()), path.clone());
        if self
            .syncing
            .with_untracked(|syncing| syncing.contains_key(&key))
        {
            return;
        }
        let status = &repo.status;
        let branch = status.branch.clone();
        let has_upstream = status.upstream.is_some();
        let Some(remote) = repo.push_remote().map(|remote| remote.name.clone()) else {
            self.error.set(Some(
                self.about(
                    &path,
                    "This repository has no remote. Add one from the remote menu.",
                )
                .into(),
            ));
            return;
        };
        let refused = match kind {
            SyncKind::Fetch => None,
            _ if status.detached => Some(format!(
                "HEAD is detached. Check out a branch before {}.",
                if kind == SyncKind::Pull {
                    "pulling"
                } else {
                    "pushing"
                }
            )),
            SyncKind::Pull if !has_upstream => Some(format!(
                "{} has no upstream branch to pull from. Publish it first.",
                branch.as_deref().unwrap_or("This branch")
            )),
            SyncKind::Pull if status.upstream_gone => Some(format!(
                "{} is gone from the remote: there is nothing to pull.",
                status.upstream.as_deref().unwrap_or("The upstream branch")
            )),
            _ => None,
        };
        if let Some(message) = refused {
            self.error.set(Some(self.about(&path, message).into()));
            return;
        }
        let done = match (kind, &branch) {
            (SyncKind::Fetch, _) => format!("Fetched from {remote}"),
            (SyncKind::Pull, Some(branch)) => format!("Pulled {branch}"),
            (SyncKind::Pull, None) => "Pulled".to_string(),
            (SyncKind::Push, Some(branch)) if !has_upstream => {
                format!("Published {branch} to {remote}")
            }
            (SyncKind::Push, Some(branch)) => format!("Pushed {branch} to {remote}"),
            (SyncKind::Push, None) => format!("Pushed to {remote}"),
        };
        let done = self.about(&path, done);
        self.set_syncing_key(key.clone(), Some(kind));
        let synced = target.clone();
        self.task(async move {
            let (sender, steps) = async_channel::unbounded::<git::Progress>();
            let work = blocking(move || {
                let progress = move |step| {
                    sender.send_blocking(step).ok();
                };
                match kind {
                    SyncKind::Fetch => git::sync::fetch(&synced, progress),
                    SyncKind::Pull => git::sync::pull(&synced, progress),
                    SyncKind::Push => match branch {
                        Some(branch) => {
                            let upstream = if has_upstream {
                                git::sync::Upstream::Tracking
                            } else {
                                git::sync::Upstream::Publish { remote: &remote }
                            };
                            git::sync::push(&synced, &branch, upstream, progress)
                        }
                        None => Err(git::GitError {
                            message: "Check out a branch before pushing.".into(),
                        }),
                    },
                }
            });
            // The steps end when git does.
            while let Ok(step) = steps.recv().await {
                self.sync_progress.update(|all| {
                    all.insert(key.clone(), step);
                });
            }
            let result = work.await.expect("background work panicked");
            self.set_syncing_key(key.clone(), None);
            match result {
                Ok(()) => {
                    self.error.set(None);
                    self.fetched_now_key(key);
                    self.toasts.push(done);
                }
                Err(err) => self.error.set(Some(self.about(&path, err.message).into())),
            }
            self.refresh_target(&target);
        });
    }

    /// Fetches every repository of the project that has a remote, a few at
    /// a time, then says in one toast how it went (and lists what failed).
    /// Repositories busy syncing already are left alone.
    pub fn fetch_all(self) {
        if self.fetching_all.get_untracked() {
            return;
        }
        let targets: Vec<(PathBuf, String)> = self.repos.with_untracked(|repos| {
            self.syncing.with_untracked(|syncing| {
                repos
                    .iter()
                    .filter(|repo| {
                        !repo.remotes.is_empty()
                            && !syncing.contains_key(&(None, repo.path.clone()))
                    })
                    .map(|repo| (repo.path.clone(), repo.name.clone()))
                    .collect()
            })
        });
        if targets.is_empty() {
            self.error.set(Some(
                "No repository here has a remote to fetch from.".into(),
            ));
            return;
        }
        let total = targets.len();
        batch(|| {
            self.fetching_all.set(true);
            self.fetch_all_count.set((0, total));
            self.syncing.update(|syncing| {
                for (path, _) in &targets {
                    syncing.insert((None, path.clone()), SyncKind::Fetch);
                }
            });
        });
        let queue = Rc::new(RefCell::new(targets.into_iter().collect::<VecDeque<_>>()));
        let failed: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
        let workers = FETCH_ALL_AT_ONCE.min(total);
        let running = Rc::new(Cell::new(workers));
        for _ in 0..workers {
            let (queue, failed, running) = (queue.clone(), failed.clone(), running.clone());
            self.task(async move {
                loop {
                    let next = queue.borrow_mut().pop_front();
                    let Some((path, name)) = next else {
                        break;
                    };
                    let fetched = path.clone();
                    let result = Self::off(move || {
                        #[cfg(test)]
                        super::workspace::test_hook::wait_while_held(&fetched);
                        git::sync::fetch(&fetched, |_| {})
                    })
                    .await;
                    self.fetch_all_count.update(|(done, _)| *done += 1);
                    let key = (None, path.clone());
                    self.set_syncing_key(key.clone(), None);
                    match result {
                        Ok(()) => self.fetched_now_key(key),
                        Err(err) => failed.borrow_mut().push((name, err.message)),
                    }
                    self.request_local_refresh(Some(RefreshScope::Repos(HashSet::from([path]))));
                }
                running.set(running.get() - 1);
                if running.get() > 0 {
                    return;
                }
                self.fetching_all.set(false);
                let failed = failed.take();
                let fetched = total - failed.len();
                let repositories = |n: usize| {
                    if n == 1 {
                        "1 repository".to_string()
                    } else {
                        format!("{n} repositories")
                    }
                };
                if failed.is_empty() {
                    self.error.set(None);
                    self.toasts
                        .push(format!("Fetched {}", repositories(fetched)));
                } else {
                    self.toasts
                        .push(format!("Fetched {} of {total}", repositories(fetched)));
                    let list: Vec<String> = failed
                        .iter()
                        .map(|(name, message)| format!("{name}: {message}"))
                        .collect();
                    self.error.set(Some(
                        format!(
                            "Could not fetch {}:\n{}",
                            repositories(failed.len()),
                            list.join("\n")
                        )
                        .into(),
                    ));
                }
            });
        }
    }

    /// Shows every line of the diffed files, or only the changed parts again.
    pub fn toggle_whole_file(self) {
        self.whole_file.update(|whole| *whole = !*whole);
        if matches!(
            self.shown.get_untracked(),
            Some(Shown::Change(_) | Shown::Commit { .. })
        ) {
            self.load_shown();
        }
    }

    /// The next (or previous) change in the shown diff.
    pub fn step_hunk(self, forward: bool) {
        if let Some(api) = self.diff_view.api::<DiffViewApi>() {
            let next = if forward {
                api.next_hunk()
            } else {
                api.previous_hunk()
            };
            if let Some(index) = next {
                api.go_to_hunk(index);
            }
        }
    }

    pub fn toggle_diff_mode(self) {
        self.split.update(|split| *split = !*split);
    }

    // --- Remotes --------------------------------------------------------------

    pub fn active_remote_names(self) -> Vec<String> {
        self.active_untracked()
            .map(|repo| {
                repo.remotes
                    .iter()
                    .map(|remote| remote.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Removes a remote after the user confirms.
    pub fn remove_remote(self, name: String) {
        let Some(repo) = self.active_untracked().map(|repo| repo.path) else {
            return;
        };
        let target = self.target_for(&repo);
        self.task(async move {
            if confirm(
                format!("Remove the remote “{name}”?"),
                "Only the link in this repository goes; the repository on the server stays.".into(),
                "Remove",
                true,
            )
            .await
            {
                self.run_git(move || git::remote::remove(&target, &name));
            }
        });
    }

    // --- Search ---------------------------------------------------------------

    /// Shows the Search tab with its field focused.
    pub fn focus_search(self) {
        self.set_tab(Tab::Search);
    }

    /// Runs the search for what the field holds, after a pause while the
    /// user is still typing.
    pub fn schedule_search(self, debounce: bool) {
        let search = self.search;
        search.stale.with(|stale| *stale = false);
        let generation = search.generation.with(|g| {
            *g += 1;
            *g
        });
        search
            .cancel
            .with(|cancel| cancel.store(true, Ordering::Relaxed));
        let query = search.query.get_untracked().trim().to_string();
        let remote_search = self.active_machine_untracked().and_then(|machine| {
            let repo = self.active_untracked()?;
            Some((machine, repo.path.to_string_lossy().into_owned()))
        });
        let (Some(project), false) = (self.project.get_untracked(), query.is_empty()) else {
            batch(|| {
                search.running.set(false);
                search.results.set(Results::default());
                search.searched.set(None);
                search.error.set(None);
                search.active.set(None);
            });
            return;
        };
        if self.is_remote_untracked() && remote_search.is_none() {
            batch(|| {
                search.running.set(false);
                search.results.set(Results::default());
                search.searched.set(None);
                search.error.set(None);
                search.active.set(None);
            });
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        search.cancel.with(|slot| *slot = cancel.clone());
        search.running.set(true);
        let options = search.options.get_untracked();
        // Only the selected repository's files, when asked to.
        let under = search
            .this_repo
            .get_untracked()
            .then(|| self.active_untracked().map(|repo| repo.path))
            .flatten()
            .filter(|_| self.repos.with_untracked(|repos| repos.len() > 1))
            .unwrap_or_else(|| project.clone());
        let pause = if remote_search.is_some() {
            Duration::from_millis(280)
        } else {
            SEARCH_DEBOUNCE
        };
        self.task(async move {
            if debounce {
                timer(pause).await;
                if search.generation.with(|g| *g) != generation {
                    return;
                }
            }
            let asked = query.clone();
            let result = Self::off(move || match remote_search {
                Some((machine, root)) => {
                    let mut res =
                        crate::machine::remote::search_repo(&machine, &root, &asked, options)
                            .map_err(|err| err.message)?;
                    // Resolve each hit's full remote path so clicking opens it cleanly.
                    for m in &mut res.names {
                        m.path = PathBuf::from(machine.join_path(&root, &m.rel));
                    }
                    for f in &mut res.files {
                        f.path = PathBuf::from(machine.join_path(&root, &f.rel));
                    }
                    Ok(res)
                }
                None => {
                    #[cfg(test)]
                    super::workspace::test_hook::take_time(&project);
                    search::search_under(&project, &under, &asked, options, &cancel)
                }
            })
            .await;
            if search.generation.with(|g| *g) != generation {
                return;
            }
            batch(|| {
                search.running.set(false);
                let new_query = search
                    .searched
                    .with_untracked(|s| s.as_ref() != Some(&(query.clone(), options)));
                match result {
                    Ok(results) => {
                        search.results.set(results);
                        search.error.set(None);
                    }
                    Err(message) => {
                        search.results.set(Results::default());
                        search.error.set(Some(message.into()));
                    }
                }
                search.searched.set(Some((query, options)));
                if new_query {
                    search.all_names.set(false);
                    search.collapsed.set(HashSet::new());
                    search.scroll_top.update(|n| *n += 1);
                }
                // The keyboard stays on its result while it is still there.
                let hits = self.search_hits();
                let keep = search.active.with_untracked(|active| {
                    active.as_ref().is_some_and(|active| {
                        !new_query && hits.iter().any(|(_, hit)| hit == active)
                    })
                });
                if !keep {
                    search.active.set(None);
                }
            });
            if search.stale.with(std::mem::take) {
                self.schedule_search(false);
            }
        });
    }

    pub fn toggle_search_option(self, toggle: fn(&mut Options)) {
        self.search.options.update(toggle);
        self.schedule_search(false);
    }

    /// Every result the keyboard can land on, top to bottom, with its row.
    pub fn search_hits(self) -> Vec<(usize, Hit)> {
        super::search_panel::rows(self)
            .into_iter()
            .enumerate()
            .filter_map(|(ix, row)| Some((ix, super::search_panel::hit(self, row)?)))
            .collect()
    }

    /// Moves the keyboard to the next or previous result and shows it.
    pub fn step_search(self, forward: bool) {
        let hits = untracked(|| self.search_hits());
        if hits.is_empty() {
            return;
        }
        let current = self.search.active.with_untracked(|active| {
            active
                .as_ref()
                .and_then(|active| hits.iter().position(|(_, hit)| hit == active))
        });
        let next = match (current, forward) {
            (None, true) => 0,
            (None, false) => hits.len() - 1,
            (Some(ix), true) => (ix + 1).min(hits.len() - 1),
            (Some(ix), false) => ix.saturating_sub(1),
        };
        let (_, hit) = hits[next].clone();
        self.open_hit(hit, false);
    }

    /// Opens the result the keyboard is on (or the first), into the editor.
    pub fn submit_search(self) {
        let hit = self.search.active.get_untracked().or_else(|| {
            untracked(|| self.search_hits())
                .into_iter()
                .next()
                .map(|(_, hit)| hit)
        });
        if let Some(hit) = hit {
            self.open_hit(hit, true);
        }
    }

    /// Empties the field.
    pub fn clear_search(self) {
        self.search.query.set(String::new());
        self.schedule_search(false);
    }

    /// Shows a result: a file, or a file with the match selected.
    pub fn open_hit(self, hit: Hit, focus: bool) {
        self.search.active.set(Some(hit.clone()));
        match hit {
            Hit::Name(path) => {
                self.reveal.with(|reveal| *reveal = None);
                let shown = Shown::File(path);
                if self.shown.get_untracked().as_ref() == Some(&shown) {
                    if focus {
                        self.focus_editor();
                    }
                } else {
                    self.open(shown);
                }
            }
            Hit::Line { path, line, first } => {
                let loaded = self
                    .editing
                    .with_untracked(|editing| editing.as_ref().is_some_and(|e| e.path == path));
                self.reveal.with(|reveal| {
                    *reveal = Some(Reveal {
                        path: path.clone(),
                        line,
                        first,
                        focus,
                    })
                });
                if loaded && self.look() != Some(Look::Text) {
                    // Lines are the code editor's: the file shows as text.
                    self.show_raw();
                    self.task(async move {
                        timer(Duration::from_millis(30)).await;
                        self.apply_reveal();
                    });
                } else if loaded {
                    self.apply_reveal();
                } else {
                    self.open(Shown::File(path));
                }
            }
        }
    }

    /// Moves focus into the editor the open file shows in.
    pub fn focus_editor(self) {
        if self.shows_rich() {
            if let Some(api) = self.rich_editor.api::<RichEditorApi>() {
                api.focus();
            }
        } else if let Some(api) = self.editor.api::<EditorApi>() {
            api.focus();
        }
    }

    /// Selects the match a result pointed at, now that its file is in the
    /// editor, and marks every other match of the query there.
    pub fn apply_reveal(self) {
        let Some(reveal) = self.reveal.with(|reveal| reveal.take()) else {
            return;
        };
        let Some(api) = self.editor.api::<EditorApi>() else {
            return;
        };
        let text = self.editor_text.with(|text| text.clone());
        let Some(line_text) = text.lines().nth(reveal.line) else {
            return;
        };
        let utf16 = |bytes: usize| -> u32 {
            line_text
                .get(..bytes.min(line_text.len()))
                .map_or(0, |s| s.encode_utf16().count() as u32)
        };
        let line = reveal.line as u32;
        let (start, end) = (utf16(reveal.first.start), utf16(reveal.first.end));
        if !reveal.first.is_empty() {
            let options = self.search.options.get_untracked();
            let mut search = nsh_base::EditorSearch::new(self.search.query.get_untracked());
            search.case_sensitive = options.case_sensitive;
            search.whole_word = options.whole_word;
            search.regex = options.regex;
            // The project search's matches show: the find bar's query
            // would mark others.
            batch(|| {
                self.find.open.set(false);
                self.editor_search.set(Some(search));
            });
        }
        api.set_selections(vec![EditorSelection::new(
            EditorPosition::new(line, start),
            EditorPosition::new(line, end),
        )]);
        api.reveal_position(EditorPosition::new(line, start), true);
        if reveal.focus {
            api.focus();
        }
    }
}

/// `["a", "b", "c"]` as "a, b and c".
fn in_words(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The index after (or before) `current` among `count`, wrapping; from
/// either end without one. `None` when there are none.
fn step(current: Option<usize>, count: usize, forward: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(match (current, forward) {
        (None, true) => 0,
        (None, false) => count - 1,
        (Some(ix), true) => (ix + 1) % count,
        (Some(ix), false) => (ix + count - 1) % count,
    })
}

/// Which of `repos` is active: the `chosen` one, else the first with
/// changes, else the first. `None` when there are none.
pub fn active_index(repos: &[Repo], chosen: Option<&Path>) -> Option<usize> {
    chosen
        .and_then(|path| repos.iter().position(|repo| repo.path == path))
        .or_else(|| {
            repos
                .iter()
                .position(|repo| !repo.status.entries.is_empty())
        })
        .or_else(|| (!repos.is_empty()).then_some(0))
}

/// Every change row of `repos` in sidebar order. Conflicted files are not
/// among them: they open as files, to be resolved, and are never picked.
pub fn change_selections(repos: &[Repo]) -> Vec<Selection> {
    let mut selections = Vec::new();
    for repo in repos {
        for staged in [true, false] {
            selections.extend(
                repo.status
                    .entries
                    .iter()
                    .filter(|entry| {
                        if entry.conflicted() {
                            false
                        } else if staged {
                            entry.staged.is_some()
                        } else {
                            entry.unstaged.is_some()
                        }
                    })
                    .map(|entry| Selection {
                        repo: repo.path.clone(),
                        path: entry.path.clone(),
                        staged,
                    }),
            );
        }
    }
    selections
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::PathBuf;

    use super::{RefreshScope, changed_scope, human_bytes};
    use crate::watcher::Changes;

    fn changes(paths: &[PathBuf]) -> Changes {
        Changes {
            paths: paths.iter().cloned().collect(),
            rescan: false,
        }
    }

    #[test]
    fn changed_files_refresh_the_repositories_they_are_in() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for repo in ["a/.git", "b/.git", "docs"] {
            std::fs::create_dir_all(root.join(repo)).unwrap();
        }
        std::fs::write(root.join("notes.txt"), "x").unwrap();
        let repos = [root.join("a"), root.join("b")];
        let scope = |paths: &[PathBuf]| changed_scope(&root, &repos, &changes(paths));
        let only = |names: &[&str]| {
            Some(RefreshScope::Repos(
                names.iter().map(|name| root.join(name)).collect(),
            ))
        };
        assert_eq!(scope(&[root.join("a/src/x.rs")]), only(&["a"]));
        assert_eq!(scope(&[root.join("a/.git/index")]), only(&["a"]));
        assert_eq!(
            scope(&[root.join("a/x"), root.join("b/y")]),
            only(&["a", "b"])
        );
        // Outside every repository: nothing of git to read.
        assert_eq!(scope(&[root.join("notes.txt")]), None);
        assert_eq!(scope(std::slice::from_ref(&root)), None);
        // A repository that came or went, or a folder that may hold one.
        std::fs::create_dir_all(root.join("c/.git")).unwrap();
        assert_eq!(scope(&[root.join("c/.git")]), Some(RefreshScope::Discover));
        assert_eq!(scope(&[root.join("docs")]), Some(RefreshScope::Discover));
        std::fs::remove_dir_all(root.join("b/.git")).unwrap();
        assert_eq!(scope(&[root.join("b/.git")]), Some(RefreshScope::Discover));
        assert_eq!(scope(&[root.join("b/file")]), Some(RefreshScope::Discover));
        // Unsure: everything.
        assert_eq!(
            scope(&[PathBuf::from("/elsewhere/x")]),
            Some(RefreshScope::Discover)
        );
        let lost = Changes {
            paths: HashSet::new(),
            rescan: true,
        };
        assert_eq!(
            changed_scope(&root, &repos, &lost),
            Some(RefreshScope::Discover)
        );
    }

    #[test]
    fn refreshes_fold_into_one_that_does_both() {
        let some = |names: &[&str]| RefreshScope::Repos(names.iter().map(PathBuf::from).collect());
        assert_eq!(some(&["a"]).merge(some(&["b"])), some(&["a", "b"]));
        assert_eq!(some(&["a"]).merge(RefreshScope::All), RefreshScope::All);
        assert_eq!(
            RefreshScope::All.merge(RefreshScope::Discover),
            RefreshScope::Discover
        );
    }

    #[test]
    fn byte_counts_read_well() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(240_400), "240 KB");
        assert_eq!(human_bytes(3_260_000), "3.3 MB");
    }
}
