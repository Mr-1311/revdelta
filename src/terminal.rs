//! A shell running in a pseudo-terminal, and the screen it draws, using
//! Alacritty's terminal engine. No UI types: the view reads the grid.

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::tty;

pub use alacritty_terminal::event::Event as TerminalEvent;
pub use alacritty_terminal::term::TermMode;

/// Forwards the engine's events (new output, title, exit) to the view.
#[derive(Clone)]
pub struct Listener(async_channel::Sender<Event>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        self.0.try_send(event).ok();
    }
}

/// The grid's size in cells, and a cell's size in pixels for the shell's
/// sake (some programs ask).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub columns: u16,
    pub lines: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.lines.into()
    }

    fn columns(&self) -> usize {
        self.columns.into()
    }
}

impl From<Size> for WindowSize {
    fn from(size: Size) -> Self {
        WindowSize {
            num_lines: size.lines,
            num_cols: size.columns,
            cell_width: size.cell_width,
            cell_height: size.cell_height,
        }
    }
}

pub struct Terminal {
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    size: Size,
}

impl Terminal {
    /// Starts the user's login shell in `cwd`. `events` reports output.
    pub fn spawn(
        cwd: &Path,
        size: Size,
    ) -> std::io::Result<(Self, async_channel::Receiver<Event>)> {
        let (tx, rx) = async_channel::unbounded();
        let listener = Listener(tx);
        let options = tty::Options {
            shell: None,
            working_directory: Some(cwd.to_path_buf()),
            drain_on_exit: false,
            env: [
                ("TERM", "xterm-256color"),
                ("COLORTERM", "truecolor"),
                ("TERM_PROGRAM", "RevDelta"),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
            #[cfg(target_os = "windows")]
            escape_args: true,
        };
        let pty = tty::new(&options, size.into(), 0)?;
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &size,
            listener.clone(),
        )));
        let event_loop = EventLoop::new(term.clone(), listener, pty, false, false)?;
        let sender = event_loop.channel();
        event_loop.spawn();
        Ok((Self { term, sender, size }, rx))
    }

    /// Sends typed or pasted bytes to the shell. Typing scrolls back down.
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        self.term.lock().scroll_display(Scroll::Bottom);
        self.sender.send(Msg::Input(bytes.into())).ok();
    }

    pub fn size(&self) -> Size {
        self.size
    }

    pub fn resize(&mut self, size: Size) {
        if size == self.size || size.columns == 0 || size.lines == 0 {
            return;
        }
        self.size = size;
        self.term.lock().resize(size);
        self.sender.send(Msg::Resize(size.into())).ok();
    }

    /// Runs `f` with the screen locked; keep it short, the shell's output
    /// waits meanwhile.
    pub fn with_term<R>(&self, f: impl FnOnce(&mut Term<Listener>) -> R) -> R {
        f(&mut self.term.lock())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // Closes the pty, which hangs up the shell.
        self.sender.send(Msg::Shutdown).ok();
    }
}

/// A key press, in the terms the shell needs.
#[derive(Debug, Clone, Copy, Default)]
pub struct Key<'a> {
    /// GPUI's key name, e.g. "a", "enter", "up", "f5".
    pub name: &'a str,
    /// The text the key types, if any.
    pub text: Option<&'a str>,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// The shell asked for application cursor keys (`ESC O A` for up).
    pub app_cursor: bool,
}

/// The bytes a key sends to the shell, as xterm does. `None` for keys the
/// shell does not see (command shortcuts, lone modifiers).
pub fn key_bytes(key: Key<'_>) -> Option<Vec<u8>> {
    let Key {
        name,
        text,
        ctrl,
        alt,
        shift,
        app_cursor,
    } = key;
    // xterm's modifier parameter: 1 + shift + 2·alt + 4·ctrl.
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let csi = |last: char| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{last}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{last}").into_bytes()
        } else {
            format!("\x1b[{last}").into_bytes()
        }
    };
    let tilde = |code: u8| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[{code};{modifier}~").into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };
    let alt_prefixed = |bytes: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        if alt {
            out.push(0x1b);
        }
        out.extend_from_slice(bytes);
        out
    };
    let bytes = match name {
        "enter" => alt_prefixed(b"\r"),
        "backspace" if ctrl => alt_prefixed(b"\x08"),
        "backspace" => alt_prefixed(b"\x7f"),
        "tab" if shift => b"\x1b[Z".to_vec(),
        "tab" => alt_prefixed(b"\t"),
        "escape" => alt_prefixed(b"\x1b"),
        "space" if ctrl => vec![0],
        "up" => csi('A'),
        "down" => csi('B'),
        "right" => csi('C'),
        "left" => csi('D'),
        "home" => csi('H'),
        "end" => csi('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => csi_ss3(modifier, 'P'),
        "f2" => csi_ss3(modifier, 'Q'),
        "f3" => csi_ss3(modifier, 'R'),
        "f4" => csi_ss3(modifier, 'S'),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        _ if ctrl => {
            // ctrl-a … ctrl-z and the punctuation xterm maps.
            let mut chars = name.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                return None;
            };
            let code = match c.to_ascii_lowercase() {
                c @ 'a'..='z' => c as u8 - b'a' + 1,
                '@' | '2' => 0,
                '[' | '3' => 0x1b,
                '\\' | '4' => 0x1c,
                ']' | '5' => 0x1d,
                '^' | '6' => 0x1e,
                '_' | '-' | '7' => 0x1f,
                '/' => 0x1f,
                '8' | '?' => 0x7f,
                _ => return None,
            };
            alt_prefixed(&[code])
        }
        // Option as Meta: alt-b and alt-f move by words in shells.
        _ if alt && name.chars().count() == 1 => {
            let text = if shift {
                name.to_uppercase()
            } else {
                name.to_string()
            };
            alt_prefixed(text.as_bytes())
        }
        _ => text?.as_bytes().to_vec(),
    };
    Some(bytes)
}

