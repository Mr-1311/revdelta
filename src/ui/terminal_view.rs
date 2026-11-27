//! The terminal panel under the main pane: NSH's terminal, fed by the
//! shell's pseudo-terminal.
//!
//! NSH's terminal draws the screen and its scrollback (a list, so the wheel
//! scrolls it), takes the keyboard (text, arrows, Control letters,
//! macOS's line editing keys, bracketed pastes) and selects and copies
//! through the Edit menu's own Copy and Paste. The panel runs the shell,
//! passes bytes between the two, and adds the keys NSH leaves out.

use std::path::PathBuf;
use std::time::Duration;

use nsh_base::{
    Terminal, TerminalApi, TerminalEmulator, TerminalEmulatorEvent, TerminalEmulatorFactory,
    TerminalEvent, TerminalLine, TerminalModes, TerminalSize, VtEmulator, terminal as term_view,
};
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{Size as BtnSize, Tone, btn, c, icon, icon_button, line};
use super::state::Ws;
use crate::app::display_name;
use crate::terminal::{Pty, PtyEvent};

thread_local! {
    /// The session made last.
    static NEWEST: std::cell::Cell<Option<Session>> = const { std::cell::Cell::new(None) };
}

/// Types `text` and Return in the newest terminal, for the debug demo.
#[cfg(debug_assertions)]
pub fn run_command(text: &str) {
    if let Some(session) = NEWEST.with(|newest| newest.get()) {
        session.write(format!("{text}\r").into_bytes());
    }
}

/// The text of the newest terminal, scrollback and screen, for tests.
#[cfg(test)]
pub fn newest_text() -> String {
    NEWEST
        .with(|newest| newest.get())
        .and_then(Session::api)
        .map(|api| api.text())
        .unwrap_or_default()
}

/// Text size of the cells.
const FONT_SIZE: f32 = 13.0;
/// A row's height.
const LINE_HEIGHT: f32 = 16.0;
/// How many lines scrolled off the top are kept.
const SCROLLBACK: u32 = 10_000;

/// The shell and what the panel shows about it.
#[derive(Clone, Copy)]
struct Session {
    /// The panel's owner: the task reading the shell's output lives as
    /// long as the panel, not as the Restart button that started it.
    owner: Owner,
    cwd: Stored<PathBuf>,
    pty: Stored<Option<Pty>>,
    events: Stored<Option<Spawned<()>>>,
    /// The terminal's size in cells, once it is laid out.
    size: Stored<Option<(u16, u16)>>,
    view: ComponentRef<Terminal>,
    title: Signal<Option<SharedString>>,
    error: Signal<Option<SharedString>>,
    running: Signal<bool>,
    focused: Signal<bool>,
}

impl Session {
    fn api(self) -> Option<std::rc::Rc<TerminalApi>> {
        self.view.api::<TerminalApi>()
    }

    /// Starts (or restarts) the shell, at the terminal's size.
    fn start(self) {
        let Some((columns, lines)) = self.size.with(|size| *size) else {
            return;
        };
        self.title.set(None);
        // The new shell starts on a clear screen.
        if self.pty.with(|pty| pty.take()).is_some()
            && let Some(api) = self.api()
        {
            api.reset();
        }
        let cwd = self.cwd.with(|cwd| cwd.clone());
        match Pty::spawn(&cwd, columns, lines) {
            Ok((pty, events)) => {
                self.pty.replace(Some(pty));
                self.error.set(None);
                self.running.set(true);
                let task = self.owner.run(|| spawn(self.show_output(events)));
                if let Some(old) = self.events.with(|slot| slot.replace(task)) {
                    old.cancel();
                }
            }
            Err(err) => {
                self.running.set(false);
                self.error
                    .set(Some(format!("Could not start a shell: {err}").into()));
            }
        }
    }

