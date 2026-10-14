//! The terminal panel under the main pane: draws the shell's screen and
//! turns keys, the mouse and the clipboard into what the shell expects.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use alacritty_terminal::grid::{Dimensions as _, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorShape, NamedColor, Rgb};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, Theme, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::actions;
use crate::app::display_name;
use crate::terminal::{Key, Size, TermMode, Terminal, TerminalEvent, key_bytes, paste_bytes};

actions!(
    terminal,
    [SendEscape, SendTab, SendBackTab, Copy, Paste, Clear]
);

pub fn init(cx: &mut App) {
    let context = Some("Terminal");
    cx.bind_keys([
        // Keys the window binds for itself belong to the shell in here.
        KeyBinding::new("escape", SendEscape, context),
        KeyBinding::new("tab", SendTab, context),
        KeyBinding::new("shift-tab", SendBackTab, context),
        KeyBinding::new("cmd-c", Copy, context),
        KeyBinding::new("cmd-v", Paste, context),
        KeyBinding::new("cmd-k", Clear, context),
        KeyBinding::new("ctrl-shift-c", Copy, context),
        KeyBinding::new("ctrl-shift-v", Paste, context),
    ]);
}

/// Where the grid was last drawn, for turning mouse positions into cells.
#[derive(Debug, Clone, Copy)]
struct Layout {
    origin: Point<Pixels>,
    cell: Size2,
}

#[derive(Debug, Clone, Copy)]
struct Size2 {
    width: Pixels,
    height: Pixels,
}

pub struct TerminalView {
    terminal: Option<Terminal>,
    /// The project folder the shell started in.
    cwd: PathBuf,
    title: Option<SharedString>,
    error: Option<SharedString>,
    focus_handle: FocusHandle,
    layout: Rc<Cell<Option<Layout>>>,
    /// Scroll left over from wheel deltas smaller than a line.
    scroll_rest: f32,
    selecting: bool,
    _events: Option<Task<()>>,
}

