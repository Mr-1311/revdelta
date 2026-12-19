//! Running commands on another machine through the system's `ssh`. Every
//! call to a machine goes through [`run`]: it never asks for a password or
//! accepts a host key (`BatchMode`), gives up on an unreachable machine in
//! seconds, shares one connection per machine between calls on Unix, and
//! runs at most [`PER_MACHINE`] at once on a machine, below the 10 sessions
//! an ssh server allows by default.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{ErrorKind, MachineError, Result};

/// How many ssh processes may talk to one machine at once.
pub const PER_MACHINE: usize = 4;

/// The ssh program a test points at instead (a shim that runs commands
/// here), set once for the whole test run.
#[cfg(test)]
pub(crate) static TEST_PROGRAM: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The ssh program to run, and whether it is the system's own: another
/// one (`REVDELTA_SSH`, for tests) shares no connections.
pub(crate) fn program() -> (OsString, bool) {
    #[cfg(test)]
    if let Some(shim) = TEST_PROGRAM.get() {
        return (shim.clone().into_os_string(), false);
    }
    match std::env::var_os("REVDELTA_SSH").filter(|program| !program.is_empty()) {
        Some(program) => (program, false),
        // Windows has OpenSSH in System32; git's own sh, which runs the
        // command a fetch gets, would otherwise find git's bundled ssh,
        // whose config and known hosts live elsewhere.
        None if cfg!(windows) => (
            crate::app::find_program("ssh")
                .map_or_else(|| OsString::from("ssh"), PathBuf::into_os_string),
            true,
        ),
        None => (OsString::from("ssh"), true),
    }
}

/// The longest socket path a system takes, less its closing NUL: macOS has
/// 104 bytes for one, Linux 108.
const SOCKET_PATH_MAX: usize = 103;
/// What OpenSSH adds to a `ControlPath` while it makes the socket: `%C`
/// (40 hex digits) here, then a dot and 16 random letters for the socket
/// it renames into place. A path too long for a socket ends every call.
const SOCKET_PATH_ADDED: usize = 40 + 17;

/// The `ControlPath` of shared connections, `%C` standing for each
/// machine's socket, in a folder only the user may enter: the app's own in
/// the cache folder, else (that path too long for a socket, as a Mac's long
/// user names make it) `~/.ssh`. `None` where connections are not shared:
/// on Windows, whose OpenSSH cannot, and where both paths are too long.
fn control_path() -> Option<String> {
    static PATH: LazyLock<Option<String>> = LazyLock::new(|| {
        if cfg!(windows) {
            return None;
        }
        let fits = |prefix: &str| {
            prefix.len() + SOCKET_PATH_ADDED <= SOCKET_PATH_MAX
                // Written in double quotes, where ssh ends a word at one.
                && !prefix.contains('"')
        };
        if let Some(dir) = dirs::cache_dir().map(|dir| dir.join("revdelta-ssh"))
            && let Some(prefix) = dir.to_str().map(|dir| format!("{dir}/"))
            && fits(&prefix)
            && std::fs::create_dir_all(&dir).is_ok()
            && private(&dir)
        {
            return Some(prefix);
        }
        let ssh = dirs::home_dir()?.join(".ssh");
        let prefix = format!("{}/revdelta-", ssh.to_str()?);
        (fits(&prefix) && ssh.is_dir()).then_some(prefix)
    });
    // `%` starts one of ssh's tokens: a folder's own is doubled.
    PATH.as_ref()
        .map(|prefix| format!("\"{}%C\"", prefix.replace('%', "%%")))
}

/// Makes `dir` the user's alone; whether it is.
pub(crate) fn private(dir: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        true
    }
}

