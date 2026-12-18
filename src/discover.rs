//! Finds git repositories: the ones inside a project folder, and the ones
//! under the home folder that the New Tab page offers.

use std::path::{Path, PathBuf};

/// How far below the project folder a repository may sit.
const MAX_DEPTH: usize = 4;

/// How far below the home folder a repository may sit.
const HOME_DEPTH: usize = 3;

/// Folders that are large, never hold a repository worth listing, or both.
const SKIPPED: &[&str] = &["node_modules", "target", "vendor", "dist", "build"];

/// Folders of the home folder itself that are never looked in. The system
/// asks the user before an app reads some of them on macOS.
const HOME_SKIPPED: &[&str] = if cfg!(target_os = "macos") {
    &[
        "Applications",
        "Desktop",
        "Documents",
        "Downloads",
        "Library",
        "Movies",
        "Music",
        "Pictures",
        "Public",
    ]
} else if cfg!(target_os = "windows") {
    &["AppData", "Music", "Pictures", "Videos"]
} else {
    &["Music", "Pictures", "Videos"]
};

/// Returns every repository root at or under `root`, sorted by path. The
/// search does not look inside a repository it has found.
pub fn discover(root: &Path) -> Vec<PathBuf> {
    let mut repos = Vec::new();
    walk(root, 0, MAX_DEPTH, &[], &mut repos);
    repos.sort();
    repos
}

/// Returns the repositories under the home folder `home`, sorted by name.
pub fn discover_home(home: &Path) -> Vec<PathBuf> {
    let mut repos = Vec::new();
    walk(home, 0, HOME_DEPTH, HOME_SKIPPED, &mut repos);
    repos.sort_by_cached_key(|repo| {
        repo.file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
    });
    repos
}

/// `top` names folders to skip right under the root.
fn walk(dir: &Path, depth: usize, max: usize, top: &[&str], repos: &mut Vec<PathBuf>) {
    // A worktree or submodule has a `.git` file rather than a directory.
    if dir.join(".git").exists() {
        // A linked worktree below the root is listed with its repository's
        // worktrees, not as a repository of its own.
        if depth == 0 || !is_linked_worktree(dir) {
            repos.push(dir.to_path_buf());
        }
        return;
    }
    if depth == max {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.')
            || SKIPPED.contains(&name.as_ref())
            || (depth == 0 && top.contains(&name.as_ref()))
        {
            continue;
        }
        // `file_type` does not follow symlinks, which keeps the walk finite.
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            walk(&entry.path(), depth + 1, max, top, repos);
        }
    }
}

/// Whether `dir` is a worktree `git worktree add` made: its `.git` file
/// points into another repository's `.git/worktrees`. A submodule's points
/// into `.git/modules`.
fn is_linked_worktree(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    if !dot_git.is_file() {
        return false;
    }
    // Its git folder names the one it shares in `commondir`; a submodule's
    // git folder is whole, even one kept under `.git/modules/worktrees`.
    crate::git::merge::git_dir(dir).join("commondir").is_file()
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
    fn linked_worktrees_go_with_their_repository_but_open_as_a_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        mkdir(root, "app/.git/worktrees/fix");
        std::fs::write(root.join("app/.git/worktrees/fix/commondir"), "../..\n").unwrap();
        mkdir(root, "app/.git/modules/worktrees/lib");
        mkdir(root, "fix");
        std::fs::write(root.join("fix/.git"), "gitdir: ../app/.git/worktrees/fix\n").unwrap();
        mkdir(root, "lib");
        std::fs::write(
            root.join("lib/.git"),
            "gitdir: ../app/.git/modules/worktrees/lib\n",
        )
        .unwrap();
        assert_eq!(discover(root), [root.join("app"), root.join("lib")]);
        assert_eq!(discover(&root.join("fix")), [root.join("fix")]);
    }

    #[test]
    fn folder_without_repos_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        mkdir(dir.path(), "docs");
        assert!(discover(dir.path()).is_empty());
    }

    #[test]
    fn home_is_searched_three_folders_deep() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        mkdir(home, "one/.git");
        mkdir(home, "dev/two/.git");
        mkdir(home, "dev/org/three/.git");
        mkdir(home, "dev/org/deep/four/.git");
        mkdir(home, ".config/hidden/.git");
        mkdir(home, "Zebra/.git");
        assert_eq!(
            discover_home(home),
            [
                home.join("one"),
                home.join("dev/org/three"),
                home.join("dev/two"),
                home.join("Zebra"),
            ]
        );
    }

    #[test]
    fn home_skips_its_system_folders_at_the_top_only() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        mkdir(home, "Music/band/.git");
        mkdir(home, "dev/Music/.git");
        assert_eq!(discover_home(home), [home.join("dev/Music")]);
    }
}
