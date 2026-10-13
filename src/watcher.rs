//! Notices when files under the project change, so the views can refresh
//! without being asked.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

/// Watches a project folder. Dropping it stops the watching.
pub struct ProjectWatcher {
    dirty: Arc<AtomicBool>,
    _watcher: RecommendedWatcher,
}

impl ProjectWatcher {
    pub fn new(root: &Path) -> notify::Result<Self> {
        let dirty = Arc::new(AtomicBool::new(false));
        let flag = dirty.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(event) = event
                    && !event.kind.is_access()
                    && event.paths.iter().any(|path| is_relevant(path))
                {
                    flag.store(true, Ordering::Relaxed);
                }
            })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        Ok(Self {
            dirty,
            _watcher: watcher,
        })
    }

    /// Whether anything changed since the last call. Polling this on a timer
    /// is what collapses a burst of events into one refresh.
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }
}

/// Filters out churn that cannot change what the app shows: build output,
/// dependencies, and git's own object store and lock files. The rest of
/// `.git` matters, since HEAD, the index and refs are how commits, staging
/// and branch switches made elsewhere are noticed.
fn is_relevant(path: &Path) -> bool {
    let mut in_git = false;
    for component in path.components() {
        let name = component.as_os_str().to_string_lossy();
        if in_git {
            return name != "objects" && !name.ends_with(".lock");
        }
        match name.as_ref() {
            "target" | "node_modules" => return false,
            ".git" => in_git = true,
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_build_output_and_git_internals() {
        for path in [
            "/p/src/main.rs",
            "/p/.git/HEAD",
            "/p/.git/index",
            "/p/.git/refs/heads/main",
            "/p/.git",
        ] {
            assert!(is_relevant(Path::new(path)), "{path}");
        }
        for path in [
            "/p/target/debug/app",
            "/p/web/node_modules/x/index.js",
            "/p/.git/objects/ab/cdef",
            "/p/.git/index.lock",
        ] {
            assert!(!is_relevant(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn reports_a_change_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let watcher = ProjectWatcher::new(&root).unwrap();
        assert!(!watcher.take_dirty());
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !watcher.take_dirty() {
            assert!(std::time::Instant::now() < deadline, "no event arrived");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
