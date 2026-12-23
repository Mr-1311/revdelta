//! The terminal drawer under the main pane: NSH's terminals, each fed by a
//! pseudo-terminal. The first session is a shell here, in the project's
//! folder, and is always there; the drawer's + opens more, here or as ssh
//! sessions on the user's other machines (which the Machines tab and the
//! top bar open too), as many on each as the user wants. Each has a tab in
//! the drawer's strip, a machine's with its name in a pill (`Mac`, `Mac 2`),
//! so it is always plain which machine the keys go to; a hidden session
//! keeps running.
//!
//! NSH's terminal draws the screen and its scrollback (a list, so the wheel
//! scrolls it), takes the keyboard (text, arrows, Control letters,
//! macOS's line editing keys, bracketed pastes) and selects and copies
//! through the Edit menu's own Copy and Paste. The drawer runs the shells,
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
use super::kit::{
    Entry, Size as BtnSize, Toggled, Tone, btn, c, dropdown, icon, icon_button, item, line, tip,
    tok,
};
use super::machines::{self, How, Reach};
use super::shortcuts::Command;
use super::state::Ws;
use crate::app::display_name;
use crate::machine::ErrorKind;
use crate::terminal::{Program, Pty, PtyEvent};

/// Text size of the cells.
const FONT_SIZE: f32 = 13.0;
/// A row's height.
const LINE_HEIGHT: f32 = 16.0;
/// How many lines scrolled off the top are kept.
const SCROLLBACK: u32 = 10_000;

/// Which session: the machine it runs on (none for this one) and its
/// number among that machine's sessions, from 1. The shell here numbered 1
/// is always there; the others open from the drawer's + menu, the Machines
/// tab and the top bar.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionKey {
    /// The machine's id; `None` for this machine.
    pub machine: Option<String>,
    pub number: u32,
}

impl SessionKey {
    /// The first shell here, the one always there.
    pub const LOCAL: SessionKey = SessionKey {
        machine: None,
        number: 1,
    };

    /// The first session on machine `id`.
    pub fn on(id: &str) -> Self {
        Self {
            machine: Some(id.to_string()),
            number: 1,
        }
    }

    /// The same machine's session numbered `number`.
    pub fn nth(mut self, number: u32) -> Self {
        self.number = number;
        self
    }

    /// The first shell here.
    fn is_first_here(&self) -> bool {
        *self == Self::LOCAL
    }

    /// What its test ids end in: `local`, `mac`, then `local-2`, `mac-2`.
    fn slug(&self) -> String {
        let base = self.machine.as_deref().unwrap_or("local");
        match self.number {
            1 => base.to_string(),
            n => format!("{base}-{n}"),
        }
    }
}

/// A session with a tab of its own in the drawer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub key: SessionKey,
    /// The folder a machine's session opens in: the machine's copy of the
    /// repository; `None` for the machine's home, when no copy is known,
    /// and for a shell here (which starts in the project's folder).
    pub dir: Option<String>,
}

impl Opened {
    /// The first shell here.
    pub fn here() -> Self {
        Self {
            key: SessionKey::LOCAL,
            dir: None,
        }
    }
}

/// The drawer's sessions, part of a project's [`Ws`]: each tab has its own.
#[derive(Clone, Copy)]
pub struct TerminalState {
    /// The sessions, in the order their tabs show: the first shell here (on
    /// the project's machine, when it is only there), then the others in the
    /// order they were opened.
    pub opened: Signal<Vec<Opened>>,
    /// The one that is always there, and can't be closed.
    first: Stored<SessionKey>,
    /// The session the drawer shows.
    pub shown: Signal<SessionKey>,
    /// The sessions made, so one can be found by its key.
    live: Stored<Vec<(SessionKey, Session)>>,
    /// Moves on as each session is made: the strip, made before them,
    /// reads them again then.
    made: Signal<u64>,
}

impl TerminalState {
    pub fn new(first: Opened) -> Self {
        Self {
            first: stored(first.key.clone()),
            shown: signal(first.key.clone()),
            opened: signal(vec![first]),
            live: stored(Vec::new()),
            made: signal(0),
        }
    }

