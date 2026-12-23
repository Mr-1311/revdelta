//! The pieces every part of the window is made of, in RevDelta's look:
//! colors from the theme, icons, buttons, rows, menus, dialogs and toasts.
//! `nsh_base` gives their behavior; the look is drawn here.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use nsh_base::{
    alert_dialog, context_menu, input, menu, menu_item, menu_separator, submenu, theme, tooltip,
};
use nsh_core::element::{Image, Reactive, StyleRefinement};
use nsh_core::keymap::When;
use nsh_core::prelude::*;
use nsh_core::{Affinity, TextGeometry, TextPosition};

use super::icons::Icon;

/// Every row of the sidebar's lists is this tall.
pub const ROW: f32 = 30.0;

/// How wide a list row's selection bar is.
pub const ROW_BAR: f32 = 2.0;

/// A color of the theme, by its token: shadcn's (`border`) or the app's own
/// (`title-bar`, `row-active`, `green`, ...).
pub fn tok(name: &'static str) -> AdaptiveColor {
    let theme = theme();
    theme.color(name).unwrap_or(theme.foreground)
}

/// A reactive color of the theme, for a setter.
pub fn c(name: &'static str) -> impl Fn() -> AdaptiveColor + Copy + 'static {
    move || tok(name)
}

/// The theme's corner radius.
pub fn radius() -> Points {
    theme().radius
}

/// The monospaced font family.
pub fn mono() -> SharedString {
    theme().font_mono.clone().unwrap_or_else(|| {
        SharedString::from(if cfg!(target_os = "macos") {
            "Menlo"
        } else {
            "monospace"
        })
    })
}

/// `icon`, `size` points square, in `color`.
pub fn icon(icon: Icon, size: f32, color: impl IntoReactive<AdaptiveColor>) -> Image {
    image(icon.uri())
        .size(px(size))
        .flex_none()
        .tint_color(color)
        .pointer_events(PointerEvents::None)
}

/// A small icon in a list row or a toolbar.
pub fn row_icon(which: Icon, color: impl IntoReactive<AdaptiveColor>) -> Image {
    icon(which, 14.0, color)
}

/// A short hint over `element` on hover.
pub fn tip<E: Interactive>(element: E, text_: impl Into<SharedString>) -> E {
    tip_toward(element, text_, Placement::Bottom)
}

/// `tip`, on the given side: beside a button at the window's edge, where
/// one below would cover its neighbors.
pub fn tip_toward<E: Interactive>(
    element: E,
    text_: impl Into<SharedString>,
    placement: Placement,
) -> E {
    let text_: SharedString = text_.into();
    element.tooltip(bubble(Reactive::Static(text_), placement, || false))
}

/// A hint whose text `content` makes as it shows (a "5m ago" that stays
/// true).
pub fn tip_live<E: Interactive>(
    element: E,
    content: impl Fn() -> SharedString + 'static,
    placement: Placement,
) -> E {
    element.tooltip(bubble(Reactive::Bound(Rc::new(content)), placement, || {
        false
    }))
}

/// The hint's bubble, saying `content`; none while `disabled`. Long
/// paths wrap rather than run past the window.
fn bubble(
    content: Reactive<SharedString>,
    placement: Placement,
    disabled: impl Fn() -> bool + 'static,
) -> nsh_base::TooltipElement {
    tooltip()
        .placement(placement)
        .offset(px(6.0))
        .delay(500.0)
        .disabled(disabled)
        .child(
            view()
                .max_w(px(560.0))
                .px_2()
                .py_1()
                .rounded(px(5.0))
                .bg(c("popover"))
                .border_1()
                .border_color(c("border"))
                .shadow_md()
                .child(text(content).text_xs().text_color(c("popover-foreground"))),
        )
}

/// How a button looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// No background until hovered: toolbars, rows.
    Ghost,
    /// Filled with the accent: the main action.
    Primary,
    /// A quiet filled button.
    Secondary,
    /// A bordered button.
    Outline,
    /// Filled red: destroys something.
    Danger,
    /// Bordered red.
    DangerOutline,
}

/// How big a button is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    /// 22 points: row actions, toolbar toggles.
    Tiny,
    /// 26 points: title bar, bars over lists.
    Small,
    /// 32 points: dialogs, the empty window.
    Medium,
}

impl Size {
    fn height(self) -> f32 {
        match self {
            Size::Tiny => 22.0,
            Size::Small => 26.0,
            Size::Medium => 32.0,
        }
    }
}

