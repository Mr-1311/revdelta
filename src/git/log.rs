use super::status::ChangeKind;
use super::{AsTarget, Result, run};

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

/// The refs that decorate a commit (`%D`): git's own default set, named
/// outright so that neither `log.initialDecorationSet=all` nor
/// `log.excludeDecoration` in the user's config brings in the refs fetched
/// from other machines (`refs/machines/…`), which are no branches of
/// this repository. The user's exclusions still apply.
const DECORATE: [&str; 5] = [
    "--decorate-refs=HEAD",
    "--decorate-refs=refs/heads/",
    "--decorate-refs=refs/remotes/",
    "--decorate-refs=refs/tags/",
    "--decorate-refs=refs/stash",
];

/// One page of history from HEAD, newest first.
pub fn log(repo: impl AsTarget, skip: usize, limit: usize) -> Result<Vec<Commit>> {
    let target = repo.as_target();
    // `git log` errors on a repository with no commits yet.
    if run(target, &["rev-parse", "--verify", "-q", "HEAD"]).is_err() {
        return Ok(Vec::new());
    }
    let (limit, skip) = (limit.to_string(), skip.to_string());
    let mut args = vec!["log", "-z", FORMAT];
    args.extend(DECORATE);
    args.extend(["-n", &limit, "--skip", &skip]);
    let out = run(target, &args)?;
    Ok(out.split('\0').filter_map(parse_commit).collect())
}

/// Up to `limit` commits reachable from `from` but not from `not`, newest
/// first: the commits one side of a comparison has that the other lacks.
pub fn range(repo: impl AsTarget, from: &str, not: &str, limit: usize) -> Result<Vec<Commit>> {
    let mut args = vec!["log", "-z", FORMAT];
    args.extend(DECORATE);
    let limit = limit.to_string();
    args.extend(["-n", &limit, from, "--not", not, "--"]);
    let out = run(repo, &args)?;
    Ok(out.split('\0').filter_map(parse_commit).collect())
}

/// The commit `hash` names, on its own.
pub fn commit(repo: impl AsTarget, hash: &str) -> Result<Option<Commit>> {
    let mut args = vec!["show", "-s", "-z", FORMAT];
    args.extend(DECORATE);
    args.extend([hash, "--"]);
    let out = run(repo, &args)?;
    Ok(out.split('\0').find_map(parse_commit))
}

/// A commit of one file's history, and what it did to the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCommit {
    pub commit: Commit,
    /// The file's path in this commit.
    pub path: String,
    /// Its path before, when this commit renamed it.
    pub orig_path: Option<String>,
    /// Lines added and removed (`None` for a binary file, or a merge).
    pub added: Option<u32>,
    pub deleted: Option<u32>,
}

/// One page of the history of `path` (relative to `repo`), newest first,
/// following it back through renames.
pub fn file_log(
    repo: impl AsTarget,
    path: &str,
    skip: usize,
    limit: usize,
) -> Result<Vec<FileCommit>> {
    let target = repo.as_target();
    if run(target, &["rev-parse", "--verify", "-q", "HEAD"]).is_err() {
        return Ok(Vec::new());
    }
    let format = format!("--format=%x1e{}", &FORMAT["--format=".len()..]);
    let (limit, skip) = (limit.to_string(), skip.to_string());
    let mut args = vec!["log", "--follow", "-M", "--numstat", "--no-color", &format];
    args.extend(DECORATE);
    args.extend(["-n", &limit, "--skip", &skip, "--", path]);
    let out = run(target, &args)?;
    Ok(parse_file_log(&out, path))
}