impl TerminalView {
    pub fn new(cwd: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            terminal: None,
            cwd,
            title: None,
            error: None,
            focus_handle: cx.focus_handle(),
            layout: Rc::new(Cell::new(None)),
            scroll_rest: 0.,
            selecting: false,
            _events: None,
        };
        this.start(cx);
        this
    }

    pub fn cwd(&self) -> &std::path::Path {
        &self.cwd
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }

    /// Types `text` and Return, for the debug demo.
    #[cfg(debug_assertions)]
    pub fn run_command(&self, text: &str) {
        self.write(format!("{text}\r").into_bytes());
    }

    /// Starts (or restarts) the shell.
    fn start(&mut self, cx: &mut Context<Self>) {
        // The real size arrives with the first frame.
        let size = Size {
            columns: 80,
            lines: 24,
            cell_width: 8,
            cell_height: 16,
        };
        self.title = None;
        match Terminal::spawn(&self.cwd, size) {
            Ok((terminal, events)) => {
                self.terminal = Some(terminal);
                self.error = None;
                self._events = Some(cx.spawn(async move |this, cx| {
                    loop {
                        // Tests poll: their scheduler refuses wakeups that
                        // come from the PTY reader's thread.
                        let event = if cfg!(test) {
                            match events.try_recv() {
                                Ok(event) => event,
                                Err(async_channel::TryRecvError::Empty) => {
                                    cx.background_executor()
                                        .timer(std::time::Duration::from_millis(10))
                                        .await;
                                    continue;
                                }
                                Err(_) => break,
                            }
                        } else {
                            match events.recv().await {
                                Ok(event) => event,
                                Err(_) => break,
                            }
                        };
                        let Ok(()) = this.update(cx, |this, cx| this.handle_event(event, cx))
                        else {
                            break;
                        };
                    }
                }));
            }
            Err(err) => {
                self.terminal = None;
                self.error = Some(format!("Could not start a shell: {err}").into());
            }
        }
        cx.notify();
    }

    fn handle_event(&mut self, event: TerminalEvent, cx: &mut Context<Self>) {
        let Some(terminal) = &self.terminal else {
            return;
        };
        match event {
            TerminalEvent::Wakeup | TerminalEvent::MouseCursorDirty => cx.notify(),
            TerminalEvent::Title(title) => {
                self.title = Some(title.into());
                cx.notify();
            }
            TerminalEvent::ResetTitle => {
                self.title = None;
                cx.notify();
            }
            TerminalEvent::PtyWrite(text) => terminal.write(text.into_bytes()),
            TerminalEvent::ClipboardStore(_, text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text))
            }
            TerminalEvent::ClipboardLoad(_, format) => {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap_or_default();
                terminal.write(format(&text).into_bytes());
            }
            TerminalEvent::TextAreaSizeRequest(format) => {
                terminal.write(format(terminal.size().into()).into_bytes())
            }
            TerminalEvent::ColorRequest(index, format) => {
                let palette = Palette::new(cx.theme());
                let color = terminal.with_term(|term| term.colors()[index]);
                let rgb = color.unwrap_or_else(|| palette.rgb_at(index));
                terminal.write(format(rgb).into_bytes());
            }
            TerminalEvent::Exit | TerminalEvent::ChildExit(_) => {
                self.terminal = None;
                self._events = None;
                cx.notify();
            }
            TerminalEvent::Bell | TerminalEvent::CursorBlinkingChange => {}
        }
    }

    fn write(&self, bytes: Vec<u8>) {
        if let Some(terminal) = &self.terminal {
            terminal.write(bytes);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        // ⌘ shortcuts are the app's.
        if modifiers.platform {
            return;
        }
        let app_cursor = self.terminal.as_ref().is_some_and(|terminal| {
            terminal.with_term(|term| term.mode().contains(TermMode::APP_CURSOR))
        });
        let key = Key {
            name: &keystroke.key,
            text: keystroke.key_char.as_deref(),
            ctrl: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
            app_cursor,
        };
        if let Some(bytes) = key_bytes(key) {
            self.clear_selection();
            self.write(bytes);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn send(&mut self, name: &str, shift: bool, cx: &mut Context<Self>) {
        if let Some(bytes) = key_bytes(Key {
            name,
            shift,
            ..Key::default()
        }) {
            self.write(bytes);
            cx.notify();
        }
    }

    fn clear_selection(&self) {
        if let Some(terminal) = &self.terminal {
            terminal.with_term(|term| term.selection = None);
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let text = self
            .terminal
            .as_ref()
            .and_then(|terminal| terminal.with_term(|term| term.selection_to_string()));
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        if let Some(terminal) = &self.terminal {
            let bracketed =
                terminal.with_term(|term| term.mode().contains(TermMode::BRACKETED_PASTE));
            terminal.write(paste_bytes(&text, bracketed));
        }
    }

    /// Clears the screen and scrollback, as ⌘K does in macOS terminals.
    fn clear(&mut self, cx: &mut Context<Self>) {
        if let Some(terminal) = &self.terminal {
            terminal.with_term(|term| {
                term.grid_mut().clear_history();
            });
            // Ctrl-L redraws the prompt at the top.
            terminal.write(vec![0x0c]);
        }
        cx.notify();
    }

    /// The grid cell under a window position.
    fn cell_at(&self, position: Point<Pixels>) -> Option<(GridPoint, Side)> {
        let layout = self.layout.get()?;
        let terminal = self.terminal.as_ref()?;
        let size = terminal.size();
        let x = (position.x - layout.origin.x) / layout.cell.width;
        let y = (position.y - layout.origin.y) / layout.cell.height;
        let column = (x.max(0.) as usize).min(usize::from(size.columns).saturating_sub(1));
        let row = (y.max(0.) as i32).min(i32::from(size.lines) - 1);
        let side = if x.fract() < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        let offset = terminal.with_term(|term| term.grid().display_offset()) as i32;
        Some((GridPoint::new(Line(row - offset), Column(column)), side))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        let Some((point, side)) = self.cell_at(event.position) else {
            return;
        };
        let kind = match event.click_count {
            2 => SelectionType::Semantic,
            3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        if let Some(terminal) = &self.terminal {
            terminal.with_term(|term| term.selection = Some(Selection::new(kind, point, side)));
        }
        self.selecting = true;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        if let (Some((point, side)), Some(terminal)) =
            (self.cell_at(event.position), &self.terminal)
        {
            terminal.with_term(|term| {
                if let Some(selection) = &mut term.selection {
                    selection.update(point, side);
                }
            });
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.selecting = false;
        // A plain click leaves an empty selection behind; drop it.
        if let Some(terminal) = &self.terminal {
            terminal.with_term(|term| {
                if term
                    .selection
                    .as_ref()
                    .is_some_and(|selection| selection.is_empty())
                {
                    term.selection = None;
                }
            });
        }
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (Some(layout), Some(terminal)) = (self.layout.get(), &self.terminal) else {
            return;
        };
        let delta = event.delta.pixel_delta(layout.cell.height).y / layout.cell.height;
        self.scroll_rest += delta;
        let lines = self.scroll_rest.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_rest -= lines as f32;
        let alternate = terminal.with_term(|term| {
            term.mode()
                .contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
        });
        if alternate {
            // Full-screen programs (less, vim) scroll by arrow keys.
            let arrow = if lines > 0 { "\x1bOA" } else { "\x1bOB" };
            terminal.write(arrow.repeat(lines.unsigned_abs() as usize).into_bytes());
        } else {
            terminal.with_term(|term| term.scroll_display(Scroll::Delta(lines)));
        }
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let place = self
            .title
            .clone()
            .unwrap_or_else(|| display_name(&self.cwd).into());
        h_flex()
            .flex_none()
            .h_7()
            .pl_3()
            .pr_1()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .text_xs()
            .bg(theme.sidebar)
            .child(
                Icon::new(IconName::SquareTerminal)
                    .xsmall()
                    .text_color(theme.muted_foreground),
            )
            .child(div().font_weight(FontWeight::MEDIUM).child("Terminal"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(place),
            )
            .when(self.terminal.is_none(), |this| {
                this.child(
                    Button::new("terminal-restart")
                        .ghost()
                        .xsmall()
                        .label("Restart")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start(cx);
                            this.focus(window, cx);
                        })),
                )
            })
            .child(
                Button::new("terminal-hide")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip("Hide Terminal (⌃`)")
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(actions::ToggleTerminal), cx)
                    }),
            )
    }
}

