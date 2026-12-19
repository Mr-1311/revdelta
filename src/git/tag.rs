//! Tags. Annotated ones, which keep who made them and when, as a release tag
//! should.

use super::{AsTarget, GitError, Result, run};

/// Fails, in git's terms, when `create` would refuse `name`.
pub fn check_name(repo: impl AsTarget, name: &str) -> Result<()> {
    let target = repo.as_target();
    let tag = format!("refs/tags/{name}");
    if name.starts_with('-') || run(target, &["check-ref-format", &tag]).is_err() {
        return Err(GitError {
            message: format!("'{name}' is not a valid tag name."),
        });
    }
    if run(target, &["rev-parse", "-q", "--verify", &tag]).is_ok() {
        return Err(GitError {
            message: format!("tag '{name}' already exists"),
        });
    }
    Ok(())
}

/// Tags `start` (HEAD when `None`).
pub fn create(repo: impl AsTarget, name: &str, start: Option<&str>) -> Result<()> {
    let mut args = vec!["tag", "-a", "-m", name, "--", name];
    args.extend(start);
    run(repo, &args).map(drop)
}

/// Deletes the tag here; the remote keeps its copy.
pub fn delete(repo: impl AsTarget, name: &str) -> Result<()> {
    run(repo, &["tag", "-d", "--", name]).map(drop)
}

/// Whether `tag`'s commit is on the current branch but not yet on `upstream`.
pub fn ahead_of(repo: impl AsTarget, tag: &str, upstream: &str) -> Result<bool> {
    let target = repo.as_target();
    let any = |range: String| {
        run(target, &["rev-list", "--count", &range]).map(|count| count.trim() != "0")
    };
    Ok(!any(format!("HEAD..{tag}"))? && any(format!("{upstream}..{tag}"))?)
}

/// Pushes the tag, and `branch` with it: both land or neither does.
pub fn push(repo: impl AsTarget, remote: &str, name: &str, branch: Option<&str>) -> Result<()> {
    let tag = format!("refs/tags/{name}");
    let mut args = vec!["push", "-q", "--atomic", remote];
    args.extend(branch);
    args.push(&tag);
    run(repo, &args).map(drop)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::git::log::log;
    use crate::git::testing::{commit_all, repo, write};

    fn refs(repo: &Path, skip: usize) -> Vec<String> {
        log(repo, skip, 1).unwrap().remove(0).refs
    }

    #[test]
    fn create_at_head_or_a_commit_then_delete() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        let first = log(root, 0, 1).unwrap().remove(0).hash;
        write(root, "a.txt", "two\n");
        commit_all(root, "second");

        create(root, "v2", None).unwrap();
        create(root, "v1", Some(&first)).unwrap();
        assert!(refs(root, 0).contains(&"tag: v2".to_string()));
        assert!(refs(root, 1).contains(&"tag: v1".to_string()));
        // Annotated: a tag object, not a bare ref.
        assert_eq!(run(root, &["cat-file", "-t", "v1"]).unwrap().trim(), "tag");

        delete(root, "v1").unwrap();
        assert!(!refs(root, 1).contains(&"tag: v1".to_string()));
    }

    #[test]
    fn a_taken_or_invalid_name_reports_git_message() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        create(root, "v1", None).unwrap();

        let err = create(root, "v1", None).unwrap_err();
        assert!(err.message.contains("already exists"), "{err}");
        // A name that reads as a flag stays a name.
        let err = create(root, "-d", None).unwrap_err();
        assert!(err.message.contains("not a valid tag name"), "{err}");
    }

    #[test]
    fn check_name_refuses_what_create_would() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        create(root, "v1", None).unwrap();

        check_name(root, "v2").unwrap();
        for name in ["v1", "-d", "two words", "a..b", "v1.lock", ""] {
            assert!(check_name(root, name).is_err(), "{name}");
            assert!(create(root, name, None).is_err(), "{name}");
        }
    }

    #[test]
    fn push_alone_or_with_its_branch() {
        let remote = tempfile::tempdir().unwrap();
        run(remote.path(), &["init", "-q", "--bare", "-b", "main"]).unwrap();
        let url = remote.path().to_str().unwrap();
        let on_remote = |name: &str| {
            run(remote.path(), &["rev-parse", "-q", "--verify", name])
                .map(|hash| hash.trim().to_string())
        };

        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        run(root, &["remote", "add", "origin", url]).unwrap();
        run(root, &["push", "-q", "-u", "origin", "main"]).unwrap();

        create(root, "v1", None).unwrap();
        assert!(!ahead_of(root, "v1", "origin/main").unwrap());
        push(root, "origin", "v1", None).unwrap();
        assert!(on_remote("refs/tags/v1").is_ok());

        write(root, "a.txt", "two\n");
        commit_all(root, "second");
        create(root, "v2", None).unwrap();
        assert!(ahead_of(root, "v2", "origin/main").unwrap());
        // Pushed alone, the commit would reach the remote on no branch.
        push(root, "origin", "v2", Some("main")).unwrap();
        assert_eq!(
            on_remote("refs/heads/main").unwrap(),
            run(root, &["rev-parse", "HEAD"]).unwrap().trim()
        );
        assert!(on_remote("refs/tags/v2").is_ok());
        run(root, &["fetch", "-q"]).unwrap();
        assert!(!ahead_of(root, "v2", "origin/main").unwrap());
    }

    #[test]
    fn a_commit_on_another_branch_is_not_ahead() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        run(root, &["branch", "base"]).unwrap();
        run(root, &["switch", "-q", "-c", "side"]).unwrap();
        write(root, "a.txt", "two\n");
        commit_all(root, "side");
        create(root, "v1", None).unwrap();
        run(root, &["switch", "-q", "main"]).unwrap();
        assert!(!ahead_of(root, "v1", "base").unwrap());
    }
}