/// A button: an icon, a label or both, in `tone`. A plain view that takes
/// presses (`nsh_base`'s `Button` is a component, which takes no test ids,
/// hints or window-drag flags).
pub fn btn(
    tone: Tone,
    size: Size,
    which: Option<Icon>,
    label: Option<SharedString>,
    on_press: impl Fn() + 'static,
) -> View {
    let height = size.height();
    let (fg, bg, hover, border): (&str, Option<&str>, &str, Option<&str>) = match tone {
        Tone::Ghost => ("foreground", None, "hover", None),
        Tone::Primary => ("primary-foreground", Some("primary"), "primary-hover", None),
        Tone::Secondary => ("secondary-foreground", Some("secondary"), "accent", None),
        Tone::Outline => ("foreground", Some("background"), "accent", Some("input")),
        Tone::Danger => ("primary-foreground", Some("danger"), "danger-hover", None),
        Tone::DangerOutline => ("danger", Some("background"), "hover", Some("danger")),
    };
    let fg: &'static str = static_token(fg);
    let hover: &'static str = static_token(hover);
    let icon_only = label.is_none();
    let mut b = view()
        .role(AccessibilityRole::Button)
        .on_press(on_press)
        .flex_row()
        .flex_none()
        .items_center()
        .justify_center()
        .gap_1p5()
        .h(px(height))
        .rounded(px(if size == Size::Medium { 7.0 } else { 5.0 }))
        .hover(move |s| s.bg(c(hover)))
        .active(|s| s.opacity(0.8))
        .disabled_style(|s| s.opacity(0.45))
        .selected(|s| s.bg(c("row-active")))
        .cursor(Cursor::Pointer);
    b = if icon_only {
        b.w(px(height))
    } else {
        b.px(px(if size == Size::Medium { 14.0 } else { 8.0 }))
    };
    if let Some(bg) = bg {
        b = b.bg(c(static_token(bg)));
    }
    if let Some(border) = border {
        b = b.border_1().border_color(c(static_token(border)));
    }
    let icon_size = if size == Size::Tiny { 13.0 } else { 15.0 };
    b.child(which.map(|which| icon(which, icon_size, c(fg)).opacity(0.9)))
        .child(label.map(|label| {
            text(label)
                .text_size(px(if size == Size::Medium { 13.0 } else { 12.5 }))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c(fg))
                .number_of_lines(1)
        }))
}

/// Marks a toggle button on while `on` holds (screen readers say so, and
/// its `selected:` style shows).
pub trait Toggled: Accessible {
    fn toggled(self, on: impl Fn() -> bool + 'static) -> Self {
        self.accessibility_state(move || AccessibilityState {
            selected: on(),
            ..AccessibilityState::default()
        })
    }
}

impl Toggled for View {}

/// Presses with the modifier keys held and the click count.
pub trait Clickable: Interactive {
    fn on_click(self, f: impl Fn(&PressEvent) + 'static) -> Self {
        self.on(
            EventKind::Press,
            move |payload: &EventPayload| match payload {
                EventPayload::Press(press) => f(press),
                _ => f(&PressEvent {
                    position: Point::default(),
                    page_position: Point::default(),
                    modifiers: Default::default(),
                    clicks: 1,
                }),
            },
        )
    }
}

impl Clickable for View {}

/// A token name the closures can hold.
fn static_token(name: &str) -> &'static str {
    match name {
        "foreground" => "foreground",
        "primary" => "primary",
        "primary-foreground" => "primary-foreground",
        "primary-hover" => "primary-hover",
        "secondary" => "secondary",
        "secondary-foreground" => "secondary-foreground",
        "accent" => "accent",
        "background" => "background",
        "input" => "input",
        "danger" => "danger",
        "danger-hover" => "danger-hover",
        _ => "hover",
    }
}

/// A ghost button with only an icon and a hint.
pub fn icon_button(
    which: Icon,
    hint: impl Into<SharedString>,
    on_press: impl Fn() + 'static,
) -> View {
    let hint: SharedString = hint.into();
    tip(
        btn(Tone::Ghost, Size::Tiny, Some(which), None, on_press).label(hint.clone()),
        hint,
    )
}

/// A thin upright line between groups of toolbar buttons.
pub fn divider() -> View {
    view()
        .flex_none()
        .w(px(1.0))
        .h(px(16.0))
        .mx_1()
        .bg(c("border"))
}

/// A flexible gap that pushes what follows to the end of a row.
pub fn spacer() -> View {
    view().flex_1()
}

/// The strip of controls above the main pane's content: a
/// [`toolbar_start`], then a [`toolbar_end`], which takes a line of its own
/// when the two do not fit on one.
pub fn toolbar() -> View {
    view()
        .flex_row()
        .flex_wrap()
        .flex_none()
        .items_center()
        .min_h(px(38.0))
        .py(px(5.0))
        .pl_3()
        .pr_2()
        .gap_1()
        .overflow_hidden()
        .border_b_1()
        .border_color(c("border"))
        .bg(c("background"))
}

/// What a toolbar shows, taking the room its actions leave.
pub fn toolbar_start() -> View {
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .flex_1()
        .min_w(px(TOOLBAR_START))
}

/// What a toolbar can do with what it shows.
pub fn toolbar_end() -> View {
    view().flex_row().flex_none().items_center().gap_1()
}

/// The width under which a toolbar's start would squeeze its file name.
const TOOLBAR_START: f32 = 260.0;

/// A rounded label, such as a branch or tag name.
pub fn chip(label: impl Into<SharedString>, color: &'static str) -> View {
    view()
        .flex_none()
        .px_1p5()
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(move || tok(color).opacity(0.14))
        .child(
            text(label.into())
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c(color))
                .number_of_lines(1),
        )
}

