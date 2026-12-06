//! Who last changed each line of a file: `git blame --porcelain`, of the
//! text the editor holds (`--contents -`), so lines edited since the last
//! commit, saved or not, read as not committed yet and the line numbers
//! are the editor's own.

use std::collections::HashMap;
use std::path::Path;

use super::{Result, run_allowing, run_with_stdin};

/// The hash git blames lines on that no commit has yet.
const UNCOMMITTED: &str = "0000000000000000000000000000000000000000";

/// A commit lines are blamed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameCommit {
    pub hash: String,
    pub author: String,
    /// Author time, seconds since the Unix epoch.
    pub time: i64,
    pub summary: String,
    /// The file's path in that commit (another before a rename).
    pub path: String,
}

impl BlameCommit {
    /// The lines no commit has yet: edited or new since the last one.
    pub fn uncommitted(&self) -> bool {
        self.hash == UNCOMMITTED
    }
}

/// The commit each line of a file is blamed on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Blame {
    pub commits: Vec<BlameCommit>,
    /// Per line, from 0: an index in `commits`.
    pub lines: Vec<u32>,
}

impl Blame {
    /// The commit line `line` (from 0) is blamed on.
    pub fn at(&self, line: usize) -> Option<&BlameCommit> {
        self.commits.get(*self.lines.get(line)? as usize)
    }
}

/// Blames `path` (relative to `repo`) as `contents`, or as it is on disk
/// when `None`.
pub fn blame(repo: &Path, path: &str, contents: Option<&str>) -> Result<Blame> {
    let out = match contents {
        Some(contents) => run_with_stdin(
            repo,
            &["blame", "--porcelain", "--contents", "-", "--", path],
            contents,
        )?,
        None => run_allowing(repo, &["blame", "--porcelain", "--", path], &[0])?,
    };
    Ok(parse(&out))
}

/// Reads `--porcelain` output: a header per group of lines
/// (`hash orig final [count]`), the commit's details the first time it
/// comes, then each line's text after a tab.
fn parse(out: &str) -> Blame {
    let mut blame = Blame::default();
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut current: Option<u32> = None;
    for line in out.lines() {
        if line.starts_with('\t') {
            if let Some(id) = current {
                blame.lines.push(id);
            }
            continue;
        }
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        if key.len() == 40 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            let id = *ids.entry(key.to_string()).or_insert_with(|| {
                blame.commits.push(BlameCommit {
                    hash: key.to_string(),
                    author: String::new(),
                    time: 0,
                    summary: String::new(),
                    path: String::new(),
                });
                blame.commits.len() as u32 - 1
            });
            current = Some(id);
            continue;
        }
        let Some(commit) = current.and_then(|id| blame.commits.get_mut(id as usize)) else {
            continue;
        };
        match key {
            "author" => commit.author = value.to_string(),
            "author-time" => commit.time = value.parse().unwrap_or(0),
            "summary" => commit.summary = value.to_string(),
            "filename" => commit.path = value.to_string(),
            _ => {}
        }
    }
    blame
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::run;
    use crate::git::testing::{commit_all, repo, write};

    #[test]
    fn git_says_why_it_stopped_reading() {
        let dir = repo();
        write(dir.path(), "a.txt", "one\n");
        commit_all(dir.path(), "init");
        // Far more than a pipe holds, for a file git cannot blame.
        let contents = "line\n".repeat(200_000);
        let err = blame(dir.path(), "nowhere.txt", Some(&contents)).unwrap_err();
        assert!(!err.message.contains("could not run git"), "{err}");
        assert!(err.message.contains("nowhere.txt"), "{err}");
    }

    #[test]
    fn blames_committed_and_edited_lines() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\ntwo\n");
        commit_all(root, "first");
        write(root, "a.txt", "one\ntwo\nthree\n");
        commit_all(root, "second");
        let head = run(root, &["rev-parse", "HEAD"]).unwrap();

        let blame = blame(root, "a.txt", None).unwrap();
        assert_eq!(blame.lines.len(), 3);
        assert_eq!(blame.at(0).unwrap().summary, "first");
        assert_eq!(blame.at(2).unwrap().summary, "second");
        assert_eq!(blame.at(2).unwrap().hash, head.trim());
        assert_eq!(blame.at(0).unwrap().author, "Test");
        assert_eq!(blame.at(0).unwrap().path, "a.txt");
        assert!(blame.at(0).unwrap().time > 0);
        assert_eq!(blame.commits.len(), 2);

        // The editor's text, a line inserted and none saved.
        let edited = super::blame(root, "a.txt", Some("zero\none\ntwo\nthree\n")).unwrap();
        assert_eq!(edited.lines.len(), 4);
        assert!(edited.at(0).unwrap().uncommitted());
        assert_eq!(edited.at(1).unwrap().summary, "first");
        assert_eq!(edited.at(3).unwrap().summary, "second");
    }

    #[test]
    fn untracked_files_cannot_be_blamed() {
        let dir = repo();
        write(dir.path(), "a.txt", "one\n");
        commit_all(dir.path(), "first");
        write(dir.path(), "new.txt", "x\n");
        assert!(blame(dir.path(), "new.txt", None).is_err());
    }
}