/// `--numstat` under [`FORMAT`] with a leading `\x1e`: a commit's header,
/// then its one file's counts (none for a merge). The path the history
/// follows is `path` until a rename takes it back to the old name.
fn parse_file_log(out: &str, path: &str) -> Vec<FileCommit> {
    let mut commits: Vec<FileCommit> = Vec::new();
    let mut following = path.to_string();
    for record in out.split('\x1e').filter(|record| !record.trim().is_empty()) {
        let mut lines = record.lines();
        let Some(commit) = lines.next().and_then(parse_commit) else {
            continue;
        };
        let mut entry = FileCommit {
            commit,
            path: following.clone(),
            orig_path: None,
            added: None,
            deleted: None,
        };
        if let Some(stat) = lines.find(|line| line.contains('\t')) {
            let mut parts = stat.splitn(3, '\t');
            if let (Some(added), Some(deleted), Some(name)) =
                (parts.next(), parts.next(), parts.next())
            {
                let (old, new) = renamed(name);
                entry.added = added.parse().ok();
                entry.deleted = deleted.parse().ok();
                entry.path = new;
                if let Some(old) = old {
                    following = old.clone();
                    entry.orig_path = Some(old);
                } else {
                    following = entry.path.clone();
                }
            }
        }
        commits.push(entry);
    }
    commits
}

/// A `--numstat` path, as its old and new names: `old => new`, or the
/// part that changed in braces, `src/{a => b}/x.rs`. A name git quoted
/// (`"say \"hi\".txt"`, each side of a rename on its own) comes unquoted.
pub(crate) fn renamed(path: &str) -> (Option<String>, String) {
    let Some(arrow) = path.find(" => ") else {
        return (None, super::unquote(path));
    };
    let tidy = |joined: String| {
        joined
            .replace("//", "/")
            .trim_start_matches('/')
            .to_string()
    };
    if let (Some(open), Some(close)) = (path[..arrow].rfind('{'), path[arrow..].find('}')) {
        let close = arrow + close;
        let (head, tail) = (&path[..open], &path[close + 1..]);
        let old = tidy(format!("{head}{}{tail}", &path[open + 1..arrow]));
        let new = tidy(format!("{head}{}{tail}", &path[arrow + 4..close]));
        return (Some(old), new);
    }
    (
        Some(super::unquote(&path[..arrow])),
        super::unquote(&path[arrow + 4..]),
    )
}

/// One page of the history of lines `start` to `end` (from 1, both
/// counted, as HEAD's copy of `path` numbers them), newest first: the
/// commits that changed them, each with the lines it added and removed
/// there, following them back through moves and renames.
pub fn line_log(
    repo: impl AsTarget,
    path: &str,
    (start, end): (u32, u32),
    skip: usize,
    limit: usize,
) -> Result<Vec<FileCommit>> {
    let target = repo.as_target();
    if run(target, &["rev-parse", "--verify", "-q", "HEAD"]).is_err() {
        return Ok(Vec::new());
    }
    let format = format!("--format=%x1e{}", &FORMAT["--format=".len()..]);
    let range = format!("-L{start},{end}:{path}");
    let (limit, skip) = (limit.to_string(), skip.to_string());
    let mut args = vec!["log", &range, "--no-color", &format];
    args.extend(DECORATE);
    args.extend(["-n", &limit, "--skip", &skip]);
    let out = run(target, &args)?;
    Ok(parse_line_log(&out, path))
}

/// `git log -L` under [`FORMAT`] with a leading `\x1e`: a commit's header,
/// then the patch of the lines followed: their path then (`+++ b/…`, or
/// `--- a/…` when it was deleted) and the lines it added and removed.
fn parse_line_log(out: &str, path: &str) -> Vec<FileCommit> {
    let mut commits = Vec::new();
    for record in out.split('\x1e').filter(|record| !record.trim().is_empty()) {
        let mut lines = record.lines();
        let Some(commit) = lines.next().and_then(parse_commit) else {
            continue;
        };
        let (mut old, mut new) = (None::<String>, None::<String>);
        let (mut added, mut deleted) = (0u32, 0u32);
        let mut in_hunk = false;
        for line in lines {
            if line.starts_with("diff --git ") {
                in_hunk = false;
            } else if line.starts_with("@@") {
                in_hunk = true;
            } else if in_hunk {
                match line.as_bytes().first() {
                    Some(b'+') => added += 1,
                    Some(b'-') => deleted += 1,
                    _ => {}
                }
            } else if let Some(name) = line.strip_prefix("--- ") {
                old = super::unquote(name).strip_prefix("a/").map(String::from);
            } else if let Some(name) = line.strip_prefix("+++ ") {
                new = super::unquote(name).strip_prefix("b/").map(String::from);
            }
        }
        let shown = new
            .clone()
            .or_else(|| old.clone())
            .unwrap_or(path.to_string());
        commits.push(FileCommit {
            commit,
            orig_path: old.filter(|old| *old != shown),
            path: shown,
            added: Some(added),
            deleted: Some(deleted),
        });
    }
    commits
}