/// A [`chip`] that gives way when its row is short of room: it shrinks to
/// a few letters with an ellipsis, its whole label in a hint while cut.
pub fn shrinking_chip(label: impl Into<SharedString>, color: &'static str) -> View {
    let label: SharedString = label.into();
    let clip = Clip::new();
    let chip = view()
        .flex_row()
        .flex_shrink(1.0)
        .min_w(px(28.0))
        .overflow_hidden()
        .px_1p5()
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(move || tok(color).opacity(0.14))
        .child(
            clip.line(label.clone())
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c(color)),
        );
    clip.tip(chip, label, None)
}

/// The small tinted square that says how a file changed.
pub fn status_badge(letter: &'static str, color: &'static str) -> View {
    view()
        .flex_none()
        .size(px(16.0))
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .bg(move || tok(color).opacity(0.16))
        .child(
            text(letter)
                .text_size(px(10.0))
                .font_weight(FontWeight::BOLD)
                .text_color(c(color)),
        )
}

/// A count in a pill, as section headers show.
pub fn count_pill(count: impl IntoReactive<SharedString>) -> View {
    view()
        .flex_none()
        .px_1p5()
        .rounded_full()
        .bg(c("muted"))
        .child(
            text(count)
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c("muted-foreground")),
        )
}

/// A list row's look: a tint and an accent bar on the left while
/// `selected`, a lighter tint on hover otherwise.
pub fn list_row(selected: impl Fn() -> bool + Clone + 'static) -> View {
    let selected_bg = selected.clone();
    view()
        .flex_row()
        .items_center()
        .h(px(ROW))
        .w_full()
        .border_l(px(ROW_BAR))
        .border_color(move || {
            if selected() {
                tok("row-active-border")
            } else {
                tok("row-active-border").opacity(0.0)
            }
        })
        .bg(move || {
            if selected_bg() {
                tok("row-active")
            } else {
                tok("row-active").opacity(0.0)
            }
        })
        .hover(|s| s.bg(c("hover")))
        .cursor(Cursor::Pointer)
}

/// A one-line text that shrinks with an ellipsis, and shows all of itself
/// in a hint while it is cut short.
pub fn line(content: impl IntoReactive<SharedString>) -> Text {
    let content = content.into_reactive();
    let clip = Clip::new();
    clip.tip(clip.line(content.clone()), content, None)
}

/// A one-line text that shrinks with an ellipsis and has no hint of its
/// own: inside something whose hint already says it all.
pub fn bare_line(content: impl IntoReactive<SharedString>) -> Text {
    text(content)
        .number_of_lines(1)
        .flex_shrink(1.0)
        .min_w(px(0.0))
}

/// Whether one-line texts are cut short with an ellipsis, as their layout
/// says. The platform's text engine tells each time a text is laid out
/// anew (its content or its width changed), so nothing is measured per
/// frame, and a row of a long list costs a signal. One clip can watch
/// several texts (a file's name and its folder) for one hint over them.
#[derive(Clone, Copy)]
pub struct Clip {
    /// One bit per text it watches, set while that text is cut short.
    cut: Signal<u64>,
    /// The bit of the next text it watches.
    next: Stored<u32>,
}

impl Clip {
    pub fn new() -> Self {
        Self {
            cut: signal(0),
            next: stored(0),
        }
    }

    /// Whether a text it watches is cut short now.
    pub fn is_cut(self) -> bool {
        self.cut.get() != 0
    }

    /// A [`bare_line`] it watches.
    pub fn line(self, content: impl IntoReactive<SharedString>) -> Text {
        let content = content.into_reactive();
        self.watch(bare_line(content.clone()), content)
    }

    /// `text_`, whose whole text is `content`, telling the clip whether
    /// its end is cut off: for a text of spans (a search hit's marks).
    pub fn watch(self, text_: Text, content: impl IntoReactive<SharedString>) -> Text {
        let content = content.into_reactive();
        let bit = self.next.with(|next| {
            let bit = 1u64 << (*next).min(63);
            *next += 1;
            bit
        });
        let cut = self.cut;
        text_.on_text_layout(move |geometry: &TextGeometry| {
            let short = untracked(|| cut_short(geometry, &content.get()));
            let was = cut.get_untracked();
            let now = if short { was | bit } else { was & !bit };
            if now != was {
                cut.set(now);
            }
        })
    }

    /// `element` with a hint of `full` while a text it watches is cut
    /// short. With `hint`, the hint it has anyway, it always has one: `full`
    /// above `hint` while cut, `hint` alone otherwise.
    pub fn tip<E: Interactive>(
        self,
        element: E,
        full: impl IntoReactive<SharedString>,
        hint: Option<&'static str>,
    ) -> E {
        self.tip_with(element, full, hint.map(SharedString::from))
    }

    /// [`Clip::tip`] with a hint made at run time (one naming a key).
    pub fn tip_with<E: Interactive>(
        self,
        element: E,
        full: impl IntoReactive<SharedString>,
        hint: Option<SharedString>,
    ) -> E {
        let full = full.into_reactive();
        let always = hint.is_some();
        let content = match hint {
            None => full,
            Some(hint) => Reactive::Bound(Rc::new(move || {
                if self.is_cut() {
                    SharedString::from(format!("{}\n{hint}", full.get()))
                } else {
                    hint.clone()
                }
            })),
        };
        element.tooltip(bubble(content, Placement::Bottom, move || {
            !always && !self.is_cut()
        }))
    }
}

