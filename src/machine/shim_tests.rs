//! The machine calls end to end, against "machines" that are folders here,
//! reached through the ssh shim ([`super::testing`]), which runs each
//! command as a login shell would after ssh joined it into one string.

use std::path::{Path, PathBuf};

use super::fetch::{self, PullOutcome};
use super::remote::{self, Change};
use super::testing;
use super::{ErrorKind, Machine, RemoteOs};
use crate::git::diff::{self, Context};
use crate::git::merge::{self, Operation};
use crate::git::status::ChangeKind;
use crate::git::testing::{commit_all, repo, write};
use crate::git::{self, run};

/// A folder name a careless quote would break on.
const AWKWARD: &str = "my 'copy' $HOME [1] ü";

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// A bare repository with one commit on `main`, as a shared remote.
fn origin() -> tempfile::TempDir {
    let origin = tempfile::tempdir().unwrap();
    run(origin.path(), &["init", "-q", "--bare", "-b", "main"]).unwrap();
    let seed = repo();
    write(seed.path(), "readme.md", "hello\n");
    commit_all(seed.path(), "first");
    run(seed.path(), &["push", "-q", &text(origin.path()), "main"]).unwrap();
    origin
}

/// A clone of `url` at `dest`, with an identity to commit as.
fn clone(url: &Path, dest: &Path) {
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    run(
        dest.parent().unwrap(),
        &["clone", "-q", &text(url), &text(dest)],
    )
    .unwrap();
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(dest, &["config", key, value]).unwrap();
    }
}

