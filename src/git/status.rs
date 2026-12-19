use super::{AsTarget, Result, run};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Untracked,
}

impl ChangeKind {
    pub(crate) fn from_code(code: char) -> Option<Self> {
        Some(match code {
            'M' => Self::Modified,
            'A' => Self::Added,
            'D' => Self::Deleted,
            'R' => Self::Renamed,
            'C' => Self::Copied,
            'T' => Self::TypeChanged,
            _ => return None,
        })
    }

    /// The single-letter badge shown beside a file.
    pub fn letter(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::TypeChanged => "T",
            Self::Untracked => "U",
        }
    }
}

/// One path from `git status`. A file changed in both the index and the
/// worktree has both `staged` and `unstaged` set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub orig_path: Option<String>,
    pub staged: Option<ChangeKind>,
    pub unstaged: Option<ChangeKind>,
    /// Set while a merge has left the file conflicted.
    pub conflict: Option<Conflict>,
}

impl FileEntry {
    pub fn conflicted(&self) -> bool {
        self.conflict.is_some()
    }
}

/// Which sides of a conflicted file deleted it (git's `DU`, `UD`, `DD`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict {
    pub ours_deleted: bool,
    pub theirs_deleted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoStatus {
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// HEAD is detached: on a commit, not a branch.
    pub detached: bool,
    /// `None` before the first commit.
    pub head: Option<String>,
    pub upstream: Option<String>,
    /// The branch tracks an upstream that is no longer on the remote (git
    /// reports no ahead/behind counts for it).
    pub upstream_gone: bool,
    pub ahead: u32,
    pub behind: u32,
    /// For a branch without an upstream: its commits on no remote yet,
    /// what publishing it would push. Zero otherwise (filled in by
    /// [`unpublished`], which `status` does not run).
    pub unpublished: u32,
    pub entries: Vec<FileEntry>,
}

impl RepoStatus {
    /// A branch is checked out that tracks nothing yet: pushing publishes it.
    pub fn needs_publish(&self) -> bool {
        self.branch.is_some() && self.upstream.is_none()
    }
}

pub fn status(repo: impl AsTarget) -> Result<RepoStatus> {
    let out = run(
        repo,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
        ],
    )?;
    Ok(parse(&out))
}

/// The commits of HEAD that are on no remote branch: what publishing a
/// branch without an upstream would push.
pub fn unpublished(repo: impl AsTarget) -> Result<u32> {
    let out = run(repo, &["rev-list", "--count", "HEAD", "--not", "--remotes"])?;
    Ok(out.trim().parse().unwrap_or(0))
}

/// `git status --porcelain=v2 -z --branch` output, read into a status.
pub(crate) fn parse(out: &str) -> RepoStatus {
    let mut status = RepoStatus::default();
    let mut saw_ab = false;
    let mut records = out.split('\0');
    while let Some(record) = records.next() {
        if let Some(header) = record.strip_prefix("# ") {
            saw_ab |= header.starts_with("branch.ab ");
            parse_header(header, &mut status);
            continue;
        }
        let Some((kind, rest)) = record.split_once(' ') else {
            continue;
        };
        match kind {
            // 1 XY sub mH mI mW hH hI path
            "1" => {
                let mut fields = rest.splitn(8, ' ');
                let xy = fields.next().unwrap_or_default();
                if let Some(path) = fields.nth(6) {
                    status.entries.push(changed(xy, path, None));
                }
            }
            // 2 XY sub mH mI mW hH hI Xscore path, then the original path as
            // its own NUL-terminated record.
            "2" => {
                let mut fields = rest.splitn(9, ' ');
                let xy = fields.next().unwrap_or_default();
                let path = fields.nth(7);
                let orig = records.next().map(str::to_string);
                if let Some(path) = path {
                    status.entries.push(changed(xy, path, orig));
                }
            }
            // u XY sub m1 m2 m3 mW h1 h2 h3 path
            "u" => {
                let mut codes = rest.chars();
                let conflict = Conflict {
                    ours_deleted: codes.next() == Some('D'),
                    theirs_deleted: codes.next() == Some('D'),
                };
                if let Some(path) = rest.splitn(10, ' ').nth(9) {
                    status.entries.push(FileEntry {
                        path: path.to_string(),
                        orig_path: None,
                        staged: None,
                        unstaged: Some(ChangeKind::Modified),
                        conflict: Some(conflict),
                    });
                }
            }
            "?" => status.entries.push(FileEntry {
                path: rest.to_string(),
                orig_path: None,
                staged: None,
                unstaged: Some(ChangeKind::Untracked),
                conflict: None,
            }),
            _ => {}
        }
    }
    // An upstream git gives no counts for is gone from the remote.
    status.upstream_gone = status.upstream.is_some() && !saw_ab;
    status
}

fn parse_header(header: &str, status: &mut RepoStatus) {
    let Some((key, value)) = header.split_once(' ') else {
        return;
    };
    match key {
        "branch.oid" if value != "(initial)" => status.head = Some(value.to_string()),
        "branch.head" if value == "(detached)" => status.detached = true,
        "branch.head" => status.branch = Some(value.to_string()),
        "branch.upstream" => status.upstream = Some(value.to_string()),
        "branch.ab" => {
            for part in value.split(' ') {
                if let Some(n) = part.strip_prefix('+') {
                    status.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    status.behind = n.parse().unwrap_or(0);
                }
            }
        }
        _ => {}
    }
}

