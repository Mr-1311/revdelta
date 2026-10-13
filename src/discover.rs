//! Finds the git repositories inside a project folder.

use std::path::{Path, PathBuf};

/// How far below the project folder a repository may sit.
const MAX_DEPTH: usize = 4;

/// Folders that are large, never hold a repository worth listing, or both.
const SKIPPED: &[&str] = &["node_modules", "target", "vendor", "dist", "build"];

/// Returns every repository root at or under `root`, sorted by path. The
/// search does not look inside a repository it has found.
pub fn discover(root: &Path) -> Vec<PathBuf> {
    let mut repos = Vec::new();
    walk(root, 0, &mut repos);
    repos.sort();
    repos
}

fn walk(dir: &Path, depth: usize, repos: &mut Vec<PathBuf>) {
    // A worktree or submodule has a `.git` file rather than a directory.
    if dir.join(".git").exists() {
        repos.push(dir.to_path_buf());
        return;
    }
    if depth == MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || SKIPPED.contains(&name.as_ref()) {
            continue;
        }
        // `file_type` does not follow symlinks, which keeps the walk finite.
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            walk(&entry.path(), depth + 1, repos);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mkdir(root: &Path, path: &str) {
        std::fs::create_dir_all(root.join(path)).unwrap();
    }

    #[test]
    fn project_that_is_a_repo_is_the_only_result() {
        let dir = tempfile::tempdir().unwrap();
        mkdir(dir.path(), ".git");
        mkdir(dir.path(), "sub/.git");
        assert_eq!(discover(dir.path()), [dir.path().to_path_buf()]);
    }

    #[test]
    fn finds_sibling_repos_and_skips_noise() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        mkdir(root, "proj-1/.git");
        mkdir(root, "group/proj-2/.git");
        mkdir(root, "node_modules/dep/.git");
        mkdir(root, ".hidden/repo/.git");
        mkdir(root, "plain/src");
        assert_eq!(
            discover(root),
            [root.join("group/proj-2"), root.join("proj-1")]
        );
    }

    #[test]
    fn folder_without_repos_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        mkdir(dir.path(), "docs");
        assert!(discover(dir.path()).is_empty());
    }
}
