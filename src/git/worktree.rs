//! A repository's worktrees: the main one and those `git worktree add`
//! made, each a folder with a branch of its own checked out.

use std::path::{Path, PathBuf};

use super::{AsTarget, Result, run};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    /// The commit checked out; none before the first commit.
    pub head: Option<String>,
    /// The branch checked out, as `main`; none when detached.
    pub branch: Option<String>,
    /// The repository's own folder, listed first; the others are linked.
    pub main: bool,
    pub bare: bool,
    /// Kept from `git worktree prune`, with the reason given (maybe empty).
    pub locked: Option<String>,
    /// Its folder is gone: `git worktree prune` forgets it.
    pub prunable: Option<String>,
}

impl Worktree {
    /// The folder's name.
    pub fn name(&self) -> String {
        crate::app::display_name(&self.path)
    }
}

/// The worktrees of the repository `repo` belongs to (any of them), the
/// main one first.
pub fn list(repo: impl AsTarget) -> Result<Vec<Worktree>> {
    let out = run(repo, &["worktree", "list", "--porcelain", "-z"])?;
    Ok(parse(&out))
}

/// Reads `git worktree list --porcelain -z`: attributes end in NUL, and an
/// empty one ends each worktree.
pub(crate) fn parse(out: &str) -> Vec<Worktree> {
    let mut worktrees: Vec<Worktree> = Vec::new();
    let mut current: Option<Worktree> = None;
    for field in out.split('\0') {
        if field.is_empty() {
            worktrees.extend(current.take());
            continue;
        }
        let (key, value) = field.split_once(' ').unwrap_or((field, ""));
        if key == "worktree" {
            worktrees.extend(current.take());
            current = Some(Worktree {
                path: PathBuf::from(value),
                head: None,
                branch: None,
                main: worktrees.is_empty(),
                bare: false,
                locked: None,
                prunable: None,
            });
            continue;
        }
        let Some(worktree) = current.as_mut() else {
            continue;
        };
        match key {
            "HEAD" => {
                worktree.head =
                    Some(value.to_string()).filter(|hash| !hash.trim_matches('0').is_empty())
            }
            "branch" => {
                worktree.branch = Some(
                    value
                        .strip_prefix("refs/heads/")
                        .unwrap_or(value)
                        .to_string(),
                )
            }
            "bare" => worktree.bare = true,
            "locked" => worktree.locked = Some(value.to_string()),
            "prunable" => worktree.prunable = Some(value.to_string()),
            _ => {}
        }
    }
    worktrees.extend(current);
    worktrees
}

/// Which branch a new worktree checks out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewBranch {
    /// A branch made for it, at `start` (HEAD when none).
    Create { name: String, start: Option<String> },
    /// A branch that exists and is checked out nowhere else.
    Existing(String),
}

/// Makes a worktree at `folder`, which must not exist or be empty.
pub fn add(repo: impl AsTarget, folder: &Path, branch: &NewBranch) -> Result<()> {
    let folder = folder.to_string_lossy();
    let mut args = vec!["worktree", "add", "--quiet"];
    match branch {
        NewBranch::Create { name, start } => {
            args.extend(["-b", name.as_str(), folder.as_ref()]);
            args.extend(start.as_deref());
        }
        NewBranch::Existing(name) => args.extend([folder.as_ref(), name.as_str()]),
    }
    run(repo, &args).map(drop)
}

/// Deletes the worktree at `folder`. Git refuses one with changes or
/// untracked files unless `force`, and a locked one always.
pub fn remove(repo: impl AsTarget, folder: &Path, force: bool) -> Result<()> {
    let folder = folder.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(folder.as_ref());
    run(repo, &args).map(drop)
}

/// Forgets the worktrees whose folders are gone.
pub fn prune(repo: impl AsTarget) -> Result<()> {
    run(repo, &["worktree", "prune"]).map(drop)
}

pub fn lock(repo: impl AsTarget, folder: &Path) -> Result<()> {
    run(
        repo,
        &["worktree", "lock", folder.to_string_lossy().as_ref()],
    )
    .map(drop)
}

pub fn unlock(repo: impl AsTarget, folder: &Path) -> Result<()> {
    run(
        repo,
        &["worktree", "unlock", folder.to_string_lossy().as_ref()],
    )
    .map(drop)
}

/// Where a new worktree for `branch` goes by default: a folder beside the
/// repository's own, `<repo>.worktrees/<branch>`, so nothing in the
/// repository has to ignore it. Slashes in the branch's name become dashes.
pub fn default_folder(main: &Path, branch: &str) -> PathBuf {
    let name = crate::app::display_name(main);
    let leaf: String = branch
        .trim()
        .chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\' | ':') {
                '-'
            } else {
                ch
            }
        })
        .collect();
    main.parent()
        .unwrap_or(main)
        .join(format!("{name}.worktrees"))
        .join(leaf)
}

/// Commits `branch` has that `base` lacks, and the other way round.
pub fn ahead_behind(repo: impl AsTarget, base: &str, branch: &str) -> Result<(u32, u32)> {
    let range = format!("{base}...{branch}");
    let out = run(repo, &["rev-list", "--left-right", "--count", &range])?;
    let mut counts = out
        .split_whitespace()
        .map(|n| n.parse::<u32>().unwrap_or(0));
    let behind = counts.next().unwrap_or(0);
    let ahead = counts.next().unwrap_or(0);
    Ok((ahead, behind))
}

