//! The app's commands, their keyboard shortcuts, and what each one does.
//! The menu bar lists the same commands.

use nsh_core::keymap::When;
use nsh_core::prelude::*;

use super::search_panel::SearchField;
use super::state::{BranchPromptKind, SyncKind, Tab, Ws};
use crate::store::Appearance;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    AddProject,
    Refresh,
    ShowChanges,
    ShowFiles,
    ShowHistory,
    ShowSearch,
    FindInProject,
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
    PickAll,
    ToggleTerminal,
    UseSystemAppearance,
    UseLightAppearance,
    UseDarkAppearance,
}

impl Command {
    pub const ALL: [Command; 29] = [
        Command::AddProject,
        Command::Refresh,
        Command::ShowChanges,
        Command::ShowFiles,
        Command::ShowHistory,
        Command::ShowSearch,
        Command::FindInProject,
        Command::ToggleDiffMode,
        Command::NextChange,
        Command::PreviousChange,
        Command::NextFile,
        Command::PreviousFile,
        Command::Commit,
        Command::NewBranch,
        Command::Fetch,
        Command::Pull,
        Command::Push,
        Command::SaveFile,
        Command::EditFile,
        Command::ToggleSoftWrap,
        Command::ToggleWholeFile,
        Command::CollapseAll,
        Command::ExpandAll,
        Command::ClearSelection,
        Command::PickAll,
        Command::ToggleTerminal,
        Command::UseSystemAppearance,
        Command::UseLightAppearance,
        Command::UseDarkAppearance,
    ];

    /// The keystroke, in `nsh/keymap`'s terms (`mod` is ⌘ on macOS).
    pub fn keystroke(self) -> Option<&'static str> {
        Some(match self {
            Command::AddProject => "mod+o",
            Command::Refresh => "mod+r",
            Command::ShowChanges => "mod+1",
            Command::ShowFiles => "mod+2",
            Command::ShowHistory => "mod+3",
            Command::ShowSearch => "mod+4",
            Command::FindInProject => "mod+f",
            Command::ToggleDiffMode => "mod+\\",
            Command::NextChange => "f7",
            Command::PreviousChange => "shift+f7",
            Command::NextFile => "mod+alt+down",
            Command::PreviousFile => "mod+alt+up",
            Command::Commit => "mod+enter",
            Command::NewBranch => "mod+b",
            Command::Fetch => "shift+mod+f",
            Command::Pull => "shift+mod+l",
            Command::Push => "shift+mod+p",
            Command::SaveFile => "mod+s",
            Command::EditFile => "mod+e",
            Command::ToggleSoftWrap => "alt+z",
            Command::ToggleWholeFile => "shift+mod+w",
            Command::CollapseAll => "mod+[",
            Command::ExpandAll => "mod+]",
            Command::ClearSelection => "escape",
            Command::PickAll => "mod+a",
            Command::ToggleTerminal => "ctrl+`",
            Command::UseSystemAppearance
            | Command::UseLightAppearance
            | Command::UseDarkAppearance => return None,
        })
    }

    /// Keys a text input would keep for itself, which the app still wants
    /// there (Commit from the message field, stepping files from anywhere).
    fn in_text(self) -> bool {
        matches!(
            self,
            Command::Commit | Command::NextFile | Command::PreviousFile
        )
    }

    pub fn title(self) -> &'static str {
        match self {
            Command::AddProject => "Add Project…",
            Command::Refresh => "Refresh",
            Command::ShowChanges => "Changes",
            Command::ShowFiles => "Files",
            Command::ShowHistory => "History",
            Command::ShowSearch => "Search",
            Command::FindInProject => "Find in Project",
            Command::ToggleDiffMode => "Toggle Split / Unified Diff",
            Command::NextChange => "Next Change",
            Command::PreviousChange => "Previous Change",
            Command::NextFile => "Next File",
            Command::PreviousFile => "Previous File",
            Command::Commit => "Commit",
            Command::NewBranch => "New Branch…",
            Command::Fetch => "Fetch",
            Command::Pull => "Pull",
            Command::Push => "Push",
            Command::SaveFile => "Save",
            Command::EditFile => "Edit File / Show Diff",
            Command::ToggleSoftWrap => "Toggle Line Wrap",
            Command::ToggleWholeFile => "Toggle Whole File",
            Command::CollapseAll => "Collapse All Files",
            Command::ExpandAll => "Expand All Files",
            Command::ClearSelection => "Clear Selection",
            Command::PickAll => "Select All Rows",
            Command::ToggleTerminal => "Toggle Terminal",
            Command::UseSystemAppearance => "Match System",
            Command::UseLightAppearance => "Light",
            Command::UseDarkAppearance => "Dark",
        }
    }

    pub fn run(self, ws: Ws) {
        match self {
            Command::AddProject => ws.add_project(),
            Command::Refresh => ws.refresh(),
            Command::ShowChanges => ws.set_tab(Tab::Changes),
            Command::ShowFiles => ws.set_tab(Tab::Files),
            Command::ShowHistory => ws.set_tab(Tab::History),
            Command::ShowSearch | Command::FindInProject => {
                ws.focus_search();
                if let Some(field) = use_context::<SearchField>() {
                    field.0.focus();
                }
            }
            Command::ToggleDiffMode => ws.toggle_diff_mode(),
            Command::NextChange => ws.step_hunk(true),
            Command::PreviousChange => ws.step_hunk(false),
            Command::NextFile => ws.step_file(true),
            Command::PreviousFile => ws.step_file(false),
            Command::Commit => ws.commit(),
            Command::NewBranch => ws.begin_branch_prompt(BranchPromptKind::Create { start: None }),
            Command::Fetch => ws.sync(SyncKind::Fetch),
            Command::Pull => ws.sync(SyncKind::Pull),
            Command::Push => ws.sync(SyncKind::Push),
            Command::SaveFile => {
                ws.save_file();
            }
            Command::EditFile => ws.edit_shown(),
            Command::ToggleSoftWrap => ws.toggle_soft_wrap(),
            Command::ToggleWholeFile => ws.toggle_whole_file(),
            Command::CollapseAll => ws.set_all_collapsed(true),
            Command::ExpandAll => ws.set_all_collapsed(false),
            Command::ClearSelection => ws.clear_picks(),
            Command::PickAll => {
                // In the editor ⌘A selects its text.
                if ws.editing.with_untracked(Option::is_some) {
                    return;
                }
                match ws.tab.get_untracked() {
                    Tab::Changes => ws.pick_whole_section(),
                    Tab::Files => ws.pick_whole_tree(),
                    Tab::History | Tab::Search => {}
                }
            }
            Command::ToggleTerminal => ws.toggle_terminal(),
            Command::UseSystemAppearance => ws.set_appearance(Appearance::System),
            Command::UseLightAppearance => ws.set_appearance(Appearance::Light),
            Command::UseDarkAppearance => ws.set_appearance(Appearance::Dark),
        }
    }
}

/// Binds every command's keystroke for as long as the calling scope lives.
pub fn bind(ws: Ws) {
    for command in Command::ALL {
        let Some(keystroke) = command.keystroke() else {
            continue;
        };
        let when = if command.in_text() {
            When::Always
        } else {
            When::Auto
        };
        let repeat = matches!(
            command,
            Command::NextChange
                | Command::PreviousChange
                | Command::NextFile
                | Command::PreviousFile
        );
        on_key_with(keystroke, KeyOptions { when, repeat }, move |_| {
            command.run(ws)
        });
    }
}
