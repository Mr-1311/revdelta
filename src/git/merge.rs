//! Merging another branch into the current one, and the state a repository
//! is left in when a merge (or a cherry-pick, revert or rebase started
//! elsewhere) stops on conflicts.

use std::path::{Path, PathBuf};

use super::{AsTarget, Result, TargetRef, run};

/// What git is in the middle of, read from the files it leaves in `.git`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Merge,
    CherryPick,
    Revert,
    Rebase,
}

impl Operation {
    /// The command's name as git takes it (`git <name> --abort`).
    fn command(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
            Self::Rebase => "rebase",
        }
    }

    /// The noun for it: "Abort Merge", "Commit Cherry-Pick".
    pub fn noun(self) -> &'static str {
        match self {
            Self::Merge => "Merge",
            Self::CherryPick => "Cherry-Pick",
            Self::Revert => "Revert",
            Self::Rebase => "Rebase",
        }
    }

    /// What the repository is doing: "Merging", "Rebasing".
    pub fn doing(self) -> &'static str {
        match self {
            Self::Merge => "Merging",
            Self::CherryPick => "Cherry-picking",
            Self::Revert => "Reverting",
            Self::Rebase => "Rebasing",
        }
    }
}

/// How a merge ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The other branch had nothing the current one lacks.
    UpToDate,
    /// The current branch only moved forward to the other.
    FastForward,
    /// A merge commit was made.
    Merged,
    /// It stopped on conflicts for the user to resolve.
    Conflicts,
}

/// The repository's git directory: `.git`, or where a `.git` file points
/// (a linked worktree's or a submodule's).
pub fn git_dir(repo: &Path) -> PathBuf {
    let dot_git = repo.join(".git");
    if dot_git.is_file()
        && let Ok(text) = std::fs::read_to_string(&dot_git)
        && let Some(dir) = text.lines().find_map(|line| line.strip_prefix("gitdir:"))
    {
        return repo.join(dir.trim());
    }
    dot_git
}

/// What the repository is in the middle of, if anything.
pub fn in_progress(repo: impl AsTarget) -> Option<Operation> {
    match repo.as_target() {
        TargetRef::Local(repo) => {
            let dir = git_dir(repo);
            if dir.join("rebase-merge").is_dir() || dir.join("rebase-apply").is_dir() {
                Some(Operation::Rebase)
            } else if dir.join("MERGE_HEAD").is_file() {
                Some(Operation::Merge)
            } else if dir.join("CHERRY_PICK_HEAD").is_file() {
                Some(Operation::CherryPick)
            } else if dir.join("REVERT_HEAD").is_file() {
                Some(Operation::Revert)
            } else {
                None
            }
        }
        TargetRef::Remote { machine, path } => crate::machine::remote::in_progress(machine, path)
            .ok()
            .flatten(),
    }
}

/// Strips `#` comment lines from git's `MERGE_MSG`.
pub(crate) fn clean_prepared_message(text: &str) -> Option<String> {
    let message: Vec<&str> = text.lines().filter(|line| !line.starts_with('#')).collect();
    let message = message.join("\n").trim().to_string();
    (!message.is_empty()).then_some(message)
}

/// The message git prepared for the commit that ends what is in progress,
/// without its `#` comments.
pub fn prepared_message(repo: &Path) -> Option<String> {
    let text = std::fs::read_to_string(git_dir(repo).join("MERGE_MSG")).ok()?;
    clean_prepared_message(&text)
}

/// What a merge in progress is bringing in, read from the message git
/// prepared: `feature` from "Merge branch 'feature'".
pub fn merge_source(message: &str) -> Option<String> {
    let first = message.lines().next()?;
    let rest = first
        .strip_prefix("Merge remote-tracking branch '")
        .or_else(|| first.strip_prefix("Merge branch '"))
        .or_else(|| first.strip_prefix("Merge tag '"))
        .or_else(|| first.strip_prefix("Merge commit '"))?;
    let (name, _) = rest.split_once('\'')?;
    Some(name.to_string())
}

/// The branch a rebase in progress is replaying (`feature`), whose commits
/// are "theirs" while it runs, the branch it goes onto being "ours".
pub fn rebase_branch(repo: impl AsTarget) -> Option<String> {
    let text = match repo.as_target() {
        TargetRef::Local(repo) => {
            let dir = git_dir(repo);
            ["rebase-merge", "rebase-apply"].iter().find_map(|folder| {
                std::fs::read_to_string(dir.join(folder).join("head-name")).ok()
            })?
        }
        TargetRef::Remote { machine, path } => {
            crate::machine::remote::rebase_head_name(machine, path).ok()??
        }
    };
    let name = text.trim();
    let name = name.strip_prefix("refs/heads/").unwrap_or(name);
    (!name.is_empty() && name != "detached HEAD").then(|| name.to_string())
}

/// The commits `other` has that HEAD does not: what merging it brings in.
pub fn incoming(repo: impl AsTarget, other: &str) -> Result<u32> {
    let out = run(repo, &["rev-list", "--count", &format!("HEAD..{other}")])?;
    Ok(out.trim().parse().unwrap_or(0))
}