impl Default for Clip {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether the laid-out `geometry` of a one-line text of `content` leaves
/// some of it out.
fn cut_short(geometry: &TextGeometry, content: &str) -> bool {
    let units = content.encode_utf16().count() as u32;
    let lines = geometry.lines();
    let Some(last) = lines.last() else {
        return false;
    };
    // The platform's engines end the line before what the ellipsis stands
    // for; one that lays all of it out on its line (the headless tests')
    // puts its end past the line's box instead.
    last.end < units
        || geometry
            .caret_rect(TextPosition::new(units, Affinity::Downstream))
            .is_some_and(|caret| caret.origin.x > last.x + last.width + Points(0.5))
}

/// A quiet, centered placeholder: an icon, a line and an optional detail.
pub fn empty_state(which: Icon, title: impl Into<SharedString>, detail: Option<String>) -> View {
    // Between two spacers, not `justify_center`: in a pane too short for it,
    // that puts its top over what is above the pane.
    view()
        .flex_1()
        .min_h(px(0.0))
        .overflow_hidden()
        .child(spacer())
        .child(empty_block(which, title, detail))
        .child(spacer())
}

/// `block` in the middle of the space left, a little lifted. Where it does
/// not fit it starts at the top and scrolls, rather than run over what is
/// around it.
pub fn centered(block: View) -> AnyElement {
    scroll()
        .flex_1()
        .min_h(px(0.0))
        .child(
            view()
                .min_h(relative(1.0))
                .items_center()
                .child(spacer())
                .child(block.flex_none())
                .child(spacer())
                // The lift: given up first where there is no room for it.
                .child(view().basis(px(64.0)).min_h(px(0.0)).flex_shrink(1.0)),
        )
        .into_element()
}

/// The icon, line and detail of `empty_state`, without filling the space.
pub fn empty_block(which: Icon, title: impl Into<SharedString>, detail: Option<String>) -> View {
    view()
        .p_6()
        .gap_2()
        .items_center()
        .justify_center()
        .child(
            view()
                .p_2p5()
                .mb_1()
                .rounded_full()
                .bg(c("muted"))
                .child(icon(which, 20.0, c("muted-foreground"))),
        )
        .child(
            text(title.into())
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_center()
                .text_color(c("foreground")),
        )
        .child(detail.map(|detail| {
            text(detail)
                .max_w(px(280.0))
                .text_xs()
                .text_center()
                .text_color(c("muted-foreground"))
        }))
}

/// A single-line text field in the app's look.
pub fn field(value: Signal<String>, placeholder: &'static str) -> Input {
    input()
        .value(move || value.get())
        .on_change(move |text_: &str| value.set(text_.to_owned()))
        .placeholder(placeholder)
        .text_size(px(13.0))
        .text_color(c("foreground"))
        .placeholder_color(move || color(tok("muted-foreground")))
        .h(px(30.0))
        .px_2p5()
        .rounded(px(6.0))
        .border_1()
        .border_color(c("input"))
        .bg(c("background"))
        .focus(|s| s.border_color(c("ring")))
}

/// A checkbox with a label after it.
pub fn checkbox_row(
    label: &'static str,
    checked: impl Fn() -> bool + Copy + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_change: impl Fn(bool) + 'static,
) -> nsh_base::CheckboxElement {
    nsh_base::checkbox()
        .checked(checked)
        .disabled(disabled)
        .on_change(move |next: &bool| on_change(*next))
        .flex_row()
        .items_center()
        .gap_2()
        .disabled_style(|s| s.opacity(0.5))
        .indicator_style(|s| {
            s.size(px(16.0))
                .items_center()
                .justify_center()
                .rounded(px(4.0))
                .border_1()
                .border_color(c("input"))
                .bg(c("background"))
                .checked(|s| s.bg(c("primary")).border_color(c("primary")))
        })
        .indicator(when(checked, || {
            icon(Icon::Check, 12.0, c("primary-foreground"))
        }))
        .child(text(label).text_sm().text_color(c("foreground")))
}

// --- Menus -------------------------------------------------------------------

/// What a menu item shows at its end: a shortcut, counts. Made each time
/// the item is.
pub type Detail = Rc<dyn Fn() -> AnyElement>;

/// What a menu shows.
#[derive(Clone)]
pub enum Entry {
    /// Something to do.
    Item {
        label: SharedString,
        icon: Option<Icon>,
        checked: bool,
        disabled: bool,
        run: Rc<dyn Fn()>,
        /// At the row's end, after the label.
        detail: Option<Detail>,
        /// More text a filter finds the item by, beside its label.
        keywords: SharedString,
        /// The row's test id.
        id: Option<SharedString>,
    },
    /// A line between groups.
    Separator,
    /// A quiet heading.
    Label(SharedString),
    /// A menu of its own beside the item.
    Sub {
        label: SharedString,
        icon: Option<Icon>,
        entries: Vec<Entry>,
        /// At the row's end, before the arrow.
        detail: Option<Detail>,
        /// The row's test id.
        id: Option<SharedString>,
    },
}

/// An item that runs `run`.
/// Where the keyboard starts in a filtered menu: on the checked item,
/// counted as the keys count, among the items that can be picked.
fn start_row(entries: &[Entry]) -> usize {
    entries
        .iter()
        .filter(|entry| {
            matches!(
                entry,
                Entry::Item {
                    disabled: false,
                    ..
                }
            )
        })
        .position(|entry| matches!(entry, Entry::Item { checked: true, .. }))
        .unwrap_or(0)
}

pub fn item(label: impl Into<SharedString>, run: impl Fn() + 'static) -> Entry {
    Entry::Item {
        label: label.into(),
        icon: None,
        checked: false,
        disabled: false,
        run: Rc::new(run),
        detail: None,
        keywords: SharedString::default(),
        id: None,
    }
}

impl Entry {
    /// With an icon before the label.
    pub fn icon(mut self, which: Icon) -> Self {
        match &mut self {
            Entry::Item { icon, .. } | Entry::Sub { icon, .. } => *icon = Some(which),
            _ => {}
        }
        self
    }