fn head(repo: &Path) -> String {
    run(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string()
}

#[test]
fn connecting_learns_the_system_its_git_and_home() {
    let machine = testing::machine(&[]);
    assert_eq!(machine.os, Some(RemoteOs::Unix));
    let git = machine.git.clone().unwrap();
    assert!(git.starts_with('/'), "{git}");
    let probe = remote::connect(&machine).unwrap();
    assert!(
        probe
            .git_version
            .as_deref()
            .unwrap()
            .starts_with("git version"),
        "{probe:?}"
    );
    assert_eq!(
        Some(probe.home.as_str()),
        std::env::var("HOME").ok().as_deref()
    );
    assert!(!probe.system.is_empty());
}

#[test]
fn failures_say_what_kind_they_are() {
    testing::install_shim();
    for (target, kind) in [
        ("offline-box", ErrorKind::Offline),
        ("denied-box", ErrorKind::Auth),
        ("changed-box", ErrorKind::HostKey),
        ("unknown-box", ErrorKind::HostKey),
    ] {
        let machine = Machine::new("x", target, &[]);
        let err = remote::connect(&machine).unwrap_err();
        assert_eq!(err.kind, kind, "{target}: {err}");
        assert_eq!(remote::status(&machine, "/x").unwrap_err().kind, kind);
    }
    let dir = tempfile::tempdir().unwrap();
    let machine = testing::machine(&[]);
    // A copy gone, or a folder that is no repository: look again.
    let gone = remote::status(&machine, &text(&dir.path().join("gone"))).unwrap_err();
    assert_eq!(gone.kind, ErrorKind::NoRepository, "{gone}");
    let plain = remote::status(&machine, &text(dir.path())).unwrap_err();
    assert_eq!(plain.kind, ErrorKind::NoRepository, "{plain}");
    assert!(plain.message.contains("not a git repository"), "{plain}");
    let gone_diff = remote::diff(
        &machine,
        &text(&dir.path().join("gone")),
        "x",
        Change::Unstaged,
        Context::Hunks,
    )
    .unwrap_err();
    assert_eq!(gone_diff.kind, ErrorKind::NoRepository, "{gone_diff}");
    // git uninstalled since connecting.
    let moved = Machine {
        git: Some("/nonexistent/bin/git".into()),
        ..machine
    };
    let missing = remote::status(&moved, &text(dir.path())).unwrap_err();
    assert_eq!(missing.kind, ErrorKind::GitMissing, "{missing}");
    let missing = remote::diff(
        &moved,
        &text(dir.path()),
        "x",
        Change::Unstaged,
        Context::Hunks,
    )
    .unwrap_err();
    assert_eq!(missing.kind, ErrorKind::GitMissing, "{missing}");
}

#[test]
fn finds_a_repositorys_copies_by_url_or_first_commit() {
    let origin = origin();
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    clone(origin.path(), &root.join("code/app"));
    clone(origin.path(), &root.join(format!("code/{AWKWARD}")));
    // Not looked in: inside a repository, hidden, too deep, or heavy.
    clone(origin.path(), &root.join("code/app/inner"));
    for skipped in [".hidden/app", "a/b/c/app", "node_modules/app"] {
        clone(origin.path(), &root.join(skipped));
    }
    let notes = root.join("notes");
    std::fs::create_dir(&notes).unwrap();
    run(&notes, &["init", "-q", "-b", "main"]).unwrap();
    run(&notes, &["config", "user.name", "T"]).unwrap();
    run(&notes, &["config", "user.email", "t@example.com"]).unwrap();
    write(&notes, "n.md", "n\n");
    run(&notes, &["add", "-A"]).unwrap();
    run(&notes, &["commit", "-q", "-m", "notes"]).unwrap();

    let machine = testing::machine(&[root]);
    let found = remote::find_repos(&machine).unwrap().repos;
    let mut paths: Vec<String> = found.iter().map(|repo| repo.path.clone()).collect();
    paths.sort();
    let expected = |rel: &str| text(&root.join(rel));
    assert_eq!(
        paths,
        [
            expected("code/app"),
            expected(&format!("code/{AWKWARD}")),
            expected("notes")
        ]
    );
    let app = found
        .iter()
        .find(|repo| repo.path == expected("code/app"))
        .unwrap();
    assert_eq!(app.urls, [text(origin.path())]);
    assert_eq!(app.roots.len(), 1);

    // A clone here of the same remote matches both copies by URL.
    let here = tempfile::tempdir().unwrap();
    let local = here.path().join("app");
    clone(origin.path(), &local);
    let identity = remote::identity(&local).unwrap();
    let mut matched: Vec<&str> = remote::matching(&identity, &found)
        .iter()
        .map(|repo| repo.path.as_str())
        .collect();
    matched.sort();
    assert_eq!(
        matched,
        [expected("code/app"), expected(&format!("code/{AWKWARD}"))]
    );
    // A repository with no remote in common matches by its first commit.
    let copy = here.path().join("notes-copy");
    clone(&notes, &copy);
    run(&copy, &["remote", "remove", "origin"]).unwrap();
    let identity = remote::identity(&copy).unwrap();
    assert!(identity.urls.is_empty());
    let matched = remote::matching(&identity, &found);
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].path, expected("notes"));
}

