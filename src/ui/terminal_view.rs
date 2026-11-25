//! The terminal panel under the main pane: draws the shell's screen on a
//! canvas and turns keys, the mouse and the clipboard into what the shell
//! expects.
//!
//! NSH has no raw key events for plain views, so a hidden text input holds
//! the keyboard focus: what it receives as text goes to the shell, and while
//! it is focused the keys a shell needs (arrows, Control letters, Tab, ...)
//! are bound to send their bytes.

use std::path::PathBuf;
use std::time::Duration;

use alacritty_terminal::grid::{Dimensions as _, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorShape, NamedColor, Rgb};
use nsh_base::input;
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{Size as BtnSize, Tone, btn, c, icon, icon_button, tok};
use super::shell::Shell;
use super::state::Ws;
use crate::app::display_name;
use crate::terminal::{Key, Size, TermMode, Terminal, TerminalEvent, key_bytes, paste_bytes};

thread_local! {
    /// The session whose input has the keyboard focus, for the menu bar's
    /// Copy and Paste.
    static FOCUSED: std::cell::Cell<Option<Session>> = const { std::cell::Cell::new(None) };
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

/// Copies the focused terminal's selection; false when no terminal has the
/// keyboard focus.
pub fn copy_selection() -> bool {
    FOCUSED
        .with(|focused| focused.get())
        .map(Session::copy)
        .is_some()
}

/// Pastes into the focused terminal; false when no terminal has the
/// keyboard focus.
pub fn paste_clipboard() -> bool {
    FOCUSED
        .with(|focused| focused.get())
        .map(Session::paste)
        .is_some()
}

/// Text size of the grid.
const FONT_SIZE: f32 = 13.0;
/// Space between the grid and the panel's edges.
const PAD_X: f32 = 8.0;
const PAD_Y: f32 = 4.0;

/// The shell, its screen, and what the panel shows about it.
#[derive(Clone, Copy)]
struct Session {
    cwd: Stored<PathBuf>,
    terminal: Stored<Option<Terminal>>,
    events: Stored<Option<Spawned<()>>>,
    /// Bumped whenever the screen changed, to draw it again.
    tick: Signal<u64>,
    title: Signal<Option<SharedString>>,
    error: Signal<Option<SharedString>>,
    running: Signal<bool>,
    /// A cell's size in points, measured from the font.
    cell: Signal<(f32, f32)>,
    focused: Signal<bool>,
    /// The last press, to count double and triple clicks.
    last_press: Stored<(f64, u32)>,
    input: ElementRef,
    /// The hidden input's text, emptied as soon as it is sent. NSH sends a
    /// value only when it differs from the last one, so emptying alternates
    /// between "" and [`BLANK`].
    typed: Signal<String>,
}

impl Session {
    fn redraw(self) {
        self.tick.update(|tick| *tick = tick.wrapping_add(1));
    }

    /// Starts (or restarts) the shell.
    fn start(self) {
        // The real size comes with the first layout.
        let (width, height) = self.cell.get_untracked();
        let size = Size {
            columns: 80,
            lines: 24,
            cell_width: width as u16,
            cell_height: height as u16,
        };
        self.title.set(None);
        let cwd = self.cwd.with(|cwd| cwd.clone());
        match Terminal::spawn(&cwd, size) {
            Ok((terminal, events)) => {
                self.terminal.with(|slot| *slot = Some(terminal));
                self.error.set(None);
                self.running.set(true);
                let task = spawn(async move {
                    while let Ok(event) = events.recv().await {
                        self.handle(event);
                    }
                });
                if let Some(old) = self.events.with(|slot| slot.replace(task)) {
                    old.cancel();
                }
            }
            Err(err) => {
                self.terminal.with(|slot| *slot = None);
                self.running.set(false);
                self.error
                    .set(Some(format!("Could not start a shell: {err}").into()));
            }
        }
        self.redraw();
    }

    fn handle(self, event: TerminalEvent) {
        match event {
            TerminalEvent::Wakeup | TerminalEvent::MouseCursorDirty => self.redraw(),
            TerminalEvent::Title(title) => self.title.set(Some(title.into())),
            TerminalEvent::ResetTitle => self.title.set(None),
            TerminalEvent::PtyWrite(text) => self.write(text.into_bytes()),
            TerminalEvent::ClipboardStore(_, text) => {
                drop(set_clipboard(text));
            }
            TerminalEvent::ClipboardLoad(_, format) => {
                spawn(async move {
                    let text = clipboard_string().await;
                    self.write(format(&text).into_bytes());
                });
            }
            TerminalEvent::TextAreaSizeRequest(format) => {
                let reply = self.with(|terminal| format(terminal.size().into()));
                if let Some(reply) = reply {
                    self.write(reply.into_bytes());
                }
            }
            TerminalEvent::ColorRequest(index, format) => {
                let palette = Palette::now();
                let reply = self.with(|terminal| {
                    let color = terminal.with_term(|term| term.colors()[index]);
                    format(color.unwrap_or_else(|| palette.rgb_at(index)))
                });
                if let Some(reply) = reply {
                    self.write(reply.into_bytes());
                }
            }
            TerminalEvent::Exit | TerminalEvent::ChildExit(_) => {
                self.terminal.with(|slot| *slot = None);
                self.running.set(false);
                self.redraw();
            }
            TerminalEvent::Bell | TerminalEvent::CursorBlinkingChange => {}
        }
    }

    fn with<R>(self, f: impl FnOnce(&Terminal) -> R) -> Option<R> {
        self.terminal.with(|terminal| terminal.as_ref().map(f))
    }

    fn write(self, bytes: Vec<u8>) {
        self.with(|terminal| terminal.write(bytes));
    }

    fn app_cursor(self) -> bool {
        self.with(|terminal| terminal.with_term(|term| term.mode().contains(TermMode::APP_CURSOR)))
            .unwrap_or(false)
    }

    /// Sends the key named `name` as xterm would.
    fn send(self, name: &str, ctrl: bool, alt: bool, shift: bool) {
        let key = Key {
            name,
            text: None,
            ctrl,
            alt,
            shift,
            app_cursor: self.app_cursor(),
        };
        if let Some(bytes) = key_bytes(key) {
            self.clear_selection();
            self.write(bytes);
        }
    }

    /// Sends typed text.
    fn type_text(self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.clear_selection();
        self.write(text.as_bytes().to_vec());
    }

    fn clear_selection(self) {
        self.with(|terminal| terminal.with_term(|term| term.selection = None));
    }

    fn copy(self) {
        let text = self
            .with(|terminal| terminal.with_term(|term| term.selection_to_string()))
            .flatten();
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            drop(set_clipboard(text));
        }
    }

    fn paste(self) {
        spawn(async move {
            let text = clipboard_string().await;
            if text.is_empty() {
                return;
            }
            self.with(|terminal| {
                let bracketed =
                    terminal.with_term(|term| term.mode().contains(TermMode::BRACKETED_PASTE));
                terminal.write(paste_bytes(&text, bracketed));
            });
        });
    }

    /// Clears the screen and scrollback, as ⌘K does in macOS terminals.
    fn clear(self) {
        self.with(|terminal| {
            terminal.with_term(|term| term.grid_mut().clear_history());
            // Ctrl-L redraws the prompt at the top.
            terminal.write(vec![0x0c]);
        });
        self.redraw();
    }

    /// Scrolls the scrollback by `lines` (up is positive), or sends arrows
    /// to a full-screen program that asked for them.
    fn scroll(self, lines: i32) {
        self.with(|terminal| {
            let alternate = terminal.with_term(|term| {
                term.mode()
                    .contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
            });
            if alternate {
                let arrow = if lines > 0 { "\x1bOA" } else { "\x1bOB" };
                terminal.write(arrow.repeat(lines.unsigned_abs() as usize).into_bytes());
            } else {
                terminal.with_term(|term| term.scroll_display(Scroll::Delta(lines)));
            }
        });
        self.redraw();
    }

    fn page(self) -> i32 {
        self.with(|terminal| i32::from(terminal.size().lines).max(2) - 1)
            .unwrap_or(10)
    }

    /// Fits the grid to the panel's inner size.
    fn fit(self, width: f32, height: f32) {
        // A hidden tab lays out at no size; the shell keeps its own.
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let (cell_width, cell_height) = self.cell.get_untracked();
        let columns = ((width - 2.0 * PAD_X) / cell_width).floor().max(2.0) as u16;
        let lines = ((height - 2.0 * PAD_Y) / cell_height).floor().max(1.0) as u16;
        self.terminal.with(|terminal| {
            if let Some(terminal) = terminal {
                terminal.resize(Size {
                    columns,
                    lines,
                    cell_width: cell_width as u16,
                    cell_height: cell_height as u16,
                });
            }
        });
        self.redraw();
    }

    /// The grid cell under a point of the canvas.
    fn cell_at(self, at: Point<Points>) -> Option<(GridPoint, Side)> {
        let (cell_width, cell_height) = self.cell.get_untracked();
        self.with(|terminal| {
            let size = terminal.size();
            let x = (at.x.0 - PAD_X) / cell_width;
            let y = (at.y.0 - PAD_Y) / cell_height;
            let column = (x.max(0.0) as usize).min(usize::from(size.columns).saturating_sub(1));
            let row = (y.max(0.0) as i32).min(i32::from(size.lines) - 1);
            let side = if x.fract() < 0.5 {
                Side::Left
            } else {
                Side::Right
            };
            let offset = terminal.with_term(|term| term.grid().display_offset()) as i32;
            (GridPoint::new(Line(row - offset), Column(column)), side)
        })
    }

    fn press(self, event: &ResponderEvent) {
        self.input.focus();
        let (last_time, last_count) = self.last_press.with(|last| *last);
        let count = if event.timestamp - last_time < 400.0 {
            last_count % 3 + 1
        } else {
            1
        };
        self.last_press.replace((event.timestamp, count));
        let Some((point, side)) = self.cell_at(event.location) else {
            return;
        };
        let kind = match count {
            2 => SelectionType::Semantic,
            3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        self.with(|terminal| {
            terminal.with_term(|term| term.selection = Some(Selection::new(kind, point, side)))
        });
        self.redraw();
    }

    fn drag(self, event: &ResponderEvent) {
        if let Some((point, side)) = self.cell_at(event.location) {
            self.with(|terminal| {
                terminal.with_term(|term| {
                    if let Some(selection) = &mut term.selection {
                        selection.update(point, side);
                    }
                })
            });
            self.redraw();
        }
    }

    fn release(self) {
        // A plain click leaves an empty selection behind; drop it.
        self.with(|terminal| {
            terminal.with_term(|term| {
                if term
                    .selection
                    .as_ref()
                    .is_some_and(|selection| selection.is_empty())
                {
                    term.selection = None;
                }
            })
        });
        self.redraw();
    }
}

pub fn terminal(ws: Ws, cwd: PathBuf) -> AnyElement {
    let font = format!("{FONT_SIZE}px {}", font_family());
    let metrics = text_metrics(&font, "m");
    let cell_width = measure_text(&font, "mmmmmmmmmm").0 / 10.0;
    let cell_height = metrics.height.0.max(FONT_SIZE * 1.25).round();
    let session = Session {
        cwd: stored(cwd),
        terminal: stored(None),
        events: stored(None),
        tick: signal(0),
        title: signal(None),
        error: signal(None),
        running: signal(false),
        cell: signal((cell_width.max(1.0), cell_height)),
        focused: signal(false),
        last_press: stored((f64::NEG_INFINITY, 0)),
        input: element_ref(),
        typed: signal(String::new()),
    };
    session.start();
    NEWEST.with(|newest| newest.set(Some(session)));
    // The keyboard stays behind when the tab hides, and comes back with it.
    let had_keyboard = stored(false);
    effect(move || {
        if !ws.on_screen.get() {
            had_keyboard.replace(session.focused.get_untracked());
        } else if had_keyboard.replace(false) {
            set_timeout(Duration::from_millis(30), move || session.input.focus());
        }
    });
    cleanup(move || {
        // Another tab's terminal may be the one that has the keyboard.
        if session.focused.get_untracked() {
            FOCUSED.with(|focused| focused.set(None));
            ws.shell.terminal_focused.set(false);
        }
        NEWEST.with(|newest| newest.set(None));
        if let Some(task) = session.events.with(Option::take) {
            task.cancel();
        }
        session.terminal.with(|slot| *slot = None);
    });

    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(c("terminal-background"))
        .child(header(ws, session))
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .cursor(Cursor::Text)
                .test_id("terminal")
                .on_layout(move |frame: &Bounds<Points>| {
                    session.fit(frame.size.width.0, frame.size.height.0)
                })
                .child(dynamic(move || {
                    session.error.get().map(|error| {
                        view()
                            .p_2()
                            .child(text(error).text_sm().text_color(c("danger")))
                    })
                }))
                .child(
                    canvas(move || draw(session, &font))
                        .flex_1()
                        .claim_touches(TouchClaim::on_start())
                        .on_responder_grant(move |event: &ResponderEvent| session.press(event))
                        .on_responder_move(move |event: &ResponderEvent| session.drag(event))
                        .on_responder_release(move |_: &ResponderEvent| session.release())
                        .on_responder_terminate(move |_: &ResponderEvent| session.release()),
                )
                .child(keyboard(session, ws.shell)),
        )
        .into_element()
}

