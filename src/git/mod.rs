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

use std::fmt;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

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

fn command(repo: &Path, args: &[&str]) -> Command {
    let mut cmd = crate::app::background_command("git");
    cmd.arg("-C")
        .arg(repo)
        // Paths come back verbatim instead of octal-escaped.
        .args(["-c", "core.quotePath=false"])
        .args(args)
        // Never block on a credential or editor prompt we cannot show.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        // Background status calls must not fight the user's own git for the
        // index lock.
        .env("GIT_OPTIONAL_LOCKS", "0")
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
pub fn run(repo: &Path, args: &[&str]) -> Result<String> {
    run_allowing(repo, args, &[0])
}

/// Like [`run`], for commands whose non-zero exit is not a failure
/// (`git diff --no-index` exits 1 when the files differ).
pub fn run_allowing(repo: &Path, args: &[&str], ok_codes: &[i32]) -> Result<String> {
    let out = command(repo, args).output().map_err(spawn_error)?;
    finish(out, ok_codes)
}

/// Runs git in `repo` and hands each line of stdout (without its newline)
/// to `line` as it comes, for output too long to hold whole (the history
/// of a big repository). `line` returning false stops git there.
pub fn run_lines(repo: &Path, args: &[&str], mut line: impl FnMut(&str) -> bool) -> Result<()> {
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
pub fn run_bytes(repo: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = command(repo, args).output().map_err(spawn_error)?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    Err(GitError {
        message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
    })
}

pub fn run_with_stdin(repo: &Path, args: &[&str], input: &str) -> Result<String> {
    let mut child = command(repo, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(spawn_error)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes()).map_err(spawn_error)?;
    }
    finish(child.wait_with_output().map_err(spawn_error)?, &[0])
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
