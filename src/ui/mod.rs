pub mod actions;
mod changes_panel;
#[cfg(debug_assertions)]
mod demo;
mod files_panel;
mod history_panel;
pub mod icons;
pub(crate) mod media_panel;
mod pdf_view;
mod player_view;
mod preview;
pub(crate) mod remote_dialogs;
pub mod terminal_view;
pub mod workspace;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

/// Marks picked and open rows: a tint plus an accent bar on the left.
fn selected_row<E: Styled + FluentBuilder>(row: E, selected: bool, cx: &App) -> E {
    let accent = cx.theme().list_active_border;
    row.border_l(px(3.))
        .border_color(if selected {
            accent
        } else {
            transparent_black()
        })
        .when(selected, |row| row.bg(accent.opacity(0.28)))
}

/// Muted explanatory text for an empty panel.
fn hint(text: &'static str, cx: &App) -> AnyElement {
    div()
        .flex_1()
        .p_4()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text)
        .into_any_element()
}

/// What a click on a list row did to that list's multi-selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picked {
    /// A plain click: the row alone is picked and should be opened.
    One,
    /// Shift or ⌘ extended or trimmed the selection; nothing opens.
    Changed,
}

/// Applies a click on `clicked` to a multi-selection. `order` is every row
/// the selection may hold, in list order: shift picks the range from the
/// anchor to `clicked`, ⌘ (ctrl elsewhere) toggles one row, and anything
/// that does not fit `order` falls back to a plain click.
fn pick<T: Clone + PartialEq>(
    picked: &mut Vec<T>,
    anchor: &mut Option<T>,
    order: &[T],
    clicked: T,
    modifiers: Modifiers,
) -> Picked {
    let position = |item: &T| order.iter().position(|row| row == item);
    if modifiers.shift
        && let (Some(from), Some(to)) = (anchor.as_ref().and_then(position), position(&clicked))
    {
        *picked = order[from.min(to)..=from.max(to)].to_vec();
        return Picked::Changed;
    }
    if modifiers.secondary() && position(&clicked).is_some() {
        picked.retain(|item| position(item).is_some());
        if let Some(ix) = picked.iter().position(|item| *item == clicked) {
            picked.remove(ix);
        } else {
            picked.push(clicked.clone());
        }
        *anchor = Some(clicked);
        return Picked::Changed;
    }
    *picked = vec![clicked.clone()];
    *anchor = Some(clicked);
    Picked::One
}

#[cfg(test)]
mod tests {
    use super::{Picked, pick};
    use gpui_kit::Modifiers;

    #[test]
    fn plain_shift_and_secondary_clicks() {
        let order = [1, 2, 3, 4, 5];
        let (mut picked, mut anchor) = (Vec::new(), None);
        let shift = Modifiers::shift();
        let toggle = Modifiers::secondary_key();

        assert_eq!(
            pick(&mut picked, &mut anchor, &order, 2, Modifiers::none()),
            Picked::One
        );
        assert_eq!(
            pick(&mut picked, &mut anchor, &order, 4, shift),
            Picked::Changed
        );
        assert_eq!(picked, [2, 3, 4]);
        // Shift ranges are measured from the anchor, in either direction.
        pick(&mut picked, &mut anchor, &order, 1, shift);
        assert_eq!(picked, [1, 2]);

        pick(&mut picked, &mut anchor, &order, 5, toggle);
        assert_eq!(picked, [1, 2, 5]);
        pick(&mut picked, &mut anchor, &order, 1, toggle);
        assert_eq!(picked, [2, 5]);
        // The toggled row became the anchor.
        pick(&mut picked, &mut anchor, &order, 3, shift);
        assert_eq!(picked, [1, 2, 3]);
    }

    #[test]
    fn rows_outside_the_order_start_over() {
        let (mut picked, mut anchor) = (vec![7], Some(7));
        // The anchor belongs to another section: shift acts like a plain click.
        let result = pick(&mut picked, &mut anchor, &[1, 2, 3], 2, Modifiers::shift());
        assert_eq!(result, Picked::One);
        assert_eq!(picked, [2]);
        // ⌘ drops rows of other sections before adding.
        let (mut picked, mut anchor) = (vec![7], Some(7));
        pick(
            &mut picked,
            &mut anchor,
            &[1, 2, 3],
            3,
            Modifiers::secondary_key(),
        );
        assert_eq!(picked, [3]);
    }
}