/// The options every ssh call gets. `batch`: fail rather than ask for a
/// password, and share one connection per machine; off only for a terminal
/// the user types in, which may sign in with a password: a connection it
/// left behind would let the calls in batch mode in without a key, so that
/// the machine seems set up when it is not. A terminal also bears a longer
/// silence of the network (a minute) before it hangs up. Host keys are
/// checked as the user's ssh config says: never loosened here.
fn options(real: bool, batch: bool) -> Vec<String> {
    let mut options: Vec<String> = Vec::new();
    let mut option = |value: String| {
        options.push("-o".into());
        options.push(value);
    };
    if batch {
        option("BatchMode=yes".into());
        option("ConnectTimeout=5".into());
        option("ServerAliveInterval=5".into());
        option("ServerAliveCountMax=2".into());
        if let Some(path) = real.then(control_path).flatten() {
            option("ControlMaster=auto".into());
            option(format!("ControlPath={path}"));
            // Outlives the 2.5-minute periodic probe so one TCP/SSH master
            // stays warm across tabs, projects, and refreshes.
            option("ControlPersist=300".into());
        }
    } else {
        option("ConnectTimeout=10".into());
        option("ServerAliveInterval=15".into());
        option("ServerAliveCountMax=4".into());
        option("ControlMaster=no".into());
    }
    options
}

/// The ssh command, sh-quoted, that git runs to fetch from a machine
/// (`GIT_SSH_COMMAND`): the same program and options as every other call.
pub(crate) fn git_ssh_command() -> String {
    let (program, real) = program();
    let mut words = vec![program.to_string_lossy().into_owned()];
    words.extend(options(real, true));
    super::quote::sh_join(&words)
}

/// The program and arguments of the ssh command, for a fetch over git's
/// `ext::` transport (to a Windows machine).
pub(crate) fn command_words() -> Vec<String> {
    let (program, real) = program();
    let mut words = vec![program.to_string_lossy().into_owned()];
    words.extend(options(real, true));
    words
}

/// The program and arguments of an interactive shell on `machine`, in
/// `dir` when given, for a terminal: the user may type a password there. A
/// folder gone since lands the shell in the home folder, after `cd` said
/// why, rather than ending the session.
pub fn terminal_command(machine: &super::Machine, dir: Option<&str>) -> (OsString, Vec<String>) {
    let (program, real) = program();
    let mut args = options(real, false);
    args.push("-t".into());
    args.push(machine.target.clone());
    if let Some(dir) = dir {
        args.push(match machine.os() {
            // Through `sh`, whatever the login shell is (fish reads no
            // `${…}`).
            super::RemoteOs::Unix => super::quote::sh_join(&[
                "sh",
                "-c",
                "cd -- \"$1\"; exec \"${SHELL:-/bin/sh}\" -l",
                "sh",
                dir,
            ]),
            super::RemoteOs::Windows => {
                let script = format!("Set-Location -LiteralPath {}", super::quote::ps_quote(dir));
                super::quote::powershell(&script).replacen("-NonInteractive", "-NoExit", 1)
            }
        });
    }
    (program, args)
}

/// What a finished ssh call left: its exit code (`None` when killed),
/// stdout as bytes and stderr as text.
#[derive(Debug, Clone)]
pub(crate) struct Output {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Rejects a destination ssh would read as an option, or that holds a
/// space: what the user typed must name a host, nothing more.
pub(crate) fn check_target(target: &str) -> Result<()> {
    if target.is_empty() {
        return Err(MachineError::other("No ssh destination given"));
    }
    if target.starts_with('-')
        || target
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(MachineError::other(format!(
            "“{target}” is not an ssh destination"
        )));
    }
    Ok(())
}

/// Runs `command` on `target` (a command line for its login shell, quoted
/// already), with `stdin` sent to it. Fails when ssh could not start, or
/// when it has not finished within `limit`: a command that hangs on the
/// machine (a folder on a dead network mount, a hook waiting for input)
/// while the connection lives is stopped then, so that the place it holds
/// on the machine ([`Slot`]) is given back. Otherwise the exit code is for
/// [`check`] to judge.
/// Blocking: run on a background thread.
pub(crate) fn run(
    target: &str,
    command: &str,
    stdin: Option<&[u8]>,
    limit: Duration,
) -> Result<Output> {
    let (program, real) = program();
    run_with(
        target,
        &program,
        options(real, true),
        &[],
        command,
        stdin,
        limit,
    )
}

