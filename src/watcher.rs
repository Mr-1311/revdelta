//! Notices when files under the project change, so the views can refresh
//! without being asked: it collects which paths changed, and the views
//! re-read only the repositories they are in.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

/// Past this many paths between two polls, the paths stop being kept and
/// everything is re-read instead.
const MAX_PATHS: usize = 2048;

/// What changed since the last poll.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Changes {
    /// The changed paths, under the project folder as it was given.
    pub paths: HashSet<PathBuf>,
    /// Too much changed, or the system lost track: re-read everything.
    pub rescan: bool,
}

impl Changes {
    fn is_empty(&self) -> bool {
        self.paths.is_empty() && !self.rescan
    }
}

/// Watches a project folder. Dropping it stops the watching.
pub struct ProjectWatcher {
    changes: Arc<Mutex<Changes>>,
    filter: Arc<RwLock<Filter>>,
    _watcher: RecommendedWatcher,
}

impl ProjectWatcher {
    pub fn new(root: &Path) -> notify::Result<Self> {
        let changes = Arc::new(Mutex::new(Changes::default()));
        let filter = Arc::new(RwLock::new(Filter::new(root)));
        // The system reports paths as they really are (`/private/var` for
        // `/var` on macOS); they are put back under the folder as given.
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let given = root.to_path_buf();
        let (sink, rules) = (changes.clone(), filter.clone());
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let event = match event {
                    Ok(event) => event,
                    Err(_) => {
                        sink.lock().unwrap().rescan = true;
                        return;
                    }
                };
                if event.kind.is_access() {
                    return;
                }
                if event.need_rescan() || event.paths.is_empty() {
                    sink.lock().unwrap().rescan = true;
                    return;
                }
                for path in &event.paths {
                    let path = match path.strip_prefix(&canonical) {
                        Ok(rel) if canonical != given => given.join(rel),
                        _ => path.clone(),
                    };
                    let relevant = {
                        let mut rules = rules.write().unwrap();
                        if is_ignore_file(&path) {
                            rules.reload(&path);
                        }
                        rules.is_relevant(&path)
                    };
                    if !relevant {
                        continue;
                    }
                    let mut changes = sink.lock().unwrap();
                    if changes.rescan {
                        return;
                    }
                    if changes.paths.len() >= MAX_PATHS {
                        changes.paths.clear();
                        changes.rescan = true;
                        return;
                    }
                    changes.paths.insert(path);
                }
            })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        Ok(Self {
            changes,
            filter,
            _watcher: watcher,
        })
    }

    /// The repositories of the project, whose ignore rules then apply.
    pub fn set_repos(&self, repos: &[PathBuf]) {
        self.filter.write().unwrap().set_repos(repos);
    }

    /// What changed since the last call, if anything. Polling this on a
    /// timer is what collapses a burst of events into one refresh.
    pub fn take(&self) -> Option<Changes> {
        let mut changes = self.changes.lock().unwrap();
        (!changes.is_empty()).then(|| std::mem::take(&mut *changes))
    }

    /// Whether anything changed since the last call.
    pub fn take_dirty(&self) -> bool {
        self.take().is_some()
    }
}

/// Whether `path` holds ignore rules that [`Filter`] reads.
fn is_ignore_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == ".gitignore") || path.ends_with(".git/info/exclude")
}

/// Which changes cannot change what the app shows: build output,
/// dependencies, what a repository's own ignore rules leave out (unless
/// git tracks it all the same), and what git keeps in `.git` besides the
/// files that say where HEAD, the index and the branches are.
struct Filter {
    root: PathBuf,
    repos: Vec<(PathBuf, Gitignore)>,
    /// The `.gitignore` of each folder below a repository's top that has
    /// been looked at, read once (`None`: the folder has none).
    nested: HashMap<PathBuf, Option<Gitignore>>,
    global: Gitignore,
    /// Each repository's tracked files that its ignore rules match, as git
    /// names them, read when first needed and again once the index or the
    /// rules change.
    tracked: HashMap<PathBuf, HashSet<String>>,
}

