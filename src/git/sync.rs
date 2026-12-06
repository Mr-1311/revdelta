//! Talking to the remote. These can be slow; never call them on the UI thread.

use std::path::Path;

use super::{Progress, Result, run_progress};

// Each asks for git's progress (`--progress`, which `-q` leaves on), so the
// window can say how far a slow remote has got.

pub fn fetch(repo: &Path, progress: impl FnMut(Progress)) -> Result<()> {
    run_progress(repo, &["fetch", "--prune", "-q", "--progress"], progress)
}

/// Fast-forward only: a diverged branch is reported, never merged for the user.
pub fn pull(repo: &Path, progress: impl FnMut(Progress)) -> Result<()> {
    run_progress(repo, &["pull", "--ff-only", "-q", "--progress"], progress)
}

/// Pushes the current branch. A branch with no upstream yet is published to
/// `remote` and starts tracking it.
pub fn push(
    repo: &Path,
    branch: &str,
    upstream: Upstream<'_>,
    progress: impl FnMut(Progress),
) -> Result<()> {
    match upstream {
        Upstream::Tracking => run_progress(repo, &["push", "-q", "--progress"], progress),
        Upstream::Publish { remote } => run_progress(
            repo,
            &["push", "-q", "--progress", "-u", remote, branch],
            progress,
        ),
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
    use crate::git::run;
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
        push(
            ours.path(),
            "main",
            Upstream::Publish { remote: "origin" },
            |_| {},
        )
        .unwrap();
        assert_eq!(
            status(ours.path()).unwrap().upstream.as_deref(),
            Some("origin/main")
        );

        let theirs = repo();
        run(theirs.path(), &["remote", "add", "origin", url]).unwrap();
        fetch(theirs.path(), |_| {}).unwrap();
        run(theirs.path(), &["reset", "-q", "--hard", "origin/main"]).unwrap();
        run(theirs.path(), &["branch", "-q", "-u", "origin/main"]).unwrap();
        write(theirs.path(), "a.txt", "two\n");
        commit_all(theirs.path(), "second");
        assert_eq!(status(theirs.path()).unwrap().ahead, 1);
        push(theirs.path(), "main", Upstream::Tracking, |_| {}).unwrap();

        fetch(ours.path(), |_| {}).unwrap();
        assert_eq!(status(ours.path()).unwrap().behind, 1);
        pull(ours.path(), |_| {}).unwrap();
        assert_eq!(
            std::fs::read_to_string(ours.path().join("a.txt")).unwrap(),
            "two\n"
        );
    }

    #[test]
    fn reads_gits_progress_lines() {
        use crate::git::parse_progress;
        let step = parse_progress("Writing objects:  45% (9/20), 1.20 MiB | 600.00 KiB/s").unwrap();
        assert_eq!(step.phase, "Writing objects");
        assert_eq!(step.percent, Some(45));
        assert_eq!(step.detail.as_deref(), Some("1.20 MiB | 600.00 KiB/s"));

        let done =
            parse_progress("Writing objects: 100% (4/4), 1.91 MiB | 26.41 MiB/s, done.").unwrap();
        assert_eq!(done.percent, Some(100));
        assert_eq!(done.detail.as_deref(), Some("1.91 MiB | 26.41 MiB/s"));

        let counted = parse_progress("Counting objects: 100% (5/5), done.").unwrap();
        assert_eq!((counted.percent, counted.detail), (Some(100), None));

        let remote = parse_progress("remote: Resolving deltas:  50% (1/2)").unwrap();
        assert_eq!(
            (remote.phase.as_str(), remote.percent),
            ("Resolving deltas", Some(50))
        );

        let enumerated = parse_progress("Enumerating objects: 6, done.").unwrap();
        assert_eq!(
            (enumerated.phase.as_str(), enumerated.percent),
            ("Enumerating objects", None)
        );

        for other in [
            "fatal: Authentication failed for 'https://example.com/x.git/'",
            "error: failed to push some refs to 'origin'",
            "ERROR: Repository not found.",
            "remote: Permission to x/y.git denied to z.",
            " ! [rejected]        main -> main (fetch first)",
            "To github.com:x/y.git",
            "Delta compression using up to 12 threads",
        ] {
            assert_eq!(parse_progress(other), None, "{other}");
        }
    }

    #[test]
    fn push_reports_its_progress_and_only_what_went_wrong() {
        let remote = tempfile::tempdir().unwrap();
        run(remote.path(), &["init", "-q", "--bare", "-b", "main"]).unwrap();
        let url = remote.path().to_str().unwrap();
        let ours = repo();
        write(
            ours.path(),
            "a.txt",
            "one
",
        );
        commit_all(ours.path(), "first");
        run(ours.path(), &["remote", "add", "origin", url]).unwrap();

        let mut steps = Vec::new();
        push(
            ours.path(),
            "main",
            Upstream::Publish { remote: "origin" },
            |step| steps.push(step),
        )
        .unwrap();
        let writing: Vec<_> = steps
            .iter()
            .filter(|step| step.phase == "Writing objects")
            .collect();
        assert_eq!(writing.last().and_then(|step| step.percent), Some(100));

        // A failure's message is git's error, none of its progress.
        let err = push(
            ours.path(),
            "main",
            Upstream::Publish { remote: "nowhere" },
            |_| {},
        )
        .unwrap_err();
        assert!(err.message.contains("nowhere"), "{}", err.message);
        assert!(!err.message.contains('%'), "{}", err.message);
    }
}