/// [`run`] with `args` for ssh's options instead of the usual ones, and
/// `envs` added to its environment: a first connection, which must check
/// a host key or sign in with a password ([`super::access`]).
pub(crate) fn run_with(
    target: &str,
    program: &OsString,
    args: Vec<String>,
    envs: &[(&str, OsString)],
    command: &str,
    stdin: Option<&[u8]>,
    limit: Duration,
) -> Result<Output> {
    check_target(target)?;
    let _slot = Slot::take(target);
    let deadline = Instant::now() + limit;
    let mut child = crate::app::background_command(program)
        .args(args)
        .envs(envs.iter().map(|(key, value)| (*key, value)))
        .arg("-T")
        .arg(target)
        .arg(command)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            MachineError::other(format!(
                "Could not run {}: {err}",
                program.to_string_lossy()
            ))
        })?;
    // Written and read apart, so neither a big input nor a chatty stderr
    // can stall the other pipes.
    let writer = stdin.zip(child.stdin.take()).map(|(bytes, mut pipe)| {
        let bytes = bytes.to_vec();
        std::thread::spawn(move || {
            // A command that stops reading early says why on stderr.
            let _ = pipe.write_all(&bytes);
        })
    });
    let (ended, ends) = std::sync::mpsc::channel();
    let stdout = child
        .stdout
        .take()
        .map(|pipe| collect(pipe, Pipe::Out, ended.clone()));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| collect(pipe, Pipe::Err, ended));
    let mut open = [stdout.is_some(), stderr.is_some()];
    // Until ssh exited and both pipes closed. Something ssh left running (a
    // shared connection's master, started by this call, lives on in the
    // background) may hold a pipe open: once ssh is gone, what came within
    // a moment will do.
    let mut exited: Option<(std::process::ExitStatus, Instant)> = None;
    let mut wait = Duration::from_millis(1);
    loop {
        if exited.is_none() {
            exited = child
                .try_wait()
                .map_err(|err| MachineError::other(format!("ssh did not finish: {err}")))?
                .map(|status| (status, Instant::now()));
        }
        let grace = Duration::from_secs(2);
        match exited {
            Some(_) if !open[Pipe::Out as usize] && !open[Pipe::Err as usize] => break,
            Some((_, at)) if !open[Pipe::Out as usize] && at.elapsed() >= grace => break,
            Some((_, at)) if at.elapsed() >= grace * 2 => break,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(MachineError::other(format!(
                    "The machine did not finish within {}, so the command was stopped",
                    crate::git::duration_words(limit)
                )));
            }
            _ => {}
        }
        // Checked again at once when a pipe closes, else soon.
        match ends.recv_timeout(wait) {
            Ok(closed) => {
                open[closed as usize] = false;
                wait = Duration::from_millis(1);
            }
            Err(_) => wait = (wait * 2).min(Duration::from_millis(20)),
        }
    }
    let status = exited.map(|(status, _)| status).expect("ssh exited");
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let take = |buffer: Option<Arc<Mutex<Vec<u8>>>>| {
        buffer
            .map(|buffer| {
                std::mem::take(&mut *buffer.lock().unwrap_or_else(PoisonError::into_inner))
            })
            .unwrap_or_default()
    };
    Ok(Output {
        code: status.code(),
        stdout: take(stdout),
        stderr: String::from_utf8_lossy(&take(stderr)).into_owned(),
    })
}