/// Lines `start` to `end` (from 1) of the working tree's `path`, as HEAD's
/// copy numbers them: what `git log -L` takes. Lines changed since HEAD
/// map to the HEAD lines they replaced; `None` when every one of them is
/// new since HEAD (or HEAD's copy is empty): they have no history yet.
pub fn head_lines(
    repo: impl AsTarget,
    path: &str,
    (start, end): (u32, u32),
) -> Result<Option<(u32, u32)>> {
    let target = repo.as_target();
    let in_head = run(target, &["show", &format!("HEAD:{path}")])?;
    let count = in_head.lines().count() as u32;
    if count == 0 {
        return Ok(None);
    }
    let diff = run(target, &["diff", "-U0", "--no-color", "HEAD", "--", path])?;
    let hunks = parse_hunks(&diff);
    let only_new = hunks.iter().any(|&(_, old_count, new_start, new_count)| {
        old_count == 0 && start >= new_start && end < new_start + new_count
    });
    if only_new {
        return Ok(None);
    }
    let first = map_line(&hunks, start, false).clamp(1, count);
    let last = map_line(&hunks, end, true).clamp(first, count);
    Ok(Some((first, last)))
}

/// The `-U0` hunks of a diff: `(old start, old count, new start, new
/// count)`, as `@@ -a,b +c,d @@` gives them.
fn parse_hunks(diff: &str) -> Vec<(u32, u32, u32, u32)> {
    let range = |part: &str| -> (u32, u32) {
        let mut numbers = part.splitn(2, ',');
        let start = numbers.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        let count = numbers.next().map_or(1, |n| n.parse().unwrap_or(0));
        (start, count)
    };
    diff.lines()
        .filter_map(|line| {
            let mut parts = line.strip_prefix("@@ ")?.split(' ');
            let (old_start, old_count) = range(parts.next()?.strip_prefix('-')?);
            let (new_start, new_count) = range(parts.next()?.strip_prefix('+')?);
            Some((old_start, old_count, new_start, new_count))
        })
        .collect()
}

/// Line `line` of the new side of `hunks` on the old side. A line the
/// hunks added maps to the old lines they replaced: the first of them for
/// a range's start, the last for its `end`.
fn map_line(hunks: &[(u32, u32, u32, u32)], line: u32, end: bool) -> u32 {
    let mut mapped = line;
    for &(old_start, old_count, new_start, new_count) in hunks {
        // Past a hunk of no lines on a side, that side resumes after
        // its start line.
        let old_end = if old_count == 0 {
            old_start + 1
        } else {
            old_start + old_count
        };
        let new_end = if new_count == 0 {
            new_start + 1
        } else {
            new_start + new_count
        };
        if line >= new_end {
            mapped = line - new_end + old_end;
        } else if new_count > 0 && line >= new_start {
            return match (old_count, end) {
                (0, false) => old_start + 1,
                (0, true) => old_start,
                (_, false) => old_start,
                (_, true) => old_start + old_count - 1,
            };
        } else {
            break;
        }
    }
    mapped
}

/// When HEAD's commit was made (Unix seconds); `None` before the first.
pub fn last_commit_time(repo: impl AsTarget) -> Result<Option<i64>> {
    let out = super::run_allowing(repo, &["log", "-1", "--format=%ct"], &[0, 128])?;
    Ok(out.trim().parse().ok())
}