impl Filter {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            repos: Vec::new(),
            nested: HashMap::new(),
            global: Gitignore::global().0,
            tracked: HashMap::new(),
        }
    }

    fn set_repos(&mut self, repos: &[PathBuf]) {
        let mut kept = std::mem::take(&mut self.repos);
        self.repos = repos
            .iter()
            .map(
                |repo| match kept.iter().position(|(path, _)| path == repo) {
                    Some(ix) => kept.swap_remove(ix),
                    None => (repo.clone(), ignores(repo)),
                },
            )
            .collect();
        // The deepest repository is looked at first.
        self.repos
            .sort_by_key(|(path, _)| std::cmp::Reverse(path.as_os_str().len()));
        self.nested.clear();
        self.tracked.clear();
    }

    /// Reads the ignore file `path` again: a repository's top rules, or a
    /// nested `.gitignore`, which is read the next time it is needed.
    fn reload(&mut self, path: &Path) {
        if let Some(folder) = path.parent() {
            self.nested.remove(folder);
        }
        if let Some((repo, rules)) = self
            .repos
            .iter_mut()
            .find(|(repo, _)| path.starts_with(repo))
        {
            *rules = ignores(repo);
            self.tracked.remove(repo);
        }
    }

    /// Whether git tracks `path`, which the ignore rules leave out: a file
    /// committed before a rule matched it, or added with `--force`. Git
    /// shows its changes all the same.
    fn tracked(&mut self, path: &Path) -> bool {
        let Some(repo) = self
            .repos
            .iter()
            .map(|(repo, _)| repo)
            .find(|repo| path.starts_with(repo))
            .cloned()
        else {
            return false;
        };
        let Ok(rel) = path.strip_prefix(&repo) else {
            return false;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let files = self
            .tracked
            .entry(repo.clone())
            .or_insert_with(|| tracked_ignored(&repo));
        // A folder holding one of them counts too.
        files.contains(&rel)
            || files.iter().any(|file| {
                file.strip_prefix(rel.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
            })
    }

    fn is_relevant(&mut self, path: &Path) -> bool {
        // Above the project (a project inside a folder named `target`)
        // nothing is left out.
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return true;
        };
        let mut names = rel.components().map(|c| c.as_os_str().to_string_lossy());
        let mut depth = 0;
        while let Some(name) = names.next() {
            match name.as_ref() {
                ".git" => {
                    let Some(next) = names.next() else {
                        // The repository itself appearing or going away.
                        return true;
                    };
                    let is_lock = path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().ends_with(".lock"));
                    if is_lock {
                        return false;
                    }
                    // What is tracked may have changed (in this repository,
                    // a submodule or a linked worktree).
                    if path.file_name().is_some_and(|name| name == "index") {
                        self.tracked.clear();
                    }
                    return match next.as_ref() {
                        // A submodule's or a linked worktree's own git
                        // folder (`modules/<name>/HEAD`): the same entries
                        // count in it.
                        "modules" | "worktrees" => {
                            for name in names {
                                if git_noise(&name) {
                                    return false;
                                }
                                if git_state(&name) {
                                    return true;
                                }
                            }
                            false
                        }
                        name => git_state(name),
                    };
                }
                "node_modules" => return self.tracked(path),
                // A build folder at the top of the project or of one of
                // its repositories (Rust's).
                "target" if depth == 0 => return self.tracked(path),
                _ => {}
            }
            depth += 1;
        }
        let Some(repo) = self
            .repos
            .iter()
            .position(|(repo, _)| path.starts_with(repo))
        else {
            return true;
        };
        let repo_path = self.repos[repo].0.clone();
        let Ok(rel) = path.strip_prefix(&repo_path) else {
            return true;
        };
        if rel.as_os_str().is_empty() {
            return true;
        }
        if rel
            .components()
            .next()
            .is_some_and(|c| c.as_os_str() == "target")
        {
            return self.tracked(path);
        }
        let is_dir = path.is_dir();
        // As git reads them: the `.gitignore` of the nearest folder that
        // has a rule for the path decides, then the repository's top
        // `.gitignore` and `info/exclude`, then the user's global rules.
        for folder in path.ancestors().skip(1) {
            if folder == repo_path || !folder.starts_with(&repo_path) {
                break;
            }
            let rules = self
                .nested
                .entry(folder.to_path_buf())
                .or_insert_with(|| nested_ignores(folder));
            if let Some(rules) = rules
                && let Ok(below) = path.strip_prefix(folder)
            {
                let matched = rules.matched_path_or_any_parents(below, is_dir);
                if !matched.is_none() {
                    let ignored = matched.is_ignore();
                    return !ignored || self.tracked(path);
                }
            }
        }
        let rules = &self.repos[repo].1;
        let ignored = rules.matched_path_or_any_parents(rel, is_dir).is_ignore()
            || self
                .global
                .matched_path_or_any_parents(rel, is_dir)
                .is_ignore();
        !ignored || self.tracked(path)
    }
}

