//! Application data that the views render. No drawing here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::discover::discover;
use crate::git::branch::{self, Branch};
use crate::git::merge::Operation;
use crate::git::remote::{self, Remote};
use crate::git::status::{self, RepoStatus, status};
use crate::git::worktree::Worktree;

/// One repository of the open project and its last known status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub path: PathBuf,
    /// Path relative to the project folder; the folder's own name when the
    /// project is itself the repository.
    pub name: String,
    pub status: RepoStatus,
    pub branches: Vec<Branch>,
    pub remotes: Vec<Remote>,
    /// When HEAD's commit was made (Unix seconds); `None` before the first.
    pub last_commit_time: Option<i64>,
    /// When git last wrote `FETCH_HEAD`: the last fetch or pull, by anyone.
    pub fetch_head: Option<SystemTime>,
    /// Set when git could not report status.
    pub error: Option<String>,
    /// A merge (or a cherry-pick, revert or rebase) git is in the middle of.
    pub operation: Option<Operation>,
    /// The message git prepared for the commit that finishes it.
    pub prepared_message: Option<String>,
    /// Every worktree of the repository, this one among them, the main one
    /// first; empty when it has no linked worktrees.
    pub worktrees: Vec<Worktree>,
}

impl Repo {
    /// The remote a new branch is published to: `origin`, else the first.
    pub fn push_remote(&self) -> Option<&Remote> {
        self.remotes
            .iter()
            .find(|remote| remote.name == "origin")
            .or_else(|| self.remotes.first())
    }

    /// The files a merge left conflicted.
    pub fn conflicts(&self) -> usize {
        self.status
            .entries
            .iter()
            .filter(|entry| entry.conflicted())
            .count()
    }

    /// This repository's own entry among its worktrees.
    pub fn this_worktree(&self) -> Option<&Worktree> {
        self.worktrees
            .iter()
            .find(|worktree| worktree.path == self.path)
    }

    /// The worktree other than this one that has `branch` checked out.
    pub fn worktree_with(&self, branch: &str) -> Option<&Worktree> {
        self.worktrees.iter().find(|worktree| {
            worktree.branch.as_deref() == Some(branch) && worktree.path != self.path
        })
    }

    /// What a merge in progress brings in: `feature`, `origin/main`.
    pub fn merge_source(&self) -> Option<String> {
        crate::git::merge::merge_source(self.prepared_message.as_deref()?)
    }
}

/// A changed file and which of its diffs is meant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub repo: PathBuf,
    pub path: String,
    pub staged: bool,
}

/// What the main pane shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// The diff of a changed file.
    Change(Selection),
    /// A whole file from the file browser.
    File(PathBuf),
    /// One commit, and the file of it whose changes show (none until its
    /// files are read, or when it changed none).
    Commit {
        repo: PathBuf,
        hash: String,
        subject: String,
        file: Option<String>,
    },
}

pub fn display_name(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| raw.into_owned())
}

/// What each tab of `projects` is called: the folder's name, with its parent
/// when another project has the same name; one only on another machine with
/// that machine's name (`machine_name`, by id) instead.
pub fn tab_titles(
    projects: &[PathBuf],
    machine_name: impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    projects
        .iter()
        .map(|project| {
            let name = display_name(project);
            let shared = projects
                .iter()
                .filter(|other| display_name(other) == name)
                .count()
                > 1;
            if shared && let Some((id, path)) = crate::project::split(project) {
                let on = machine_name(id).unwrap_or_else(|| id.to_string());
                // Two on one machine are told by their folders too.
                let twice = projects.iter().any(|other| {
                    other != project
                        && display_name(other) == name
                        && crate::project::split(other).is_some_and(|(of, _)| of == id)
                });
                let above = path
                    .trim_end_matches(['/', '\\'])
                    .rsplit(['/', '\\'])
                    .nth(1)
                    .filter(|above| twice && !above.is_empty());
                return match above {
                    Some(above) => format!("{above}/{name} ({on})"),
                    None => format!("{name} ({on})"),
                };
            }
            match project.parent().filter(|_| shared) {
                Some(parent) => format!("{}/{name}", display_name(parent)),
                None => name,
            }
        })
        .collect()
}

/// `path` with the home folder written as `~`.
pub fn tilde_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rel) if !rel.as_os_str().is_empty() => format!("~/{}", rel.display()),
        Some(_) => "~".to_owned(),
        None => path.display().to_string(),
    }
}

/// Whether `path` holds what was typed into a filter, in any case.
pub fn matches_filter(path: &Path, query: &str) -> bool {
    path.to_string_lossy()
        .to_lowercase()
        .contains(&query.trim().to_lowercase())
}

/// What an earlier read of each repository learned that only changes
/// with HEAD: its head and when that commit was made.
pub type Known = HashMap<PathBuf, (Option<String>, Option<i64>)>;