    /// Feeds what the shell prints to the terminal until the shell is gone.
    async fn show_output(self, events: async_channel::Receiver<PtyEvent>) {
        while let Ok(event) = events.recv().await {
            let mut exited = matches!(event, PtyEvent::Exit);
            let mut bytes = match event {
                PtyEvent::Output(bytes) => bytes,
                PtyEvent::Exit => Vec::new(),
            };
            // What else came meanwhile goes in one write: the terminal
            // redraws once.
            loop {
                match events.try_recv() {
                    Ok(PtyEvent::Output(more)) => bytes.extend(more),
                    Ok(PtyEvent::Exit) => exited = true,
                    Err(_) => break,
                }
            }
            if !bytes.is_empty()
                && let Some(api) = self.api()
            {
                api.write_bytes(&bytes);
            }
            if exited {
                self.running.set(false);
            }
        }
    }

    fn write(self, bytes: impl Into<Vec<u8>>) {
        self.pty.with(|pty| {
            if let Some(pty) = pty {
                pty.write(bytes);
            }
        });
    }

    fn resized(self, columns: u16, lines: u16) {
        // A hidden tab or panel lays out at no size: the shell keeps its own.
        if !laid_out(columns, lines) {
            return;
        }
        let first = self.size.replace(Some((columns, lines))).is_none();
        if first {
            self.start();
        } else {
            self.pty.with(|pty| {
                if let Some(pty) = pty {
                    pty.resize(columns, lines);
                }
            });
        }
    }

    /// Clears the screen and scrollback, as ⌘K does in macOS terminals.
    fn clear(self) {
        if let Some(api) = self.api() {
            api.write_bytes(b"\x1b[3J\x1b[H\x1b[2J");
        }
        // Ctrl-L has the shell draw its prompt again, at the top.
        self.write(vec![0x0c]);
    }

    fn focus(self) {
        if let Some(api) = self.api() {
            api.focus();
        }
    }
}

/// Whether a size in cells is one a layout gave the terminal on screen,
/// not the single cell a hidden one gets.
fn laid_out(columns: u16, lines: u16) -> bool {
    columns > 1 && lines > 1
}

/// NSH's emulator, kept at its size while the terminal is hidden: a hidden
/// view is laid out at no size, which would cut every line to one column.
struct Emulator(VtEmulator);

impl TerminalEmulator for Emulator {
    fn feed(&mut self, bytes: &[u8]) {
        self.0.feed(bytes);
    }

    fn resize(&mut self, size: TerminalSize) {
        if laid_out(size.cols, size.rows) {
            self.0.resize(size);
        }
    }

    fn line_count(&self) -> usize {
        self.0.line_count()
    }

    fn line(&self, index: usize) -> TerminalLine {
        self.0.line(index)
    }

    fn cursor(&self) -> Option<nsh_base::TerminalCursor> {
        self.0.cursor()
    }

    fn cursor_position(&self) -> nsh_base::TerminalCursor {
        self.0.cursor_position()
    }

    fn take_events(&mut self) -> Vec<TerminalEmulatorEvent> {
        self.0.take_events()
    }

    fn modes(&self) -> TerminalModes {
        self.0.modes()
    }
}

/// Gives the terminals below [`Emulator`]s; called in a component's body
/// (a component sees what those above it provide).
pub fn provide_emulator() {
    provide_context(TerminalEmulatorFactory::new(|size, scrollback| {
        Box::new(Emulator(VtEmulator::new(size, scrollback)))
    }));
}