/// Whether a change to `name`, an entry at the top of `.git`, can change
/// what the app shows: where HEAD and the branches point (HEAD, refs,
/// packed-refs), what is staged (index), a merge, rebase, cherry-pick or
/// revert under way, the last fetch, the remotes (config) and the ignore
/// rules (info/exclude). The rest (objects, logs, hooks, Git LFS's
/// temporary files, ...) changes all the time and shows nowhere; each
/// change that matters to the app also writes one of these (a commit
/// writes objects, then moves a ref).
fn git_state(name: &str) -> bool {
    matches!(
        name,
        "HEAD"
            | "index"
            | "refs"
            | "packed-refs"
            // Git 2.45's other ref store.
            | "reftable"
            | "shallow"
            | "sequencer"
            | "config"
            | "info"
            | "FETCH_HEAD"
            | "ORIG_HEAD"
            | "MERGE_HEAD"
            | "MERGE_MSG"
            | "CHERRY_PICK_HEAD"
            | "REVERT_HEAD"
            | "REBASE_HEAD"
            | "rebase-merge"
            | "rebase-apply"
    )
}

/// The folders of a git folder that churn without changing what it shows.
fn git_noise(name: &str) -> bool {
    matches!(name, "objects" | "logs" | "hooks" | "lfs")
}

/// The tracked files of `repo` its ignore rules match, or that sit in a
/// folder left out as dependencies or build output, as git names them
/// (none when git cannot say).
fn tracked_ignored(repo: &Path) -> HashSet<String> {
    crate::git::run(
        repo,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--ignored",
            "--exclude-standard",
            "--exclude=node_modules",
            "--exclude=target",
        ],
    )
    .map(|out| {
        out.split('\0')
            .filter(|path| !path.is_empty())
            .map(String::from)
            .collect()
    })
    .unwrap_or_default()
}

/// The `.gitignore` of `folder`, below a repository's top, if it has one.
fn nested_ignores(folder: &Path) -> Option<Gitignore> {
    let file = folder.join(".gitignore");
    if !file.is_file() {
        return None;
    }
    let mut builder = GitignoreBuilder::new(folder);
    builder.add(file);
    builder.build().ok()
}

