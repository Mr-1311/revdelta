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
/// `remote` and starts tracking it.
pub fn push(repo: &Path, branch: &str, upstream: Upstream<'_>) -> Result<()> {
    match upstream {
        Upstream::Tracking => run(repo, &["push", "-q"]).map(drop),
        Upstream::Publish { remote } => run(repo, &["push", "-q", "-u", remote, branch]).map(drop),
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Upstream<'a> {
    /// The branch already tracks a remote branch.
    Tracking,
    /// The branch is new to the remote.
    Publish { remote: &'a str },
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
        push(ours.path(), "main", Upstream::Publish { remote: "origin" }).unwrap();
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
        push(theirs.path(), "main", Upstream::Tracking).unwrap();

        fetch(ours.path()).unwrap();
        assert_eq!(status(ours.path()).unwrap().behind, 1);
        pull(ours.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(ours.path().join("a.txt")).unwrap(),
            "two\n"
        );
    }
}
