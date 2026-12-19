//! What is not committed yet, in numbers, for the Stats tab: the staged
//! and unstaged changes as git counts them, and the untracked files'
//! lines, read from disk.

use std::collections::HashSet;
use std::path::Path;

use super::log::parse_numstat;
use super::{AsTarget, Result, TargetRef, run};

/// The tree of no files: what an unborn branch's changes are against.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Untracked files larger than this are counted, not read.
const MAX_READ: u64 = 1 << 20;

/// Untracked files read for their lines at most; the rest are counted.
const MAX_FILES: usize = 2000;

/// Files and their lines added and removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Lines {
    pub files: u32,
    pub added: u64,
    pub removed: u64,
    /// Files among them with no lines to count.
    pub binary: u32,
}

impl Lines {
    fn add(&mut self, added: Option<u32>, removed: Option<u32>) {
        self.files += 1;
        match added.zip(removed) {
            Some((added, removed)) => {
                self.added += u64::from(added);
                self.removed += u64::from(removed);
            }
            None => self.binary += 1,
        }
    }
}

/// The changes of a repository not committed yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Uncommitted {
    /// The index against HEAD.
    pub staged: Lines,
    /// The working tree against the index, untracked files left out.
    pub unstaged: Lines,
    /// New files git does not track yet, each line added.
    pub untracked: Lines,
    /// All of it against HEAD: each file once, though it has staged and
    /// unstaged changes both.
    pub total: Lines,
    /// Untracked files whose lines were not read (too large, or too many):
    /// the line counts are at least what they show.
    pub skipped: u32,
}

impl Uncommitted {
    pub fn is_clean(&self) -> bool {
        self.total.files == 0
    }
}

/// Counts the uncommitted changes of `repo`, whose untracked files (as
/// `git status` lists them, relative to it) are `untracked`.
pub fn uncommitted(repo: impl AsTarget, untracked: &[String]) -> Result<Uncommitted> {
    let target = repo.as_target();
    type Counts = Vec<(String, Option<u32>, Option<u32>)>;
    let numstat = |args: &[&str]| -> Result<Counts> {
        let mut all = vec!["diff", "--numstat", "-z", "--no-color", "-M"];
        all.extend_from_slice(args);
        Ok(parse_numstat(&run(target, &all)?))
    };
    let has_head = run(target, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok();
    let base = if has_head { "HEAD" } else { EMPTY_TREE };
    let staged = numstat(&["--cached", base])?;
    let unstaged = numstat(&[])?;
    let against_head = numstat(&[base])?;

    let mut out = Uncommitted::default();
    let mut paths: HashSet<&str> = HashSet::new();
    for (path, added, removed) in &staged {
        out.staged.add(*added, *removed);
        paths.insert(path);
    }
    for (path, added, removed) in &unstaged {
        out.unstaged.add(*added, *removed);
        paths.insert(path);
    }
    for (_, added, removed) in &against_head {
        if let Some((added, removed)) = added.zip(*removed) {
            out.total.added += u64::from(added);
            out.total.removed += u64::from(removed);
        }
    }
    match target {
        TargetRef::Local(local) => {
            for (index, path) in untracked.iter().enumerate() {
                paths.insert(path);
                if index >= MAX_FILES {
                    out.untracked.files += 1;
                    out.skipped += 1;
                    continue;
                }
                match count_lines(&local.join(path)) {
                    Some(Some(lines)) => out.untracked.add(Some(lines), Some(0)),
                    Some(None) => out.untracked.add(None, None),
                    None => {
                        out.untracked.files += 1;
                        out.skipped += 1;
                    }
                }
            }
        }
        TargetRef::Remote {
            machine,
            path: root,
        } => {
            let cap = untracked.len().min(MAX_FILES);
            let counts = if cap > 0 {
                crate::machine::remote::count_untracked_lines(
                    machine,
                    root,
                    &untracked[..cap],
                    MAX_READ,
                )
                .unwrap_or_default()
            } else {
                Vec::new()
            };
            for (index, path) in untracked.iter().enumerate() {
                paths.insert(path);
                if index >= MAX_FILES {
                    out.untracked.files += 1;
                    out.skipped += 1;
                    continue;
                }
                match counts.get(index).copied().flatten() {
                    Some(Some(lines)) => out.untracked.add(Some(lines), Some(0)),
                    Some(None) => out.untracked.add(None, None),
                    None => {
                        out.untracked.files += 1;
                        out.skipped += 1;
                    }
                }
            }
        }
    }
    out.total.added += out.untracked.added;
    out.total.files = paths.len() as u32;
    out.total.binary = out.staged.binary.max(out.unstaged.binary) + out.untracked.binary;
    Ok(out)
}

/// The lines of the file at `path`: `Some(None)` for a binary file, `None`
/// for one too large to read (or that cannot be).
fn count_lines(path: &Path) -> Option<Option<u32>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_READ {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.contains(&0) {
        return Some(None);
    }
    let breaks = bytes.iter().filter(|&&b| b == b'\n').count();
    let unfinished = bytes.last().is_some_and(|&b| b != b'\n');
    Some(Some((breaks + usize::from(unfinished)) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::{commit_all, repo, write};

    #[test]
    fn counts_staged_unstaged_and_untracked() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\ntwo\n");
        write(root, "b.txt", "keep\n");
        commit_all(root, "init");
        assert!(uncommitted(root, &[]).unwrap().is_clean());

        // a.txt: a line staged, another left unstaged.
        write(root, "a.txt", "one\ntwo\nthree\n");
        run(root, &["add", "a.txt"]).unwrap();
        write(root, "a.txt", "one\ntwo\nthree\nfour\n");
        // b.txt: a line removed, unstaged.
        write(root, "b.txt", "");
        write(root, "new.txt", "x\ny\nz");
        write(root, "blob.bin", "\0\x01\x02");

        let counted = uncommitted(root, &["new.txt".into(), "blob.bin".into()]).unwrap();
        assert_eq!(
            (
                counted.staged.files,
                counted.staged.added,
                counted.staged.removed
            ),
            (1, 1, 0)
        );
        assert_eq!(
            (
                counted.unstaged.files,
                counted.unstaged.added,
                counted.unstaged.removed
            ),
            (2, 1, 1)
        );
        assert_eq!(
            (
                counted.untracked.files,
                counted.untracked.added,
                counted.untracked.binary
            ),
            (2, 3, 1)
        );
        // a.txt once; its two lines against HEAD, b.txt's one, new.txt's three.
        assert_eq!(
            (
                counted.total.files,
                counted.total.added,
                counted.total.removed
            ),
            (4, 5, 1)
        );
        assert_eq!(counted.skipped, 0);
    }

    #[test]
    fn counts_before_the_first_commit() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\ntwo\n");
        run(root, &["add", "a.txt"]).unwrap();
        let counted = uncommitted(root, &[]).unwrap();
        assert_eq!((counted.staged.files, counted.staged.added), (1, 2));
        assert_eq!((counted.total.files, counted.total.added), (1, 2));
    }
}