    /// With a check mark when `on`.
    pub fn checked(mut self, on: bool) -> Self {
        if let Entry::Item { checked, .. } = &mut self {
            *checked = on;
        }
        self
    }

    /// Greyed out when `off`.
    pub fn disabled(mut self, off: bool) -> Self {
        if let Entry::Item { disabled, .. } = &mut self {
            *disabled = off;
        }
        self
    }

    /// With what `make` makes at the row's end.
    pub fn detail(mut self, make: impl Fn() -> AnyElement + 'static) -> Self {
        if let Entry::Item { detail, .. } | Entry::Sub { detail, .. } = &mut self {
            *detail = Some(Rc::new(make));
        }
        self
    }

    /// With a keystroke's label at the row's end, when it has one.
    pub fn keys(self, keys: Option<String>) -> Self {
        match keys {
            Some(keys) => self.detail(move || {
                text(keys.clone())
                    .flex_none()
                    .pl_3()
                    .text_size(px(12.0))
                    .text_color(c("muted-foreground"))
                    .into_element()
            }),
            None => self,
        }
    }

    /// Found by a filter by `words` too.
    pub fn keywords(mut self, words: impl Into<SharedString>) -> Self {
        if let Entry::Item { keywords, .. } = &mut self {
            *keywords = words.into();
        }
        self
    }

    /// With a test id on its row.
    pub fn id(mut self, test_id: impl Into<SharedString>) -> Self {
        if let Entry::Item { id, .. } | Entry::Sub { id, .. } = &mut self {
            *id = Some(test_id.into());
        }
        self
    }

    /// Whether a filter of `query` (words, any case) keeps it.
    fn matches(&self, query: &str) -> bool {
        let Entry::Item {
            label, keywords, ..
        } = self
        else {
            return false;
        };
        let hay = format!("{label} {keywords}").to_lowercase();
        query
            .split_whitespace()
            .all(|word| hay.contains(&word.to_lowercase()))
    }
}

/// A submenu.
pub fn sub(label: impl Into<SharedString>, entries: Vec<Entry>) -> Entry {
    Entry::Sub {
        label: label.into(),
        icon: None,
        entries,
        detail: None,
        id: None,
    }
}

/// The popup's own look.
fn popup(s: StyleRefinement) -> StyleRefinement {
    s.min_w(px(200.0))
        .max_w(px(420.0))
        .p_1()
        .rounded(px(8.0))
        .bg(c("popover"))
        .border_1()
        .border_color(c("border"))
        .shadow_lg()
}

/// The rows of a menu.
pub fn menu_rows(entries: Vec<Entry>) -> Vec<AnyElement> {
    let checks = has_checks(&entries);
    entries
        .into_iter()
        .map(|entry| menu_row(entry, checks))
        .collect()
}

/// Whether any item has a check mark: then every row keeps room for one.
fn has_checks(entries: &[Entry]) -> bool {
    entries
        .iter()
        .any(|entry| matches!(entry, Entry::Item { checked: true, .. }))
}

/// An item's row: its check mark's room when `checks`, its icon, label
/// and detail, tinted while the pointer is on it.
fn item_row(
    which: Option<Icon>,
    label: SharedString,
    checked: bool,
    checks: bool,
    disabled: bool,
    detail: Option<Detail>,
) -> View {
    item_look(which, label, checked, checks, disabled, detail).hover(|s| s.bg(c("accent")))
}

/// [`item_row`] without its tint.
fn item_look(
    which: Option<Icon>,
    label: SharedString,
    checked: bool,
    checks: bool,
    disabled: bool,
    detail: Option<Detail>,
) -> View {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .h(px(26.0))
        .px_2()
        .rounded(px(5.0))
        .opacity(if disabled { 0.45 } else { 1.0 })
        .child(checks.then(|| {
            view()
                .w(px(14.0))
                .child(checked.then(|| icon(Icon::Check, 13.0, c("foreground"))))
        }))
        .child(which.map(|which| icon(which, 14.0, c("muted-foreground"))))
        .child(
            line(label)
                .flex_1()
                .text_size(px(13.0))
                .text_color(c("popover-foreground")),
        )
        .child(detail.map(|make| make()))
}

/// Row `ix` of a filtered menu's items, the item `entry`: tinted while
/// `lit` is on it, which the pointer moving over it moves (`pointed`
/// says so). Not an NSH menu item: the pointer moving over one gives it
/// the keyboard focus, and the focus scrolls it into view, so resting
/// the pointer on a row the list cuts off scrolled the list (on Linux,
/// to its end, each row it scrolled under the pointer taking the focus
/// in turn).
fn pick_row(
    entry: Entry,
    checks: bool,
    ix: usize,
    lit: Signal<usize>,
    pointed: Rc<Cell<bool>>,
    open: Signal<bool>,
) -> AnyElement {
    let Entry::Item {
        label,
        icon,
        checked,
        run,
        detail,
        id,
        ..
    } = entry
    else {
        return menu_row(entry, checks);
    };
    let mut row = item_look(icon, label, checked, checks, false, detail)
        .style_when(move || lit.get() == ix, |s| s.bg(c("accent")))
        .role(AccessibilityRole::Menuitem)
        .on_mouse_move(move |_: &MouseEvent| {
            pointed.set(true);
            if lit.get_untracked() != ix {
                lit.set(ix);
            }
        })
        .on_press(move || {
            open.set(false);
            run();
        });
    if let Some(id) = id {
        row = row.test_id(&id);
    }
    row.into_element()
}

/// The row of `entry`.
fn menu_row(entry: Entry, checks: bool) -> AnyElement {
    match entry {
        Entry::Item {
            label,
            icon,
            checked,
            disabled,
            run,
            detail,
            id,
            ..
        } => {
            let mut row = item_row(icon, label, checked, checks, disabled, detail);
            if let Some(id) = id {
                row = row.test_id(&id);
            }
            menu_item()
                .disabled(disabled)
                .on_select(move || run())
                .child(row)
                .into_element()
        }
        Entry::Separator => menu_separator()
            .h(px(1.0))
            .my_1()
            .mx_1()
            .bg(c("border"))
            .into_element(),
        Entry::Label(label) => line(label)
            .px_2()
            .pt_1p5()
            .pb_1()
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c("muted-foreground"))
            .into_element(),
        Entry::Sub {
            label,
            icon: which,
            entries,
            detail,
            id,
        } => {
            let mut trigger = item_row(which, label, false, checks, false, detail).child(icon(
                Icon::ChevronRight,
                12.0,
                c("muted-foreground"),
            ));
            if let Some(id) = id {
                trigger = trigger.test_id(&id);
            }
            submenu()
                .trigger(trigger)
                .back(item_row(
                    Some(Icon::ChevronRight),
                    "Back".into(),
                    false,
                    false,
                    false,
                    None,
                ))
                .child(menu_rows(entries))
                .into_element()
        }
    }
}