/// The ignore rules of `repo`: its top `.gitignore` and `.git/info/exclude`.
/// Those of the folders below it are read as paths in them change
/// ([`nested_ignores`]).
fn ignores(repo: &Path) -> Gitignore {
    let mut builder = GitignoreBuilder::new(repo);
    for file in [repo.join(".gitignore"), repo.join(".git/info/exclude")] {
        if file.is_file() {
            builder.add(file);
        }
    }
    builder.build().unwrap_or_else(|_| Gitignore::empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(root: &Path, repos: &[&str]) -> Filter {
        let mut filter = Filter::new(root);
        filter.global = Gitignore::empty();
        filter.set_repos(&repos.iter().map(|r| root.join(r)).collect::<Vec<_>>());
        filter
    }

    #[test]
    fn ignores_build_output_and_git_internals() {
        let mut filter = filter(Path::new("/p"), &[""]);
        for path in [
            "/p/src/main.rs",
            "/p/.git/HEAD",
            "/p/.git/index",
            "/p/.git/refs/heads/main",
            "/p/.git/packed-refs",
            "/p/.git/FETCH_HEAD",
            "/p/.git/MERGE_HEAD",
            "/p/.git/rebase-merge/done",
            "/p/.git/config",
            "/p/.git/info/exclude",
            "/p/.git/reftable/tables.list",
            "/p/.git/sequencer/todo",
            // A submodule's own HEAD, index and refs live in its parent's
            // git folder, as a linked worktree's do.
            "/p/.git/modules/lib/HEAD",
            "/p/.git/modules/lib/index",
            "/p/.git/modules/lib/refs/heads/main",
            "/p/.git/modules/lib/modules/inner/HEAD",
            "/p/.git/worktrees/feature/HEAD",
            "/p/.git",
            "/p/src/target/notes.txt",
        ] {
            assert!(filter.is_relevant(Path::new(path)), "{path}");
        }
        for path in [
            "/p/target/debug/app",
            "/p/web/node_modules/x/index.js",
            "/p/.git/objects/ab/cdef",
            "/p/.git/index.lock",
            "/p/.git/refs/heads/main.lock",
            // Git LFS touches these on every git command that reads a file.
            "/p/.git/lfs/tmp/3366049994",
            "/p/.git/hooks/pre-push",
            "/p/.git/logs/HEAD",
            "/p/.git/modules/lib/objects/ab/cdef",
            "/p/.git/modules/lib/logs/refs/heads/main",
            "/p/.git/modules/lib/lfs/tmp/123",
            "/p/.git/modules/lib/index.lock",
        ] {
            assert!(!filter.is_relevant(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn tracked_files_count_though_left_out() {
        use crate::git::testing::{commit_all, repo, write};
        let dir = repo();
        let root = dir.path();
        write(
            root,
            "config.local",
            "a
",
        );
        write(
            root,
            "node_modules/patched/index.js",
            "a
",
        );
        write(
            root,
            "target/keep.txt",
            "a
",
        );
        commit_all(root, "init");
        write(
            root,
            ".gitignore",
            "config.local
*.tmp
node_modules/
",
        );
        write(
            root, "x.tmp", "a
",
        );
        let mut filter = filter(root, &[""]);
        for path in [
            "config.local",
            "node_modules/patched/index.js",
            "node_modules/patched",
            "target/keep.txt",
        ] {
            assert!(filter.is_relevant(&root.join(path)), "{path}");
        }
        for path in [
            "x.tmp",
            "node_modules/other/index.js",
            "node_modules/patched/other.js",
            "target/debug/app",
        ] {
            assert!(!filter.is_relevant(&root.join(path)), "{path}");
        }

        // Once git stops tracking it, it is left out again.
        crate::git::run(root, &["rm", "-q", "--cached", "config.local"]).unwrap();
        assert!(filter.is_relevant(&root.join(".git/index")));
        assert!(!filter.is_relevant(&root.join("config.local")));
    }

    #[test]
    fn a_target_folder_above_the_project_is_not_build_output() {
        let mut filter = filter(Path::new("/work/target/p"), &["a"]);
        assert!(filter.is_relevant(Path::new("/work/target/p/a/src/x.rs")));
        assert!(!filter.is_relevant(Path::new("/work/target/p/a/target/debug/x")));
        assert!(!filter.is_relevant(Path::new("/work/target/p/target/x")));
    }

    #[test]
    fn follows_each_repositorys_ignore_rules() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for repo in ["a", "b"] {
            std::fs::create_dir_all(root.join(repo).join(".git/info")).unwrap();
        }
        std::fs::write(root.join("a/.gitignore"), "dist/\n*.log\n").unwrap();
        std::fs::write(root.join("b/.git/info/exclude"), "cache\n").unwrap();
        let mut filter = filter(&root, &["a", "b"]);
        assert!(!filter.is_relevant(&root.join("a/dist/app.js")));
        assert!(!filter.is_relevant(&root.join("a/run.log")));
        assert!(filter.is_relevant(&root.join("a/src/app.js")));
        // Another repository's rules do not apply.
        assert!(filter.is_relevant(&root.join("b/dist/app.js")));
        assert!(!filter.is_relevant(&root.join("b/cache/x")));
        // The rules are read again when they change.
        std::fs::write(root.join("a/.gitignore"), "dist/\n").unwrap();
        filter.reload(&root.join("a/.gitignore"));
        assert!(filter.is_relevant(&root.join("a/run.log")));
    }

    /// A Unity project in a folder of the repository: its `.gitignore`
    /// leaves out `Library`, which the editor writes to all the time.
    #[test]
    fn follows_the_gitignore_of_each_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("game/Library/Pipeline")).unwrap();
        std::fs::create_dir_all(root.join("game/Assets/keep")).unwrap();
        std::fs::write(root.join(".gitignore"), "*.tmp\n").unwrap();
        std::fs::write(root.join("game/.gitignore"), "/[Ll]ibrary/\n*.log\n").unwrap();
        std::fs::write(root.join("game/Assets/keep/.gitignore"), "!*.log\n").unwrap();
        let mut filter = filter(&root, &[""]);
        assert!(!filter.is_relevant(&root.join("game/Library/Pipeline/port")));
        assert!(!filter.is_relevant(&root.join("game/Assets/run.log")));
        assert!(!filter.is_relevant(&root.join("game/Assets/a.tmp")));
        assert!(filter.is_relevant(&root.join("game/Assets/Player.cs")));
        // `/Library/` is anchored to its folder.
        assert!(filter.is_relevant(&root.join("Library/x")));
        // A deeper folder's rule wins.
        assert!(filter.is_relevant(&root.join("game/Assets/keep/run.log")));
        // A nested file is read again when it changes.
        std::fs::write(root.join("game/.gitignore"), "/[Ll]ibrary/\n").unwrap();
        filter.reload(&root.join("game/.gitignore"));
        assert!(filter.is_relevant(&root.join("game/Assets/run.log")));
    }

    #[test]
    fn reports_the_changed_paths_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let watcher = ProjectWatcher::new(&root).unwrap();
        assert!(watcher.take().is_none());
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let changes = loop {
            if let Some(changes) = watcher.take() {
                break changes;
            }
            assert!(std::time::Instant::now() < deadline, "no event arrived");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(
            changes.rescan || changes.paths.iter().any(|p| p.starts_with(&root)),
            "{changes:?}"
        );
    }
}
