//! Thin wrapper over the system `git` binary. Blocking and free of GPUI
//! types: callers run these on a background executor.

pub mod blame;
pub mod branch;
pub mod commit;
pub mod diff;
pub mod log;
pub mod merge;
pub mod remote;
pub mod stats;
pub mod status;
pub mod sync;
pub mod tag;
pub mod uncommitted;
pub mod worktree;

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where a git repository lives: a local folder, or a copy on another
/// machine reached over SSH.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    Local(PathBuf),
    Remote {
        machine: crate::machine::Machine,
        path: String,
    },
}

impl Target {
    pub fn local(path: impl Into<PathBuf>) -> Self {
        Self::Local(path.into())
    }

    pub fn remote(machine: crate::machine::Machine, path: impl Into<String>) -> Self {
        Self::Remote {
            machine,
            path: path.into(),
        }
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    pub fn local_path(&self) -> Option<&Path> {
        match self {
            Self::Local(path) => Some(path.as_path()),
            Self::Remote { .. } => None,
        }
    }

    pub fn remote_machine(&self) -> Option<&crate::machine::Machine> {
        match self {
            Self::Local(_) => None,
            Self::Remote { machine, .. } => Some(machine),
        }
    }

    pub fn remote_path(&self) -> Option<&str> {
        match self {
            Self::Local(_) => None,
            Self::Remote { path, .. } => Some(path.as_str()),
        }
    }

    pub fn as_ref(&self) -> TargetRef<'_> {
        match self {
            Self::Local(path) => TargetRef::Local(path.as_path()),
            Self::Remote { machine, path } => TargetRef::Remote {
                machine,
                path: path.as_str(),
            },
        }
    }
}

/// A borrowed [`Target`], so functions accept `&Path`, `&PathBuf`, or `&Target`
/// without allocating.
#[derive(Debug, Clone, Copy)]
pub enum TargetRef<'a> {
    Local(&'a Path),
    Remote {
        machine: &'a crate::machine::Machine,
        path: &'a str,
    },
}

impl<'a> TargetRef<'a> {
    pub fn to_owned(self) -> Target {
        match self {
            Self::Local(path) => Target::Local(path.to_path_buf()),
            Self::Remote { machine, path } => Target::Remote {
                machine: machine.clone(),
                path: path.to_string(),
            },
        }
    }

    pub fn is_remote(self) -> bool {
        matches!(self, Self::Remote { .. })
    }
}

pub trait AsTarget {
    fn as_target(&self) -> TargetRef<'_>;
}

impl AsTarget for Target {
    fn as_target(&self) -> TargetRef<'_> {
        self.as_ref()
    }
}

impl AsTarget for TargetRef<'_> {
    fn as_target(&self) -> TargetRef<'_> {
        *self
    }
}

impl AsTarget for Path {
    fn as_target(&self) -> TargetRef<'_> {
        TargetRef::Local(self)
    }
}

impl AsTarget for PathBuf {
    fn as_target(&self) -> TargetRef<'_> {
        TargetRef::Local(self.as_path())
    }
}

impl<T: AsTarget + ?Sized> AsTarget for &T {
    fn as_target(&self) -> TargetRef<'_> {
        (**self).as_target()
    }
}

impl From<crate::machine::MachineError> for GitError {
    fn from(err: crate::machine::MachineError) -> Self {
        Self {
            message: err.message,
        }
    }
}