/// A commit a worktree's branch has that the main branch lacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unmerged {
    pub hash: String,
    pub subject: String,
    /// When it was made (Unix seconds).
    pub time: i64,
}

/// The newest `limit` commits on `branch` that `base` lacks.
pub fn unmerged(
    repo: impl AsTarget,
    base: &str,
    branch: &str,
    limit: usize,
) -> Result<Vec<Unmerged>> {
    let range = format!("{base}..{branch}");
    let limit = format!("--max-count={limit}");
    let out = run(
        repo,
        &["log", &limit, "--format=%H%x1f%s%x1f%ct", &range, "--"],
    )?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\x1f');
            Some(Unmerged {
                hash: fields.next()?.to_string(),
                subject: fields.next()?.to_string(),
                time: fields.next()?.trim().parse().ok()?,
            })
        })
        .collect())
}

/// The folder git keeps what the worktrees share in: the main worktree's
/// `.git`.
pub fn common_dir(repo: impl AsTarget) -> Result<PathBuf> {
    let out = run(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(PathBuf::from(out.trim()))
}

/// Whether the repository has worktrees besides the main one, read from
/// its git folder without running git.
pub fn has_linked(repo: &Path) -> bool {
    let dir = super::merge::git_dir(repo);
    // A linked worktree's git folder names the folder it shares in
    // `commondir`; a submodule's is a whole git folder of its own.
    if dir.join("commondir").is_file() {
        return true;
    }
    std::fs::read_dir(dir.join("worktrees")).is_ok_and(|mut entries| entries.next().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::{commit_all, repo, write};

    fn canonical(path: &Path) -> PathBuf {
        path.canonicalize().unwrap()
    }

    #[test]
    fn reads_every_kind_of_entry() {
        let out = "worktree /src/app\0HEAD 1111111111111111111111111111111111111111\0branch refs/heads/main\0\0\
                   worktree /src/app.worktrees/fix\0HEAD 2222222222222222222222222222222222222222\0detached\0locked moving disks\0\0\
                   worktree /tmp/gone\0HEAD 3333333333333333333333333333333333333333\0branch refs/heads/feature/x\0prunable gitdir file points to non-existent location\0\0";
        let list = parse(out);
        assert_eq!(list.len(), 3);
        assert!(list[0].main && !list[1].main && !list[2].main);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert_eq!(list[1].branch, None);
        assert_eq!(list[1].locked.as_deref(), Some("moving disks"));
        assert_eq!(list[2].branch.as_deref(), Some("feature/x"));
        assert!(list[2].prunable.is_some());
        assert_eq!(list[2].path, PathBuf::from("/tmp/gone"));
    }

    #[test]
    fn a_repository_without_commits_has_no_head() {
        let list = parse(
            "worktree /a\0HEAD 0000000000000000000000000000000000000000\0branch refs/heads/main\0\0",
        );
        assert_eq!(list[0].head, None);
    }

    #[test]
    fn add_list_lock_and_remove() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        assert!(!has_linked(root));
        let place = tempfile::tempdir().unwrap();
        let folder = place.path().join("feature");
        let new = NewBranch::Create {
            name: "feature".into(),
            start: None,
        };
        add(root, &folder, &new).unwrap();
        assert!(has_linked(root));
        assert!(has_linked(&folder));

        let list = list(&folder).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(canonical(&list[0].path), canonical(root));
        assert_eq!(list[1].branch.as_deref(), Some("feature"));
        assert_eq!(canonical(&list[1].path), canonical(&folder));
        assert_eq!(common_dir(&folder).unwrap(), canonical(&root.join(".git")));

        // A commit on the worktree's branch is ahead of main.
        write(&folder, "b.txt", "two\n");
        commit_all(&folder, "second");
        assert_eq!(ahead_behind(root, "main", "feature").unwrap(), (1, 0));
        let commits = unmerged(root, "main", "feature", 10).unwrap();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].subject, "second");

        lock(root, &folder).unwrap();
        assert!(super::list(root).unwrap()[1].locked.is_some());
        assert!(remove(root, &folder, true).is_err());
        unlock(root, &folder).unwrap();

        // Changes keep it unless forced.
        write(&folder, "c.txt", "three\n");
        assert!(remove(root, &folder, false).is_err());
        remove(root, &folder, true).unwrap();
        assert!(!folder.exists());
        assert_eq!(super::list(root).unwrap().len(), 1);
        assert!(!has_linked(root));
    }

    #[test]
    fn an_existing_branch_and_a_gone_folder() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        run(root, &["branch", "topic"]).unwrap();
        let place = tempfile::tempdir().unwrap();
        let folder = place.path().join("topic");
        add(root, &folder, &NewBranch::Existing("topic".into())).unwrap();
        // The branch is busy in the worktree.
        assert!(crate::git::branch::switch(root, "topic").is_err());

        std::fs::remove_dir_all(&folder).unwrap();
        let list = super::list(root).unwrap();
        assert!(list[1].prunable.is_some());
        prune(root).unwrap();
        assert_eq!(super::list(root).unwrap().len(), 1);
    }

    #[test]
    fn default_folders_sit_beside_the_repository() {
        assert_eq!(
            default_folder(Path::new("/dev/app"), "feature/login"),
            PathBuf::from("/dev/app.worktrees/feature-login")
        );
    }
}