fn head(repo: impl AsTarget) -> Option<String> {
    run(repo, &["rev-parse", "-q", "--verify", "HEAD"])
        .ok()
        .map(|out| out.trim().to_string())
}

/// Merges `other` into the current branch, fast-forwarding when it can.
pub fn merge(repo: impl AsTarget, other: &str) -> Result<Outcome> {
    merge_with_message(repo, other, None)
}

/// [`merge`], a merge commit (if one is made) saying `message` instead of
/// what git would write: "Merge commit 'refs/machines/…'" says nothing to
/// a person.
pub fn merge_with_message(
    repo: impl AsTarget,
    other: &str,
    message: Option<&str>,
) -> Result<Outcome> {
    let target = repo.as_target();
    if incoming(target, other)? == 0 {
        return Ok(Outcome::UpToDate);
    }
    let before = head(target);
    let target_rev = run(
        target,
        &[
            "rev-parse",
            "-q",
            "--verify",
            &format!("{other}^{{commit}}"),
        ],
    )
    .ok()
    .map(|out| out.trim().to_string());
    let mut args = vec!["merge", "--no-edit"];
    if let Some(message) = message {
        args.extend(["-m", message]);
    }
    args.push(other);
    match run(target, &args) {
        Ok(_) => {
            // A merge commit is new, so HEAD landing on `other` itself is a
            // fast-forward, even when `other` is a merge commit.
            let after = head(target);
            Ok(match () {
                _ if after == before => Outcome::UpToDate,
                _ if after.is_some() && after == target_rev => Outcome::FastForward,
                _ => Outcome::Merged,
            })
        }
        // A merge that stopped on conflicts fails but leaves MERGE_HEAD:
        // that is a state to resolve, not an error to show.
        Err(_) if in_progress(target) == Some(Operation::Merge) => Ok(Outcome::Conflicts),
        Err(err) => Err(err),
    }
}

/// Gives up what is in progress, putting the branch and files back as they
/// were before it started.
pub fn abort(repo: impl AsTarget, operation: Operation) -> Result<()> {
    run(repo, &[operation.command(), "--abort"]).map(drop)
}

/// Which side of a conflict to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The current branch's version.
    Ours,
    /// The version being brought in.
    Theirs,
}

/// Resolves conflicted `path` with one side's whole file, and marks it
/// resolved. `deleted`: that side deleted the file, so keeping it deletes it.
pub fn take(repo: impl AsTarget, path: &str, side: Side, deleted: bool) -> Result<()> {
    let target = repo.as_target();
    if deleted {
        return run(target, &["rm", "-q", "--", path]).map(drop);
    }
    let flag = match side {
        Side::Ours => "--ours",
        Side::Theirs => "--theirs",
    };
    run(target, &["checkout", flag, "--", path])?;
    run(target, &["add", "--", path]).map(drop)
}

/// Marks conflicted `path` resolved as it is on disk; one that is no longer
/// there is resolved as deleted.
pub fn mark_resolved(repo: impl AsTarget, path: &str) -> Result<()> {
    let target = repo.as_target();
    let exists = match target {
        TargetRef::Local(local) => local.join(path).exists(),
        TargetRef::Remote {
            machine,
            path: root,
        } => crate::machine::remote::path_exists(machine, &machine.join_path(root, path))
            .unwrap_or(false),
    };
    if exists {
        run(target, &["add", "--", path]).map(drop)
    } else {
        run(target, &["rm", "-q", "--cached", "--", path]).map(drop)
    }
}

