//! Every function returns unified patch text, ready for `DiffFile::parse`.

use super::{AsTarget, Result, TargetRef, run, run_allowing};

/// How much unchanged text surrounds each change in a patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    /// Git's default of three lines.
    Hunks,
    /// Every line of the file, so the view can reveal any of it.
    WholeFile,
}

impl Context {
    pub(crate) fn flag(self) -> &'static str {
        match self {
            Self::Hunks => "--unified=3",
            // More lines than any file the app will show.
            Self::WholeFile => "--unified=100000000",
        }
    }
}

/// Worktree against the index.
pub fn unstaged(repo: impl AsTarget, path: &str, context: Context) -> Result<String> {
    run(repo, &["diff", context.flag(), "--", path])
}

/// Index against HEAD. A file staged as renamed names its old path too,
/// so the rename is found.
pub fn staged(
    repo: impl AsTarget,
    path: &str,
    orig_path: Option<&str>,
    context: Context,
) -> Result<String> {
    let mut args = vec!["diff", "--cached", "-M", context.flag(), "--"];
    args.extend(orig_path);
    args.push(path);
    run(repo, &args)
}

/// An untracked file, shown as entirely added.
pub fn untracked(repo: impl AsTarget, path: &str) -> Result<String> {
    let target = repo.as_target();
    let null = match target {
        TargetRef::Remote { machine, .. } if machine.os() == crate::machine::RemoteOs::Windows => {
            "NUL"
        }
        _ => "/dev/null",
    };
    run_allowing(target, &["diff", "--no-index", "--", null, path], &[0, 1])
}

/// What a commit changed in one file (a merge: against its first parent).
/// A renamed file names its old path too, so the rename is found.
pub fn commit_file(
    repo: impl AsTarget,
    hash: &str,
    path: &str,
    orig_path: Option<&str>,
    context: Context,
) -> Result<String> {
    let mut args = vec![
        "show",
        "--format=",
        "--patch",
        "-M",
        "--diff-merges=first-parent",
        context.flag(),
        hash,
        "--",
    ];
    args.extend(orig_path);
    args.push(path);
    run(repo, &args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::{commit_all, repo, write};

    #[test]
    fn splits_staged_from_unstaged() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "init");
        write(root, "a.txt", "two\n");
        run(root, &["add", "a.txt"]).unwrap();
        write(root, "a.txt", "three\n");

        let staged = staged(root, "a.txt", None, Context::Hunks).unwrap();
        assert!(staged.contains("-one") && staged.contains("+two"));
        let unstaged = unstaged(root, "a.txt", Context::Hunks).unwrap();
        assert!(unstaged.contains("-two") && unstaged.contains("+three"));
    }

    #[test]
    fn patches_name_files_as_a_and_b_whatever_the_users_prefixes() {
        let dir = repo();
        let root = dir.path();
        write(root, "a.txt", "one\n");
        commit_all(root, "init");
        write(root, "a.txt", "two\n");
        // `i/` and `w/`, or no prefix at all, in the user's own diffs.
        for (key, value) in [("diff.mnemonicPrefix", "true"), ("diff.noprefix", "true")] {
            run(root, &["config", key, value]).unwrap();
            let patch = unstaged(root, "a.txt", Context::Hunks).unwrap();
            assert!(
                patch.contains("--- a/a.txt\n+++ b/a.txt\n"),
                "{key}: {patch}"
            );
        }
    }

    #[test]
    fn a_staged_rename_is_a_rename() {
        let dir = repo();
        let root = dir.path();
        let text: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        write(root, "old.txt", &text);
        commit_all(root, "init");
        run(root, &["mv", "old.txt", "new.txt"]).unwrap();
        write(root, "new.txt", &text.replace("line 7\n", "line seven\n"));
        run(root, &["add", "new.txt"]).unwrap();

        let patch = staged(root, "new.txt", Some("old.txt"), Context::Hunks).unwrap();
        assert!(patch.contains("rename from old.txt"), "{patch}");
        assert!(!patch.contains("new file mode"), "{patch}");
        let changed: Vec<&str> = patch
            .lines()
            .filter(|line| {
                (line.starts_with('+') || line.starts_with('-'))
                    && !line.starts_with("+++")
                    && !line.starts_with("---")
            })
            .collect();
        assert_eq!(changed, ["-line 7", "+line seven"]);
    }

    #[test]
    fn untracked_file_is_all_additions() {
        let dir = repo();
        write(dir.path(), "new.txt", "hello\n");
        let patch = untracked(dir.path(), "new.txt").unwrap();
        assert!(patch.contains("new file mode"));
        assert!(patch.contains("+hello"));
    }

    #[test]
    fn commit_patch_covers_root_commit() {
        let dir = repo();
        write(dir.path(), "a.txt", "one\n");
        commit_all(dir.path(), "init");
        let patch = commit_file(dir.path(), "HEAD", "a.txt", None, Context::Hunks).unwrap();
        assert!(patch.contains("+one"));
    }

    #[test]
    fn whole_file_context_reaches_far_lines() {
        let dir = repo();
        let root = dir.path();
        let lines = |last: &str| {
            let mut text: String = (1..=40).map(|n| format!("line {n}\n")).collect();
            text.push_str(last);
            text
        };
        write(root, "a.txt", &lines("old\n"));
        commit_all(root, "init");
        write(root, "a.txt", &lines("new\n"));

        let hunks = unstaged(root, "a.txt", Context::Hunks).unwrap();
        assert!(!hunks.contains(" line 1\n"));
        let whole = unstaged(root, "a.txt", Context::WholeFile).unwrap();
        assert!(whole.contains(" line 1\n") && whole.contains("+new"));
    }
}