/// A menu opened by pressing `trigger`, with the entries `entries` makes
/// as it opens.
pub fn dropdown(
    trigger: impl IntoElement,
    entries: impl Fn() -> Vec<Entry> + 'static,
) -> nsh_base::MenuElement {
    menu()
        .offset(px(4.0))
        .placement(Placement::Bottom)
        .align(Align::Start)
        .popup_style(popup)
        .trigger(trigger)
        .child(dynamic(move || {
            scroll()
                .max_h(px(420.0))
                .child(view().children(menu_rows(entries())))
        }))
}

/// Past this many items, a [`filter_dropdown`] has a field that filters
/// them.
pub const FILTER_AT: usize = 6;

/// A menu opened by pressing `trigger` or setting `open`: the `items`
/// (made as it opens, and again as what they read changes), then the
/// `footer`'s. Past [`FILTER_AT`] items a field over them filters them
/// by their labels and keywords as the user types: ↑ and ↓ move between
/// the items left, ↩ picks one, Esc closes the menu. The footer stays.
pub fn filter_dropdown(
    trigger: impl IntoElement,
    open: Signal<bool>,
    placeholder: &'static str,
    field_id: &'static str,
    items: impl Fn() -> Vec<Entry> + 'static,
    footer: impl Fn() -> Vec<Entry> + 'static,
) -> nsh_base::MenuElement {
    let items: Rc<dyn Fn() -> Vec<Entry>> = Rc::new(items);
    let footer: Rc<dyn Fn() -> Vec<Entry>> = Rc::new(footer);
    menu()
        .open(move || Some(open.get()))
        .on_open_change(move |event: &nsh_base::MenuEvent| {
            if let nsh_base::MenuEvent::OpenChange(next, _) = event {
                open.set(*next);
            }
        })
        .offset(px(4.0))
        .placement(Placement::Bottom)
        .align(Align::Start)
        .popup_style(popup)
        .trigger(trigger)
        .child(dynamic(move || {
            let (items, footer) = (items.clone(), footer.clone());
            // Made once per opening: typing must not make the field again.
            untracked(move || filter_body(open, placeholder, field_id, items, footer))
        }))
}