/// Runs `command` on `target`, streaming stdout line-by-line (without
/// trailing `\r`/`\n`) to `on_line`. Returning `false` from `on_line` stops
/// ssh cleanly (for cancellation, e.g. Stats). Fails if ssh stalls past
/// `limit` or exits non-zero.
/// Blocking: run on a background thread.
pub(crate) fn run_lines(
    target: &str,
    command: &str,
    limit: Duration,
    mut on_line: impl FnMut(&str) -> bool,
) -> Result<()> {
    use std::io::BufRead;
    use std::sync::atomic::{AtomicBool, Ordering};

    check_target(target)?;
    let _slot = Slot::take(target);
    let (program, real) = program();
    let mut cmd = crate::app::background_command(&program);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    let mut child = cmd
        .args(options(real, true))
        .arg("-T")
        .arg(target)
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            MachineError::other(format!(
                "Could not run {}: {err}",
                program.to_string_lossy()
            ))
        })?;

    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
    });

    let (heard, reads) = std::sync::mpsc::channel::<()>();
    let timed_out = Arc::new(AtomicBool::new(false));
    let pid = child.id();
    let watch_timeout = timed_out.clone();
    std::thread::spawn(move || {
        use std::sync::mpsc::RecvTimeoutError;
        loop {
            match reads.recv_timeout(limit) {
                Ok(()) => {}
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    watch_timeout.store(true, Ordering::SeqCst);
                    crate::git::kill_group(pid);
                    return;
                }
            }
        }
    });

    let mut reader =
        std::io::BufReader::with_capacity(1 << 16, child.stdout.take().expect("piped"));
    let mut buf = Vec::new();
    let mut stopped_early = false;
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                let _ = heard.send(());
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                }
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
                if !on_line(&String::from_utf8_lossy(&buf)) {
                    stopped_early = true;
                    crate::git::kill_group(pid);
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                drop(heard);
                crate::git::kill_group(pid);
                let _ = child.wait();
                return Err(MachineError::other(format!("ssh read failed: {err}")));
            }
        }
    }
    drop(heard);
    let status = child
        .wait()
        .map_err(|err| MachineError::other(format!("ssh did not finish: {err}")))?;
    if stopped_early {
        return Ok(());
    }
    if timed_out.load(Ordering::SeqCst) {
        return Err(MachineError::other(format!(
            "The machine did not respond for {}, so the command was stopped",
            crate::git::duration_words(limit)
        )));
    }
    let stderr = stderr
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        Err(error(&Output {
            code: status.code(),
            stdout: Vec::new(),
            stderr,
        }))
    }
}

/// Runs a remote git sync command (`fetch`/`pull`/`push --progress`) on
/// `target`, streaming git's stderr progress lines to `on_progress`, and
/// killing the process group if nothing arrives for `stall`.
/// Blocking: run on a background thread.
pub(crate) fn run_progress(
    target: &str,
    command: &str,
    stall: Duration,
    mut on_progress: impl FnMut(crate::git::Progress),
) -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};

    check_target(target)?;
    let _slot = Slot::take(target);
    let (program, real) = program();
    let mut cmd = crate::app::background_command(&program);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    let mut child = cmd
        .args(options(real, true))
        .arg("-T")
        .arg(target)
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            MachineError::other(format!(
                "Could not run {}: {err}",
                program.to_string_lossy()
            ))
        })?;

    let mut stderr = child.stderr.take().expect("piped");
    let (heard, reads) = std::sync::mpsc::channel::<()>();
    let stalled = Arc::new(AtomicBool::new(false));
    let pid = child.id();
    let watch_stalled = stalled.clone();
    std::thread::spawn(move || {
        use std::sync::mpsc::RecvTimeoutError;
        loop {
            match reads.recv_timeout(stall) {
                Ok(()) => {}
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    watch_stalled.store(true, Ordering::SeqCst);
                    crate::git::kill_group(pid);
                    return;
                }
            }
        }
    });

    let mut raw_stderr = String::new();
    let mut said: Vec<String> = Vec::new();
    let mut last: Option<crate::git::Progress> = None;
    let mut line: Vec<u8> = Vec::new();
    let mut take = |line: &mut Vec<u8>| {
        let text = String::from_utf8_lossy(line).replace("\x1b[K", "");
        line.clear();
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        raw_stderr.push_str(text);
        raw_stderr.push('\n');
        match crate::git::parse_progress(text) {
            Some(step) => {
                if last.as_ref() != Some(&step) {
                    on_progress(step.clone());
                    last = Some(step);
                }
            }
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
            Err(err) => {
                drop(heard);
                crate::git::kill_group(pid);
                let _ = child.wait();
                return Err(MachineError::other(format!("ssh read failed: {err}")));
            }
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
    let status = child
        .wait()
        .map_err(|err| MachineError::other(format!("ssh did not finish: {err}")))?;
    if stalled.load(Ordering::SeqCst) {
        return Err(MachineError::other(format!(
            "Nothing came for {}, so the command was stopped",
            crate::git::duration_words(stall)
        )));
    }
    if status.success() {
        return Ok(());
    }
    let clean = said.join("\n");
    Err(error(&Output {
        code: status.code(),
        stdout: Vec::new(),
        stderr: if clean.is_empty() { raw_stderr } else { clean },
    }))
}

/// One of a call's output pipes.
#[derive(Clone, Copy)]
enum Pipe {
    Out = 0,
    Err = 1,
}

/// Reads `pipe` on a thread of its own into the buffer returned, as it
/// comes (what came is there even if the pipe never closes), and says on
/// `ended` once it closes.
fn collect(
    mut pipe: impl Read + Send + 'static,
    which: Pipe,
    ended: std::sync::mpsc::Sender<Pipe>,
) -> Arc<Mutex<Vec<u8>>> {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let filled = buffer.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => filled
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(&chunk[..read]),
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = ended.send(which);
    });
    buffer
}