/// A failed git invocation, carrying git's own message for display.
#[derive(Debug, Clone)]
pub struct GitError {
    pub message: String,
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GitError {}

pub type Result<T> = std::result::Result<T, GitError>;

/// A path as git prints it outside `-z` output: as it is, or in quotes
/// with C escapes when it holds a quote, backslash or control character
/// (`"say \"hi\".txt"`).
pub fn unquote(path: &str) -> String {
    let Some(inner) = path
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return path.to_string();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut chars = inner.bytes().peekable();
    while let Some(byte) = chars.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match chars.next() {
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'r') => bytes.push(b'\r'),
            Some(b'a') => bytes.push(7),
            Some(b'b') => bytes.push(8),
            Some(b'f') => bytes.push(12),
            Some(b'v') => bytes.push(11),
            Some(digit @ b'0'..=b'7') => {
                let mut value = u32::from(digit - b'0');
                for _ in 0..2 {
                    match chars.peek() {
                        Some(&next @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(next - b'0');
                            chars.next();
                        }
                        _ => break,
                    }
                }
                bytes.push(value as u8);
            }
            Some(other) => bytes.push(other),
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The `-c` options every git call gets, here and on other machines
/// (`crate::machine` passes the same list to a remote git).
pub(crate) const CONFIG: [&str; 10] = [
    // Paths come back verbatim instead of octal-escaped.
    "-c",
    "core.quotePath=false",
    // Patches name their files `a/…` and `b/…`, as the diff view and the
    // parsers here read them, whatever the user's own diffs use (`i/` and
    // `w/` under `diff.mnemonicPrefix`, none under `diff.noprefix`, their
    // own under `diff.srcPrefix`).
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "diff.noprefix=false",
    "-c",
    "diff.srcPrefix=a/",
    "-c",
    "diff.dstPrefix=b/",
];

/// The environment every git call gets, here and on other machines.
pub(crate) const ENV: [(&str, &str); 4] = [
    // A path is a file's name, never a pattern: discarding `a[1].log`
    // must not delete `a1.log` too.
    ("GIT_LITERAL_PATHSPECS", "1"),
    // Never block on a credential or editor prompt we cannot show.
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_EDITOR", "true"),
    // Background status calls must not fight the user's own git for the
    // index lock.
    ("GIT_OPTIONAL_LOCKS", "0"),
];

fn command(repo: &Path, args: &[&str]) -> Command {
    let mut cmd = crate::app::background_command("git");
    cmd.arg("-C")
        .arg(repo)
        .args(CONFIG)
        .args(args)
        .envs(ENV)
        .stdin(Stdio::null());
    cmd
}

fn finish(out: std::process::Output, ok_codes: &[i32]) -> Result<String> {
    if out
        .status
        .code()
        .is_some_and(|code| ok_codes.contains(&code))
    {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let message = if stderr.trim().is_empty() {
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    } else {
        stderr.trim().to_string()
    };
    Err(GitError { message })
}

fn spawn_error(err: std::io::Error) -> GitError {
    GitError {
        message: format!("could not run git: {err}"),
    }
}

/// Runs git in `repo` and returns stdout.
pub fn run(repo: impl AsTarget, args: &[&str]) -> Result<String> {
    run_allowing(repo, args, &[0])
}

/// Like [`run`], for commands whose non-zero exit is not a failure
/// (`git diff --no-index` exits 1 when the files differ).
pub fn run_allowing(repo: impl AsTarget, args: &[&str], ok_codes: &[i32]) -> Result<String> {
    match repo.as_target() {
        TargetRef::Local(repo) => {
            let out = command(repo, args).output().map_err(spawn_error)?;
            finish(out, ok_codes)
        }
        TargetRef::Remote { machine, path } => {
            let bytes = crate::machine::remote::git_allowing(machine, path, args, ok_codes, None)?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        }
    }
}

/// A step of the progress git reports on stderr under `--progress`, as
/// `Writing objects:  45% (9/20), 1.20 MiB | 600.00 KiB/s`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// What git is doing: "Writing objects", "Receiving objects".
    pub phase: String,
    /// How far along it is, when git counts it.
    pub percent: Option<u8>,
    /// What git adds after the count: how much it moved and how fast.
    pub detail: Option<String>,
}

/// Reads one line of git's progress, `None` for anything else (an error,
/// a hint, a remote's message). A remote's own progress (`remote: …`)
/// counts as progress too.
pub(crate) fn parse_progress(line: &str) -> Option<Progress> {
    let line = line.trim();
    let line = line.strip_prefix("remote:").map(str::trim).unwrap_or(line);
    let (phase, rest) = line.split_once(": ")?;
    // A phase is a few words, capitalized: "fatal: …" and "error: …" are not.
    let words_only = phase
        .chars()
        .all(|ch| ch.is_ascii_alphabetic() || ch == ' ');
    if !words_only || !phase.starts_with(|ch: char| ch.is_ascii_uppercase()) {
        return None;
    }
    let rest = rest.trim_start();
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let after = &rest[digits..];
    if let Some(after) = after.strip_prefix('%') {
        // `45% (9/20)`, then perhaps `, 1.20 MiB | 600.00 KiB/s`, `, done.`
        let percent = rest[..digits].parse::<u8>().ok()?.min(100);
        let tail = after.split_once(')').map(|(_, tail)| tail).unwrap_or("");
        let detail = tail
            .trim()
            .trim_start_matches(',')
            .trim()
            .trim_end_matches("done.")
            .trim()
            .trim_end_matches(',')
            .trim();
        return Some(Progress {
            phase: phase.to_string(),
            percent: Some(percent),
            detail: (!detail.is_empty()).then(|| detail.to_string()),
        });
    }
    // `Enumerating objects: 6, done.`: a count, but no share of a whole.
    (after.starts_with(',') || after.is_empty()).then(|| Progress {
        phase: phase.to_string(),
        percent: None,
        detail: None,
    })
}

/// Runs git in `repo` with `--progress` among `args`, handing `progress`
/// each new step as git reports it. git rewrites its progress lines in
/// place (`\r`), so stderr is read as it comes, not line by line; what is
/// not progress is kept for the error.
pub(crate) fn run_progress(
    repo: impl AsTarget,
    args: &[&str],
    progress: impl FnMut(Progress),
) -> Result<()> {
    match repo.as_target() {
        TargetRef::Local(repo) => run_progress_with(repo, args, &[], None, progress),
        TargetRef::Remote { machine, path } => Ok(crate::machine::remote::git_progress(
            machine, path, args, progress,
        )?),
    }
}

/// [`run_progress`] with `env` set for git too (how a fetch from another
/// machine reaches it over ssh), stopped once git has said nothing for
/// `stall` when one is given: a command hanging on the other side of an
/// ssh connection that stays up would hold git forever. git goes with what
/// it started (ssh), in a process group of its own on Unix.
pub(crate) fn run_progress_with(
    repo: &Path,
    args: &[&str],
    env: &[(&str, String)],
    stall: Option<std::time::Duration>,
    mut progress: impl FnMut(Progress),
) -> Result<()> {
    use std::io::Read;

    let mut command = command(repo, args);
    #[cfg(unix)]
    if stall.is_some() {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command
        .envs(env.iter().map(|(key, value)| (*key, value)))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(spawn_error)?;
    let mut stderr = child.stderr.take().expect("piped");
    // Told of each read; stops git when none comes for `stall`. It ends
    // with the reads, when `heard` is dropped.
    let (heard, reads) = std::sync::mpsc::channel::<()>();
    let stalled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Some(stall) = stall {
        let (pid, stalled) = (child.id(), stalled.clone());
        std::thread::spawn(move || {
            use std::sync::mpsc::RecvTimeoutError;
            loop {
                match reads.recv_timeout(stall) {
                    Ok(()) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => {
                        stalled.store(true, std::sync::atomic::Ordering::SeqCst);
                        kill_group(pid);
                        return;
                    }
                }
            }
        });
    }
    let mut said: Vec<String> = Vec::new();
    let mut last: Option<Progress> = None;
    let mut line: Vec<u8> = Vec::new();
    let mut take = |line: &mut Vec<u8>| {
        let text = String::from_utf8_lossy(line).replace("\x1b[K", "");
        line.clear();
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        match parse_progress(text) {
            Some(step) => {
                if last.as_ref() != Some(&step) {
                    progress(step.clone());
                    last = Some(step);
                }
            }
            // How git packed what it sent says nothing of what went wrong.
            None if text.starts_with("Delta compression") || text.starts_with("Total ") => {}
            None => said.push(text.to_string()),
        }
    };
    let mut buf = [0u8; 4096];
    loop {
        let read = match stderr.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(spawn_error(err)),
        };
        let _ = heard.send(());
        for &byte in &buf[..read] {
            if byte == b'\r' || byte == b'\n' {
                take(&mut line);
            } else {
                line.push(byte);
            }
        }
    }
    take(&mut line);
    drop(heard);
    let status = child.wait().map_err(spawn_error)?;
    if stalled.load(std::sync::atomic::Ordering::SeqCst) {
        let verb = args
            .iter()
            .find(|arg| !arg.starts_with('-') && !arg.contains('='))
            .unwrap_or(&"");
        return Err(GitError {
            message: format!(
                "Nothing came for {}, so git {verb} was stopped",
                duration_words(stall.unwrap_or_default())
            ),
        });
    }
    if status.success() {
        return Ok(());
    }
    Err(GitError {
        message: if said.is_empty() {
            format!("git {} failed ({status})", args.first().unwrap_or(&""))
        } else {
            said.join("\n")
        },
    })
}

/// "1 second", "30 seconds", "5 minutes".
pub(crate) fn duration_words(limit: std::time::Duration) -> String {
    match limit.as_secs() {
        1 => "1 second".to_string(),
        secs if secs < 120 => format!("{secs} seconds"),
        secs => format!("{} minutes", secs / 60),
    }
}

/// Kills the process group `pid` leads (a process and what it started),
/// or the process alone where there are no groups.
pub(crate) fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        // SAFETY: `kill` only sends a signal; a group gone already is an
        // error, ignored.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        let _ = crate::app::background_command("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Runs git in `repo` and hands each line of stdout (without its newline)
/// to `line` as it comes, for output too long to hold whole (the history
/// of a big repository). `line` returning false stops git there.
pub fn run_lines(
    repo: impl AsTarget,
    args: &[&str],
    mut line: impl FnMut(&str) -> bool,
) -> Result<()> {
    if let TargetRef::Remote { machine, path } = repo.as_target() {
        return Ok(crate::machine::remote::git_lines(
            machine, path, args, line,
        )?);
    }
    let TargetRef::Local(repo) = repo.as_target() else {
        unreachable!();
    };
    use std::io::{BufRead, BufReader, Read};

    let mut child = command(repo, args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(spawn_error)?;
    // Read apart, so a chatty stderr cannot stall stdout.
    let stderr = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        })
    });
    let mut reader = BufReader::with_capacity(1 << 16, child.stdout.take().expect("piped"));
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                }
                if !line(&String::from_utf8_lossy(&buf)) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(());
                }
            }
            Err(err) => return Err(spawn_error(err)),
        }
    }
    let status = child.wait().map_err(spawn_error)?;
    let stderr = stderr
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        Err(GitError {
            message: stderr.trim().to_string(),
        })
    }
}