/// What a [`filter_dropdown`] shows while open.
fn filter_body(
    open: Signal<bool>,
    placeholder: &'static str,
    field_id: &'static str,
    items: Rc<dyn Fn() -> Vec<Entry>>,
    footer: Rc<dyn Fn() -> Vec<Entry>>,
) -> AnyElement {
    let joined = move |items: Vec<Entry>, footer: Vec<Entry>| {
        let mut all = items;
        if !footer.is_empty() {
            if !all.is_empty() {
                all.push(Entry::Separator);
            }
            all.extend(footer);
        }
        all
    };
    let first = items();
    let count = first
        .iter()
        .filter(|entry| matches!(entry, Entry::Item { .. }))
        .count();
    if count <= FILTER_AT {
        return dynamic(move || {
            scroll()
                .max_h(px(420.0))
                .child(view().children(menu_rows(joined(items(), footer()))))
        })
        .into_element();
    }
    let query = signal(String::new());
    let lit = signal(start_row(&first));
    // Whether the pointer, not the keys, moved `lit` last: a row the
    // pointer is on shows already, and scrolling it would move the list
    // under the pointer.
    let pointed = Rc::new(Cell::new(false));
    let matching = {
        let items = items.clone();
        move || -> Vec<Entry> {
            let query = query.get();
            let entries = items();
            if query.trim().is_empty() {
                return entries;
            }
            entries
                .into_iter()
                .filter(|entry| entry.matches(&query))
                .collect()
        }
    };
    let pickable = Rc::new(matching.clone());
    let picked = move |ix: usize| -> Option<Rc<dyn Fn()>> {
        untracked(|| pickable())
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Item {
                    run,
                    disabled: false,
                    ..
                } => Some(run),
                _ => None,
            })
            .nth(ix)
    };
    let picked = Rc::new(picked);
    let count_left = {
        let picked = picked.clone();
        move || (0..).take_while(|ix| picked(*ix).is_some()).count()
    };
    let field_ref = element_ref();
    let focused = signal(false);
    set_timeout(Duration::from_millis(50), move || field_ref.focus());
    let field = input()
        .element_ref(&field_ref)
        .value(move || query.get())
        .on_change({
            let pointed = pointed.clone();
            move |text_: &str| {
                query.set(text_.to_owned());
                pointed.set(false);
                lit.set(0);
            }
        })
        .on_focus(move |_: &()| focused.set(true))
        .on_blur(move |_: &()| focused.set(false))
        .placeholder(placeholder)
        .label(placeholder)
        .test_id(field_id)
        .text_size(px(13.0))
        .text_color(c("foreground"))
        .placeholder_color(move || color(tok("muted-foreground")))
        .h(px(28.0))
        .px_2()
        .mb_1()
        .rounded(px(5.0))
        .border_1()
        .border_color(c("input"))
        .bg(c("background"))
        .focus(|s| s.border_color(c("ring")));
    let keys_pointed = pointed.clone();
    let keys = dynamic(move || {
        let count_left = count_left.clone();
        let picked = picked.clone();
        let pointed = keys_pointed.clone();
        focused.get().then(move || {
            let options = KeyOptions {
                when: When::Always,
                repeat: true,
                ..Default::default()
            };
            let step = move |forward: bool| {
                let count = count_left();
                if count == 0 {
                    return;
                }
                let at = lit.get_untracked().min(count - 1);
                pointed.set(false);
                lit.set(if forward {
                    (at + 1) % count
                } else {
                    (at + count - 1) % count
                });
            };
            let down = step.clone();
            on_key_with("down", options, move |_| down(true));
            on_key_with("up", options, move |_| step(false));
            on_key_with("enter", options, move |_| {
                if let Some(run) = picked(lit.get_untracked()) {
                    open.set(false);
                    run();
                }
            });
            on_key_with("escape", options, move |_| open.set(false));
            view()
        })
    });
    let list = dynamic(move || {
        let entries = matching();
        let checks = has_checks(&entries);
        let mut at = 0usize;
        let mut rows: Vec<AnyElement> = Vec::new();
        let filtering = query.with(|query| !query.trim().is_empty());
        for entry in entries {
            match &entry {
                Entry::Item {
                    disabled: false, ..
                } => {
                    let ix = at;
                    at += 1;
                    let row_ref = element_ref();
                    let by_pointer = pointed.clone();
                    effect(move || {
                        if lit.get() == ix && !by_pointer.get() {
                            row_ref.reveal(
                                nsh_core::RevealOptions::default()
                                    .vertical(nsh_core::ScrollAlignment::Nearest)
                                    .animated(false),
                            );
                        }
                    });
                    rows.push(
                        view()
                            .element_ref(&row_ref)
                            .child(pick_row(entry, checks, ix, lit, pointed.clone(), open))
                            .into_element(),
                    );
                }
                // A heading says nothing of a filtered list.
                Entry::Label(_) if filtering => {}
                _ => rows.push(menu_row(entry, checks)),
            }
        }
        if at == 0 {
            rows.push(
                text("No matches")
                    .px_2()
                    .py_1p5()
                    .text_size(px(12.5))
                    .text_color(c("muted-foreground"))
                    .into_element(),
            );
        }
        rows
    });
    let footer = dynamic(move || {
        let entries = footer();
        (!entries.is_empty()).then(|| {
            view()
                .child(menu_separator().h(px(1.0)).my_1().mx_1().bg(c("border")))
                .children(menu_rows(entries))
        })
    });
    view()
        .child(field)
        .child(keys)
        .child(scroll().max_h(px(340.0)).child(view().child(list)))
        .child(footer)
        .into_element()
}