#[test]
fn status_of_a_copy_with_awkward_names() {
    let origin = origin();
    let root = tempfile::tempdir().unwrap();
    let copy = root.path().join(AWKWARD);
    clone(origin.path(), &copy);
    write(&copy, "say \"hi\".txt", "one\n");
    write(&copy, "a1.log", "one\n");
    write(&copy, "a[1].log", "one\n");
    commit_all(&copy, "Add files");
    write(&copy, "say \"hi\".txt", "two\n");
    write(&copy, "it's.txt", "new\n");
    run(&copy, &["add", "--", "it's.txt"]).unwrap();
    for name in ["$HOME.txt", "ünï 日本.txt", "with space/inner file.txt"] {
        write(&copy, name, "untracked\n");
    }

    let machine = testing::machine(&[]);
    let status = remote::status(&machine, &text(&copy)).unwrap();
    assert_eq!(status.status.branch.as_deref(), Some("main"));
    assert_eq!(status.status.head, Some(head(&copy)));
    assert_eq!(status.status.upstream.as_deref(), Some("origin/main"));
    assert_eq!((status.status.ahead, status.status.behind), (1, 0));
    assert_eq!(status.subject.as_deref(), Some("Add files"));
    assert_eq!(status.operation, None);
    let kind = |path: &str| {
        let entry = status
            .status
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .unwrap_or_else(|| panic!("{path}: {:?}", status.status.entries));
        (entry.staged, entry.unstaged)
    };
    assert_eq!(kind("say \"hi\".txt"), (None, Some(ChangeKind::Modified)));
    assert_eq!(kind("it's.txt"), (Some(ChangeKind::Added), None));
    for name in ["$HOME.txt", "ünï 日本.txt", "with space/inner file.txt"] {
        assert_eq!(kind(name), (None, Some(ChangeKind::Untracked)));
    }
    assert_eq!(status.status.entries.len(), 5);
    // What git here says of the same folder.
    assert_eq!(status.status, crate::git::status::status(&copy).unwrap());

    // A merge left in progress (git's own marker of one).
    let merge_head = merge::git_dir(&copy).join("MERGE_HEAD");
    std::fs::write(&merge_head, format!("{}\n", head(&copy))).unwrap();
    let merging = remote::status(&machine, &text(&copy)).unwrap();
    assert_eq!(merging.operation, Some(Operation::Merge));
    std::fs::remove_file(merge_head).unwrap();

    // A login shell that greets first changes nothing.
    let chatty = Machine {
        target: "chatty-host".into(),
        ..machine.clone()
    };
    assert_eq!(remote::status(&chatty, &text(&copy)).unwrap(), status);
    assert_eq!(remote::connect(&chatty).unwrap().os, RemoteOs::Unix);
    assert_eq!(
        remote::diff(
            &chatty,
            &text(&copy),
            "say \"hi\".txt",
            Change::Unstaged,
            Context::Hunks
        )
        .unwrap(),
        diff::unstaged(&copy, "say \"hi\".txt", Context::Hunks).unwrap()
    );

    // Detached, and a copy without a commit.
    run(&copy, &["switch", "-q", "--detach", "HEAD"]).unwrap();
    let detached = remote::status(&machine, &text(&copy)).unwrap();
    assert!(detached.status.detached && detached.status.branch.is_none());
    let empty = root.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    run(&empty, &["init", "-q", "-b", "trunk"]).unwrap();
    let empty = remote::status(&machine, &text(&empty)).unwrap();
    assert_eq!(empty.status.branch.as_deref(), Some("trunk"));
    assert_eq!((empty.status.head, empty.subject), (None, None));
}

