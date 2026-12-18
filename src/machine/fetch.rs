//! Bringing a machine's commits here: `git fetch` straight from its copy
//! over ssh, no shared remote needed, into refs of their own,
//! `refs/machines/<machine>/<copy>/heads/<branch>` (and `…/HEAD`, which
//! a detached HEAD has too). `<copy>` tells apart the copies one machine
//! has of a repository. These refs are no branches of this repository:
//! the History's decorations, the branch lists and the Stats leave them
//! out, and [`remove_refs`] deletes them with their machine.
//!
//! Once fetched, a machine's commits are commits of this repository:
//! `crate::git::log` and `crate::git::diff` show them as any other.

use std::path::Path;
use std::time::Duration;

use super::command;
use super::quote::{ps_quote, sh_quote};
use super::ssh;
use super::{Machine, MachineError, RemoteOs, Result};
use crate::git::{self, Progress, log::Commit};

/// Where every ref fetched from machine `machine_id` lives.
pub fn machine_refs(machine_id: &str) -> String {
    format!("refs/machines/{machine_id}/")
}

/// Where the refs fetched from the copy at `path` on machine `machine_id`
/// live: under [`machine_refs`], in a folder named by a hash of `path`.
pub fn copy_refs(machine_id: &str, path: &str) -> String {
    // FNV-1a: stable across runs and builds, unlike std's hasher.
    let hash = path.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{}{:012x}/", machine_refs(machine_id), hash >> 16)
}

/// The ref of `branch` of the copy at `path` on `machine_id`, once fetched.
pub fn branch_ref(machine_id: &str, path: &str, branch: &str) -> String {
    format!("{}heads/{branch}", copy_refs(machine_id, path))
}

/// The ref of the HEAD of the copy at `path` on `machine_id`, once fetched.
pub fn head_ref(machine_id: &str, path: &str) -> String {
    format!("{}HEAD", copy_refs(machine_id, path))
}

/// The URL git fetches the copy at `path` on `machine` from. Unix:
/// `ssh://<target><path>`, git running ssh as [`ssh::git_ssh_command`] and
/// the machine's git by its path; git reads `%` and two hex digits in such
/// a URL as the byte they encode, so a `%` of the path's own is written
/// `%25`. Windows: git's `ext::` transport running ssh with a PowerShell
/// command that starts `git upload-pack`, since the command git would send
/// (`git-upload-pack '<path>'`) is quoted for a POSIX shell, which a
/// Windows machine has not.
pub fn fetch_url(machine: &Machine, path: &str) -> String {
    match machine.os() {
        RemoteOs::Unix => {
            let authority = machine.target.trim_start_matches("ssh://");
            let authority = authority.trim_end_matches('/');
            let path = if path.starts_with('/') {
                path.to_string()
            } else {
                format!("/{path}")
            };
            format!("ssh://{authority}{path}").replace('%', "%25")
        }
        RemoteOs::Windows => {
            let body = format!(
                "exit (G {} {})",
                command::ps_args(&["upload-pack", path]),
                ps_quote(path)
            );
            let mut words = ssh::command_words();
            words.push(machine.target.clone());
            words.push(command::windows_stream_script(machine, &[], &body));
            // ext:: splits on spaces; `% ` is a space and `%%` a percent
            // sign inside a word.
            let words: Vec<String> = words
                .iter()
                .map(|word| word.replace('%', "%%").replace(' ', "% "))
                .collect();
            format!("ext::{}", words.join(" "))
        }
    }
}

/// How long a fetch may go without a word from the machine before it is
/// stopped: git reports its progress every second while there is any.
const STALL: Duration = Duration::from_secs(300);

/// Fetches every branch, and HEAD, of the copy at `path` on `machine` into
/// [`copy_refs`], dropping the refs of branches it no longer has. No tags
/// come along, `FETCH_HEAD` (the last fetch from the remote, shown in the
/// repository list) is left alone, and submodules are not fetched. One
/// that hears nothing from the machine for a while is stopped.
/// Blocking: run on a background thread.
pub fn fetch(
    repo: &Path,
    machine: &Machine,
    path: &str,
    progress: impl FnMut(Progress),
) -> Result<()> {
    fetch_within(repo, machine, path, STALL, progress)
}