/// The files `hash` changed, in git's order (a merge: against its first
/// parent).
pub fn commit_files(repo: impl AsTarget, hash: &str) -> Result<Vec<CommitFile>> {
    let target = repo.as_target();
    let show = |what: &str| {
        run(
            target,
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
pub(crate) fn parse_numstat(out: &str) -> Vec<(String, Option<u32>, Option<u32>)> {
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
    fn a_files_history_follows_renames() {
        let dir = repo();
        let root = dir.path();
        write(root, "old.txt", "one\ntwo\nthree\nfour\n");
        write(root, "other.txt", "x\n");
        commit_all(root, "add");
        write(root, "other.txt", "y\n");
        commit_all(root, "elsewhere");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::rename(root.join("old.txt"), root.join("src/new.txt")).unwrap();
        commit_all(root, "move");
        write(root, "src/new.txt", "one\ntwo\nthree\nfour\nfive\n");
        commit_all(root, "grow");

        let history = file_log(root, "src/new.txt", 0, 10).unwrap();
        assert_eq!(
            history
                .iter()
                .map(|c| (c.commit.subject.as_str(), c.path.as_str(), c.added))
                .collect::<Vec<_>>(),
            [
                ("grow", "src/new.txt", Some(1)),
                ("move", "src/new.txt", Some(0)),
                ("add", "old.txt", Some(4)),
            ]
        );
        assert_eq!(history[1].orig_path.as_deref(), Some("old.txt"));
        assert_eq!(
            file_log(root, "src/new.txt", 1, 1).unwrap()[0]
                .commit
                .subject,
            "move"
        );
    }

    #[test]
    fn a_lines_history_lists_only_the_commits_that_changed_them() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\ntwo\nthree\nfour\n");
        commit_all(root, "add");
        write(root, "a.txt", "one\nTWO\nthree\nfour\n");
        commit_all(root, "second line");
        write(root, "a.txt", "one\nTWO\nthree\nFOUR\n");
        commit_all(root, "fourth line");

        let second = line_log(root, "a.txt", (2, 2), 0, 10).unwrap();
        assert_eq!(
            second
                .iter()
                .map(|c| (c.commit.subject.as_str(), c.added, c.deleted))
                .collect::<Vec<_>>(),
            [("second line", Some(1), Some(1)), ("add", Some(1), Some(0))]
        );
        assert_eq!(second[0].path, "a.txt");
        let both = line_log(root, "a.txt", (2, 4), 0, 10).unwrap();
        assert_eq!(both.len(), 3);
        assert_eq!(
            line_log(root, "a.txt", (2, 4), 1, 1).unwrap()[0]
                .commit
                .subject,
            "second line"
        );
    }

    #[test]
    fn worktree_lines_map_to_heads() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "1\n2\n3\n4\n5\n6\n");
        commit_all(root, "add");
        // Unchanged: the same lines.
        assert_eq!(head_lines(root, "a.txt", (2, 3)).unwrap(), Some((2, 3)));
        // Two lines put in after line 1, line 5 taken out.
        write(root, "a.txt", "1\nx\ny\n2\n3\n4\n6\n");
        assert_eq!(head_lines(root, "a.txt", (4, 5)).unwrap(), Some((2, 3)));
        assert_eq!(head_lines(root, "a.txt", (7, 7)).unwrap(), Some((6, 6)));
        // New lines alone have no history yet.
        assert_eq!(head_lines(root, "a.txt", (2, 3)).unwrap(), None);
        assert_eq!(head_lines(root, "a.txt", (1, 3)).unwrap(), Some((1, 1)));
        // A file HEAD does not have.
        write(root, "b.txt", "new\n");
        assert!(head_lines(root, "b.txt", (1, 1)).is_err());
    }

    #[test]
    fn rename_paths_split_in_two() {
        assert_eq!(renamed("a.txt"), (None, "a.txt".into()));
        assert_eq!(renamed("a => b"), (Some("a".into()), "b".into()));
        assert_eq!(
            renamed("\"say \\\"hi\\\".txt\" => \"d/say \\\"hi\\\".txt\""),
            (Some("say \"hi\".txt".into()), "d/say \"hi\".txt".into())
        );
        assert_eq!(
            renamed("src/{a => b}/x.rs"),
            (Some("src/a/x.rs".into()), "src/b/x.rs".into())
        );
        assert_eq!(
            renamed("{ => src}/x.rs"),
            (Some("x.rs".into()), "src/x.rs".into())
        );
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
