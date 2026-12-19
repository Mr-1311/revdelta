use super::{AsTarget, Result, run};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub current: bool,
    pub upstream: Option<String>,
}

/// Local branches, in git's own order.
pub fn list(repo: impl AsTarget) -> Result<Vec<Branch>> {
    let out = run(
        repo,
        &[
            "branch",
            "--format=%(refname:short)%1f%(HEAD)%1f%(upstream:short)",
        ],
    )?;
    Ok(parse(&out))
}

/// Parses `git branch --format=%(refname:short)%1f%(HEAD)%1f%(upstream:short)`.
pub(crate) fn parse(out: &str) -> Vec<Branch> {
    out.lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            let mut fields = line.split('\x1f');
            let name = fields.next()?;
            // A detached HEAD is listed as "(HEAD detached at ...)".
            if name.is_empty() || name.starts_with('(') {
                return None;
            }
            Some(Branch {
                name: name.to_string(),
                current: fields.next() == Some("*"),
                upstream: fields
                    .next()
                    .filter(|upstream| !upstream.is_empty())
                    .map(str::to_string),
            })
        })
        .collect()
}

pub fn switch(repo: impl AsTarget, name: &str) -> Result<()> {
    run(repo, &["switch", "-q", name]).map(drop)
}

/// Creates a branch at `start` (HEAD when `None`) and switches to it.
pub fn create(repo: impl AsTarget, name: &str, start: Option<&str>) -> Result<()> {
    let mut args = vec!["switch", "-q", "-c", name];
    args.extend(start);
    run(repo, &args).map(drop)
}

pub fn rename(repo: impl AsTarget, old: &str, new: &str) -> Result<()> {
    run(repo, &["branch", "-m", old, new]).map(drop)
}

/// Deletes a branch; git refuses when it holds unmerged commits.
pub fn delete(repo: impl AsTarget, name: &str) -> Result<()> {
    run(repo, &["branch", "-d", name]).map(drop)
}

/// Deletes a branch whether or not its commits were merged anywhere.
pub fn force_delete(repo: impl AsTarget, name: &str) -> Result<()> {
    run(repo, &["branch", "-D", name]).map(drop)
}

/// Checks out a commit with HEAD detached, leaving branches untouched.
pub fn checkout_detached(repo: impl AsTarget, hash: &str) -> Result<()> {
    run(repo, &["switch", "-q", "--detach", hash]).map(drop)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    /// Move the branch; keep index and worktree, so undone commits end up
    /// staged.
    Soft,
    /// Move the branch and discard every uncommitted change.
    Hard,
}

pub fn reset(repo: impl AsTarget, mode: ResetMode, hash: &str) -> Result<()> {
    let flag = match mode {
        ResetMode::Soft => "--soft",
        ResetMode::Hard => "--hard",
    };
    run(repo, &["reset", "-q", flag, hash]).map(drop)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::git::status::status;
    use crate::git::testing::{commit_all, repo, write};

    fn head(repo: &Path) -> String {
        run(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    #[test]
    fn create_switch_rename_delete() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "init");

        create(root, "feature", None).unwrap();
        let branches = list(root).unwrap();
        assert_eq!(branches.len(), 2);
        assert!(branches.iter().any(|b| b.name == "feature" && b.current));

        rename(root, "feature", "topic").unwrap();
        switch(root, "main").unwrap();
        delete(root, "topic").unwrap();
        let branches = list(root).unwrap();
        assert_eq!(branches.len(), 1);
        assert!(branches[0].current && branches[0].name == "main");
    }

    #[test]
    fn detached_checkout_then_branch_from_commit() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        let first = head(root);
        write(root, "a.txt", "two\n");
        commit_all(root, "second");

        checkout_detached(root, &first).unwrap();
        assert_eq!(status(root).unwrap().branch, None);
        assert_eq!(list(root).unwrap().len(), 1);

        switch(root, "main").unwrap();
        create(root, "from-first", Some(&first)).unwrap();
        assert_eq!(head(root), first);
    }

    #[test]
    fn soft_reset_keeps_changes_hard_reset_drops_them() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        let first = head(root);
        write(root, "a.txt", "two\n");
        commit_all(root, "second");
        let second = head(root);

        reset(root, ResetMode::Soft, &first).unwrap();
        assert_eq!(head(root), first);
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "two\n"
        );
        assert!(status(root).unwrap().entries[0].staged.is_some());

        reset(root, ResetMode::Hard, &second).unwrap();
        write(root, "a.txt", "scratch\n");
        reset(root, ResetMode::Hard, &first).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "one\n"
        );
        assert!(status(root).unwrap().entries.is_empty());
    }
}