#[test]
fn uncommitted_diffs_are_the_ones_git_gives_here() {
    let dir = repo();
    let copy = dir.path().join(AWKWARD);
    std::fs::create_dir(&copy).unwrap();
    run(&copy, &["init", "-q", "-b", "main"]).unwrap();
    run(&copy, &["config", "user.name", "T"]).unwrap();
    run(&copy, &["config", "user.email", "t@example.com"]).unwrap();
    write(&copy, "a1.log", "one\n");
    write(&copy, "a[1].log", "one\n");
    write(&copy, "it's \"x\".txt", "one\n");
    run(&copy, &["add", "-A"]).unwrap();
    run(&copy, &["commit", "-q", "-m", "init"]).unwrap();
    write(&copy, "a1.log", "two\n");
    write(&copy, "a[1].log", "two\n");
    write(&copy, "it's \"x\".txt", "staged\n");
    run(&copy, &["add", "--", "it's \"x\".txt"]).unwrap();
    write(&copy, "it's \"x\".txt", "unstaged\n");
    write(&copy, "new $file ü.txt", "fresh\n");
    run(&copy, &["mv", "a1.log", "renamed.log"]).unwrap();

    let machine = testing::machine(&[]);
    let path = text(&copy);
    let remote = |file: &str, change: Change<'_>| {
        remote::diff(&machine, &path, file, change, Context::Hunks).unwrap()
    };
    // `a[1].log` is that file, not a pattern that takes `a1.log` too.
    let literal = remote("a[1].log", Change::Unstaged);
    assert_eq!(
        literal,
        diff::unstaged(&copy, "a[1].log", Context::Hunks).unwrap()
    );
    assert!(
        literal.contains("+++ b/a[1].log") && !literal.contains("a1.log"),
        "{literal}"
    );
    assert_eq!(
        remote("it's \"x\".txt", Change::Unstaged),
        diff::unstaged(&copy, "it's \"x\".txt", Context::Hunks).unwrap()
    );
    let staged = remote("it's \"x\".txt", Change::Staged { orig_path: None });
    assert!(staged.contains("+staged"), "{staged}");
    assert_eq!(
        staged,
        diff::staged(&copy, "it's \"x\".txt", None, Context::Hunks).unwrap()
    );
    assert_eq!(
        remote(
            "renamed.log",
            Change::Staged {
                orig_path: Some("a1.log")
            }
        ),
        diff::staged(&copy, "renamed.log", Some("a1.log"), Context::Hunks).unwrap()
    );
    let untracked = remote("new $file ü.txt", Change::Untracked);
    assert!(untracked.contains("+fresh"), "{untracked}");
    assert_eq!(
        untracked,
        diff::untracked(&copy, "new $file ü.txt").unwrap()
    );
    // Every line, when the whole file is asked for.
    let whole = remote::diff(
        &machine,
        &path,
        "a[1].log",
        Change::Unstaged,
        Context::WholeFile,
    )
    .unwrap();
    assert_eq!(
        whole,
        diff::unstaged(&copy, "a[1].log", Context::WholeFile).unwrap()
    );
}

/// A repository here and a copy on the "machine", clones of one origin.
/// Bind `_dirs` (not `..`) where it is taken apart: the folders go with it.
struct Pair {
    origin: tempfile::TempDir,
    _dirs: tempfile::TempDir,
    here: PathBuf,
    there: PathBuf,
    machine: Machine,
}

fn pair() -> Pair {
    let origin = origin();
    let dirs = tempfile::tempdir().unwrap();
    let here = dirs.path().join("here");
    let there = dirs.path().join("machine").join(AWKWARD);
    clone(origin.path(), &here);
    clone(origin.path(), &there);
    let machine = testing::machine(&[]);
    Pair {
        origin,
        _dirs: dirs,
        here,
        there,
        machine,
    }
}