    /// Whether session `key` is the one that can't be closed.
    fn is_first(self, key: &SessionKey) -> bool {
        self.first.with(|first| first == key)
    }

    fn session(self, key: &SessionKey) -> Option<Session> {
        self.live
            .try_with(|live| {
                live.iter()
                    .find(|(made, _)| made == key)
                    .map(|(_, session)| *session)
            })
            .flatten()
    }

    /// Session `key`, read again once it is made (tracked).
    fn tracked(self, key: &SessionKey) -> Option<Session> {
        self.made.get();
        self.session(key)
    }

    /// Whether session `key` runs: its shell or ssh has not exited.
    pub fn running(self, key: &SessionKey) -> bool {
        self.session(key)
            .is_some_and(|session| session.running.get_untracked())
    }

    /// Whether session `key` has a tab.
    pub fn is_open(self, key: &SessionKey) -> bool {
        self.opened
            .with_untracked(|all| all.iter().any(|opened| opened.key == *key))
    }

    /// The sessions on machine `id` (`None`: here), in tab order.
    pub fn on_machine(self, id: Option<&str>) -> Vec<SessionKey> {
        self.opened.with_untracked(|all| {
            all.iter()
                .filter(|opened| opened.key.machine.as_deref() == id)
                .map(|opened| opened.key.clone())
                .collect()
        })
    }

    /// The folder session `key` opens in (tracked).
    fn dir_of(self, key: &SessionKey) -> Option<String> {
        self.opened.with(|all| {
            all.iter()
                .find(|opened| opened.key == *key)
                .and_then(|opened| opened.dir.clone())
        })
    }

    /// The next free number on machine `id`.
    fn next_number(self, id: Option<&str>) -> u32 {
        let taken: Vec<u32> = self.on_machine(id).iter().map(|key| key.number).collect();
        (1..).find(|n| !taken.contains(n)).unwrap_or(1)
    }

    /// Whether one of the sessions has the keyboard.
    fn has_keyboard(self) -> bool {
        self.live
            .try_with(|live| {
                live.iter()
                    .any(|(_, session)| session.focused.get_untracked())
            })
            .unwrap_or(false)
    }

    fn focus_shown(self) {
        if let Some(session) = self.session(&self.shown.get_untracked()) {
            session.focus();
        }
    }
}

/// Takes the keyboard from the terminal, as the drawer hides: keys typed
/// then must not reach a session nobody sees.
pub fn release_keyboard(ws: Ws) {
    if ws.terminal.has_keyboard() {
        dismiss_keyboard();
    }
}

/// Opens a terminal on machine `id`, in its copy of the selected
/// repository (its home when no copy is known), in a tab of the drawer
/// beside the shell here, which keeps running. The ssh is interactive: a
/// password or a new host key is asked in the terminal, for the user to
/// answer. A machine's session that is open already shows again, started
/// anew if it had ended: the one shown, else its first.
pub fn open_on_machine(ws: Ws, id: &str) {
    open_on_machine_in(ws, id, copy_of(ws, id));
}

/// Opens a terminal on machine `id` in `dir` (its home when `None`).
pub fn open_on_machine_in(ws: Ws, id: &str, dir: Option<String>) {
    if machines::machine_of(ws.shell, id).is_none() {
        return;
    }
    let state = ws.terminal;
    let shown = state.shown.get_untracked();
    let existing = if shown.machine.as_deref() == Some(id) {
        Some(shown)
    } else {
        state.on_machine(Some(id)).into_iter().next()
    };
    let Some(key) = existing else {
        new_session(ws, Some(id), dir);
        return;
    };
    if let Some(session) = state.session(&key)
        && !session.running.get_untracked()
    {
        // In the copy known now, which may have been found since.
        state.opened.update(|all| {
            if let Some(opened) = all.iter_mut().find(|opened| opened.key == key) {
                opened.dir = dir;
            }
        });
        session.start();
    }
    state.shown.set(key);
    ws.show_terminal();
}