/// `output`'s stdout when its exit code is one of `ok_codes`; otherwise
/// the error, classified, with ssh's or git's message.
pub(crate) fn check(output: Output, ok_codes: &[i32]) -> Result<Vec<u8>> {
    if output.code.is_some_and(|code| ok_codes.contains(&code)) {
        return Ok(output.stdout);
    }
    Err(error(&output))
}

/// The error a failed call stands for.
pub(crate) fn error(output: &Output) -> MachineError {
    let mut message = message(&output.stderr);
    if message.is_empty() {
        message = String::from_utf8_lossy(&output.stdout).trim().to_string();
    }
    if message.is_empty() {
        message = match output.code {
            Some(code) => format!("The command failed (exit code {code})"),
            None => "The command was stopped".to_string(),
        };
    }
    MachineError::new(classify(output.code, &output.stderr), message)
}

/// `stderr` without the warnings OpenSSH prints that say nothing of what
/// went wrong (`** WARNING: connection is not using a post-quantum key
/// exchange algorithm`).
/// PowerShell's errors, which it writes as CLIXML when its stderr is a
/// pipe, come out as the text it would print.
fn message(stderr: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in stderr.lines() {
        if line.starts_with("** ") || line.trim() == "#< CLIXML" {
            continue;
        }
        if line.trim_start().starts_with("<Objs ") {
            lines.extend(clixml_errors(line).lines().map(str::to_string));
        } else {
            lines.push(line.to_string());
        }
    }
    lines.join("\n").trim().to_string()
}