/// [`fetch`], stopped after `stall` without a word from the machine.
pub(crate) fn fetch_within(
    repo: &Path,
    machine: &Machine,
    path: &str,
    stall: Duration,
    mut progress: impl FnMut(Progress),
) -> Result<()> {
    ssh::check_target(&machine.target)?;
    let prefix = copy_refs(&machine.id, path);
    let heads = format!("+refs/heads/*:{prefix}heads/*");
    let head = format!("+HEAD:{prefix}HEAD");
    let url = fetch_url(machine, path);
    let upload_pack = format!(
        "{} upload-pack",
        sh_quote(machine.git.as_deref().unwrap_or("git"))
    );
    // git's messages in English, here and (as ssh passes the locale on)
    // there: they are read to tell what went wrong.
    let env = [
        ("GIT_SSH_COMMAND", ssh::git_ssh_command()),
        ("GIT_SSH_VARIANT", "ssh".to_string()),
        (command::MESSAGES[0].0, command::MESSAGES[0].1.to_string()),
    ];
    let run = |refspecs: &[&str], progress: &mut dyn FnMut(Progress)| {
        let mut args: Vec<&str> = Vec::new();
        if machine.os() == RemoteOs::Windows {
            args.extend(["-c", "protocol.ext.allow=always"]);
        }
        args.extend([
            "fetch",
            "--prune",
            "--no-tags",
            "--no-write-fetch-head",
            "--recurse-submodules=no",
            "-q",
            "--progress",
        ]);
        if machine.os() == RemoteOs::Unix {
            args.extend(["--upload-pack", &upload_pack]);
        }
        args.push(&url);
        args.extend(refspecs);
        let _slot = ssh::Slot::take(&machine.target);
        git::run_progress_with(repo, &args, &env, Some(stall), progress)
    };
    match run(&[&heads, &head], &mut progress) {
        // A copy without a commit has no HEAD to fetch.
        Err(err) if err.message.contains("couldn't find remote ref HEAD") => {
            run(&[&heads], &mut progress).map_err(fetch_error)
        }
        result => result.map_err(fetch_error),
    }
}

/// A failed fetch, classified as ssh's own failures are: git prints what
/// ssh said.
fn fetch_error(err: git::GitError) -> MachineError {
    let message = err.message;
    let mut kind = ssh::classify(Some(255), &message);
    if kind == super::ErrorKind::Other {
        kind = ssh::classify(Some(128), &message);
    }
    MachineError::new(kind, message)
}

/// How far two commits are apart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Divergence {
    /// Commits only `ours` has.
    pub ours: u32,
    /// Commits only `theirs` has.
    pub theirs: u32,
}

/// How far `theirs` (a ref of a machine's copy) and `ours` (`HEAD`, a
/// branch) are apart.
pub fn compare(repo: &Path, theirs: &str, ours: &str) -> Result<Divergence> {
    let out = git::run(
        repo,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{theirs}...{ours}"),
            "--",
        ],
    )?;
    let mut counts = out.split_whitespace().map(|n| n.parse().unwrap_or(0));
    Ok(Divergence {
        theirs: counts.next().unwrap_or(0),
        ours: counts.next().unwrap_or(0),
    })
}

/// Up to `limit` commits `theirs` has that `ours` lacks, newest first.
pub fn their_commits(repo: &Path, theirs: &str, ours: &str, limit: usize) -> Result<Vec<Commit>> {
    Ok(git::log::range(repo, theirs, ours, limit)?)
}

/// Up to `limit` commits `ours` has that `theirs` lacks, newest first.
pub fn our_commits(repo: &Path, theirs: &str, ours: &str, limit: usize) -> Result<Vec<Commit>> {
    Ok(git::log::range(repo, ours, theirs, limit)?)
}

/// Deletes the refs fetched from machine `machine_id`: all of them, or
/// only those of its copy at `path`. For a machine removed, or a copy
/// gone.
pub fn remove_refs(repo: &Path, machine_id: &str, path: Option<&str>) -> Result<()> {
    let prefix = match path {
        Some(path) => copy_refs(machine_id, path),
        None => machine_refs(machine_id),
    };
    let refs = git::run(repo, &["for-each-ref", "--format=%(refname)", &prefix])?;
    let commands: String = refs
        .lines()
        .filter(|name| !name.is_empty())
        .map(|name| format!("delete {name}\n"))
        .collect();
    if !commands.is_empty() {
        git::run_with_stdin(repo, &["update-ref", "--stdin"], &commands)?;
    }
    Ok(())
}

/// What pulling from a machine did, or why it did not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullOutcome {
    /// The machine had nothing this branch lacks; `ours` commits are here
    /// only (pushing on this side would bring them there).
    UpToDate { ours: u32 },
    /// The branch moved forward by `commits`.
    FastForwarded { commits: u32 },
    /// Both sides have commits the other lacks on `branch`, the branch
    /// both are on: fetched, nothing merged. Merging is
    /// `crate::git::merge::merge` with [`branch_ref`] of that branch.
    Diverged {
        branch: String,
        ours: u32,
        theirs: u32,
    },
    /// The machine's copy is on another branch than this one (`None`:
    /// HEAD is detached on that side): fetched, nothing merged.
    DifferentBranch {
        ours: Option<String>,
        theirs: Option<String>,
    },
}