/// Opens another session, on machine `id` (`None`: here), beside the
/// others, and shows it. A machine's opens in `dir`, its home when `None`.
pub fn new_session(ws: Ws, id: Option<&str>, dir: Option<String>) {
    if let Some(id) = id
        && machines::machine_of(ws.shell, id).is_none()
    {
        return;
    }
    let state = ws.terminal;
    let key = SessionKey {
        machine: id.map(str::to_string),
        number: state.next_number(id),
    };
    state.opened.update(|all| {
        all.push(Opened {
            key: key.clone(),
            dir: if id.is_some() { dir } else { None },
        })
    });
    state.shown.set(key);
    ws.show_terminal();
}

/// Another session on the machine the top bar has switched to, else here.
pub fn new_on_active_machine(ws: Ws) {
    if ws.project.with_untracked(Option::is_none) {
        ws.toggle_terminal();
        return;
    }
    match ws.active_machine.get_untracked() {
        Some(id) => {
            let dir =
                untracked(|| ws.active()).map(|repo| repo.path.to_string_lossy().into_owned());
            new_session(ws, Some(&id), dir);
        }
        None => new_session(ws, None, None),
    }
}

/// Closes session `key`, which hangs its program up; the tab before it
/// shows in its place. The first one stays.
pub fn close(ws: Ws, key: &SessionKey) {
    let state = ws.terminal;
    if state.is_first(key) {
        return;
    }
    if let Some(session) = state.session(key) {
        // Hung up while the session is whole, and the keyboard taken from
        // it before its view goes.
        session.hang_up();
        if session.focused.get_untracked() {
            dismiss_keyboard();
        }
    }
    if state.shown.with_untracked(|shown| shown == key) {
        let before = state.opened.with_untracked(|all| {
            let at = all.iter().position(|opened| opened.key == *key)?;
            all[..at].last().map(|opened| opened.key.clone())
        });
        state
            .shown
            .set(before.unwrap_or_else(|| state.first.with(|first| first.clone())));
    }
    state
        .opened
        .update(|all| all.retain(|opened| opened.key != *key));
}

/// Closes the sessions on machine `id`, which hangs their ssh up.
pub fn close_on_machine(ws: Ws, id: &str) {
    for key in ws.terminal.on_machine(Some(id)) {
        close(ws, &key);
    }
}

/// Shows session `key`, if it is still there.
fn show(ws: Ws, key: &SessionKey) {
    let state = ws.terminal;
    if state.is_open(key) && state.shown.with_untracked(|shown| shown != key) {
        state.shown.set(key.clone());
    }
}

/// Where machine `id` has its copy of the selected repository: the one
/// selected in the top bar or the Machines tab, else the first one found.
fn copy_of(ws: Ws, id: &str) -> Option<String> {
    let repo = ws.anchor_untracked()?.path;
    ws.remote_copy
        .with_untracked(|map| map.get(&(id.to_string(), repo.clone())).cloned())
        .or_else(|| untracked(|| machines::known(ws, &repo, id).copy))
        .or_else(|| {
            ws.shell.read_store(|store| {
                store
                    .machine_copies(id, &repo)
                    .and_then(|copies| copies.first().cloned())
            })
        })
}