/// `row` with a right-click menu of the entries `entries` makes as it
/// opens.
pub fn with_menu(
    row: impl IntoElement,
    entries: impl Fn() -> Vec<Entry> + 'static,
) -> nsh_base::ContextMenuElement {
    context_menu()
        .popup_style(popup)
        .trigger(row)
        .child(dynamic(move || menu_rows(entries())))
}

// --- Dialogs and toasts ------------------------------------------------------

/// Asks `title` with `detail`; true when the user chose `confirm`.
pub async fn confirm(
    title: String,
    detail: String,
    confirm: &'static str,
    destructive: bool,
) -> bool {
    let dialog = alert_dialog()
        .title(title)
        .description(detail)
        .cancel("cancel", "Cancel");
    let dialog = if destructive {
        dialog.destructive(confirm, confirm)
    } else {
        dialog.action(confirm, confirm)
    };
    matches!(dialog.show().await, Ok(result) if result.action.as_deref() == Some(confirm))
}

/// Asks `title` with `detail` and answers which of `actions` was chosen
/// (`None`: cancelled).
pub async fn choose(
    title: String,
    detail: String,
    actions: &[impl AsRef<str>],
) -> Option<SharedString> {
    let mut dialog = alert_dialog().title(title).description(detail);
    for action in actions {
        let action = action.as_ref().to_string();
        dialog = dialog.action(action.clone(), action);
    }
    dialog
        .cancel("cancel", "Cancel")
        .show()
        .await
        .ok()
        .and_then(|result| result.action)
        .filter(|id| id != "cancel")
}

/// Says `title` with `detail`, with only OK to press.
pub async fn tell(title: String, detail: String) {
    let _ = alert_dialog()
        .title(title)
        .description(detail)
        .action("ok", "OK")
        .show()
        .await;
}

/// A brief note in the corner that something went through.
#[derive(Clone, Copy)]
pub struct Toasts {
    shown: Signal<Vec<(u64, SharedString)>>,
    next: Stored<u64>,
}

impl Toasts {
    pub fn new() -> Self {
        Self {
            shown: signal(Vec::new()),
            next: stored(0),
        }
    }

    /// Shows `message` for a few seconds.
    pub fn push(self, message: impl Into<SharedString>) {
        let id = self.next.with(|next| {
            *next += 1;
            *next
        });
        let message = message.into();
        self.shown.update(|shown| shown.push((id, message)));
        let shown = self.shown;
        set_timeout(Duration::from_millis(3200), move || {
            shown.update(|shown| shown.retain(|(at, _)| *at != id));
        });
    }

    /// The messages shown now.
    pub fn messages(self) -> Vec<SharedString> {
        self.shown
            .with(|shown| shown.iter().map(|(_, m)| m.clone()).collect())
    }

    /// The stack of toasts, over the bottom right of the window.
    pub fn view(self) -> View {
        let shown = self.shown;
        view()
            .absolute()
            .right(px(16.0))
            .bottom(px(16.0))
            .gap_2()
            .items_end()
            .pointer_events(PointerEvents::BoxNone)
            .child(each(
                move || shown.get(),
                |(id, _)| *id,
                |toast, _| {
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .pl_3()
                        .pr_4()
                        .py_2p5()
                        .rounded(px(8.0))
                        .bg(c("popover"))
                        .border_1()
                        .border_color(c("border"))
                        .shadow_lg()
                        .child(icon(Icon::CircleCheck, 16.0, c("green")))
                        .child(
                            text(move || toast.get().1)
                                .text_sm()
                                .text_color(c("popover-foreground")),
                        )
                },
            ))
    }
}

impl Default for Toasts {
    fn default() -> Self {
        Self::new()
    }
}

/// A dialog over the window: a dimmed backdrop and a card in the middle,
/// titled `title`. Escape or a press outside calls `close`.
pub fn modal(
    title: impl IntoReactive<SharedString>,
    width: f32,
    close: impl Fn() + Copy + 'static,
    body: impl IntoElement,
) -> View {
    on_key("escape", move |_| close());
    view()
        .absolute()
        .inset_0()
        .items_center()
        .justify_center()
        .child(
            view()
                .absolute()
                .inset_0()
                .bg(c("backdrop"))
                .focusable(false)
                .on_press(close),
        )
        .child(
            view()
                .w(px(width))
                .max_w(relative(0.92))
                .rounded(px(12.0))
                .bg(c("popover"))
                .border_1()
                .border_color(c("border"))
                .shadow_xl()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .pl_5()
                        .pr_3()
                        .pt_4()
                        .pb_2()
                        .child(
                            line(title)
                                .flex_1()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c("popover-foreground")),
                        )
                        .child(icon_button(Icon::X, "Close", close)),
                )
                .child(view().px_5().pb_5().pt_1().child(body)),
        )
}

#[cfg(test)]
mod tests {
    use super::{Entry, item, start_row};

    #[test]
    fn the_keyboard_starts_on_the_checked_item() {
        let entries = vec![
            Entry::Label("Branches".into()),
            item("a", || {}),
            item("b", || {}).disabled(true),
            item("c", || {}).checked(true),
            item("d", || {}),
        ];
        // "c" is the second item the keys reach: "b" is skipped.
        assert_eq!(start_row(&entries), 1);
        assert_eq!(start_row(&[item("a", || {})]), 0);
    }
}
