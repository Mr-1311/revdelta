//! Notices when files under the project change, so the views can refresh
//! without being asked: it collects which paths changed, and the views
//! re-read only the repositories they are in.

use std::collections::HashSet;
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
                    if is_ignore_file(&path) {
                        rules.write().unwrap().reload(&path);
                    }
                    if !rules.read().unwrap().is_relevant(&path) {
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
/// dependencies, what a repository's own ignore rules leave out, and git's
/// object store and lock files.
struct Filter {
    root: PathBuf,
    repos: Vec<(PathBuf, Gitignore)>,
    global: Gitignore,
}

impl Filter {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            repos: Vec::new(),
            global: Gitignore::global().0,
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
    }

    /// Reads the rules of the repository whose ignore file `path` is again.
    fn reload(&mut self, path: &Path) {
        if let Some((repo, rules)) = self
            .repos
            .iter_mut()
            .find(|(repo, _)| path.starts_with(repo))
        {
            *rules = ignores(repo);
        }
    }

    fn is_relevant(&self, path: &Path) -> bool {
        // Above the project (a project inside a folder named `target`)
        // nothing is left out.
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return true;
        };
        let repo = self.repos.iter().find(|(repo, _)| path.starts_with(repo));
        let in_repo = repo.and_then(|(repo, rules)| Some((path.strip_prefix(repo).ok()?, rules)));
        // HEAD, the index and refs are how commits, staging and branch
        // switches made elsewhere are noticed; objects and locks churn.
        let mut names = rel.components().map(|c| c.as_os_str().to_string_lossy());
        let mut depth = 0;
        while let Some(name) = names.next() {
            match name.as_ref() {
                ".git" => {
                    return match names.next() {
                        None => true,
                        Some(next) if next == "objects" => false,
                        Some(_) => !path
                            .file_name()
                            .is_some_and(|name| name.to_string_lossy().ends_with(".lock")),
                    };
                }
                "node_modules" => return false,
                // A build folder at the top of the project or of one of
                // its repositories (Rust's).
                "target" if depth == 0 => return false,
                _ => {}
            }
            depth += 1;
        }
        if let Some((rel, rules)) = in_repo
            && !rel.as_os_str().is_empty()
        {
            if rel
                .components()
                .next()
                .is_some_and(|c| c.as_os_str() == "target")
            {
                return false;
            }
            let is_dir = path.is_dir();
            if rules.matched_path_or_any_parents(rel, is_dir).is_ignore()
                || self
                    .global
                    .matched_path_or_any_parents(rel, is_dir)
                    .is_ignore()
            {
                return false;
            }
        }
        true
    }
}

/// The ignore rules of `repo`: its top `.gitignore` and `.git/info/exclude`.
/// Nested `.gitignore` files are not read; what they leave out still
/// refreshes.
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
        let filter = filter(Path::new("/p"), &[""]);
        for path in [
            "/p/src/main.rs",
            "/p/.git/HEAD",
            "/p/.git/index",
            "/p/.git/refs/heads/main",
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
        ] {
            assert!(!filter.is_relevant(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn a_target_folder_above_the_project_is_not_build_output() {
        let filter = filter(Path::new("/work/target/p"), &["a"]);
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
