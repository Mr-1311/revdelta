//! Talking to the remote. These can be slow; never call them on the UI thread.

use std::path::Path;

use super::{Result, run};

pub fn fetch(repo: &Path) -> Result<()> {
    run(repo, &["fetch", "--prune", "-q"]).map(drop)
}

/// Fast-forward only: a diverged branch is reported, never merged for the user.
pub fn pull(repo: &Path) -> Result<()> {
    run(repo, &["pull", "--ff-only", "-q"]).map(drop)
}

/// Pushes the current branch. A branch with no upstream yet is published to
/// `origin` and starts tracking it.
pub fn push(repo: &Path, branch: &str, has_upstream: bool) -> Result<()> {
    if has_upstream {
        run(repo, &["push", "-q"]).map(drop)
    } else {
        run(repo, &["push", "-q", "-u", "origin", branch]).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::status::status;
    use crate::git::testing::{commit_all, repo, write};

    #[test]
    fn publish_then_fetch_pull_push_round_trip() {
        let remote = tempfile::tempdir().unwrap();
        run(remote.path(), &["init", "-q", "--bare", "-b", "main"]).unwrap();
        let url = remote.path().to_str().unwrap();

        let ours = repo();
        write(ours.path(), "a.txt", "one\n");
        commit_all(ours.path(), "first");
        run(ours.path(), &["remote", "add", "origin", url]).unwrap();
        push(ours.path(), "main", false).unwrap();
        assert_eq!(
            status(ours.path()).unwrap().upstream.as_deref(),
            Some("origin/main")
        );

        let theirs = repo();
        run(theirs.path(), &["remote", "add", "origin", url]).unwrap();
        fetch(theirs.path()).unwrap();
        run(theirs.path(), &["reset", "-q", "--hard", "origin/main"]).unwrap();
        run(theirs.path(), &["branch", "-q", "-u", "origin/main"]).unwrap();
        write(theirs.path(), "a.txt", "two\n");
        commit_all(theirs.path(), "second");
        assert_eq!(status(theirs.path()).unwrap().ahead, 1);
        push(theirs.path(), "main", true).unwrap();

        fetch(ours.path()).unwrap();
        assert_eq!(status(ours.path()).unwrap().behind, 1);
        pull(ours.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(ours.path().join("a.txt")).unwrap(),
            "two\n"
        );
    }
}