#[test]
fn fetched_commits_compare_and_stay_out_of_branches_and_history() {
    let Pair {
        here,
        there,
        machine,
        _dirs,
        ..
    } = pair();
    write(&there, "b.txt", "b\n");
    commit_all(&there, "Second");
    write(&there, "c.txt", "c\n");
    commit_all(&there, "Third");
    run(&there, &["branch", "topic"]).unwrap();
    let path = text(&there);

    let mut steps = 0;
    fetch::fetch(&here, &machine, &path, |_| steps += 1).unwrap();
    let theirs = fetch::branch_ref(&machine.id, &path, "main");
    assert_eq!(
        run(&here, &["rev-parse", &theirs]).unwrap().trim(),
        head(&there)
    );
    assert_eq!(
        run(&here, &["rev-parse", &fetch::head_ref(&machine.id, &path)])
            .unwrap()
            .trim(),
        head(&there)
    );
    let apart = fetch::compare(&here, &theirs, "HEAD").unwrap();
    assert_eq!((apart.theirs, apart.ours), (2, 0));
    let subjects: Vec<String> = fetch::their_commits(&here, &theirs, "HEAD", 10)
        .unwrap()
        .into_iter()
        .map(|commit| commit.subject)
        .collect();
    assert_eq!(subjects, ["Third", "Second"]);
    assert!(
        fetch::our_commits(&here, &theirs, "HEAD", 10)
            .unwrap()
            .is_empty()
    );
    // Their commits read as any other: files and diffs.
    let files = git::log::commit_files(&here, &head(&there)).unwrap();
    assert_eq!(files[0].path, "c.txt");

    // No tags, no FETCH_HEAD, no branches; no decorations even where the
    // user's config asks for every ref.
    assert!(!merge::git_dir(&here).join("FETCH_HEAD").exists());
    run(&here, &["config", "log.initialDecorationSet", "all"]).unwrap();
    let theirs_commit = git::log::commit(&here, &head(&there)).unwrap().unwrap();
    assert!(theirs_commit.refs.is_empty(), "{:?}", theirs_commit.refs);
    run(&here, &["update-ref", "refs/heads/side", &head(&there)]).unwrap();
    let decorated = git::log::commit(&here, &head(&there)).unwrap().unwrap();
    assert_eq!(decorated.refs, ["side"]);
    let mut branches: Vec<String> = git::branch::list(&here)
        .unwrap()
        .into_iter()
        .map(|branch| branch.name)
        .collect();
    // In the order the user's `branch.sort` gives.
    branches.sort();
    assert_eq!(branches, ["main", "side"]);

    // A branch deleted there goes here at the next fetch.
    run(&there, &["branch", "-q", "-D", "topic"]).unwrap();
    let topic = fetch::branch_ref(&machine.id, &path, "topic");
    assert!(run(&here, &["rev-parse", "-q", "--verify", &topic]).is_ok());
    fetch::fetch(&here, &machine, &path, |_| {}).unwrap();
    assert!(run(&here, &["rev-parse", "-q", "--verify", &topic]).is_err());

    // Removing the machine removes its refs, and only its own.
    run(
        &here,
        &["update-ref", "refs/machines/other/x/heads/main", "HEAD"],
    )
    .unwrap();
    fetch::remove_refs(&here, &machine.id, None).unwrap();
    let left = run(
        &here,
        &["for-each-ref", "--format=%(refname)", "refs/machines/"],
    )
    .unwrap();
    assert_eq!(left.trim(), "refs/machines/other/x/heads/main");
}

#[test]
fn fetching_from_a_machine_that_cannot_be_reached_says_so() {
    let Pair {
        here, there, _dirs, ..
    } = pair();
    let offline = Machine::new("Gone", "offline-box", &[]);
    let err = fetch::fetch(&here, &offline, &text(&there), |_| {}).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Offline, "{err}");
    let machine = testing::machine(&[]);
    let err = fetch::fetch(&here, &machine, "/nonexistent/repo", |_| {}).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NoRepository, "{err}");
    // A copy with no commit yet has no HEAD, and nothing to fetch.
    let empty = there.parent().unwrap().join("empty");
    std::fs::create_dir(&empty).unwrap();
    run(&empty, &["init", "-q"]).unwrap();
    fetch::fetch(&here, &machine, &text(&empty), |_| {}).unwrap();
}