/// The error text in a line of PowerShell's CLIXML (`<S S="Error">…</S>`
/// records), its escapes undone; progress records are left out.
fn clixml_errors(xml: &str) -> String {
    const OPEN: &str = "<S S=\"Error\">";
    let mut text = String::new();
    let mut rest = xml;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find("</S>") else {
            break;
        };
        text.push_str(&after[..end]);
        rest = &after[end + 4..];
    }
    // `_xHHHH_` stands for a character XML could not hold (line breaks).
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find("_x") {
        out.push_str(&rest[..at]);
        let code = rest.get(at + 2..at + 6);
        let decoded = code
            .filter(|_| rest.get(at + 6..at + 7) == Some("_"))
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .and_then(char::from_u32);
        match decoded {
            Some(ch) => {
                if ch != '\r' {
                    out.push(ch);
                }
                rest = &rest[at + 7..];
            }
            None => {
                out.push_str("_x");
                rest = &rest[at + 2..];
            }
        }
    }
    out.push_str(rest);
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// What kind of failure an exit code and stderr tell of. ssh itself
/// fails with 255, after its own message; anything else is the command's.
/// The scripts here exit with 3 for a folder that is gone, 4 for a folder
/// that is no repository and 127 when git cannot be found.
pub fn classify(code: Option<i32>, stderr: &str) -> ErrorKind {
    let text = stderr.to_lowercase();
    let says = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    if code == Some(255) {
        return if says(&[
            "host key verification failed",
            "remote host identification has changed",
            "host key is known for",
            "host key for",
        ]) {
            ErrorKind::HostKey
        } else if says(&[
            "permission denied (",
            "too many authentication failures",
            "no more authentication methods",
            "authentication failed",
            // Tailscale SSH refusing the user, before it closes the
            // connection (so before "connection closed by" below).
            "does not permit you to ssh",
        ]) {
            ErrorKind::Auth
        } else if says(&[
            "could not resolve hostname",
            "name or service not known",
            "nodename nor servname",
            "temporary failure in name resolution",
            "no address associated",
            "no route to host",
            "connection refused",
            "connection timed out",
            "operation timed out",
            "timed out",
            "network is unreachable",
            "host is down",
            "timeout, server",
            "connection closed by",
            "closed by remote host",
            "shared connection to",
            "mux_client_request_session",
            "connection reset",
            "software caused connection abort",
            "network is down",
            "kex_exchange_identification",
            "broken pipe",
        ]) {
            ErrorKind::Offline
        } else {
            ErrorKind::Other
        };
    }
    match code {
        Some(127) => ErrorKind::GitMissing,
        Some(3 | 4) => ErrorKind::NoRepository,
        _ if says(&[
            "not a git repository",
            "does not appear to be a git repository",
            "cannot change to",
        ]) =>
        {
            ErrorKind::NoRepository
        }
        _ if says(&[
            "authentication failed",
            "could not read username",
            "could not read password",
            "terminal prompts disabled",
            "permission denied",
            "access denied",
        ]) =>
        {
            ErrorKind::RemoteAuth
        }
        _ => ErrorKind::Other,
    }
}

/// The ssh processes running per machine (by destination), and a signal
/// for the calls waiting for one to end.
struct Slots {
    busy: Mutex<HashMap<String, usize>>,
    freed: Condvar,
}

static SLOTS: LazyLock<Slots> = LazyLock::new(|| Slots {
    busy: Mutex::new(HashMap::new()),
    freed: Condvar::new(),
});

/// One of a machine's [`PER_MACHINE`] places, held while an ssh process
/// (a call, or a fetch's) runs.
pub(crate) struct Slot {
    target: String,
}

