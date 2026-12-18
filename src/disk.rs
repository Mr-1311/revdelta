//! How much room a worktree takes on disk: its own files, what git
//! ignores in it (build output, dependencies), and the git folder the
//! worktrees of a repository share. Sizes are the space files take on
//! disk, as `du` counts it, each hard-linked file once.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::git;

/// What a worktree's folder holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    /// Everything in the folder but its `.git`.
    pub total: u64,
    /// The part of `total` that git ignores.
    pub ignored: u64,
    /// The largest ignored entries (as git lists them, `target/`), largest
    /// first.
    pub largest_ignored: Vec<(String, u64)>,
}

impl Usage {
    /// What is not ignored: the project's own files and new ones.
    pub fn files(&self) -> u64 {
        self.total.saturating_sub(self.ignored)
    }
}

/// How many of the largest ignored entries are kept.
const LARGEST: usize = 3;

/// Measures the worktree at `root` in one walk, each ignored entry's files
/// counted toward it as they are met. Blocking, and slow for big build
/// folders: run it off the engine's thread. `None` once `cancel` is set.
pub fn measure(root: &Path, cancel: &AtomicBool) -> Option<Usage> {
    // `--directory` lists a folder that is ignored as a whole once, as
    // `target/`, instead of every file in it.
    let listed = git::run(
        root,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ],
    )
    .unwrap_or_default();
    let names: Vec<String> = listed
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect();
    let ignored: HashMap<PathBuf, usize> = names
        .iter()
        .enumerate()
        .map(|(ix, name)| (root.join(name.trim_end_matches('/')), ix))
        .collect();
    let mut sizes = vec![0u64; names.len()];
    let mut seen = HashSet::new();
    let mut total = 0;
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return Some(Usage::default());
    };
    // Each entry with the ignored entry it is in, if any.
    let mut stack: Vec<(PathBuf, std::fs::Metadata, Option<usize>)> =
        vec![(root.to_path_buf(), meta, None)];
    while let Some((path, meta, within)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let size = taken(&meta, &mut seen);
        total += size;
        if let Some(ix) = within {
            sizes[ix] += size;
        }
        if !meta.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        let top = path == root;
        for entry in entries.flatten() {
            // The worktree's `.git` is git's, not the worktree's.
            if top && entry.file_name() == ".git" {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let path = entry.path();
                let within = within.or_else(|| ignored.get(&path).copied());
                stack.push((path, meta, within));
            }
        }
    }
    let ignored_total = sizes.iter().sum::<u64>().min(total);
    let mut largest: Vec<(String, u64)> = names.into_iter().zip(sizes).collect();
    largest.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    largest.truncate(LARGEST);
    largest.retain(|(_, size)| *size > 0);
    Some(Usage {
        total,
        ignored: ignored_total,
        largest_ignored: largest,
    })
}

/// The size of the folder git keeps a repository's objects and refs in,
/// which all its worktrees share.
pub fn shared_size(common_dir: &Path, cancel: &AtomicBool) -> Option<u64> {
    size_of(common_dir, &mut HashSet::new(), cancel)
}

/// The space `path` takes, a folder with everything in it. Symlinks count
/// as themselves and are not followed.
fn size_of(path: &Path, seen: &mut HashSet<(u64, u64)>, cancel: &AtomicBool) -> Option<u64> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Some(0);
    };
    let mut total = 0;
    let mut stack = vec![(path.to_path_buf(), meta)];
    while let Some((path, meta)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        total += taken(&meta, seen);
        if !meta.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                stack.push((entry.path(), meta));
            }
        }
    }
    Some(total)
}

/// The space a file takes; nothing for a hard link counted before.
#[cfg(unix)]
fn taken(meta: &std::fs::Metadata, seen: &mut HashSet<(u64, u64)>) -> u64 {
    use std::os::unix::fs::MetadataExt;
    if meta.nlink() > 1 && !meta.is_dir() && !seen.insert((meta.dev(), meta.ino())) {
        return 0;
    }
    meta.blocks() * 512
}

#[cfg(not(unix))]
fn taken(meta: &std::fs::Metadata, _seen: &mut HashSet<(u64, u64)>) -> u64 {
    if meta.is_dir() { 0 } else { meta.len() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::{commit_all, repo, write};

    #[test]
    fn ignored_files_are_counted_apart_and_git_is_left_out() {
        let dir = repo();
        let root = dir.path();
        write(root, ".gitignore", "target/\n*.log\n");
        write(root, "src/main.rs", "fn main() {}\n");
        commit_all(root, "first");
        write(root, "target/debug/app", &"x".repeat(200_000));
        write(root, "run.log", &"y".repeat(50_000));
        let cancel = AtomicBool::new(false);
        let usage = measure(root, &cancel).unwrap();
        assert!(usage.ignored >= 250_000, "{usage:?}");
        assert!(usage.total > usage.ignored);
        assert_eq!(usage.largest_ignored[0].0, "target/");
        assert_eq!(usage.largest_ignored[1].0, "run.log");
        // The repository's own .git is not the worktree's.
        let shared = shared_size(&root.join(".git"), &cancel).unwrap();
        assert!(shared > 0);
        assert!(usage.total < usage.ignored + shared + 200_000);
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_file_counts_once() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a", &"z".repeat(100_000));
        std::fs::hard_link(dir.path().join("a"), dir.path().join("b")).unwrap();
        let cancel = AtomicBool::new(false);
        let both = size_of(dir.path(), &mut HashSet::new(), &cancel).unwrap();
        assert!(both < 200_000, "{both}");
    }

    #[test]
    fn cancelling_stops_the_count() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a", "z");
        assert_eq!(measure(dir.path(), &AtomicBool::new(true)), None);
    }
}
