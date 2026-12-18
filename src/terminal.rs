//! A shell running in a pseudo-terminal, through `portable-pty` (ConPTY on
//! Windows): the user's own, or ssh to another machine. No UI types: the
//! view feeds what the shell prints to NSH's terminal and sends back what
//! the user types.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc;

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// What runs in the pseudo-terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Program {
    /// The user's login shell.
    Shell,
    /// A program and its arguments, such as an interactive ssh to another
    /// machine (`crate::machine::ssh::terminal_command`).
    Command(OsString, Vec<String>),
}

/// What the shell's side sends the view.
#[derive(Debug)]
pub enum PtyEvent {
    /// Bytes the shell printed, as they came (a read can end in the middle
    /// of a character or an escape sequence).
    Output(Vec<u8>),
    /// The shell exited.
    Exit,
}

/// The shell and its pseudo-terminal. Dropping it hangs the shell up.
pub struct Pty {
    master: Box<dyn MasterPty + Send>,
    /// Writes go through a thread of their own: a shell that does not read
    /// (busy, or a large paste) must not block the UI.
    input: mpsc::Sender<Vec<u8>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

impl Pty {
    /// Starts `program` in `cwd`, `columns` × `lines` cells. The receiver
    /// reports its output and its exit.
    pub fn spawn(
        program: &Program,
        cwd: &Path,
        columns: u16,
        lines: u16,
    ) -> std::io::Result<(Self, async_channel::Receiver<PtyEvent>)> {
        let pair = native_pty_system()
            .openpty(size(columns, lines))
            .map_err(std::io::Error::other)?;
        let mut child = pair
            .slave
            .spawn_command(command(program, cwd))
            .map_err(std::io::Error::other)?;
        // The shell holds the only other end now, so the reader sees the
        // end of its output once the shell (and what it started) is gone.
        drop(pair.slave);
        let killer = child.clone_killer();
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(std::io::Error::other)?;
        let mut writer = pair.master.take_writer().map_err(std::io::Error::other)?;

        let (events, receiver) = async_channel::unbounded();
        let output = events.clone();
        std::thread::Builder::new()
            .name("terminal-output".into())
            .spawn(move || {
                let mut buf = vec![0; 64 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if output
                                .send_blocking(PtyEvent::Output(buf[..n].to_vec()))
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            })?;
        // Waiting reaps the shell, so it leaves no zombie behind.
        std::thread::Builder::new()
            .name("terminal-wait".into())
            .spawn(move || {
                child.wait().ok();
                events.send_blocking(PtyEvent::Exit).ok();
            })?;
        let (input, typed) = mpsc::channel::<Vec<u8>>();
        std::thread::Builder::new()
            .name("terminal-input".into())
            .spawn(move || {
                // Ends when the Pty, and with it the sender, is dropped.
                for bytes in typed {
                    if writer
                        .write_all(&bytes)
                        .and_then(|_| writer.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })?;
        Ok((
            Self {
                master: pair.master,
                input,
                killer,
            },
            receiver,
        ))
    }

    /// Sends typed or pasted bytes, or the terminal's answers, to the shell.
    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        self.input.send(bytes.into()).ok();
    }

    /// Tells the shell its new size (it redraws for it).
    pub fn resize(&self, columns: u16, lines: u16) {
        self.master.resize(size(columns, lines)).ok();
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // A hangup (SIGHUP; on Windows the process ends), as closing a
        // terminal window does. The threads end with the shell.
        self.killer.kill().ok();
    }
}

fn size(columns: u16, lines: u16) -> PtySize {
    PtySize {
        rows: lines.max(1),
        cols: columns.max(1),
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// `program` in `cwd`, told what terminal it is in. The login shell is
/// the user's from the password database on Unix, PowerShell on Windows.
fn command(program: &Program, cwd: &Path) -> CommandBuilder {
    let mut command = match program {
        Program::Command(program, args) => {
            let mut command = CommandBuilder::new(program);
            command.args(args);
            command
        }
        Program::Shell if cfg!(windows) => CommandBuilder::new("powershell"),
        Program::Shell => CommandBuilder::new_default_prog(),
    };
    command.cwd(cwd);
    command.env("TERM", "xterm-256color");
    // NSH's emulator draws 24-bit colors as given.
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", "RevDelta");
    // An app opened from the Finder or the Dock has no locale in its
    // environment, and shells then take UTF-8 input for bytes.
    if cfg!(unix)
        && ["LANG", "LC_ALL", "LC_CTYPE"]
            .iter()
            .all(|key| command.get_env(key).is_none())
    {
        command.env("LANG", "en_US.UTF-8");
    }
    command
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn runs_commands_in_its_folder_and_reports_its_exit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker-file.txt"), "").unwrap();
        let (pty, events) = Pty::spawn(&Program::Shell, dir.path(), 80, 24).unwrap();
        pty.write(&b"ls; exit\r"[..]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut output = Vec::new();
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "{}",
                String::from_utf8_lossy(&output)
            );
            match events.recv_blocking() {
                Ok(PtyEvent::Output(bytes)) => output.extend(bytes),
                Ok(PtyEvent::Exit) | Err(_) => break,
            }
        }
        assert!(
            String::from_utf8_lossy(&output).contains("marker-file.txt"),
            "{}",
            String::from_utf8_lossy(&output)
        );
    }
}