/// Whether `text` still holds a conflict marker git wrote.
pub fn has_markers(text: &str) -> bool {
    text.lines().any(|line| {
        ["<<<<<<< ", "=======", ">>>>>>> "]
            .iter()
            .any(|marker| line.starts_with(marker))
            && (line.len() == 7 || !line.starts_with("========"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::status::status;
    use crate::git::testing::{commit_all, repo, write};

    /// `a.txt`, whatever line endings git checked it out with.
    fn read(root: &Path) -> String {
        std::fs::read_to_string(root.join("a.txt"))
            .unwrap()
            .replace("\r\n", "\n")
    }

    /// `feature` changes the first line of `a.txt`; `main` changes it too
    /// when `conflicting`, else another file.
    fn diverged(root: &Path, conflicting: bool) {
        write(root, "a.txt", "one\ntwo\n");
        commit_all(root, "first");
        run(root, &["switch", "-q", "-c", "feature"]).unwrap();
        write(root, "a.txt", "ONE\ntwo\n");
        commit_all(root, "feature's");
        run(root, &["switch", "-q", "main"]).unwrap();
        if conflicting {
            write(root, "a.txt", "uno\ntwo\n");
        } else {
            write(root, "b.txt", "b\n");
        }
        commit_all(root, "main's");
    }

    #[test]
    fn a_clean_merge_commits_and_a_second_is_up_to_date() {
        let dir = repo();
        let root = dir.path();
        diverged(root, false);
        assert_eq!(incoming(root, "feature").unwrap(), 1);
        assert_eq!(merge(root, "feature").unwrap(), Outcome::Merged);
        assert_eq!(in_progress(root), None);
        assert_eq!(read(root), "ONE\ntwo\n");
        assert_eq!(merge(root, "feature").unwrap(), Outcome::UpToDate);
    }

    #[test]
    fn a_branch_behind_fast_forwards() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        run(root, &["switch", "-q", "-c", "feature"]).unwrap();
        write(root, "a.txt", "ONE\n");
        commit_all(root, "feature's");
        run(root, &["switch", "-q", "main"]).unwrap();
        assert_eq!(merge(root, "feature").unwrap(), Outcome::FastForward);
    }

    #[test]
    fn a_rebase_names_the_branch_it_replays() {
        let dir = repo();
        let root = dir.path();
        diverged(root, true);
        assert_eq!(rebase_branch(root), None);
        run(root, &["switch", "-q", "feature"]).unwrap();
        assert!(run(root, &["rebase", "main"]).is_err());
        assert_eq!(in_progress(root), Some(Operation::Rebase));
        assert_eq!(rebase_branch(root).as_deref(), Some("feature"));
        // Theirs is the commit replayed: feature's.
        take(root, "a.txt", Side::Theirs, false).unwrap();
        assert_eq!(read(root), "ONE\ntwo\n");
        abort(root, Operation::Rebase).unwrap();
        assert_eq!(rebase_branch(root), None);
    }

    #[test]
    fn fast_forwarding_onto_a_merge_is_a_fast_forward() {
        let dir = repo();
        let root = dir.path();
        // `feature` ends in a merge of main's latest commit.
        diverged(root, false);
        run(root, &["switch", "-q", "feature"]).unwrap();
        run(root, &["merge", "-q", "--no-edit", "main"]).unwrap();
        run(root, &["switch", "-q", "main"]).unwrap();
        assert_eq!(merge(root, "feature").unwrap(), Outcome::FastForward);
        let tip = |rev: &str| run(root, &["rev-parse", rev]).unwrap();
        assert_eq!(tip("HEAD"), tip("feature"));
    }

    #[test]
    fn a_conflicting_merge_waits_and_can_be_resolved_or_aborted() {
        let dir = repo();
        let root = dir.path();
        diverged(root, true);
        assert_eq!(merge(root, "feature").unwrap(), Outcome::Conflicts);
        assert_eq!(in_progress(root), Some(Operation::Merge));
        let message = prepared_message(root).unwrap();
        assert_eq!(merge_source(&message).as_deref(), Some("feature"));
        let entry = status(root).unwrap().entries.remove(0);
        assert!(entry.conflicted());
        assert!(has_markers(&read(root)));

        abort(root, Operation::Merge).unwrap();
        assert_eq!(in_progress(root), None);
        assert_eq!(read(root), "uno\ntwo\n");

        merge(root, "feature").unwrap();
        take(root, "a.txt", Side::Theirs, false).unwrap();
        assert!(!status(root).unwrap().entries[0].conflicted());
        assert_eq!(read(root), "ONE\ntwo\n");
        crate::git::commit::commit(root, &message, false).unwrap();
        assert_eq!(in_progress(root), None);
        let parents = run(root, &["rev-list", "--parents", "-n1", "HEAD"]).unwrap();
        assert_eq!(parents.split_whitespace().count(), 3, "a merge commit");
    }

    #[test]
    fn a_file_deleted_on_one_side_conflicts_as_deleted() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        run(root, &["switch", "-q", "-c", "feature"]).unwrap();
        run(root, &["rm", "-q", "a.txt"]).unwrap();
        commit_all(root, "gone");
        run(root, &["switch", "-q", "main"]).unwrap();
        write(root, "a.txt", "uno\n");
        commit_all(root, "changed");
        assert_eq!(merge(root, "feature").unwrap(), Outcome::Conflicts);
        let conflict = status(root).unwrap().entries[0].conflict.unwrap();
        assert!(!conflict.ours_deleted && conflict.theirs_deleted);
        take(root, "a.txt", Side::Theirs, true).unwrap();
        assert!(!root.join("a.txt").exists());
        assert!(
            status(root)
                .unwrap()
                .entries
                .iter()
                .all(|e| !e.conflicted())
        );
    }

    #[test]
    fn messages_name_what_is_merged_and_markers_are_found() {
        assert_eq!(
            merge_source("Merge remote-tracking branch 'origin/main'\n").as_deref(),
            Some("origin/main")
        );
        assert_eq!(
            merge_source("Merge branch 'x' of github.com:a/b").as_deref(),
            Some("x")
        );
        assert_eq!(merge_source("Something else"), None);
        assert!(has_markers("a\n<<<<<<< HEAD\nb\n=======\nc\n>>>>>>> x\n"));
        assert!(!has_markers("Title\n========\n"));
    }
}