/// What `repos` know that [`load_repo`] can reuse.
pub fn known(repos: &[Repo]) -> Known {
    repos
        .iter()
        .map(|repo| {
            (
                repo.path.clone(),
                (repo.status.head.clone(), repo.last_commit_time),
            )
        })
        .collect()
}

/// Discovers the project's repositories and reads each one's status.
/// Blocking: run on a background thread.
pub fn load_repos(project: &Path, known: &Known) -> Vec<Repo> {
    reload_repos(project, &discover(project), known)
}

/// Reads the status of each of `paths`, repositories of `project`, a few
/// at a time. Blocking: run on a background thread.
pub fn reload_repos(project: &Path, paths: &[PathBuf], known: &Known) -> Vec<Repo> {
    let threads = std::thread::available_parallelism()
        .map_or(4, usize::from)
        .clamp(1, 8);
    if paths.len() <= 1 || threads == 1 {
        return paths
            .iter()
            .map(|path| load_repo(project, path, known.get(path)))
            .collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut loaded: Vec<(usize, Repo)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads.min(paths.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let ix = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(path) = paths.get(ix) else {
                            break mine;
                        };
                        mine.push((ix, load_repo(project, path, known.get(path))));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap_or_default())
            .collect()
    });
    loaded.sort_by_key(|(ix, _)| *ix);
    loaded.into_iter().map(|(_, repo)| repo).collect()
}

/// Reads one repository of `project`. `known` is what an earlier read
/// learned: the time of HEAD's commit is read again only when HEAD moved.
pub fn load_repo(
    project: &Path,
    path: &Path,
    known: Option<&(Option<String>, Option<i64>)>,
) -> Repo {
    let name = match path.strip_prefix(project) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
        _ => display_name(path),
    };
    let (mut status, error) = match status(path) {
        Ok(status) => (status, None),
        Err(err) => (RepoStatus::default(), Some(err.message)),
    };
    let branches = branch::list(path).unwrap_or_default();
    let remotes = remote::list(path).unwrap_or_default();
    if status.needs_publish() && status.head.is_some() && !remotes.is_empty() {
        status.unpublished = status::unpublished(path).unwrap_or(0);
    }
    let last_commit_time = match known {
        Some((head, time)) if *head == status.head => *time,
        _ if status.head.is_none() => None,
        _ => crate::git::log::last_commit_time(path).ok().flatten(),
    };
    let fetch_head = std::fs::metadata(path.join(".git").join("FETCH_HEAD"))
        .and_then(|meta| meta.modified())
        .ok();
    let operation = crate::git::merge::in_progress(path);
    let prepared_message = operation.and_then(|_| crate::git::merge::prepared_message(path));
    // Most repositories have none: their git folder says so without git.
    let mut worktrees = if crate::git::worktree::has_linked(path) {
        crate::git::worktree::list(path).unwrap_or_default()
    } else {
        Vec::new()
    };
    // Its own entry is written as the project has it, so a plain compare
    // finds it.
    if let Some(own) = worktrees
        .iter_mut()
        .find(|worktree| same_folder(&worktree.path, path))
    {
        own.path = path.to_path_buf();
    }
    Repo {
        path: path.to_path_buf(),
        name,
        status,
        branches,
        remotes,
        last_commit_time,
        fetch_head,
        error,
        operation,
        prepared_message,
        worktrees,
    }
}

/// Whether `a` and `b` are the same folder, however each is written (git
/// gives worktrees' paths with symlinks resolved).
pub fn same_folder(a: &Path, b: &Path) -> bool {
    a == b
        || match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

/// `path` without the `\\?\` that Windows' `canonicalize` puts in front:
/// `C:\work\app`, as the folder picker and Explorer give it, so the same
/// folder is one project however it was opened.
pub fn plain_path(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

/// A program from `PATH`, or from where package managers put it: apps
/// opened from the Finder do not get the shell's `PATH`.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let from_path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    let extra = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/home/linuxbrew/.linuxbrew/bin",
        "/snap/bin",
    ]
    .map(PathBuf::from);
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    from_path
        .into_iter()
        .chain(extra)
        .map(|dir| dir.join(&file))
        .find(|path| path.is_file())
}

/// A command for a console program the app runs out of sight (git, gh,
/// ffmpeg). On Windows the app has no console of its own, so each such
/// program would get a console window that flashes up and closes; it is
/// started with none (and what it starts in turn, such as ssh, shares that).
pub fn background_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Whether a file is Markdown (`.md`, `.markdown`), which opens in the rich
/// editor.
pub fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
        })
}

/// A short "how long ago" label; `timestamp` and `now` are Unix seconds.
pub fn relative_time(timestamp: i64, now: i64) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    let age = now - timestamp;
    match age {
        _ if age < MINUTE => "just now".into(),
        _ if age < HOUR => format!("{}m ago", age / MINUTE),
        _ if age < DAY => format!("{}h ago", age / HOUR),
        _ if age < 30 * DAY => format!("{}d ago", age / DAY),
        _ if age < 365 * DAY => format!("{}mo ago", age / (30 * DAY)),
        _ => format!("{}y ago", age / (365 * DAY)),
    }
}