/// Runs git with `input` on stdin.
/// Like `run`, for output that is not text (file contents).
pub fn run_bytes(repo: impl AsTarget, args: &[&str]) -> Result<Vec<u8>> {
    match repo.as_target() {
        TargetRef::Local(repo) => {
            let out = command(repo, args).output().map_err(spawn_error)?;
            if out.status.success() {
                return Ok(out.stdout);
            }
            Err(GitError {
                message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            })
        }
        TargetRef::Remote { machine, path } => Ok(crate::machine::remote::git_allowing(
            machine,
            path,
            args,
            &[0],
            None,
        )?),
    }
}

pub fn run_with_stdin(repo: impl AsTarget, args: &[&str], input: &str) -> Result<String> {
    match repo.as_target() {
        TargetRef::Local(repo) => {
            let mut child = command(repo, args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(spawn_error)?;
            // Git may stop reading early, on an error it explains on stderr: its
            // own message says more than the pipe closing.
            let written = child
                .stdin
                .take()
                .map_or(Ok(()), |mut stdin| stdin.write_all(input.as_bytes()));
            let output = finish(child.wait_with_output().map_err(spawn_error)?, &[0])?;
            written.map_err(spawn_error)?;
            Ok(output)
        }
        TargetRef::Remote { machine, path } => {
            let bytes = crate::machine::remote::git_allowing(
                machine,
                path,
                args,
                &[0],
                Some(input.as_bytes()),
            )?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::path::Path;

    use tempfile::TempDir;

    /// A throwaway repository with an identity configured.
    pub fn repo() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        super::run(dir.path(), &["init", "-q", "-b", "main"]).unwrap();
        super::run(dir.path(), &["config", "user.name", "Test"]).unwrap();
        super::run(dir.path(), &["config", "user.email", "test@example.com"]).unwrap();
        super::run(dir.path(), &["config", "commit.gpgsign", "false"]).unwrap();
        dir
    }

    pub fn write(repo: &Path, path: &str, text: &str) {
        let full = repo.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }

    pub fn commit_all(repo: &Path, message: &str) {
        super::run(repo, &["add", "-A"]).unwrap();
        super::run(repo, &["commit", "-q", "-m", message]).unwrap();
    }
}