#[test]
fn pulling_fast_forwards_or_says_why_not() {
    let Pair {
        here,
        there,
        machine,
        _dirs,
        ..
    } = pair();
    let path = text(&there);
    write(&there, "b.txt", "b\n");
    commit_all(&there, "Second");
    write(&there, "c.txt", "c\n");
    commit_all(&there, "Third");

    let pulled = fetch::pull(&here, &machine, &path, Some("main"), |_| {}).unwrap();
    assert_eq!(pulled, PullOutcome::FastForwarded { commits: 2 });
    assert_eq!(head(&here), head(&there));
    assert_eq!(std::fs::read_to_string(here.join("c.txt")).unwrap(), "c\n");
    let again = fetch::pull(&here, &machine, &path, Some("main"), |_| {}).unwrap();
    assert_eq!(again, PullOutcome::UpToDate { ours: 0 });

    // Both sides move on: fetched, nothing merged, until asked.
    write(&here, "here.txt", "here\n");
    commit_all(&here, "Here");
    write(&there, "there.txt", "there\n");
    commit_all(&there, "There");
    let before = head(&here);
    let diverged = fetch::pull(&here, &machine, &path, Some("main"), |_| {}).unwrap();
    assert_eq!(
        diverged,
        PullOutcome::Diverged {
            branch: "main".into(),
            ours: 1,
            theirs: 1
        }
    );
    assert_eq!(head(&here), before);
    let theirs = fetch::branch_ref(&machine.id, &path, "main");
    assert_eq!(
        merge::merge(&here, &theirs).unwrap(),
        merge::Outcome::Merged
    );
    assert!(here.join("there.txt").exists());
    let ahead = fetch::pull(&here, &machine, &path, Some("main"), |_| {}).unwrap();
    assert_eq!(ahead, PullOutcome::UpToDate { ours: 2 });

    // Another branch there, or a detached HEAD: fetched, not merged.
    run(&there, &["switch", "-q", "-c", "topic"]).unwrap();
    let other = fetch::pull(&here, &machine, &path, Some("topic"), |_| {}).unwrap();
    assert_eq!(
        other,
        PullOutcome::DifferentBranch {
            ours: Some("main".into()),
            theirs: Some("topic".into())
        }
    );
    assert!(
        run(
            &here,
            &[
                "rev-parse",
                "-q",
                "--verify",
                &fetch::branch_ref(&machine.id, &path, "topic")
            ]
        )
        .is_ok()
    );
    let detached = fetch::pull(&here, &machine, &path, None, |_| {}).unwrap();
    assert_eq!(
        detached,
        PullOutcome::DifferentBranch {
            ours: Some("main".into()),
            theirs: None
        }
    );
    // A branch the machine no longer has is an error, not a silent no-op.
    run(&here, &["switch", "-q", "-c", "gone"]).unwrap();
    let err = fetch::pull(&here, &machine, &path, Some("gone"), |_| {}).unwrap_err();
    assert!(err.message.contains("no longer has"), "{err}");
}

#[test]
fn pushing_on_a_machine_then_pulling_here() {
    let Pair {
        origin,
        here,
        there,
        machine,
        _dirs,
    } = pair();
    let path = text(&there);
    write(&there, "b.txt", "b\n");
    commit_all(&there, "From the machine");
    remote::push(&machine, &path).unwrap();
    assert_eq!(
        run(origin.path(), &["rev-parse", "main"]).unwrap().trim(),
        head(&there)
    );
    git::sync::pull(&here, |_| {}).unwrap();
    assert_eq!(head(&here), head(&there));

    // A branch tracking nothing is published, and tracks it from then on.
    run(&there, &["switch", "-q", "-c", "feature"]).unwrap();
    write(&there, "f.txt", "f\n");
    commit_all(&there, "Feature");
    remote::push(&machine, &path).unwrap();
    assert_eq!(
        run(origin.path(), &["rev-parse", "feature"])
            .unwrap()
            .trim(),
        head(&there)
    );
    let status = remote::status(&machine, &path).unwrap();
    assert_eq!(status.status.upstream.as_deref(), Some("origin/feature"));

    // The remote has moved on: git's refusal, as git words it.
    run(&there, &["switch", "-q", "main"]).unwrap();
    write(&here, "here.txt", "here\n");
    commit_all(&here, "From here");
    run(&here, &["push", "-q"]).unwrap();
    write(&there, "there.txt", "there\n");
    commit_all(&there, "Also there");
    let rejected = remote::push(&machine, &path).unwrap_err();
    assert_eq!(rejected.kind, ErrorKind::Other);
    assert!(rejected.message.contains("rejected"), "{rejected}");

    // Detached: nothing to push.
    run(&there, &["switch", "-q", "--detach", "HEAD"]).unwrap();
    let detached = remote::push(&machine, &path).unwrap_err();
    assert!(detached.message.contains("detached"), "{detached}");
}