/// The 16 ANSI colors and defaults, matched to the app's light or dark
/// theme.
#[derive(Clone, Copy)]
struct Palette {
    ansi: [Rgb; 16],
    foreground: Hsla,
    background: Hsla,
}

const fn rgb(hex: u32) -> Rgb {
    Rgb {
        r: (hex >> 16) as u8,
        g: (hex >> 8) as u8,
        b: hex as u8,
    }
}

const DARK: [Rgb; 16] = [
    rgb(0x000000),
    rgb(0xcd3131),
    rgb(0x0dbc79),
    rgb(0xe5e510),
    rgb(0x2472c8),
    rgb(0xbc3fbc),
    rgb(0x11a8cd),
    rgb(0xe5e5e5),
    rgb(0x666666),
    rgb(0xf14c4c),
    rgb(0x23d18b),
    rgb(0xf5f543),
    rgb(0x3b8eea),
    rgb(0xd670d6),
    rgb(0x29b8db),
    rgb(0xffffff),
];

const LIGHT: [Rgb; 16] = [
    rgb(0x000000),
    rgb(0xcd3131),
    rgb(0x00bc00),
    rgb(0x949800),
    rgb(0x0451a5),
    rgb(0xbc05bc),
    rgb(0x0598bc),
    rgb(0x555555),
    rgb(0x666666),
    rgb(0xcd3131),
    rgb(0x14ce14),
    rgb(0xb5ba00),
    rgb(0x0451a5),
    rgb(0xbc05bc),
    rgb(0x0598bc),
    rgb(0xa5a5a5),
];

fn hsla(color: Rgb) -> Hsla {
    gpui_kit::rgb((u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b))
        .into()
}

