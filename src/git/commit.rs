//! Staging and committing.

use std::path::Path;

use super::{Result, run, run_with_stdin};

fn has_head(repo: &Path) -> bool {
    run(repo, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok()
}

pub fn stage(repo: &Path, path: &str) -> Result<()> {
    run(repo, &["add", "--", path]).map(drop)
}

pub fn stage_all(repo: &Path) -> Result<()> {
    run(repo, &["add", "-A"]).map(drop)
}

pub fn unstage(repo: &Path, path: &str) -> Result<()> {
    // `git restore --staged` needs a HEAD to restore from.
    if has_head(repo) {
        run(repo, &["restore", "--staged", "--", path]).map(drop)
    } else {
        run(repo, &["rm", "-q", "--cached", "--", path]).map(drop)
    }
}

pub fn unstage_all(repo: &Path) -> Result<()> {
    if has_head(repo) {
        run(repo, &["reset", "-q"]).map(drop)
    } else {
        run(repo, &["rm", "-r", "-q", "--cached", "--", "."]).map(drop)
    }
}

/// Throws away the worktree changes of a tracked file.
pub fn discard(repo: &Path, path: &str) -> Result<()> {
    run(repo, &["restore", "--", path]).map(drop)
}

/// Deletes an untracked file.
pub fn discard_untracked(repo: &Path, path: &str) -> Result<()> {
    run(repo, &["clean", "-f", "-q", "--", path]).map(drop)
}

/// Commits the index. With `amend`, replaces the last commit instead.
pub fn commit(repo: &Path, message: &str, amend: bool) -> Result<()> {
    let mut args = vec!["commit", "-q", "-F", "-"];
    if amend {
        args.push("--amend");
    }
    run_with_stdin(repo, &args, message).map(drop)
}

/// The full message of the last commit, for pre-filling an amend.
pub fn last_message(repo: &Path) -> Result<String> {
    run(repo, &["log", "-1", "--format=%B"]).map(|message| message.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::log::log;
    use crate::git::status::{ChangeKind, status};
    use crate::git::testing::{commit_all, repo, write};

    #[test]
    fn stage_unstage_before_first_commit() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        stage(root, "a.txt").unwrap();
        assert_eq!(
            status(root).unwrap().entries[0].staged,
            Some(ChangeKind::Added)
        );
        unstage(root, "a.txt").unwrap();
        assert_eq!(
            status(root).unwrap().entries[0].unstaged,
            Some(ChangeKind::Untracked)
        );
        stage_all(root).unwrap();
        unstage_all(root).unwrap();
        assert_eq!(status(root).unwrap().entries[0].staged, None);
    }

    #[test]
    fn commit_then_amend() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        stage_all(root).unwrap();
        commit(root, "first\n\nbody line", false).unwrap();
        assert_eq!(last_message(root).unwrap(), "first\n\nbody line");

        write(root, "b.txt", "two\n");
        stage_all(root).unwrap();
        commit(root, "first, amended", true).unwrap();
        let history = log(root, 0, 10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].subject, "first, amended");
        assert!(status(root).unwrap().entries.is_empty());
    }

    #[test]
    fn commit_with_nothing_staged_reports_git_message() {
        let dir = repo();
        write(dir.path(), "a.txt", "one\n");
        commit_all(dir.path(), "init");
        let err = commit(dir.path(), "empty", false).unwrap_err();
        assert!(err.message.contains("nothing to commit"), "{err}");
    }

    #[test]
    fn discard_restores_tracked_and_removes_untracked() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "init");
        write(root, "a.txt", "changed\n");
        write(root, "junk.txt", "x\n");

        unstage_all(root).unwrap();
        discard(root, "a.txt").unwrap();
        discard_untracked(root, "junk.txt").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "one\n"
        );
        assert!(status(root).unwrap().entries.is_empty());
    }
}
