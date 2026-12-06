//! Staging and committing.

use std::path::Path;

use super::{Result, run, run_with_stdin};

fn has_head(repo: &Path) -> bool {
    run(repo, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok()
}

/// `git <args> -- <paths>`, skipped when there are no paths.
fn run_on_paths<S: AsRef<str>>(repo: &Path, args: &[&str], paths: &[S]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut args = args.to_vec();
    args.push("--");
    args.extend(paths.iter().map(AsRef::as_ref));
    run(repo, &args).map(drop)
}

pub fn stage<S: AsRef<str>>(repo: &Path, paths: &[S]) -> Result<()> {
    run_on_paths(repo, &["add"], paths)
}

pub fn stage_all(repo: &Path) -> Result<()> {
    run(repo, &["add", "-A"]).map(drop)
}

pub fn unstage<S: AsRef<str>>(repo: &Path, paths: &[S]) -> Result<()> {
    // `git restore --staged` needs a HEAD to restore from. `-f`: a file
    // edited since it was staged is still only dropped from the index,
    // which git refuses without it; the file itself is left alone.
    if has_head(repo) {
        run_on_paths(repo, &["restore", "--staged"], paths)
    } else {
        run_on_paths(repo, &["rm", "-q", "-f", "--cached"], paths)
    }
}

pub fn unstage_all(repo: &Path) -> Result<()> {
    if has_head(repo) {
        run(repo, &["reset", "-q"]).map(drop)
    } else {
        run(repo, &["rm", "-r", "-q", "-f", "--cached", "--", "."]).map(drop)
    }
}

/// Throws away the worktree changes of tracked files.
pub fn discard<S: AsRef<str>>(repo: &Path, paths: &[S]) -> Result<()> {
    run_on_paths(repo, &["restore"], paths)
}

/// Deletes untracked files.
pub fn discard_untracked<S: AsRef<str>>(repo: &Path, paths: &[S]) -> Result<()> {
    run_on_paths(repo, &["clean", "-f", "-q"], paths)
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
        stage(root, &["a.txt"]).unwrap();
        assert_eq!(
            status(root).unwrap().entries[0].staged,
            Some(ChangeKind::Added)
        );
        unstage(root, &["a.txt"]).unwrap();
        assert_eq!(
            status(root).unwrap().entries[0].unstaged,
            Some(ChangeKind::Untracked)
        );
        stage_all(root).unwrap();
        unstage_all(root).unwrap();
        assert_eq!(status(root).unwrap().entries[0].staged, None);

        // Edited after it was staged: the edit stays, only the index forgets.
        for unstaged in [
            |root: &Path| unstage(root, &["a.txt"]),
            |root: &Path| unstage_all(root),
        ] {
            stage(root, &["a.txt"]).unwrap();
            write(
                root, "a.txt", "edited
",
            );
            unstaged(root).unwrap();
            let entry = &status(root).unwrap().entries[0];
            assert_eq!(
                (entry.staged, entry.unstaged),
                (None, Some(ChangeKind::Untracked))
            );
            assert_eq!(
                std::fs::read_to_string(root.join("a.txt")).unwrap(),
                "edited
"
            );
            write(
                root, "a.txt", "one
",
            );
        }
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
        discard(root, &["a.txt"]).unwrap();
        discard_untracked(root, &["junk.txt"]).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "one\n"
        );
        assert!(status(root).unwrap().entries.is_empty());
    }

    #[test]
    fn paths_are_names_not_patterns() {
        let dir = repo();
        let root = dir.path();
        write(
            root, "a.txt", "one
",
        );
        write(
            root, "[ab].txt", "one
",
        );
        commit_all(root, "init");
        write(
            root, "a.txt", "two
",
        );
        write(
            root, "[ab].txt", "two
",
        );
        write(
            root, "a1.log", "x
",
        );
        write(
            root, "a[1].log", "x
",
        );

        let kinds = |root: &Path| {
            let mut kinds: Vec<_> = status(root)
                .unwrap()
                .entries
                .into_iter()
                .map(|e| (e.path, e.staged, e.unstaged))
                .collect();
            kinds.sort_by(|a, b| a.0.cmp(&b.0));
            kinds
        };
        stage(root, &["[ab].txt"]).unwrap();
        let modified = Some(ChangeKind::Modified);
        let untracked = Some(ChangeKind::Untracked);
        assert_eq!(
            kinds(root),
            [
                ("[ab].txt".to_string(), modified, None),
                ("a.txt".to_string(), None, modified),
                ("a1.log".to_string(), None, untracked),
                ("a[1].log".to_string(), None, untracked),
            ]
        );
        unstage(root, &["[ab].txt"]).unwrap();
        stage(root, &["a.txt"]).unwrap();
        unstage(root, &["[ab].txt"]).unwrap();
        assert_eq!(kinds(root)[1], ("a.txt".to_string(), modified, None));

        discard_untracked(root, &["a[1].log"]).unwrap();
        assert!(root.join("a1.log").exists());
        assert!(!root.join("a[1].log").exists());
    }

    #[test]
    fn several_paths_in_one_call() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        write(root, "b.txt", "one\n");
        commit_all(root, "init");
        write(root, "a.txt", "two\n");
        write(root, "b.txt", "two\n");
        write(root, "c.txt", "new\n");
        write(root, "d.txt", "new\n");

        stage(root, &["a.txt", "b.txt"]).unwrap();
        let entries = status(root).unwrap().entries;
        assert!(entries[..2].iter().all(|entry| entry.staged.is_some()));
        unstage(root, &["a.txt", "b.txt"]).unwrap();
        discard(root, &["a.txt", "b.txt"]).unwrap();
        discard_untracked(root, &["c.txt", "d.txt"]).unwrap();
        stage(root, &[] as &[&str]).unwrap();
        assert!(status(root).unwrap().entries.is_empty());
    }
}