pub fn terminal(ws: Ws, cwd: PathBuf) -> AnyElement {
    let session = Session {
        owner: Owner::current(),
        cwd: stored(cwd),
        pty: stored(None),
        events: stored(None),
        size: stored(None),
        view: component_ref::<Terminal>(),
        title: signal(None),
        error: signal(None),
        running: signal(false),
        focused: signal(false),
    };
    NEWEST.with(|newest| newest.set(Some(session)));
    let area = element_ref();
    area.on_focus_in(move || session.focused.set(true));
    area.on_focus_out(move || session.focused.set(false));
    effect(move || {
        if session.focused.get() {
            bind_keys(session);
        }
    });
    // Opening the panel gives it the keyboard; a tab that hides keeps
    // whether it had it, and gets it back when it shows again.
    let was_open = stored(false);
    let had_keyboard = stored(false);
    effect(move || {
        let open = ws.terminal_open.get();
        let was = was_open.replace(open);
        let opened = open && !was;
        if !ws.on_screen.get() {
            had_keyboard.replace(session.focused.get_untracked());
        } else if opened || (open && had_keyboard.replace(false)) {
            set_timeout(Duration::from_millis(30), move || session.focus());
        }
    });
    cleanup(move || {
        NEWEST.with(|newest| newest.set(None));
        if let Some(task) = session.events.with(Option::take) {
            task.cancel();
        }
        // Hangs the shell up.
        session.pty.replace(None);
    });

    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(c("terminal-background"))
        .child(header(ws, session))
        .child(
            view()
                .element_ref(&area)
                .flex_1()
                .min_h(px(0.0))
                .cursor(Cursor::Text)
                .test_id("terminal")
                .child(dynamic(move || {
                    session.error.get().map(|error| {
                        view()
                            .p_2()
                            .child(text(error).text_sm().text_color(c("danger")))
                    })
                }))
                .child(
                    term_view()
                        .component_ref(&session.view)
                        .scrollback(SCROLLBACK)
                        .font_family(Some(SharedString::from(font_family())))
                        .font_size(px(FONT_SIZE))
                        .line_height(px(LINE_HEIGHT))
                        .accessibility_label(Some(SharedString::from("Terminal input")))
                        // A block under the letter while the terminal has the
                        // keyboard, an outline when it does not.
                        .cursor_class(move || {
                            Some(SharedString::from(if session.focused.get() {
                                "bg-foreground/50"
                            } else {
                                "border border-foreground/60"
                            }))
                        })
                        .on_data(move |data: &SharedString| session.write(data.as_bytes()))
                        .on_resize(move |event: &TerminalEvent| {
                            if let TerminalEvent::Resize(columns, lines) = event {
                                let clamp = |n: u32| n.min(u16::MAX.into()) as u16;
                                session.resized(clamp(*columns), clamp(*lines));
                            }
                        })
                        .on_title_change(move |title: &SharedString| {
                            session.title.set(Some(title.clone()))
                        })
                        .flex_1()
                        .px_2()
                        .py_1(),
                ),
        )
        .into_element()
}

fn font_family() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(target_os = "windows") {
        "Consolas"
    } else {
        "monospace"
    }
}

fn header(ws: Ws, session: Session) -> View {
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .h(px(30.0))
        .pl_3()
        .pr_1()
        .gap_2()
        .border_b_1()
        .border_color(c("border"))
        .bg(c("sidebar"))
        .child(icon(Icon::SquareTerminal, 13.0, c("muted-foreground")))
        .child(text("Terminal").text_xs().font_weight(FontWeight::MEDIUM))
        .child(
            line(move || {
                session
                    .title
                    .get()
                    .unwrap_or_else(|| session.cwd.with(|cwd| display_name(cwd)).into())
            })
            .flex_1()
            .text_xs()
            .text_color(c("muted-foreground")),
        )
        .child(when(
            move || !session.running.get(),
            move || {
                btn(
                    Tone::Ghost,
                    BtnSize::Tiny,
                    Some(Icon::RotateCcw),
                    Some("Restart".into()),
                    move || {
                        session.start();
                        session.focus();
                    },
                )
                .test_id("terminal-restart")
            },
        ))
        .child(
            icon_button(
                Icon::X,
                format!("Hide Terminal ({})", key_label("ctrl+`")),
                move || ws.toggle_terminal(),
            )
            .test_id("terminal-hide"),
        )
}