#[test]
fn a_fetch_that_hears_nothing_is_stopped() {
    let Pair {
        here, there, _dirs, ..
    } = pair();
    // A machine whose git hangs, as one waiting on a dead network mount.
    let bin = tempfile::tempdir().unwrap();
    let hanging = bin.path().join("git");
    std::fs::write(&hanging, "#!/bin/sh\nsleep 60\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hanging, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let machine = Machine {
        git: Some(text(&hanging)),
        ..testing::machine(&[])
    };
    let started = std::time::Instant::now();
    let err = fetch::fetch_within(
        &here,
        &machine,
        &text(&there),
        std::time::Duration::from_secs(1),
        |_| {},
    )
    .unwrap_err();
    assert!(err.message.contains("Nothing came for 1 second"), "{err}");
    // Stopped with what it started, which held git's stderr open.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_copy_whose_path_has_a_percent_sign_fetches() {
    let Pair {
        here,
        there,
        machine,
        _dirs,
        ..
    } = pair();
    // git would read `%41` in its URL as `A`.
    let odd = there.parent().unwrap().join("100%41 done");
    std::fs::rename(&there, &odd).unwrap();
    write(&odd, "b.txt", "b\n");
    commit_all(&odd, "Second");
    let path = text(&odd);
    fetch::fetch(&here, &machine, &path, |_| {}).unwrap();
    assert_eq!(
        run(&here, &["rev-parse", &fetch::head_ref(&machine.id, &path)])
            .unwrap()
            .trim(),
        head(&odd)
    );
}

#[test]
fn merging_waits_for_the_branch_it_was_asked_for() {
    let Pair { here, _dirs, .. } = pair();
    assert!(fetch::check_branch(&here, "main").is_ok());
    run(&here, &["switch", "-q", "-c", "elsewhere"]).unwrap();
    let err = fetch::check_branch(&here, "main").unwrap_err();
    assert!(err.message.contains("no longer checked out"), "{err}");
    run(&here, &["switch", "-q", "--detach", "HEAD"]).unwrap();
    assert!(fetch::check_branch(&here, "main").is_err());
}

#[test]
fn load_repo_reads_status_branches_remotes_worktrees_in_one_call() {
    let Pair {
        there,
        machine,
        _dirs,
        ..
    } = pair();
    run(&there, &["branch", "topic"]).unwrap();
    let wt = there.parent().unwrap().join("linked-wt");
    run(
        &there,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch",
            wt.to_str().unwrap(),
        ],
    )
    .unwrap();
    write(&there, "a.txt", "modified\n");
    write(&there, "staged.txt", "staged\n");
    run(&there, &["add", "staged.txt"]).unwrap();
    write(&there, "untracked.txt", "fresh\n");

    let loaded = remote::load_repo(&machine, &text(&there), "app".into()).unwrap();
    assert_eq!(loaded.name, "app");
    assert_eq!(loaded.status.branch.as_deref(), Some("main"));
    assert_eq!(loaded.status.entries.len(), 3);
    assert!(loaded.branches.iter().any(|b| b.name == "topic"));
    assert!(loaded.branches.iter().any(|b| b.name == "wt-branch"));
    assert!(loaded.remotes.iter().any(|r| r.name == "origin"));
    assert_eq!(loaded.worktrees.len(), 2);
    assert!(loaded.last_commit_time.is_some());
}

