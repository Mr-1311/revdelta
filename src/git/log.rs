use std::path::Path;

use super::status::ChangeKind;
use super::{Result, run};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub short_hash: String,
    pub author: String,
    /// Author date, seconds since the Unix epoch.
    pub timestamp: i64,
    pub subject: String,
    /// Branch and tag names pointing here, as git decorates them.
    pub refs: Vec<String>,
}

/// A file one commit changed, with its counts (`None` for a binary file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFile {
    pub path: String,
    /// The path before a rename or copy.
    pub orig_path: Option<String>,
    pub kind: ChangeKind,
    pub added: Option<u32>,
    pub deleted: Option<u32>,
}

const FORMAT: &str = "--format=%H%x1f%h%x1f%an%x1f%at%x1f%s%x1f%D";

/// One page of history from HEAD, newest first.
pub fn log(repo: &Path, skip: usize, limit: usize) -> Result<Vec<Commit>> {
    // `git log` errors on a repository with no commits yet.
    if run(repo, &["rev-parse", "--verify", "-q", "HEAD"]).is_err() {
        return Ok(Vec::new());
    }
    let out = run(
        repo,
        &[
            "log",
            "-z",
            FORMAT,
            "-n",
            &limit.to_string(),
            "--skip",
            &skip.to_string(),
        ],
    )?;
    Ok(out.split('\0').filter_map(parse_commit).collect())
}

/// The files `hash` changed, in git's order (a merge: against its first
/// parent).
/// When HEAD's commit was made (Unix seconds); `None` before the first.
pub fn last_commit_time(repo: &Path) -> Result<Option<i64>> {
    let out = super::run_allowing(repo, &["log", "-1", "--format=%ct"], &[0, 128])?;
    Ok(out.trim().parse().ok())
}

pub fn commit_files(repo: &Path, hash: &str) -> Result<Vec<CommitFile>> {
    let show = |what: &str| {
        run(
            repo,
            &[
                "show",
                "--format=",
                what,
                "-z",
                "-M",
                "--diff-merges=first-parent",
                hash,
                "--",
            ],
        )
    };
    let mut files = parse_name_status(&show("--name-status")?);
    for (path, added, deleted) in parse_numstat(&show("--numstat")?) {
        if let Some(file) = files.iter_mut().find(|file| file.path == path) {
            (file.added, file.deleted) = (added, deleted);
        }
    }
    Ok(files)
}

/// `--name-status -z`: `M\0path\0`, or `R100\0old\0new\0` for a rename or
/// copy.
fn parse_name_status(out: &str) -> Vec<CommitFile> {
    let mut files = Vec::new();
    let mut fields = out.split('\0').filter(|field| !field.is_empty());
    while let Some(status) = fields.next() {
        let code = status.chars().next().unwrap_or('M');
        let kind = ChangeKind::from_code(code).unwrap_or(ChangeKind::Modified);
        let orig_path = matches!(kind, ChangeKind::Renamed | ChangeKind::Copied)
            .then(|| fields.next().map(str::to_string))
            .flatten();
        let Some(path) = fields.next() else {
            break;
        };
        files.push(CommitFile {
            path: path.to_string(),
            orig_path,
            kind,
            added: None,
            deleted: None,
        });
    }
    files
}

/// `--numstat -z`: `added\tdeleted\tpath\0`, or `added\tdeleted\t\0old\0new\0`
/// for a rename; `-\t-` for a binary file. Gives each new path's counts.
fn parse_numstat(out: &str) -> Vec<(String, Option<u32>, Option<u32>)> {
    let mut counts = Vec::new();
    let mut fields = out.split('\0');
    while let Some(record) = fields.next() {
        let mut parts = record.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            // A rename: the old path, then the new one.
            fields.next();
            match fields.next() {
                Some(path) => path,
                None => break,
            }
        } else {
            path
        };
        counts.push((path.to_string(), added.parse().ok(), deleted.parse().ok()));
    }
    counts
}

fn parse_commit(record: &str) -> Option<Commit> {
    let mut fields = record.split('\x1f');
    Some(Commit {
        hash: fields.next().filter(|hash| !hash.is_empty())?.to_string(),
        short_hash: fields.next()?.to_string(),
        author: fields.next()?.to_string(),
        timestamp: fields.next()?.parse().ok()?,
        subject: fields.next()?.to_string(),
        refs: fields
            .next()
            .unwrap_or_default()
            .split(", ")
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::{commit_all, repo, write};

    #[test]
    fn last_commit_time_is_none_before_the_first_commit() {
        let dir = repo();
        let root = dir.path();
        assert_eq!(last_commit_time(root).unwrap(), None);
        write(root, "a.txt", "one\n");
        commit_all(root, "init");
        let at = last_commit_time(root).unwrap().unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert!((now - at).abs() < 120, "{at} vs {now}");
    }

    #[test]
    fn lists_a_commits_files_with_counts() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\ntwo\n");
        write(root, "old.txt", "same\nlines\nhere\n");
        commit_all(root, "init");
        let first = log(root, 0, 1).unwrap().remove(0);
        assert_eq!(
            commit_files(root, &first.hash)
                .unwrap()
                .iter()
                .map(|file| (file.path.as_str(), file.kind, file.added))
                .collect::<Vec<_>>(),
            [
                ("a.txt", ChangeKind::Added, Some(2)),
                ("old.txt", ChangeKind::Added, Some(3))
            ]
        );

        write(root, "a.txt", "one\n2\n");
        std::fs::rename(root.join("old.txt"), root.join("new.txt")).unwrap();
        write(root, "img.bin", "\0\x01");
        commit_all(root, "second");
        let second = log(root, 0, 1).unwrap().remove(0);
        let files = commit_files(root, &second.hash).unwrap();
        let find = |path: &str| files.iter().find(|file| file.path == path).unwrap();
        assert_eq!(find("a.txt").kind, ChangeKind::Modified);
        assert_eq!(
            (find("a.txt").added, find("a.txt").deleted),
            (Some(1), Some(1))
        );
        assert_eq!(find("new.txt").kind, ChangeKind::Renamed);
        assert_eq!(find("new.txt").orig_path.as_deref(), Some("old.txt"));
        assert_eq!(find("new.txt").added, Some(0));
        assert_eq!(find("img.bin").added, None);
        assert_eq!(files.len(), 3);

        let patch = crate::git::diff::commit_file(
            root,
            &second.hash,
            "a.txt",
            None,
            crate::git::diff::Context::Hunks,
        )
        .unwrap();
        assert!(patch.contains("-two") && patch.contains("+2") && !patch.contains("new.txt"));
    }

    #[test]
    fn empty_repo_has_no_history() {
        let dir = repo();
        assert!(log(dir.path(), 0, 10).unwrap().is_empty());
    }

    #[test]
    fn pages_newest_first() {
        let dir = repo();
        for n in 1..=3 {
            write(dir.path(), "a.txt", &format!("{n}\n"));
            commit_all(dir.path(), &format!("commit {n}"));
        }
        let first = log(dir.path(), 0, 2).unwrap();
        assert_eq!(
            first.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(),
            ["commit 3", "commit 2"]
        );
        assert_eq!(first[0].author, "Test");
        assert!(first[0].refs.iter().any(|name| name.contains("main")));
        assert_eq!(first[0].hash.len(), 40);

        let rest = log(dir.path(), 2, 2).unwrap();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].subject, "commit 1");
    }
}
