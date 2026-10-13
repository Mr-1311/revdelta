pub mod actions;
mod changes_panel;
mod files_panel;
mod history_panel;
pub mod workspace;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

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