#[test]
fn remote_filesystem_and_search_ops_round_trip() {
    let dir = repo();
    let copy = dir.path().join("project");
    std::fs::create_dir(&copy).unwrap();
    run(&copy, &["init", "-q", "-b", "main"]).unwrap();
    run(&copy, &["config", "user.name", "T"]).unwrap();
    run(&copy, &["config", "user.email", "t@example.com"]).unwrap();
    std::fs::create_dir(copy.join("sub")).unwrap();
    write(&copy, "sub/hello.txt", "alpha needle beta\nsecond line\n");
    run(&copy, &["add", "-A"]).unwrap();
    run(&copy, &["commit", "-q", "-m", "init"]).unwrap();
    write(&copy, "extra.txt", "untracked needle here\n");

    let machine = testing::machine(&[]);
    let root = text(&copy);

    let entries = remote::read_dir(&machine, &root).unwrap();
    assert!(entries.iter().any(|e| e.name == "sub" && e.is_dir));
    assert!(entries.iter().any(|e| e.name == "extra.txt" && !e.is_dir));
    assert!(!entries.iter().any(|e| e.name == ".git"));

    let file_path = text(&copy.join("sub/hello.txt"));
    let body = remote::read_text(&machine, &file_path, 1024 * 1024).unwrap();
    assert_eq!(body, "alpha needle beta\nsecond line\n");

    remote::write_file(&machine, &file_path, b"updated 'quoted' $value\nline 2\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(copy.join("sub/hello.txt")).unwrap(),
        "updated 'quoted' $value\nline 2\n"
    );

    let found =
        remote::search_repo(&machine, &root, "needle", crate::search::Options::default()).unwrap();
    assert!(
        found
            .files
            .iter()
            .any(|g| g.rel == "extra.txt" && g.lines.len() == 1),
        "{found:?}"
    );
    let by_name =
        remote::search_repo(&machine, &root, "hello", crate::search::Options::default()).unwrap();
    assert!(
        by_name.names.iter().any(|n| n.rel == "sub/hello.txt"),
        "{by_name:?}"
    );

    let extra_path = text(&copy.join("extra.txt"));
    remote::delete_paths(&machine, &[extra_path]).unwrap();
    assert!(!copy.join("extra.txt").exists());
}

#[test]
fn git_target_remote_operations_work_across_modules() {
    let Pair {
        origin: _origin,
        there,
        machine,
        _dirs,
        ..
    } = pair();
    let target = crate::git::Target::remote(machine.clone(), text(&there));

    // Create & switch branch remotely.
    crate::git::branch::create(&target, "feature", None).unwrap();
    assert_eq!(
        crate::git::status::status(&target)
            .unwrap()
            .branch
            .as_deref(),
        Some("feature")
    );

    // Stage and commit via stdin remotely.
    write(&there, "remote.txt", "line one\nline two\n");
    crate::git::run(&target, &["add", "remote.txt"]).unwrap();
    crate::git::commit::commit(&target, "Remote commit\n\nwith body", false).unwrap();

    // Blame and streaming stats remotely.
    let blame = crate::git::blame::blame(&target, "remote.txt", None).unwrap();
    assert_eq!(blame.lines.len(), 2);
    assert_eq!(blame.commits[blame.lines[0] as usize].author, "Test");

    let stats_history = crate::git::stats::load(&target).unwrap();
    assert!(stats_history.commits.len() >= 2);

    // Push with progress streaming remotely.
    let mut progress_seen = false;
    crate::git::sync::push(
        &target,
        "feature",
        crate::git::sync::Upstream::Publish { remote: "origin" },
        |_| progress_seen = true,
    )
    .unwrap();
    assert!(
        run(
            &there,
            &["rev-parse", "-q", "--verify", "refs/remotes/origin/feature"]
        )
        .is_ok()
    );
    let _ = progress_seen;
}

#[test]
fn a_new_host_key_is_read_without_being_trusted() {
    testing::install_shim();
    let new = remote::connect(&Machine::new("x", "unknown-box", &[])).unwrap_err();
    assert!(!super::access::host_key_changed(&new), "{new}");
    let changed = remote::connect(&Machine::new("x", "changed-box", &[])).unwrap_err();
    assert!(super::access::host_key_changed(&changed), "{changed}");
    let key = super::access::read_host_key("unknown-box").unwrap();
    assert_eq!(
        key.prints,
        vec![(
            "ED25519".to_string(),
            "SHA256:ClR3/ysziNdI4YCLfySKgvbXNVyN3px94QVm8KScc4g".to_string()
        )]
    );
    // Unreachable: why, not an empty key.
    let err = super::access::read_host_key("offline-box").unwrap_err();
    assert_eq!(err.kind, ErrorKind::Offline, "{err}");
}