/// F1–F4 are `ESC O P`… alone and `ESC [ 1 ; m P`… with modifiers.
fn csi_ss3(modifier: u8, last: char) -> Vec<u8> {
    if modifier > 1 {
        format!("\x1b[1;{modifier}{last}").into_bytes()
    } else {
        format!("\x1bO{last}").into_bytes()
    }
}

/// What a paste sends: line breaks as carriage returns, and wrapped in
/// bracketed-paste markers when the shell asked for them.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        // A pasted end marker must not end the paste early.
        let text = text.replace("\x1b[201~", "");
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;

    fn bytes(name: &str, text: Option<&str>, f: impl FnOnce(&mut Key)) -> Vec<u8> {
        let mut key = Key {
            name,
            text,
            ..Key::default()
        };
        f(&mut key);
        key_bytes(key).unwrap_or_default()
    }

    #[test]
    fn keys_send_what_xterm_sends() {
        assert_eq!(bytes("a", Some("a"), |_| {}), b"a");
        assert_eq!(bytes("a", Some("A"), |k| k.shift = true), b"A");
        assert_eq!(bytes("c", None, |k| k.ctrl = true), [3]);
        assert_eq!(bytes("enter", None, |_| {}), b"\r");
        assert_eq!(bytes("backspace", None, |_| {}), [0x7f]);
        assert_eq!(bytes("up", None, |_| {}), b"\x1b[A");
        assert_eq!(bytes("up", None, |k| k.app_cursor = true), b"\x1bOA");
        assert_eq!(bytes("left", None, |k| k.alt = true), b"\x1b[1;3D");
        assert_eq!(bytes("b", Some("∫"), |k| k.alt = true), b"\x1bb");
        assert_eq!(bytes("tab", None, |k| k.shift = true), b"\x1b[Z");
        assert_eq!(bytes("delete", None, |_| {}), b"\x1b[3~");
        assert_eq!(bytes("f1", None, |_| {}), b"\x1bOP");
        assert_eq!(bytes("f5", None, |_| {}), b"\x1b[15~");
        assert!(
            key_bytes(Key {
                name: "shift",
                ..Key::default()
            })
            .is_none()
        );
    }

    #[test]
    fn pastes_use_carriage_returns_and_brackets() {
        assert_eq!(paste_bytes("a\nb", false), b"a\rb");
        assert_eq!(paste_bytes("x", true), b"\x1b[200~x\x1b[201~");
        assert_eq!(paste_bytes("x\x1b[201~y", true), b"\x1b[200~xy\x1b[201~");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn screen_text(terminal: &Terminal) -> String {
        terminal.with_term(|term| {
            let mut text = String::new();
            let mut line = None;
            for cell in term.renderable_content().display_iter {
                if line.is_some_and(|line| line != cell.point.line) {
                    text.push('\n');
                }
                line = Some(cell.point.line);
                text.push(cell.c);
            }
            text
        })
    }

    #[test]
    fn runs_commands_in_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker-file.txt"), "").unwrap();
        let size = Size {
            columns: 80,
            lines: 24,
            cell_width: 8,
            cell_height: 16,
        };
        let (terminal, events) = Terminal::spawn(dir.path(), size).unwrap();
        terminal.write(&b"ls\r"[..]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !screen_text(&terminal).contains("marker-file.txt") {
            assert!(
                std::time::Instant::now() < deadline,
                "{}",
                screen_text(&terminal)
            );
            let _ = events.recv_blocking();
        }
    }
}