fn font_family() -> String {
    if cfg!(target_os = "macos") {
        "Menlo".into()
    } else if cfg!(target_os = "windows") {
        "Consolas".into()
    } else {
        "monospace".into()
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
            text(move || {
                session
                    .title
                    .get()
                    .unwrap_or_else(|| session.cwd.with(|cwd| display_name(cwd)).into())
            })
            .flex_1()
            .min_w(px(0.0))
            .number_of_lines(1)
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
                        session.input.focus();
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

/// An empty-looking text for the hidden input (a zero-width space).
const BLANK: char = '\u{200B}';

/// The hidden input that holds the keyboard focus, and the keys bound
/// while it does.
fn keyboard(session: Session, shell: Shell) -> View {
    view()
        .absolute()
        .left(px(0.0))
        .bottom(px(0.0))
        .w(px(1.0))
        .h(px(1.0))
        .opacity(0.0)
        .child(
            input()
                .element_ref(&session.input)
                .value(move || session.typed.get())
                .caret(false)
                .auto_correct(false)
                .auto_capitalize(AutoCapitalize::None)
                .test_id("terminal-input")
                .label("Terminal input")
                .on_focus(move |_: &()| {
                    session.focused.set(true);
                    FOCUSED.with(|focused| focused.set(Some(session)));
                    shell.terminal_focused.set(true);
                })
                .on_blur(move |_: &()| {
                    session.focused.set(false);
                    FOCUSED.with(|focused| focused.set(None));
                    shell.terminal_focused.set(false);
                })
                .on_change(move |text: &str| {
                    let text = text.replace(BLANK, "");
                    if text.is_empty() {
                        return;
                    }
                    session.type_text(&text);
                    session.typed.update(|typed| {
                        *typed = if typed.is_empty() {
                            BLANK.to_string()
                        } else {
                            String::new()
                        }
                    });
                })
                .w(px(1.0))
                .h(px(1.0)),
        )
        .child(dynamic(move || {
            session.focused.get().then(|| {
                bind_keys(session);
                view()
            })
        }))
}

/// Binds the keys a shell needs, for as long as the calling scope lives.
fn bind_keys(session: Session) {
    let bind = |keystroke: &str, run: Box<dyn Fn()>| {
        on_key_with(
            keystroke,
            KeyOptions {
                when: When::Always,
                repeat: true,
                // They are the keys of the focused input: Return goes to
                // the shell, not to a press of the input.
                for_focus: true,
                ..Default::default()
            },
            move |_| run(),
        );
    };
    let named = [
        "enter",
        "backspace",
        "tab",
        "escape",
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "pageup",
        "pagedown",
        "delete",
        "insert",
        "f1",
        "f2",
        "f3",
        "f4",
        "f5",
        "f6",
        "f7",
        "f8",
        "f9",
        "f10",
        "f11",
        "f12",
    ];
    for name in named {
        bind(
            name,
            Box::new(move || session.send(name, false, false, false)),
        );
    }
    // Modified arrows and editing keys, for shells and editors.
    for name in [
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "delete",
        "backspace",
    ] {
        bind(
            &format!("alt+{name}"),
            Box::new(move || session.send(name, false, true, false)),
        );
        bind(
            &format!("ctrl+{name}"),
            Box::new(move || session.send(name, true, false, false)),
        );
        if !matches!(name, "backspace") {
            bind(
                &format!("shift+{name}"),
                Box::new(move || session.send(name, false, false, true)),
            );
        }
    }
    bind(
        "shift+tab",
        Box::new(move || session.send("tab", false, false, true)),
    );
    bind(
        "shift+enter",
        Box::new(move || session.send("enter", false, false, false)),
    );
    bind(
        "alt+enter",
        Box::new(move || session.send("enter", false, true, false)),
    );
    // Control letters and the punctuation xterm maps.
    for letter in 'a'..='z' {
        let name: &'static str = LETTERS[(letter as u8 - b'a') as usize];
        bind(
            &format!("ctrl+{letter}"),
            Box::new(move || session.send(name, true, false, false)),
        );
    }
    for (key, name) in [
        ("[", "["),
        ("]", "]"),
        ("\\", "\\"),
        ("/", "/"),
        ("space", "space"),
    ] {
        bind(
            &format!("ctrl+{key}"),
            Box::new(move || session.send(name, true, false, false)),
        );
    }
    // Option as Meta: alt-b and alt-f move by words in shells.
    for (letter, name) in [('b', "b"), ('f', "f"), ('d', "d"), ('.', ".")] {
        bind(
            &format!("alt+{letter}"),
            Box::new(move || session.send(name, false, true, false)),
        );
    }
    // The scrollback (no wheel events reach plain views in NSH).
    bind(
        "shift+pageup",
        Box::new(move || session.scroll(session.page())),
    );
    bind(
        "shift+pagedown",
        Box::new(move || session.scroll(-session.page())),
    );
    bind("shift+up", Box::new(move || session.scroll(1)));
    bind("shift+down", Box::new(move || session.scroll(-1)));
    bind("mod+up", Box::new(move || session.scroll(i32::MAX / 2)));
    bind(
        "mod+down",
        Box::new(move || {
            session
                .with(|t| t.with_term(|term| term.scroll_display(Scroll::Bottom)))
                .unwrap_or(())
        }),
    );
    bind("mod+c", Box::new(move || session.copy()));
    bind("mod+v", Box::new(move || session.paste()));
    bind("mod+k", Box::new(move || session.clear()));
    if !cfg!(target_os = "macos") {
        bind("ctrl+shift+c", Box::new(move || session.copy()));
        bind("ctrl+shift+v", Box::new(move || session.paste()));
    }
}

const LETTERS: [&str; 26] = [
    "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s",
    "t", "u", "v", "w", "x", "y", "z",
];

// --- Drawing ------------------------------------------------------------------

/// The 16 ANSI colors and defaults, matched to the light or dark theme.
#[derive(Clone, Copy)]
struct Palette {
    ansi: [Rgb; 16],
    foreground: Hsla,
    background: Hsla,
}

const fn ansi(hex: u32) -> Rgb {
    Rgb {
        r: (hex >> 16) as u8,
        g: (hex >> 8) as u8,
        b: hex as u8,
    }
}

const DARK: [Rgb; 16] = [
    ansi(0x000000),
    ansi(0xcd3131),
    ansi(0x0dbc79),
    ansi(0xe5e510),
    ansi(0x2472c8),
    ansi(0xbc3fbc),
    ansi(0x11a8cd),
    ansi(0xe5e5e5),
    ansi(0x666666),
    ansi(0xf14c4c),
    ansi(0x23d18b),
    ansi(0xf5f543),
    ansi(0x3b8eea),
    ansi(0xd670d6),
    ansi(0x29b8db),
    ansi(0xffffff),
];

const LIGHT: [Rgb; 16] = [
    ansi(0x000000),
    ansi(0xcd3131),
    ansi(0x00bc00),
    ansi(0x949800),
    ansi(0x0451a5),
    ansi(0xbc05bc),
    ansi(0x0598bc),
    ansi(0x555555),
    ansi(0x666666),
    ansi(0xcd3131),
    ansi(0x14ce14),
    ansi(0xb5ba00),
    ansi(0x0451a5),
    ansi(0xbc05bc),
    ansi(0x0598bc),
    ansi(0xa5a5a5),
];

fn hsla(color: Rgb) -> Hsla {
    rgb((u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)).into()
}

impl Palette {
    /// The palette for the appearance now (reading it subscribes).
    fn now() -> Self {
        Self {
            ansi: if dark() { DARK } else { LIGHT },
            foreground: color(tok("terminal-foreground")),
            background: color(tok("terminal-background")),
        }
    }

    /// One of the 256 indexed colors.
    fn rgb_at(&self, index: usize) -> Rgb {
        match index {
            0..16 => self.ansi[index],
            16..232 => {
                let index = index - 16;
                let level = |v: usize| if v == 0 { 0 } else { (55 + 40 * v) as u8 };
                Rgb {
                    r: level(index / 36),
                    g: level(index / 6 % 6),
                    b: level(index % 6),
                }
            }
            232..256 => {
                let gray = (8 + 10 * (index - 232)) as u8;
                Rgb {
                    r: gray,
                    g: gray,
                    b: gray,
                }
            }
            _ => ansi(0x808080),
        }
    }

    fn resolve(&self, color: AnsiColor, overrides: &dyn Fn(usize) -> Option<Rgb>) -> Hsla {
        match color {
            AnsiColor::Spec(rgb) => hsla(rgb),
            AnsiColor::Indexed(index) => {
                hsla(overrides(index.into()).unwrap_or_else(|| self.rgb_at(index.into())))
            }
            AnsiColor::Named(named) => {
                if let Some(rgb) = overrides(named as usize) {
                    return hsla(rgb);
                }
                match named {
                    NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Cursor => {
                        self.foreground
                    }
                    NamedColor::DimForeground => self.foreground.opacity(0.7),
                    NamedColor::Background => self.background,
                    named => {
                        let index = named as usize;
                        if index < 16 {
                            hsla(self.ansi[index])
                        } else {
                            // The dim colors follow the bright ones in order.
                            let base = index.saturating_sub(NamedColor::DimBlack as usize) % 8;
                            hsla(self.ansi[base]).opacity(0.7)
                        }
                    }
                }
            }
        }
    }
}

/// One stretch of a row drawn the same way.
struct Run {
    line: usize,
    column: usize,
    text: String,
    cells: usize,
    color: Hsla,
    background: Option<Hsla>,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

/// What a frame draws, copied out of the locked grid.
struct Frame {
    runs: Vec<Run>,
    cursor: Option<(usize, usize, CursorShape)>,
    cursor_color: Hsla,
}

fn build_frame(terminal: &Terminal, palette: &Palette, selection_color: Hsla) -> Frame {
    terminal.with_term(|term| {
        let colors = *term.colors();
        let overrides = |index: usize| colors[index];
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let selection = content.selection;
        let cursor_point = content.cursor.point;
        let mut runs: Vec<Run> = Vec::new();
        // The cursor's cell is a run of its own, so its letter can be drawn
        // in another color.
        let mut after_cursor = false;
        for cell in content.display_iter {
            let flags = cell.flags;
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let line = (cell.point.line.0 + offset) as usize;
            let column = cell.point.column.0;
            let mut fg = palette.resolve(cell.fg, &overrides);
            let mut bg = palette.resolve(cell.bg, &overrides);
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if flags.contains(Flags::DIM) {
                fg = fg.opacity(0.7);
            }
            if flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            let background = if selection.is_some_and(|range| range.contains(cell.point)) {
                Some(selection_color)
            } else {
                (bg != palette.background).then_some(bg)
            };
            let wide = flags.contains(Flags::WIDE_CHAR);
            let (bold, italic) = (flags.contains(Flags::BOLD), flags.contains(Flags::ITALIC));
            let underline = flags.intersects(Flags::ALL_UNDERLINES);
            let strike = flags.contains(Flags::STRIKEOUT);
            let c = if cell.c == '\0' || cell.c == '\t' {
                ' '
            } else {
                cell.c
            };
            let is_cursor = cell.point == cursor_point;
            let mergeable = !wide && !is_cursor && !after_cursor && cell.zerowidth().is_none();
            after_cursor = is_cursor;
            if let Some(last) = runs.last_mut()
                && mergeable
                && last.line == line
                && last.column + last.cells == column
                && last.color == fg
                && last.background == background
                && (last.bold, last.italic, last.underline, last.strike)
                    == (bold, italic, underline, strike)
                && last.cells == last.text.chars().count()
            {
                last.text.push(c);
                last.cells += 1;
                continue;
            }
            let mut text = String::from(c);
            if let Some(extra) = cell.zerowidth() {
                text.extend(extra);
            }
            runs.push(Run {
                line,
                column,
                text,
                cells: if wide { 2 } else { 1 },
                color: fg,
                background,
                bold,
                italic,
                underline,
                strike,
            });
        }
        let cursor = (content.cursor.shape != CursorShape::Hidden).then(|| {
            let point = content.cursor.point;
            (
                (point.line.0 + offset) as usize,
                point.column.0,
                content.cursor.shape,
            )
        });
        let cursor_color = colors[NamedColor::Cursor as usize]
            .map(hsla)
            .unwrap_or(palette.foreground);
        Frame {
            runs,
            cursor: cursor.filter(|(line, _, _)| *line < term.screen_lines()),
            cursor_color,
        }
    })
}

/// The screen as a drawing: backgrounds, the cursor, then the letters.
fn draw(session: Session, font: &str) -> Painter {
    session.tick.get();
    let palette = Palette::now();
    let selection_color = color(tok("selection")).opacity(0.6);
    let focused = session.focused.get();
    let (cell_width, cell_height) = session.cell.get();
    let mut painter = Painter::new();
    let Some(frame) = session.with(|terminal| build_frame(terminal, &palette, selection_color))
    else {
        return painter;
    };
    let at = |line: usize, column: usize| {
        (
            PAD_X + cell_width * column as f32,
            PAD_Y + cell_height * line as f32,
        )
    };
    for run in &frame.runs {
        if let Some(background) = run.background {
            let (x, y) = at(run.line, run.column);
            painter = painter.fill_color(background).fill_rect(
                x,
                y,
                cell_width * run.cells as f32,
                cell_height,
            );
        }
    }
    // A focused block cursor sits under its letter, which then takes the
    // background color; unfocused, it is an outline.
    let solid_block = |shape| focused && matches!(shape, CursorShape::Block);
    if let Some((line, column, shape)) = frame.cursor {
        let (x, y) = at(line, column);
        painter = painter.fill_color(frame.cursor_color);
        painter = match shape {
            CursorShape::Beam => painter.fill_rect(x, y, 2.0, cell_height),
            CursorShape::Underline => painter.fill_rect(x, y + cell_height - 2.0, cell_width, 2.0),
            shape if solid_block(shape) => painter.fill_rect(x, y, cell_width, cell_height),
            _ => painter
                .stroke_color(frame.cursor_color)
                .line_width(1.0)
                .stroke_rect(Bounds::new(
                    point(px(x + 0.5), px(y + 0.5)),
                    size(px(cell_width - 1.0), px(cell_height - 1.0)),
                )),
        };
    }
    painter = painter.text_baseline(nsh_core::canvas::CanvasTextBaseline::Middle);
    let mut current_font = String::new();
    for run in &frame.runs {
        if run.text.trim().is_empty() {
            continue;
        }
        let mut color = run.color;
        if let Some((line, column, shape)) = frame.cursor
            && solid_block(shape)
            && line == run.line
            && (run.column..run.column + run.cells).contains(&column)
        {
            color = palette.background;
        }
        let run_font = match (run.bold, run.italic) {
            (true, true) => format!("italic bold {font}"),
            (true, false) => format!("bold {font}"),
            (false, true) => format!("italic {font}"),
            (false, false) => font.to_string(),
        };
        if run_font != current_font {
            painter = painter.font(&run_font);
            current_font = run_font;
        }
        let (x, y) = at(run.line, run.column);
        painter = painter.fill_color(color);
        if run.cells == run.text.chars().count() {
            // Every letter on its cell, whatever the font says.
            let mut x = x;
            let mut stretch = String::new();
            let mut start = x;
            for ch in run.text.chars() {
                if ch == ' ' {
                    if !stretch.is_empty() {
                        painter = painter.fill_text(&stretch, start, y + cell_height / 2.0);
                        stretch.clear();
                    }
                } else {
                    if stretch.is_empty() {
                        start = x;
                    }
                    stretch.push(ch);
                }
                x += cell_width;
            }
            if !stretch.is_empty() {
                painter = painter.fill_text(&stretch, start, y + cell_height / 2.0);
            }
        } else {
            painter = painter.fill_text(&run.text, x, y + cell_height / 2.0);
        }
        let width = cell_width * run.cells as f32;
        if run.underline {
            painter = painter.fill_rect(x, y + cell_height - 2.0, width, 1.0);
        }
        if run.strike {
            painter = painter.fill_rect(x, y + cell_height / 2.0, width, 1.0);
        }
    }
    painter
}