/// What the keys NSH's terminal leaves unbound send, as xterm sends them:
/// function keys, modified arrows and editing keys, Control punctuation and
/// Option as Meta for the shell's word moves. They win over the app's
/// shortcuts while the terminal has the keyboard.
const KEYS: &[(&str, &str)] = &[
    ("f1", "\x1bOP"),
    ("f2", "\x1bOQ"),
    ("f3", "\x1bOR"),
    ("f4", "\x1bOS"),
    ("f5", "\x1b[15~"),
    ("f6", "\x1b[17~"),
    ("f7", "\x1b[18~"),
    ("f8", "\x1b[19~"),
    ("f9", "\x1b[20~"),
    ("f10", "\x1b[21~"),
    ("f11", "\x1b[23~"),
    ("f12", "\x1b[24~"),
    ("insert", "\x1b[2~"),
    ("shift+enter", "\r"),
    ("alt+enter", "\x1b\r"),
    ("shift+up", "\x1b[1;2A"),
    ("shift+down", "\x1b[1;2B"),
    ("shift+right", "\x1b[1;2C"),
    ("shift+left", "\x1b[1;2D"),
    ("shift+home", "\x1b[1;2H"),
    ("shift+end", "\x1b[1;2F"),
    ("shift+delete", "\x1b[3;2~"),
    ("alt+up", "\x1b[1;3A"),
    ("alt+down", "\x1b[1;3B"),
    ("alt+home", "\x1b[1;3H"),
    ("alt+end", "\x1b[1;3F"),
    ("alt+delete", "\x1b[3;3~"),
    ("ctrl+up", "\x1b[1;5A"),
    ("ctrl+down", "\x1b[1;5B"),
    ("ctrl+right", "\x1b[1;5C"),
    ("ctrl+left", "\x1b[1;5D"),
    ("ctrl+home", "\x1b[1;5H"),
    ("ctrl+end", "\x1b[1;5F"),
    ("ctrl+delete", "\x1b[3;5~"),
    ("ctrl+backspace", "\x08"),
    ("ctrl+space", "\x00"),
    ("ctrl+[", "\x1b"),
    ("ctrl+]", "\x1d"),
    ("ctrl+\\", "\x1c"),
    ("ctrl+/", "\x1f"),
    ("alt+b", "\x1bb"),
    ("alt+f", "\x1bf"),
    ("alt+d", "\x1bd"),
    ("alt+.", "\x1b."),
];

/// Whether the desktop keeps `keystroke` for itself on `os` (F11 toggles
/// full screen on Windows and Linux): NSH refuses to bind such a key, with
/// a panic, so the terminal leaves it to the desktop.
fn reserved(keystroke: &str, os: nsh_core::platform::Os, apple: bool) -> bool {
    nsh_core::keymap::Keystroke::parse_with(keystroke, apple)
        .is_ok_and(|parsed| parsed.reserved(os).is_some())
}

/// Binds [`KEYS`] and ⌘K, for as long as the calling scope lives.
fn bind_keys(session: Session) {
    let (os, apple) = (os(), apple_keys());
    let bind = |keystroke: &str, run: Box<dyn Fn()>| {
        on_key_with(
            keystroke,
            KeyOptions {
                when: When::Always,
                repeat: true,
                // They are the keys of the focused input.
                for_focus: true,
                ..Default::default()
            },
            move |_| run(),
        );
    };
    for &(keystroke, bytes) in KEYS {
        if reserved(keystroke, os, apple) {
            continue;
        }
        bind(keystroke, Box::new(move || session.write(bytes.as_bytes())));
    }
    bind("mod+k", Box::new(move || session.clear()));
}

#[cfg(test)]
mod tests {
    use super::{KEYS, reserved};
    use nsh_core::platform::Os;

    #[test]
    fn every_key_parses() {
        for apple in [true, false] {
            for (keys, _) in KEYS {
                nsh_core::keymap::Keystroke::parse_with(keys, apple).unwrap();
            }
        }
    }

    /// The keys NSH would refuse to bind (with a panic, the app's end) are
    /// the ones the terminal skips: F11 off the Mac, nothing on it.
    #[test]
    fn skips_the_keys_each_desktop_keeps() {
        let skipped = |os, apple| {
            KEYS.iter()
                .map(|(keys, _)| *keys)
                .filter(|keys| reserved(keys, os, apple))
                .collect::<Vec<_>>()
        };
        assert_eq!(skipped(Os::Windows, false), ["f11"]);
        assert_eq!(skipped(Os::Linux, false), ["f11"]);
        assert!(skipped(Os::MacOs, true).is_empty());
        assert!(reserved("f11", Os::Windows, false));
        assert!(reserved("f11", Os::Linux, false));
        assert!(!reserved("f11", Os::MacOs, true));
        assert!(!reserved("f12", Os::Windows, false));
    }
}
