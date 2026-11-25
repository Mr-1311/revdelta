//! The Stats tab: numbers about the active repository. Its sidebar part
//! (`panel`) and the page it shows in the main pane (`page`) are empty
//! states for now.

use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{empty_block, empty_state};
use super::state::Ws;

/// The sidebar while the Stats tab is open.
pub fn panel(_ws: Ws) -> AnyElement {
    empty_state(
        Icon::ChartColumn,
        "Statistics",
        Some("Numbers about the repository's history show up here.".into()),
    )
    .into_element()
}

/// The main pane while the Stats tab is open, in place of the diff or the
/// editor (which stay mounted underneath, hidden, and come back as they
/// were).
pub fn page(_ws: Ws) -> AnyElement {
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .child(empty_block(
            Icon::ChartColumn,
            "Statistics",
            Some("Commits, authors and files over time, for the active repository.".into()),
        ))
        // The same lift as the other empty pages, which sit a little above
        // the middle.
        .child(view().h(px(64.0)))
        .test_id("stats-page")
        .into_element()
}