impl Slot {
    /// Waits for a free place on `target`.
    pub(crate) fn take(target: &str) -> Self {
        let mut busy = SLOTS.busy.lock().unwrap_or_else(PoisonError::into_inner);
        while busy.get(target).copied().unwrap_or(0) >= PER_MACHINE {
            busy = SLOTS
                .freed
                .wait(busy)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *busy.entry(target.to_string()).or_default() += 1;
        Self {
            target: target.to_string(),
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut busy = SLOTS.busy.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = busy.get_mut(&self.target) {
            *count -= 1;
            if *count == 0 {
                busy.remove(&self.target);
            }
        }
        SLOTS.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_errors_read_as_text() {
        let stderr = "#< CLIXML\n<Objs Version=\"1.1.0.1\" xmlns=\"http://schemas.microsoft.com/powershell/2004/04\"><Obj S=\"progress\" RefId=\"0\"><MS><PR N=\"Record\"><AV>Preparing modules for first use.</AV></PR></MS></Obj><S S=\"Error\">R : Cannot locate the history_x000D__x000A_</S><S S=\"Error\">At line:18 char:111 &amp; more_x000D__x000A_</S></Objs>";
        assert_eq!(
            message(stderr),
            "R : Cannot locate the history\nAt line:18 char:111 & more"
        );
        assert_eq!(message("plain\n** WARNING: x\nerror"), "plain\nerror");
    }

    #[test]
    fn failures_are_told_apart_by_ssh_and_git_messages() {
        let cases: &[(i32, &str, ErrorKind)] = &[
            (
                255,
                "ssh: connect to host mac port 22: Connection refused\r\n",
                ErrorKind::Offline,
            ),
            (
                255,
                "ssh: connect to host 100.64.0.2 port 22: Operation timed out",
                ErrorKind::Offline,
            ),
            (
                255,
                "ssh: connect to host pc port 22: No route to host",
                ErrorKind::Offline,
            ),
            (
                255,
                "ssh: Could not resolve hostname nowhere: Name or service not known",
                ErrorKind::Offline,
            ),
            (
                255,
                "ssh: Could not resolve hostname nowhere: nodename nor servname provided, or not known",
                ErrorKind::Offline,
            ),
            (
                255,
                "kex_exchange_identification: read: Connection reset by peer",
                ErrorKind::Offline,
            ),
            (
                255,
                "Connection to mac closed by remote host.",
                ErrorKind::Offline,
            ),
            (255, "Shared connection to mac closed.", ErrorKind::Offline),
            (
                255,
                "mux_client_request_session: read from master failed: Broken pipe",
                ErrorKind::Offline,
            ),
            (
                255,
                "client_loop: send disconnect: Software caused connection abort",
                ErrorKind::Offline,
            ),
            (
                255,
                "ssh: connect to host mac port 22: Network is down",
                ErrorKind::Offline,
            ),
            (
                255,
                "me@mac: Permission denied (publickey,password,keyboard-interactive).",
                ErrorKind::Auth,
            ),
            (
                255,
                "tailscale: tailnet policy does not permit you to SSH as user \"me\"\r\n\
                 Connection closed by 100.64.0.2 port 22",
                ErrorKind::Auth,
            ),
            (
                255,
                "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
                 @    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
                 @@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
                 Host key verification failed.",
                ErrorKind::HostKey,
            ),
            (
                255,
                "No ED25519 host key is known for mac and you have requested strict checking.\n\
                 Host key verification failed.",
                ErrorKind::HostKey,
            ),
            (
                255,
                "Unable to negotiate with 10.0.0.2 port 22: no matching cipher found",
                ErrorKind::Other,
            ),
            (
                127,
                "env: 'git': No such file or directory",
                ErrorKind::GitMissing,
            ),
            (127, "git not found: /usr/bin/git", ErrorKind::GitMissing),
            (
                128,
                "fatal: cannot change to '/home/me/gone': No such file or directory",
                ErrorKind::NoRepository,
            ),
            (
                4,
                "fatal: not a git repository (or any of the parent directories): .git",
                ErrorKind::NoRepository,
            ),
            (
                128,
                "remote: Invalid username or password.\nfatal: Authentication failed for 'https://github.com/me/app.git/'",
                ErrorKind::RemoteAuth,
            ),
            (
                128,
                "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
                ErrorKind::RemoteAuth,
            ),
            (
                128,
                "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
                ErrorKind::RemoteAuth,
            ),
            (
                1,
                " ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs",
                ErrorKind::Other,
            ),
        ];
        for (code, stderr, kind) in cases {
            assert_eq!(classify(Some(*code), stderr), *kind, "{stderr}");
        }
    }

    #[test]
    fn messages_keep_what_went_wrong_and_drop_ssh_warnings() {
        let err = error(&Output {
            code: Some(255),
            stdout: Vec::new(),
            stderr: "** WARNING: connection is not using a post-quantum key exchange algorithm.\n\
                     ** This session may be vulnerable to \"store now, decrypt later\" attacks.\n\
                     me@pc: Permission denied (publickey).\n"
                .into(),
        });
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(err.message, "me@pc: Permission denied (publickey).");
        let silent = error(&Output {
            code: Some(2),
            stdout: Vec::new(),
            stderr: String::new(),
        });
        assert_eq!(silent.message, "The command failed (exit code 2)");
    }

    #[test]
    fn destinations_that_read_as_options_are_refused() {
        assert!(check_target("me@mac").is_ok());
        assert!(check_target("ssh://me@mac:2222").is_ok());
        for bad in ["", "-oProxyCommand=touch /tmp/x", "mac evil", "mac\nx"] {
            assert!(check_target(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn options_never_loosen_host_key_checks() {
        for real in [false, true] {
            let options = options(real, true).join(" ");
            assert!(options.contains("BatchMode=yes"));
            assert!(options.contains("ConnectTimeout=5"));
            assert!(!options.contains("StrictHostKeyChecking"));
            assert!(!options.contains("UserKnownHostsFile"));
        }
        assert!(!options(false, true).join(" ").contains("ControlMaster"));
        for real in [false, true] {
            // A terminal's password login leaves no connection behind for
            // the batch calls to sign in through.
            let terminal = options(real, false).join(" ");
            assert!(!terminal.contains("BatchMode"), "{terminal}");
            assert!(terminal.contains("ControlMaster=no"), "{terminal}");
            assert!(!terminal.contains("ControlPersist"), "{terminal}");
            assert!(!terminal.contains("ServerAliveInterval=5 "), "{terminal}");
        }
    }

    #[test]
    fn shared_connections_fit_a_socket_and_read_as_one_word() {
        let Some(path) = control_path() else {
            return;
        };
        let path = path.strip_prefix('"').and_then(|p| p.strip_suffix('"'));
        let path = path.expect("in double quotes");
        let prefix = path.strip_suffix("%C").expect("ends in %C");
        assert!(
            prefix.len() + SOCKET_PATH_ADDED <= SOCKET_PATH_MAX,
            "{path}"
        );
        assert!(!prefix.contains('"'), "{path}");
    }

    #[test]
    fn a_terminal_lands_somewhere_even_when_its_folder_is_gone() {
        let machine = super::super::Machine::new("box", "me@box", &[]);
        let (_, args) = terminal_command(&machine, Some("/home/me/it's gone"));
        let line = args.last().unwrap();
        assert_eq!(
            line,
            r#"sh -c 'cd -- "$1"; exec "${SHELL:-/bin/sh}" -l' sh '/home/me/it'\''s gone'"#
        );
        #[cfg(unix)]
        {
            // Run as the machine's shell would, with `exec` and the shell
            // stood in for: it carries on after `cd` fails.
            let line = line.replace("exec \"${SHELL:-/bin/sh}\" -l", "echo landed");
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(&line)
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "landed");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_hangs_is_stopped_and_what_it_said_comes_back() {
        crate::machine::testing::install_shim();
        let started = Instant::now();
        let err = run(
            "shim-host",
            "echo started >&2; sleep 30",
            None,
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(
            err.message.contains("did not finish within 1 second"),
            "{err}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));

        // Something left running holds stderr open after the command ends
        // (as a shared connection's master may): what it said comes back.
        let started = Instant::now();
        let output = run(
            "shim-host",
            "echo 'fatal: it broke' >&2; sleep 5 >/dev/null & exit 3",
            None,
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(output.code, Some(3));
        assert_eq!(output.stderr.trim(), "fatal: it broke");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn at_most_four_calls_run_on_a_machine_at_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (running, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..12 {
                scope.spawn(|| {
                    let _slot = Slot::take("slots-test-host");
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    running.fetch_sub(1, Ordering::SeqCst);
                });
            }
            // Another machine is not held up by this one.
            let _other = Slot::take("slots-test-other");
        });
        let most = most.load(Ordering::SeqCst);
        assert!((2..=PER_MACHINE).contains(&most), "{most}");
    }
}
