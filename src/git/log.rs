use std::path::Path;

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
