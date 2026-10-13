//! Every function returns unified patch text, ready for `DiffFile::parse`.

use std::path::Path;

use super::{Result, run, run_allowing};

/// Worktree against the index.
pub fn unstaged(repo: &Path, path: &str) -> Result<String> {
    run(repo, &["diff", "--", path])
}

/// Index against HEAD.
pub fn staged(repo: &Path, path: &str) -> Result<String> {
    run(repo, &["diff", "--cached", "--", path])
}

/// An untracked file, shown as entirely added.
pub fn untracked(repo: &Path, path: &str) -> Result<String> {
    run_allowing(
        repo,
        &["diff", "--no-index", "--", "/dev/null", path],
        &[0, 1],
    )
}

/// Everything a commit changed.
pub fn commit(repo: &Path, hash: &str) -> Result<String> {
    run(repo, &["show", "--format=", "--patch", hash, "--"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::{commit_all, repo, write};

    #[test]
    fn splits_staged_from_unstaged() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "init");
        write(root, "a.txt", "two\n");
        run(root, &["add", "a.txt"]).unwrap();
        write(root, "a.txt", "three\n");

        let staged = staged(root, "a.txt").unwrap();
        assert!(staged.contains("-one") && staged.contains("+two"));
        let unstaged = unstaged(root, "a.txt").unwrap();
        assert!(unstaged.contains("-two") && unstaged.contains("+three"));
    }

    #[test]
    fn untracked_file_is_all_additions() {
        let dir = repo();
        write(dir.path(), "new.txt", "hello\n");
        let patch = untracked(dir.path(), "new.txt").unwrap();
        assert!(patch.contains("new file mode"));
        assert!(patch.contains("+hello"));
    }

    #[test]
    fn commit_patch_covers_root_commit() {
        let dir = repo();
        write(dir.path(), "a.txt", "one\n");
        commit_all(dir.path(), "init");
        let patch = commit(dir.path(), "HEAD").unwrap();
        assert!(patch.contains("+one"));
    }
}