impl Palette {
    fn new(theme: &Theme) -> Self {
        Self {
            ansi: if theme.is_dark() { DARK } else { LIGHT },
            foreground: theme.foreground,
            background: theme.background,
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
            _ => rgb(0x808080),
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

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let palette = Palette::new(theme);
        let selection_color = theme.selection.opacity(0.5);
        let danger = theme.danger;
        let font = Font {
            family: theme.mono_font_family.clone(),
            ..Font::default()
        };
        let font_size = theme.mono_font_size.max(px(12.));
        let focused = self.focus_handle.is_focused(window);
        let view = cx.entity();
        let layout = self.layout.clone();

        let grid = canvas(
            {
                let view = view.clone();
                let font = font.clone();
                move |bounds, window, cx| {
                    let font_id = window.text_system().resolve_font(&font);
                    let width = window
                        .text_system()
                        .advance(font_id, font_size, 'm')
                        .map(|size| size.width)
                        .unwrap_or(font_size * 0.6);
                    let height = (font_size * 1.3).round();
                    let columns = (bounds.size.width / width).floor().max(2.) as u16;
                    let lines = (bounds.size.height / height).floor().max(1.) as u16;
                    view.update(cx, |this, _| {
                        if let Some(terminal) = &mut this.terminal {
                            terminal.resize(Size {
                                columns,
                                lines,
                                cell_width: f32::from(width) as u16,
                                cell_height: f32::from(height) as u16,
                            });
                        }
                    });
                    Size2 { width, height }
                }
            },
            move |bounds, cell: Size2, window, cx| {
                layout.set(Some(Layout {
                    origin: bounds.origin,
                    cell,
                }));
                let Some(frame) = view
                    .read(cx)
                    .terminal
                    .as_ref()
                    .map(|terminal| build_frame(terminal, &palette, selection_color))
                else {
                    return;
                };
                let origin = bounds.origin;
                let at = |line: usize, column: usize| {
                    point(
                        origin.x + cell.width * column as f32,
                        origin.y + cell.height * line as f32,
                    )
                };
                for run in &frame.runs {
                    if let Some(background) = run.background {
                        window.paint_quad(fill(
                            Bounds::new(
                                at(run.line, run.column),
                                size(cell.width * run.cells as f32, cell.height),
                            ),
                            background,
                        ));
                    }
                }
                let cursor = frame.cursor.map(|(line, column, shape)| {
                    let origin = at(line, column);
                    let bounds = match (shape, focused) {
                        (CursorShape::Beam, _) => Bounds::new(origin, size(px(2.), cell.height)),
                        (CursorShape::Underline, _) => Bounds::new(
                            point(origin.x, origin.y + cell.height - px(2.)),
                            size(cell.width, px(2.)),
                        ),
                        _ => Bounds::new(origin, size(cell.width, cell.height)),
                    };
                    (bounds, shape, line, column)
                });
                // A focused block cursor sits under its letter, which then
                // takes the background color.
                let solid_block = |shape| focused && matches!(shape, CursorShape::Block);
                if let Some((bounds, shape, _, _)) = cursor {
                    if solid_block(shape)
                        || matches!(shape, CursorShape::Beam | CursorShape::Underline)
                    {
                        window.paint_quad(fill(bounds, frame.cursor_color));
                    } else {
                        window.paint_quad(outline(bounds, frame.cursor_color, BorderStyle::Solid));
                    }
                }
                for run in &frame.runs {
                    if run.text.trim().is_empty() {
                        continue;
                    }
                    let mut color = run.color;
                    if let Some((_, shape, line, column)) = cursor
                        && solid_block(shape)
                        && line == run.line
                        && (run.column..run.column + run.cells).contains(&column)
                    {
                        color = palette.background;
                    }
                    let font = Font {
                        weight: if run.bold {
                            FontWeight::BOLD
                        } else {
                            FontWeight::NORMAL
                        },
                        style: if run.italic {
                            FontStyle::Italic
                        } else {
                            FontStyle::Normal
                        },
                        ..font.clone()
                    };
                    let text_run = TextRun {
                        len: run.text.len(),
                        font,
                        color,
                        background_color: None,
                        underline: run.underline.then(|| UnderlineStyle {
                            thickness: px(1.),
                            color: Some(color),
                            wavy: false,
                        }),
                        strikethrough: run.strike.then(|| StrikethroughStyle {
                            thickness: px(1.),
                            color: Some(color),
                        }),
                    };
                    let shaped = window.text_system().shape_line(
                        run.text.clone().into(),
                        font_size,
                        &[text_run],
                        // Every letter on its cell, whatever the font says.
                        (run.cells == run.text.chars().count()).then_some(cell.width),
                    );
                    shaped
                        .paint(
                            at(run.line, run.column),
                            cell.height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .ok();
                }
            },
        )
        .size_full();

        v_flex()
            .size_full()
            .bg(palette.background)
            .child(self.render_header(cx))
            .child(
                div()
                    .id("terminal")
                    .test_support()
                    .key_context("Terminal")
                    .track_focus(&self.focus_handle)
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .py_1()
                    .cursor(CursorStyle::IBeam)
                    .on_key_down(cx.listener(Self::on_key_down))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                    .on_mouse_move(cx.listener(Self::on_mouse_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                    .on_scroll_wheel(cx.listener(Self::on_scroll))
                    .on_action(
                        cx.listener(|this, _: &SendEscape, _, cx| this.send("escape", false, cx)),
                    )
                    .on_action(cx.listener(|this, _: &SendTab, _, cx| this.send("tab", false, cx)))
                    .on_action(
                        cx.listener(|this, _: &SendBackTab, _, cx| this.send("tab", true, cx)),
                    )
                    .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
                    .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
                    .on_action(cx.listener(|this, _: &Clear, _, cx| this.clear(cx)))
                    .map(|this| match &self.error {
                        Some(error) => this.child(
                            div()
                                .p_2()
                                .text_sm()
                                .text_color(danger)
                                .child(error.clone()),
                        ),
                        None => this.child(grid),
                    }),
            )
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