fn changed(xy: &str, path: &str, orig_path: Option<String>) -> FileEntry {
    let mut codes = xy.chars();
    FileEntry {
        path: path.to_string(),
        orig_path,
        staged: codes.next().and_then(ChangeKind::from_code),
        unstaged: codes.next().and_then(ChangeKind::from_code),
        conflict: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::{commit_all, repo, write};

    fn entry<'a>(status: &'a RepoStatus, path: &str) -> &'a FileEntry {
        status.entries.iter().find(|e| e.path == path).unwrap()
    }

    #[test]
    fn empty_repo_has_branch_but_no_head() {
        let dir = repo();
        let status = status(dir.path()).unwrap();
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.head, None);
        assert!(status.entries.is_empty());
    }

    #[test]
    fn reports_staged_unstaged_untracked_and_renames() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        write(root, "old name.txt", "same content\nacross rename\n");
        write(root, "gone.txt", "bye\n");
        commit_all(root, "init");

        write(root, "a.txt", "two\n");
        run(root, &["add", "a.txt"]).unwrap();
        write(root, "a.txt", "three\n");
        run(root, &["mv", "old name.txt", "new name.txt"]).unwrap();
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        write(root, "dir/fresh.txt", "new\n");

        let status = status(root).unwrap();
        assert!(status.head.is_some());

        let a = entry(&status, "a.txt");
        assert_eq!(a.staged, Some(ChangeKind::Modified));
        assert_eq!(a.unstaged, Some(ChangeKind::Modified));

        let renamed = entry(&status, "new name.txt");
        assert_eq!(renamed.staged, Some(ChangeKind::Renamed));
        assert_eq!(renamed.orig_path.as_deref(), Some("old name.txt"));

        let gone = entry(&status, "gone.txt");
        assert_eq!(gone.staged, None);
        assert_eq!(gone.unstaged, Some(ChangeKind::Deleted));

        let fresh = entry(&status, "dir/fresh.txt");
        assert_eq!(fresh.unstaged, Some(ChangeKind::Untracked));
    }

    #[test]
    fn detached_head_has_no_branch() {
        let dir = repo();
        write(dir.path(), "a.txt", "one\n");
        commit_all(dir.path(), "init");
        run(dir.path(), &["switch", "-q", "--detach", "HEAD"]).unwrap();
        let status = status(dir.path()).unwrap();
        assert_eq!(status.branch, None);
        assert!(status.head.is_some());
    }

    #[test]
    fn upstream_states_parse_from_the_headers() {
        let parsed = |headers: &[&str]| {
            let out: String = headers.iter().map(|h| format!("# {h}\0")).collect();
            parse(&out)
        };
        // Tracking, with counts.
        let tracking = parsed(&[
            "branch.oid abc",
            "branch.head main",
            "branch.upstream origin/main",
            "branch.ab +2 -1",
        ]);
        assert_eq!(tracking.upstream.as_deref(), Some("origin/main"));
        assert!(!tracking.upstream_gone && !tracking.detached);
        assert!(!tracking.needs_publish());
        assert_eq!((tracking.ahead, tracking.behind), (2, 1));
        // The upstream was deleted on the remote: git names it, without counts.
        let gone = parsed(&[
            "branch.oid abc",
            "branch.head feature",
            "branch.upstream origin/feature",
        ]);
        assert!(gone.upstream_gone);
        assert!(!gone.needs_publish());
        // A branch that tracks nothing.
        let local = parsed(&["branch.oid abc", "branch.head topic"]);
        assert!(local.needs_publish());
        assert!(!local.upstream_gone);
        // Detached HEAD.
        let detached = parsed(&["branch.oid abc", "branch.head (detached)"]);
        assert!(detached.detached);
        assert_eq!(detached.branch, None);
        assert!(!detached.needs_publish());
    }

    #[test]
    fn real_upstream_states() {
        let remote = tempfile::tempdir().unwrap();
        run(remote.path(), &["init", "-q", "--bare", "-b", "main"]).unwrap();
        let url = remote.path().to_str().unwrap();
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "first");
        run(root, &["remote", "add", "origin", url]).unwrap();
        // Nothing on the remote yet: every commit is unpublished.
        assert!(status(root).unwrap().needs_publish());
        assert_eq!(unpublished(root).unwrap(), 1);
        run(root, &["push", "-q", "-u", "origin", "main"]).unwrap();
        // A new branch off a pushed commit has only its own to publish.
        run(root, &["switch", "-q", "-c", "topic"]).unwrap();
        write(root, "b.txt", "two\n");
        commit_all(root, "second");
        write(root, "c.txt", "three\n");
        commit_all(root, "third");
        assert!(status(root).unwrap().needs_publish());
        assert_eq!(unpublished(root).unwrap(), 2);
        // Published, then deleted on the remote: the upstream is gone.
        run(root, &["push", "-q", "-u", "origin", "topic"]).unwrap();
        assert!(!status(root).unwrap().upstream_gone);
        run(root, &["push", "-q", "origin", "--delete", "topic"]).unwrap();
        let gone = status(root).unwrap();
        assert!(gone.upstream_gone, "{gone:?}");
        assert_eq!((gone.ahead, gone.behind), (0, 0));
        // Detached.
        run(root, &["switch", "-q", "--detach", "HEAD"]).unwrap();
        let detached = status(root).unwrap();
        assert!(detached.detached && detached.branch.is_none());
    }

    #[test]
    fn parses_ahead_behind() {
        let mut status = RepoStatus::default();
        parse_header("branch.ab +3 -2", &mut status);
        assert_eq!((status.ahead, status.behind), (3, 2));
    }
}