/// The full local date and time of `timestamp` (Unix seconds), with the
/// machine's offset from UTC, for the hint over a "how long ago" label:
/// `2026-11-25 14:32:05 +03:00`.
pub fn full_date(timestamp: i64) -> String {
    full_date_in(timestamp, &chrono::Local)
}

/// [`full_date`] in `zone`.
fn full_date_in<Tz: chrono::TimeZone>(timestamp: i64, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    zone.timestamp_opt(timestamp, 0)
        .earliest()
        .map(|at| at.format("%Y-%m-%d %H:%M:%S %:z").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        full_date_in, is_markdown, matches_filter, plain_path, relative_time, tab_titles,
        tilde_path,
    };

    #[test]
    fn verbatim_prefixes_come_off() {
        let plain = |path: &str| plain_path(PathBuf::from(path));
        assert_eq!(plain(r"\\?\C:\work\app"), PathBuf::from(r"C:\work\app"));
        assert_eq!(
            plain(r"\\?\UNC\server\share\app"),
            PathBuf::from(r"\\server\share\app")
        );
        // Only a drive or a share: other verbatim paths need the prefix.
        assert_eq!(
            plain(r"\\?\Volume{1234}\app"),
            PathBuf::from(r"\\?\Volume{1234}\app")
        );
        assert_eq!(plain("/home/me/app"), PathBuf::from("/home/me/app"));
    }

    #[test]
    fn tabs_of_the_same_name_show_their_parents() {
        let projects = ["/a/app", "/b/app", "/c/site"].map(PathBuf::from);
        assert_eq!(tab_titles(&projects, |_| None), ["a/app", "b/app", "site"]);
        // One on another machine is told by it.
        let projects = [
            PathBuf::from("/a/app"),
            PathBuf::from("machine:mac//Users/me/app"),
            PathBuf::from(r"machine:pc/D:\one\app"),
            PathBuf::from(r"machine:pc/D:\two\app"),
            PathBuf::from("machine:mac//Users/me/site"),
        ];
        let named = |id: &str| (id == "mac").then(|| "Mac".to_string());
        assert_eq!(
            tab_titles(&projects, named),
            ["a/app", "app (Mac)", "one/app (pc)", "two/app (pc)", "site"]
        );
    }

    #[test]
    fn paths_under_home_start_with_a_tilde() {
        let home = Some(Path::new("/Users/me"));
        assert_eq!(tilde_path(Path::new("/Users/me/dev/x"), home), "~/dev/x");
        assert_eq!(tilde_path(Path::new("/Users/me"), home), "~");
        assert_eq!(tilde_path(Path::new("/opt/x"), home), "/opt/x");
        assert_eq!(tilde_path(Path::new("/opt/x"), None), "/opt/x");
    }

    #[test]
    fn filter_ignores_case_and_outer_spaces() {
        let path = Path::new("/Users/me/dev/RevDelta");
        assert!(matches_filter(path, " revd "));
        assert!(matches_filter(path, ""));
        assert!(!matches_filter(path, "oxigen"));
    }

    #[test]
    fn markdown_goes_by_extension_in_any_case() {
        for name in ["README.md", "notes.MD", "guide.Markdown"] {
            assert!(is_markdown(Path::new(name)), "{name}");
        }
        for name in ["page.mdx", "md", "notes.txt", "markdown"] {
            assert!(!is_markdown(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn full_dates_show_the_zone_offset() {
        let at = 1_795_606_325; // 2026-11-25 11:32:05 UTC
        let utc = chrono::FixedOffset::east_opt(0).unwrap();
        let istanbul = chrono::FixedOffset::east_opt(3 * 3600).unwrap();
        let new_york = chrono::FixedOffset::west_opt(5 * 3600).unwrap();
        assert_eq!(full_date_in(at, &utc), "2026-11-25 11:32:05 +00:00");
        assert_eq!(full_date_in(at, &istanbul), "2026-11-25 14:32:05 +03:00");
        assert_eq!(full_date_in(at, &new_york), "2026-11-25 06:32:05 -05:00");
    }

    #[test]
    fn relative_time_picks_the_largest_unit() {
        let now = 1_000_000_000;
        let ago = |seconds| relative_time(now - seconds, now);
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(59 * 60), "59m ago");
        assert_eq!(ago(3 * 3600), "3h ago");
        assert_eq!(ago(29 * 86400), "29d ago");
        assert_eq!(ago(90 * 86400), "3mo ago");
        assert_eq!(ago(800 * 86400), "2y ago");
        // A clock skewed into the future must not underflow.
        assert_eq!(ago(-30), "just now");
    }
}