/// Fetches the copy at `path` on `machine`, then fast-forwards this
/// repository's branch to the machine's when both are on the same branch
/// (`their_branch`, as the copy's last [`super::remote::status`] said) and
/// this side has nothing the machine lacks. Otherwise says why not; the
/// commits are fetched either way.
/// Blocking: run on a background thread.
pub fn pull(
    repo: &Path,
    machine: &Machine,
    path: &str,
    their_branch: Option<&str>,
    progress: impl FnMut(Progress),
) -> Result<PullOutcome> {
    let our_branch = current_branch(repo)?;
    fetch(repo, machine, path, progress)?;
    let (Some(ours), Some(theirs)) = (our_branch.as_deref(), their_branch) else {
        return Ok(PullOutcome::DifferentBranch {
            ours: our_branch,
            theirs: their_branch.map(str::to_string),
        });
    };
    if ours != theirs {
        return Ok(PullOutcome::DifferentBranch {
            ours: our_branch,
            theirs: Some(theirs.to_string()),
        });
    }
    let their_ref = branch_ref(&machine.id, path, theirs);
    if git::run(repo, &["rev-parse", "-q", "--verify", &their_ref]).is_err() {
        return Err(MachineError::other(format!(
            "{} no longer has the branch {theirs}",
            machine.name
        )));
    }
    let apart = compare(repo, &their_ref, "HEAD")?;
    if apart.theirs == 0 {
        return Ok(PullOutcome::UpToDate { ours: apart.ours });
    }
    if apart.ours > 0 {
        return Ok(PullOutcome::Diverged {
            branch: ours.to_string(),
            ours: apart.ours,
            theirs: apart.theirs,
        });
    }
    // The user may have switched branches here during the fetch.
    check_branch(repo, ours)?;
    git::run(repo, &["merge", "--ff-only", "-q", &their_ref])?;
    Ok(PullOutcome::FastForwarded {
        commits: apart.theirs,
    })
}

/// The branch checked out here, `None` when HEAD is detached.
pub fn current_branch(repo: &Path) -> Result<Option<String>> {
    let branch = git::run_allowing(repo, &["symbolic-ref", "-q", "--short", "HEAD"], &[0, 1])?;
    Ok(Some(branch.trim().to_string()).filter(|name| !name.is_empty()))
}

/// Fails unless `branch` is still the one checked out here: what was
/// fetched or asked for was for that branch.
pub fn check_branch(repo: &Path, branch: &str) -> Result<()> {
    if current_branch(repo)?.as_deref() == Some(branch) {
        return Ok(());
    }
    Err(MachineError::other(format!(
        "{branch} is no longer checked out here, so nothing was merged into it"
    )))
}

/// The PowerShell `fetch_url` runs on a Windows machine, for tests.
#[cfg(test)]
fn decoded_ext_script(url: &str) -> String {
    use base64::Engine as _;
    let last = url.rsplit(' ').next().unwrap();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(last)
        .unwrap();
    let units: Vec<u16> = bytes
        .chunks(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16(&units).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_have_refs_of_their_own() {
        let a = copy_refs("mac", "/Users/me/app");
        let b = copy_refs("mac", "/Users/me/app.worktrees/topic");
        assert!(a.starts_with("refs/machines/mac/") && a.ends_with('/'));
        assert_ne!(a, b);
        // The same every run.
        assert_eq!(a, copy_refs("mac", "/Users/me/app"));
        assert_eq!(
            branch_ref("mac", "/Users/me/app", "feature/x"),
            format!("{a}heads/feature/x")
        );
        // Valid ref names, whatever the path.
        let dir = crate::git::testing::repo();
        let name = branch_ref("pc", r"C:\Users\me\my app", "main");
        assert!(
            git::run(dir.path(), &["check-ref-format", &name]).is_ok(),
            "{name}"
        );
    }

    #[test]
    fn urls_for_each_system() {
        let mac = Machine::new("Mac", "me@mac", &[]);
        assert_eq!(
            fetch_url(&mac, "/Users/me/my app"),
            "ssh://me@mac/Users/me/my app"
        );
        let port = Machine::new("Box", "ssh://me@box:2222/", &[]);
        assert_eq!(fetch_url(&port, "/srv/app"), "ssh://me@box:2222/srv/app");
        // git decodes `%41` in such a URL: a percent sign of the path's own
        // is written so that it reads back as one.
        assert_eq!(
            fetch_url(&mac, "/Users/me/100%41"),
            "ssh://me@mac/Users/me/100%2541"
        );

        let pc = Machine {
            os: Some(RemoteOs::Windows),
            git: Some(r"C:\Program Files\Git\cmd\git.exe".into()),
            ..Machine::new("PC", "me@pc", &[])
        };
        let url = fetch_url(&pc, r"C:\Users\me\my app");
        assert!(url.starts_with("ext::"), "{url}");
        // Spaces inside a word are escaped; the words themselves split.
        assert!(url.contains(" me@pc powershell% -NoLogo% "), "{url}");
        let script = decoded_ext_script(&url);
        assert!(
            script.ends_with(r#"upload-pack "C:\Users\me\my app"' 'C:\Users\me\my app')"#),
            "{script}"
        );
    }
}