/// The last folder of `dir`, a path on a machine of either kind.
fn folder_name(dir: &str) -> String {
    let trimmed = dir.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// Types `text` and Return in the session `ws` shows, for the debug demo.
#[cfg(debug_assertions)]
pub fn run_command(ws: Ws, text: &str) {
    let state = ws.terminal;
    if let Some(session) = state.session(&state.shown.get_untracked()) {
        session.write(format!("{text}\r").into_bytes());
    }
}

/// The text of session `key`, scrollback and screen, for tests.
#[cfg(test)]
pub fn text_of(ws: Ws, key: &SessionKey) -> String {
    ws.terminal
        .session(key)
        .and_then(Session::api)
        .map(|api| api.text())
        .unwrap_or_default()
}

/// A shell or ssh and what the drawer shows about it.
#[derive(Clone, Copy)]
struct Session {
    ws: Ws,
    /// The session's owner: the task reading its output lives as long as
    /// the session, not as the Restart button that started it.
    owner: Owner,
    /// Which session it is, and so the machine it runs on.
    key: Stored<SessionKey>,
    /// Where the program starts here: the shell's folder.
    cwd: Stored<PathBuf>,
    pty: Stored<Option<Pty>>,
    events: Stored<Option<Spawned<()>>>,
    /// The terminal's size in cells, once it is laid out.
    size: Stored<Option<(u16, u16)>>,
    view: ComponentRef<Terminal>,
    title: Signal<Option<SharedString>>,
    error: Signal<Option<SharedString>>,
    running: Signal<bool>,
    /// The program exited, and was not started again.
    ended: Signal<bool>,
    focused: Signal<bool>,
}

impl Session {
    fn api(self) -> Option<std::rc::Rc<TerminalApi>> {
        self.view.api::<TerminalApi>()
    }

    /// The machine it runs on, by id; none for a shell here.
    fn machine(self) -> Option<String> {
        self.key.with(|key| key.machine.clone())
    }

    /// What the session runs: the shell here, or an interactive ssh to its
    /// machine, in the folder its tab was last opened for.
    fn program(self) -> Result<Program, String> {
        let Some(id) = self.machine() else {
            return Ok(Program::Shell);
        };
        let Some(machine) = machines::machine_of(self.ws.shell, &id) else {
            return Err("This machine was removed.".to_string());
        };
        crate::machine::ssh::check_target(&machine.target).map_err(|err| err.message)?;
        let key = self.key.with(|key| key.clone());
        let dir = untracked(|| self.ws.terminal.dir_of(&key));
        let (program, args) = crate::machine::ssh::terminal_command(&machine, dir.as_deref());
        Ok(Program::Command(program, args))
    }

    /// Stops reading the program's output and hangs it up, if the session
    /// still has them: safe to call once its values are gone.
    fn hang_up(self) {
        if let Some(Some(task)) = self.events.try_with(Option::take) {
            task.cancel();
        }
        self.pty.try_with(Option::take);
    }

    /// Starts (or restarts) the program, at the terminal's size.
    fn start(self) {
        let Some((columns, lines)) = self.size.with(|size| *size) else {
            return;
        };
        self.title.set(None);
        // The old program's output stops being read before it is hung up:
        // its exit is not the new one's, whether that starts or not.
        if let Some(old) = self.events.with(Option::take) {
            old.cancel();
        }
        // The new program starts on a clear screen.
        if self.pty.with(|pty| pty.take()).is_some()
            && let Some(api) = self.api()
        {
            api.reset();
        }
        let remote = self.machine().is_some();
        let spawned = self.program().and_then(|program| {
            let cwd = self.cwd.with(|cwd| cwd.clone());
            Pty::spawn(&program, &cwd, columns, lines).map_err(|err| {
                if remote {
                    format!("Could not start ssh: {err}")
                } else {
                    format!("Could not start a shell: {err}")
                }
            })
        });
        match spawned {
            Ok((pty, events)) => {
                self.pty.replace(Some(pty));
                self.error.set(None);
                self.running.set(true);
                self.ended.set(false);
                let task = self.owner.run(|| spawn(self.show_output(events)));
                self.events.replace(Some(task));
            }
            Err(err) => {
                self.running.set(false);
                self.error.set(Some(err.into()));
            }
        }
    }

    /// Feeds what the program prints to the terminal until it is gone.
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
                self.ended.set(true);
                self.exited();
            }
        }
    }

    /// An ssh opened to fix a refused key or an untrusted host key has
    /// ended: the machine is asked again, which may work now.
    fn exited(self) {
        let Some(id) = self.machine() else {
            return;
        };
        let refused = matches!(
            untracked(|| machines::reach(self.ws, &id)),
            Some(Reach::Failed(err)) if matches!(err.kind, ErrorKind::Auth | ErrorKind::HostKey)
        );
        if refused {
            machines::probe_machine(self.ws, &id, How::FORCED);
        }
    }

    /// Whether the session is the one the drawer shows, on screen: keys and
    /// text typed reach only that one.
    fn visible(self) -> bool {
        let state = self.ws.terminal;
        let key = self.key.with(|key| key.clone());
        self.ws.terminal_open.get_untracked()
            && self.ws.on_screen.get_untracked()
            && state.shown.with_untracked(|shown| *shown == key)
    }

    /// Sends what the user typed, if they can see where it goes.
    fn typed(self, bytes: impl Into<Vec<u8>>) {
        if self.visible() {
            self.write(bytes);
        }
    }

    /// Sends what the terminal gives: what the user typed while it has the
    /// keyboard (only if they can see where it goes), and its answers to
    /// the program's queries, which a hidden session's program waits for
    /// too.
    fn data(self, bytes: impl Into<Vec<u8>>) {
        if !self.focused.get_untracked() || self.visible() {
            self.write(bytes);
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
        // A hidden tab, drawer or session lays out at no size: the program
        // keeps its own.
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

/// The drawer: the strip of sessions over the one shown. `cwd` is where
/// the shell here starts.
pub fn terminal(ws: Ws, cwd: PathBuf) -> AnyElement {
    let state = ws.terminal;
    follow_focus(ws);
    let here = cwd.clone();
    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(c("terminal-background"))
        .child(strip(ws, &cwd))
        .child(view().flex_1().min_h(px(0.0)).child(each(
            move || state.opened.get(),
            |opened| opened.key.clone(),
            move |opened, _| session_view(ws, opened.get_untracked().key, here.clone()),
        )))
        .into_element()
}

/// Opening the drawer, or showing another session, gives the shown one
/// the keyboard; a tab that hides keeps whether a session had it, and
/// gives it back when it shows again.
fn follow_focus(ws: Ws) {
    let state = ws.terminal;
    let was = stored((false, SessionKey::LOCAL));
    let had_keyboard = stored(false);
    effect(move || {
        let open = ws.terminal_open.get();
        let shown = state.shown.get();
        let (was_open, was_shown) = was.replace((open, shown.clone()));
        let moved = open && (!was_open || was_shown != shown);
        if !ws.on_screen.get() {
            had_keyboard.replace(untracked(|| state.has_keyboard()));
        } else if moved || (open && had_keyboard.replace(false)) {
            set_timeout(Duration::from_millis(30), move || state.focus_shown());
        }
    });
}

/// One session's terminal, laid out only while it shows.
fn session_view(ws: Ws, key: SessionKey, cwd: PathBuf) -> View {
    let state = ws.terminal;
    let machine = key.machine.clone();
    // `Mac`, `Mac 2`: as its tab says.
    let name = machine.as_deref().map(|id| {
        let name = machines::machine_of(ws.shell, id).map_or_else(|| id.to_string(), |m| m.name);
        match key.number {
            1 => name,
            n => format!("{name} {n}"),
        }
    });
    let session = Session {
        ws,
        owner: Owner::current(),
        key: stored(key.clone()),
        cwd: stored(cwd),
        pty: stored(None),
        events: stored(None),
        size: stored(None),
        view: component_ref::<Terminal>(),
        title: signal(None),
        error: signal(None),
        running: signal(false),
        ended: signal(false),
        focused: signal(false),
    };
    state.live.with(|live| {
        live.retain(|(made, _)| *made != key);
        live.push((key.clone(), session));
    });
    state.made.update(|made| *made += 1);
    let area = element_ref();
    // The platform may report the focus leaving after the session is gone.
    area.on_focus_in(move || {
        session.focused.try_set(true);
    });
    area.on_focus_out(move || {
        session.focused.try_set(false);
    });
    effect(move || {
        if session.focused.get() {
            bind_keys(session);
        }
    });
    let gone = key.clone();
    // Cleanups run after the session's own values are dropped (which hangs
    // its program up too): only what may outlive them is touched.
    cleanup(move || {
        state
            .live
            .try_with(|live| live.retain(|(made, _)| *made != gone));
        session.hang_up();
    });
    let test_id = if key.is_first_here() {
        "terminal".to_string()
    } else {
        format!("terminal-{}", key.slug())
    };
    let input_label = match (&name, key.number) {
        (Some(name), _) => format!("Terminal input on {name}"),
        (None, 1) => "Terminal input".to_string(),
        (None, n) => format!("Terminal input {n}"),
    };
    let shown = key.clone();
    view()
        .element_ref(&area)
        .flex_1()
        .min_h(px(0.0))
        .cursor(Cursor::Text)
        .test_id(&test_id)
        .style_when(
            move || state.shown.with(|key| *key != shown),
            |s| s.hidden(),
        )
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
                .accessibility_label(Some(SharedString::from(input_label)))
                // A block under the letter while the terminal has the
                // keyboard, an outline when it does not.
                .cursor_class(move || {
                    Some(SharedString::from(if session.focused.get() {
                        "bg-foreground/50"
                    } else {
                        "border border-foreground/60"
                    }))
                })
                .on_data(move |data: &SharedString| session.data(data.as_bytes()))
                .on_resize(move |event: &TerminalEvent| {
                    if let TerminalEvent::Resize(columns, lines) = event {
                        let clamp = |n: u32| n.min(u16::MAX.into()) as u16;
                        session.resized(clamp(*columns), clamp(*lines));
                    }
                })
                .on_title_change(move |title: &SharedString| {
                    session.title.try_set(Some(title.clone()));
                })
                .flex_1()
                .px_2()
                .py_1(),
        )
        .child(name.map(|name| ended_bar(session, key.slug(), name)))
}

/// Under a machine's session once its ssh has exited: that it ended, and
/// a way to connect again. `slug` ends its Restart's test id.
fn ended_bar(session: Session, slug: String, name: String) -> AnyElement {
    dynamic(move || {
        session.ended.get().then(|| {
            view()
                .flex_row()
                .flex_none()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .border_t_1()
                .border_color(c("border"))
                .bg(c("sidebar"))
                .test_id("terminal-ended")
                .child(icon(Icon::CircleX, 13.0, c("muted-foreground")))
                .child(
                    line(format!("The session on {name} ended"))
                        .flex_1()
                        .text_xs()
                        .text_color(c("muted-foreground")),
                )
                .child(
                    btn(
                        Tone::Secondary,
                        BtnSize::Tiny,
                        Some(Icon::RotateCcw),
                        Some("Restart".into()),
                        move || {
                            session.start();
                            session.focus();
                        },
                    )
                    .test_id(&format!("terminal-restart-{slug}")),
                )
        })
    })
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

/// The strip over the sessions: a tab each, the shown one's title, its
/// Restart once a shell here ended, + for another session, and Hide.
fn strip(ws: Ws, cwd: &std::path::Path) -> View {
    let state = ws.terminal;
    let here = display_name(cwd);
    let title_of_here = here.clone();
    let title = move || -> SharedString {
        let shown = state.shown.get();
        let session = state.tracked(&shown);
        if let Some(title) = session.and_then(|session| session.title.get()) {
            return title;
        }
        match &shown.machine {
            None => title_of_here.clone().into(),
            Some(id) => {
                let target = machines::machine_of(ws.shell, id)
                    .map_or_else(|| id.clone(), |machine| machine.target);
                match state.dir_of(&shown) {
                    Some(dir) => format!("{target}:{dir}").into(),
                    None => target.into(),
                }
            }
        }
    };
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .h(px(32.0))
        .pl_1p5()
        .pr_1()
        .gap_1()
        .border_b_1()
        .border_color(c("border"))
        .bg(c("sidebar"))
        .test_id("terminal-strip")
        .child(
            view()
                .flex_row()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .items_center()
                .gap_1()
                .child(each(
                    move || state.opened.get(),
                    |opened| opened.key.clone(),
                    move |opened, _| {
                        let key = opened.get_untracked().key;
                        match key.machine.clone() {
                            None => local_tab(ws, key, here.clone()),
                            Some(id) => remote_tab(ws, key, id),
                        }
                    },
                )),
        )
        .child(
            line(title)
                .flex_1()
                .min_w(px(40.0))
                .pl_2()
                .text_xs()
                .text_color(c("muted-foreground")),
        )
        .child(when(
            move || {
                let shown = state.shown.get();
                shown.machine.is_none()
                    && state
                        .tracked(&shown)
                        .is_some_and(|session| !session.running.get())
            },
            move || {
                btn(
                    Tone::Ghost,
                    BtnSize::Tiny,
                    Some(Icon::RotateCcw),
                    Some("Restart".into()),
                    move || {
                        if let Some(session) = state.session(&state.shown.get_untracked()) {
                            session.start();
                            session.focus();
                        }
                    },
                )
                .test_id("terminal-restart")
            },
        ))
        .child(new_button(ws))
        .child(
            icon_button(
                Icon::X,
                format!("Hide Terminal ({})", key_label("ctrl+`")),
                move || ws.toggle_terminal(),
            )
            .test_id("terminal-hide"),
        )
}

/// The + button for another session: one more shell here, or, once
/// machines are added, a menu of here and each machine.
fn new_button(ws: Ws) -> AnyElement {
    let hint = Command::NewTerminal.hint("New Terminal");
    dynamic(move || {
        let machines = ws.shell.machines.get();
        if machines.is_empty() {
            return icon_button(Icon::Plus, hint.clone(), move || {
                new_session(ws, None, None)
            })
            .test_id("terminal-new")
            .into_element();
        }
        let trigger = tip(
            btn(Tone::Ghost, BtnSize::Tiny, Some(Icon::Plus), None, || {})
                .label("New Terminal")
                .test_id("terminal-new"),
            hint.clone(),
        );
        view()
            .flex_none()
            .child(
                dropdown(trigger, move || new_entries(ws))
                    .placement(Placement::Top)
                    .align(Align::End),
            )
            .into_element()
    })
    .into_element()
}

/// The + menu: a new session here, or on each machine, in its copy of
/// the selected repository (its home when none is known).
fn new_entries(ws: Ws) -> Vec<Entry> {
    let here = untracked(|| ws.local_active())
        .map(|repo| display_name(&repo.path))
        .or_else(|| ws.project.get_untracked().map(|dir| display_name(&dir)))
        .unwrap_or_default();
    let mut entries = vec![Entry::Label("New Terminal".into())];
    // A project that is only on another machine has no folder here.
    if ws.home().is_none() {
        entries.push(
            item("This Machine", move || new_session(ws, None, None))
                .icon(Icon::HardDrive)
                .id("terminal-new-local")
                .detail(move || detail(here.clone())),
        );
        entries.push(Entry::Separator);
    }
    for machine in ws.shell.machines.get_untracked() {
        let id = machine.id.clone();
        let dir = copy_of(ws, &id);
        let place = dir.as_deref().map_or_else(|| "~".to_string(), folder_name);
        let open_dir = dir.clone();
        let open_id = id.clone();
        entries.push(
            item(machine.name.clone(), move || {
                new_session(ws, Some(&open_id), open_dir.clone())
            })
            .icon(machines::os_icon(&machine))
            .keywords(machine.target.clone())
            .id(format!("terminal-new-{id}"))
            .detail(move || detail(place.clone())),
        );
    }
    entries
}

/// A menu row's quiet text at its end.
fn detail(label: String) -> AnyElement {
    text(label)
        .flex_none()
        .pl_3()
        .text_size(px(12.0))
        .text_color(c("muted-foreground"))
        .into_element()
}

/// A session's tab: raised, as the terminal under it, while it shows.
fn tab(ws: Ws, key: SessionKey) -> View {
    let state = ws.terminal;
    let selected = {
        let key = key.clone();
        move || state.shown.with(|shown| *shown == key)
    };
    let raised = selected.clone();
    let edged = selected.clone();
    view()
        .flex_row()
        .flex_shrink(1.0)
        .min_w(px(64.0))
        .items_center()
        .gap_1p5()
        .h(px(24.0))
        .pl_2()
        .rounded(px(5.0))
        .border_1()
        .border_color(move || {
            if edged() {
                tok("border")
            } else {
                tok("border").opacity(0.0)
            }
        })
        .bg(move || {
            if raised() {
                tok("terminal-background")
            } else {
                tok("terminal-background").opacity(0.0)
            }
        })
        .hover(|s| s.bg(c("hover")))
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .toggled(selected)
        .on_press(move || {
            show(ws, &key);
        })
}

/// × at a tab's end, which closes its session.
fn close_button(ws: Ws, key: SessionKey, what: String) -> View {
    let slug = key.slug();
    tip(
        view()
            .flex_none()
            .size(px(18.0))
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .hover(|s| s.bg(c("hover")))
            .cursor(Cursor::Pointer)
            .role(AccessibilityRole::Button)
            .label(format!("Close the {what}"))
            .test_id(&format!("terminal-close-{slug}"))
            .on_press(move || close(ws, &key))
            .child(icon(Icon::X, 11.0, c("muted-foreground"))),
        format!("Close the {what}"),
    )
}

/// A shell here's tab: `local · <repository>`, `local 2 · <repository>`
/// with × for each but the first.
fn local_tab(ws: Ws, key: SessionKey, here: String) -> AnyElement {
    let state = ws.terminal;
    let number = key.number;
    let first = key.is_first_here();
    let name = if first {
        "local".to_string()
    } else {
        format!("local {number}")
    };
    let ended = {
        let key = key.clone();
        move || {
            state
                .tracked(&key)
                .is_some_and(|session| !session.running.get())
        }
    };
    let label = if first {
        format!("Terminal here, in {here}")
    } else {
        format!("Terminal {number} here, in {here}")
    };
    tab(ws, key.clone())
        .pr(px(if first { 8.0 } else { 3.0 }))
        .label(label)
        .test_id(&format!("terminal-tab-{}", key.slug()))
        .style_when(move || !first && ended(), |s| s.opacity(0.6))
        .child(icon(Icon::SquareTerminal, 13.0, c("muted-foreground")))
        .child(
            text(name)
                .flex_none()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(c("muted-foreground")),
        )
        .child(dot())
        .child(line(here).text_xs().text_color(c("foreground")))
        .child((!first).then(|| close_button(ws, key, format!("terminal {number} here"))))
        .into_element()
}

/// The tab of a session on machine `id`: its system's icon and its name
/// in a pill (`mac`, `mac 2`), the folder, and × to close it. Dimmed once
/// its ssh ended.
fn remote_tab(ws: Ws, key: SessionKey, id: String) -> AnyElement {
    let state = ws.terminal;
    let first = state.is_first(&key);
    let machine = machines::machine_of(ws.shell, &id);
    let name = machine
        .as_ref()
        .map_or_else(|| id.clone(), |machine| machine.name.clone());
    let which = machine.as_ref().map_or(Icon::Monitor, machines::os_icon);
    let target = machine
        .as_ref()
        .map_or_else(String::new, |machine| machine.target.clone());
    let numbered = match key.number {
        1 => name.clone(),
        n => format!("{name} {n}"),
    };
    let ended = {
        let key = key.clone();
        move || {
            state
                .tracked(&key)
                .is_some_and(|session| session.ended.get())
        }
    };
    let folder = {
        let key = key.clone();
        move || -> SharedString {
            state
                .dir_of(&key)
                .as_deref()
                .map_or_else(|| "~".to_string(), folder_name)
                .into()
        }
    };
    let hint = {
        let (key, name) = (key.clone(), name.clone());
        move || -> SharedString {
            let place = match state.dir_of(&key) {
                Some(dir) => format!("{target}:{dir}"),
                None => format!("{target}, in its home folder"),
            };
            format!("ssh on {name}: {place}").into()
        }
    };
    let what = match key.number {
        1 => format!("session on {name}"),
        n => format!("session {n} on {name}"),
    };
    let pill = view()
        .flex_none()
        .px_1p5()
        .rounded(px(4.0))
        .bg(move || tok("primary").opacity(0.14))
        .child(
            text(numbered.clone())
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c("primary"))
                .number_of_lines(1),
        );
    super::kit::tip_live(
        tab(ws, key.clone())
            .pr(px(if first { 8.0 } else { 3.0 }))
            .label(format!("Terminal on {numbered}"))
            .test_id(&format!("terminal-tab-{}", key.slug()))
            .style_when(ended, |s| s.opacity(0.6))
            .child(icon(which, 13.0, c("primary")))
            .child(pill)
            .child(dot())
            .child(line(folder).text_xs().text_color(c("foreground")))
            .child((!first).then(|| close_button(ws, key, what))),
        hint,
        Placement::Top,
    )
    .into_element()
}

fn dot() -> Text {
    text("·")
        .flex_none()
        .text_xs()
        .text_color(c("muted-foreground"))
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
        bind(keystroke, Box::new(move || session.typed(bytes.as_bytes())));
    }
    bind(
        "mod+k",
        Box::new(move || {
            if session.visible() {
                session.clear();
            }
        }),
    );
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
