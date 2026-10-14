//! Commands, their keyboard shortcuts and the menu bar.

use gpui_kit::component::input::{Copy, Cut, Paste, Redo, Search, SelectAll, Undo};
use gpui_kit::*;

use crate::store::Appearance;

actions!(
    revdelta,
    [
        Quit,
        AddProject,
        Refresh,
        ShowChanges,
        ShowFiles,
        ShowHistory,
        ShowSearch,
        FindInProject,
        SearchNext,
        SearchPrevious,
        ClearSearch,
        ToggleDiffMode,
        NextChange,
        PreviousChange,
        NextFile,
        PreviousFile,
        Commit,
        NewBranch,
        Fetch,
        Pull,
        Push,
        SaveFile,
        EditFile,
        ToggleSoftWrap,
        ToggleWholeFile,
        CollapseAll,
        ExpandAll,
        ClearSelection,
        ToggleTerminal,
        UseSystemAppearance,
        UseLightAppearance,
        UseDarkAppearance,
    ]
);

pub fn init(cx: &mut App) {
    super::terminal_view::init(cx);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-o", AddProject, None),
        KeyBinding::new("cmd-r", Refresh, None),
        KeyBinding::new("cmd-1", ShowChanges, None),
        KeyBinding::new("cmd-2", ShowFiles, None),
        KeyBinding::new("cmd-3", ShowHistory, None),
        KeyBinding::new("cmd-4", ShowSearch, None),
        KeyBinding::new("cmd-p", ShowSearch, None),
        // In the editor ⌘F finds in the file; anywhere else, in the project.
        KeyBinding::new("cmd-f", FindInProject, Some("Workspace")),
        // The search field's own keys step through results and clear it.
        KeyBinding::new("down", SearchNext, Some("ProjectSearch > Input")),
        KeyBinding::new("up", SearchPrevious, Some("ProjectSearch > Input")),
        KeyBinding::new("escape", ClearSearch, Some("ProjectSearch > Input")),
        KeyBinding::new("cmd-\\", ToggleDiffMode, None),
        KeyBinding::new("f7", NextChange, None),
        KeyBinding::new("shift-f7", PreviousChange, None),
        KeyBinding::new("cmd-alt-down", NextFile, None),
        KeyBinding::new("cmd-alt-up", PreviousFile, None),
        KeyBinding::new("cmd-enter", Commit, None),
        KeyBinding::new("cmd-b", NewBranch, None),
        KeyBinding::new("cmd-shift-f", Fetch, None),
        KeyBinding::new("cmd-shift-l", Pull, None),
        KeyBinding::new("cmd-shift-p", Push, None),
        KeyBinding::new("cmd-s", SaveFile, None),
        KeyBinding::new("cmd-e", EditFile, None),
        KeyBinding::new("alt-z", ToggleSoftWrap, None),
        KeyBinding::new("cmd-shift-w", ToggleWholeFile, None),
        KeyBinding::new("cmd-[", CollapseAll, None),
        KeyBinding::new("cmd-]", ExpandAll, None),
        KeyBinding::new("escape", ClearSelection, Some("Workspace")),
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
    ]);
    set_menus(Appearance::System, cx);
}

/// Builds the menu bar, with a check mark on the chosen `appearance`.
pub fn set_menus(appearance: Appearance, cx: &mut App) {
    cx.set_menus([
        Menu::new("RevDelta").items([MenuItem::action("Quit RevDelta", Quit)]),
        Menu::new("File").items([
            MenuItem::action("Add Project…", AddProject),
            MenuItem::action("Refresh", Refresh),
            MenuItem::separator(),
            MenuItem::action("Edit File / Show Diff", EditFile),
            MenuItem::action("Save", SaveFile),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action("Find", Search),
        ]),
        Menu::new("View").items([
            MenuItem::action("Changes", ShowChanges),
            MenuItem::action("Files", ShowFiles),
            MenuItem::action("History", ShowHistory),
            MenuItem::action("Search", ShowSearch),
            MenuItem::separator(),
            MenuItem::action("Toggle Split / Unified Diff", ToggleDiffMode),
            MenuItem::action("Toggle Line Wrap", ToggleSoftWrap),
            MenuItem::action("Toggle Whole File", ToggleWholeFile),
            MenuItem::action("Collapse All Files", CollapseAll),
            MenuItem::action("Expand All Files", ExpandAll),
            MenuItem::separator(),
            MenuItem::action("Toggle Terminal", ToggleTerminal),
            MenuItem::separator(),
            MenuItem::submenu(
                Menu::new("Appearance").items([
                    MenuItem::action("Match System", UseSystemAppearance)
                        .checked(appearance == Appearance::System),
                    MenuItem::separator(),
                    MenuItem::action("Light", UseLightAppearance)
                        .checked(appearance == Appearance::Light),
                    MenuItem::action("Dark", UseDarkAppearance)
                        .checked(appearance == Appearance::Dark),
                ]),
            ),
            MenuItem::separator(),
            MenuItem::action("Next Change", NextChange),
            MenuItem::action("Previous Change", PreviousChange),
            MenuItem::action("Next File", NextFile),
            MenuItem::action("Previous File", PreviousFile),
        ]),
        Menu::new("Repository").items([
            MenuItem::action("Commit", Commit),
            MenuItem::action("New Branch…", NewBranch),
            MenuItem::separator(),
            MenuItem::action("Fetch", Fetch),
            MenuItem::action("Pull", Pull),
            MenuItem::action("Push", Push),
        ]),
    ]);
}
