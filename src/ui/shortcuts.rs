//! The app's commands, their keyboard shortcuts, and what each one does.
//! The menu bar lists the same commands.

use nsh_core::keymap::When;
use nsh_core::prelude::*;

use super::find_bar;
use super::shell::Shell;
use super::state::{BranchPromptKind, SyncKind, Tab};
use crate::store::Appearance;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    NewTab,
    CloseTab,
    NextTab,
    PreviousTab,
    /// The tab at this index; the last one for 8.
    GoToTab(u8),
    AddProject,
    Refresh,
    ShowChanges,
    ShowFiles,
    ShowHistory,
    ShowSearch,
    ShowStats,
    ShowWorktrees,
    ShowMachines,
    /// The find bar over the shown file; the project search without one.
    Find,
    FindAndReplace,
    FindNext,
    FindPrevious,
    FindInProject,
    ToggleDiffMode,
    NextChange,
    PreviousChange,
    NextFile,
    PreviousFile,
    Commit,
    NewBranch,
    NewTag,
    Fetch,
    /// Fetches every repository of the project.
    FetchAll,
    Pull,
    Push,
    /// Opens the bar's list of repositories.
    SwitchRepository,
    PreviousRepository,
    NextRepository,
    /// Opens the bar's list of branches.
    SwitchBranch,
    SaveFile,
    EditFile,
    ToggleSoftWrap,
    ToggleWholeFile,
    ClearSelection,
    PickAll,
    ToggleTerminal,
    /// Opens another terminal session, on the machine the top bar shows.
    NewTerminal,
    UseSystemAppearance,
    UseLightAppearance,
    UseDarkAppearance,
}

impl Command {
    pub const ALL: [Command; 54] = [
        Command::NewTab,
        Command::CloseTab,
        Command::NextTab,
        Command::PreviousTab,
        Command::GoToTab(0),
        Command::GoToTab(1),
        Command::GoToTab(2),
        Command::GoToTab(3),
        Command::GoToTab(4),
        Command::GoToTab(5),
        Command::GoToTab(6),
        Command::GoToTab(7),
        Command::GoToTab(8),
        Command::AddProject,
        Command::Refresh,
        Command::ShowChanges,
        Command::ShowFiles,
        Command::ShowHistory,
        Command::ShowSearch,
        Command::ShowStats,
        Command::ShowWorktrees,
        Command::ShowMachines,
        Command::Find,
        Command::FindAndReplace,
        Command::FindNext,
        Command::FindPrevious,
        Command::FindInProject,
        Command::ToggleDiffMode,
        Command::NextChange,
        Command::PreviousChange,
        Command::NextFile,
        Command::PreviousFile,
        Command::Commit,
        Command::NewBranch,
        Command::NewTag,
        Command::Fetch,
        Command::FetchAll,
        Command::Pull,
        Command::Push,
        Command::SwitchRepository,
        Command::PreviousRepository,
        Command::NextRepository,
        Command::SwitchBranch,
        Command::SaveFile,
        Command::EditFile,
        Command::ToggleSoftWrap,
        Command::ToggleWholeFile,
        Command::ClearSelection,
        Command::PickAll,
        Command::ToggleTerminal,
        Command::NewTerminal,
        Command::UseSystemAppearance,
        Command::UseLightAppearance,
        Command::UseDarkAppearance,
    ];

    /// The keystroke, in `nsh/keymap`'s terms (`mod` is ⌘ on macOS).
    pub fn keystroke(self) -> Option<&'static str> {
        Some(match self {
            Command::NewTab => "mod+t",
            Command::CloseTab => "mod+w",
            Command::NextTab => "ctrl+tab",
            Command::PreviousTab => "shift+ctrl+tab",
            Command::GoToTab(0) => "ctrl+1",
            Command::GoToTab(1) => "ctrl+2",
            Command::GoToTab(2) => "ctrl+3",
            Command::GoToTab(3) => "ctrl+4",
            Command::GoToTab(4) => "ctrl+5",
            Command::GoToTab(5) => "ctrl+6",
            Command::GoToTab(6) => "ctrl+7",
            Command::GoToTab(7) => "ctrl+8",
            Command::GoToTab(_) => "ctrl+9",
            Command::AddProject => "mod+o",
            Command::Refresh => "mod+r",
            // Control and the digits pick tabs, as in browsers. On a Mac
            // ⌘ and the digits are left for the sidebar; elsewhere `mod` is
            // Control, and the sidebar takes Alt.
            Command::ShowChanges if on_mac() => "mod+1",
            Command::ShowFiles if on_mac() => "mod+2",
            Command::ShowHistory if on_mac() => "mod+3",
            Command::ShowSearch if on_mac() => "mod+4",
            Command::ShowStats if on_mac() => "mod+5",
            Command::ShowWorktrees if on_mac() => "mod+6",
            Command::ShowMachines if on_mac() => "mod+7",
            Command::ShowChanges => "alt+1",
            Command::ShowFiles => "alt+2",
            Command::ShowHistory => "alt+3",
            Command::ShowSearch => "alt+4",
            Command::ShowStats => "alt+5",
            Command::ShowWorktrees => "alt+6",
            Command::ShowMachines => "alt+7",
            Command::Find => "mod+f",
            Command::FindAndReplace => "alt+mod+f",
            Command::FindNext => "mod+g",
            Command::FindPrevious => "shift+mod+g",
            Command::FindInProject => "shift+mod+f",
            Command::ToggleDiffMode => "mod+\\",
            Command::NextChange => "f7",
            Command::PreviousChange => "shift+f7",
            Command::NextFile => "mod+alt+down",
            Command::PreviousFile => "mod+alt+up",
            Command::Commit => "mod+enter",
            Command::NewBranch => "mod+b",
            // ⇧⌘F is Find in Project's, as in editors; ⇧⌘T fetches in
            // GitHub Desktop too.
            Command::Fetch => "shift+mod+t",
            Command::FetchAll => "alt+shift+mod+t",
            Command::Pull => "shift+mod+l",
            Command::Push => "shift+mod+p",
            Command::SwitchRepository => "shift+mod+r",
            Command::SwitchBranch => "shift+mod+b",
            // ⌃⌘ and the arrows on a Mac. Elsewhere `mod` is Control
            // already: Alt and Shift, which the editor keeps for itself
            // (duplicating lines) while it has the keyboard.
            Command::PreviousRepository if cfg!(target_os = "macos") => "ctrl+cmd+up",
            Command::NextRepository if cfg!(target_os = "macos") => "ctrl+cmd+down",
            Command::PreviousRepository => "alt+shift+up",
            Command::NextRepository => "alt+shift+down",
            Command::SaveFile => "mod+s",
            Command::EditFile => "mod+e",
            Command::ToggleSoftWrap => "alt+z",
            Command::ToggleWholeFile => "shift+mod+w",
            Command::ClearSelection => "escape",
            Command::PickAll => "mod+a",
            Command::ToggleTerminal => "ctrl+`",
            Command::NewTerminal => "shift+ctrl+`",
            Command::NewTag
            | Command::UseSystemAppearance
            | Command::UseLightAppearance
            | Command::UseDarkAppearance => return None,
        })
    }

    /// Keys a text input would keep for itself, which the app still wants
    /// there (Commit from the message field, stepping files and tabs from
    /// anywhere).
    fn in_text(self) -> bool {
        matches!(
            self,
            Command::Commit
                | Command::NextFile
                | Command::PreviousFile
                | Command::NewTab
                | Command::CloseTab
                | Command::NextTab
                | Command::PreviousTab
                | Command::GoToTab(_)
        )
    }

    /// The keystroke as hints show it on this desktop (`⇧⌘T` on macOS,
    /// `Ctrl+Shift+T` elsewhere), from the binding itself.
    pub fn key_label(self) -> Option<String> {
        let os = try_os().unwrap_or(if cfg!(target_os = "macos") {
            nsh_core::platform::Os::MacOs
        } else {
            nsh_core::platform::Os::Linux
        });
        let keystroke = self.keystroke()?;
        nsh_core::desktop::Shortcut::parse(keystroke, os == nsh_core::platform::Os::MacOs)
            .ok()
            .map(|shortcut| shortcut.label_for(os))
    }

    /// "Fetch from the remote (⇧⌘T)": `what`, with the keystroke if any.
    pub fn hint(self, what: &str) -> String {
        match self.key_label() {
            Some(keys) => format!("{what} ({keys})"),
            None => what.to_string(),
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Command::NewTab => "New Tab",
            Command::CloseTab => "Close Tab",
            Command::NextTab => "Next Tab",
            Command::PreviousTab => "Previous Tab",
            Command::GoToTab(_) => "Go to Tab",
            Command::AddProject => "Add Project…",
            Command::Refresh => "Refresh",
            Command::ShowChanges => "Changes",
            Command::ShowFiles => "Files",
            Command::ShowHistory => "History",
            Command::ShowSearch => "Search",
            Command::ShowStats => "Stats",
            Command::ShowWorktrees => "Worktrees",
            Command::ShowMachines => "Machines",
            Command::Find => "Find…",
            Command::FindAndReplace => "Find and Replace…",
            Command::FindNext => "Find Next",
            Command::FindPrevious => "Find Previous",
            Command::FindInProject => "Find in Project…",
            Command::ToggleDiffMode => "Toggle Split / Unified Diff",
            Command::NextChange => "Next Change",
            Command::PreviousChange => "Previous Change",
            Command::NextFile => "Next File",
            Command::PreviousFile => "Previous File",
            Command::Commit => "Commit",
            Command::NewBranch => "New Branch…",
            Command::NewTag => "New Tag…",
            Command::Fetch => "Fetch",
            Command::FetchAll => "Fetch All",
            Command::Pull => "Pull",
            Command::Push => "Push",
            Command::SwitchRepository => "Switch Repository…",
            Command::PreviousRepository => "Previous Repository",
            Command::NextRepository => "Next Repository",
            Command::SwitchBranch => "Switch Branch…",
            Command::SaveFile => "Save",
            Command::EditFile => "Edit File / Show Diff",
            Command::ToggleSoftWrap => "Toggle Line Wrap",
            Command::ToggleWholeFile => "Toggle Whole File",
            Command::ClearSelection => "Clear Selection",
            Command::PickAll => "Select All Rows",
            Command::ToggleTerminal => "Toggle Terminal",
            Command::NewTerminal => "New Terminal",
            Command::UseSystemAppearance => "Match System",
            Command::UseLightAppearance => "Light",
            Command::UseDarkAppearance => "Dark",
        }
    }

    pub fn run(self, shell: Shell) {
        match self {
            Command::NewTab => return shell.new_tab(),
            Command::CloseTab => {
                if let Some(page) = shell.page() {
                    shell.close(page.id);
                }
                return;
            }
            Command::NextTab => return shell.step_tab(true),
            Command::PreviousTab => return shell.step_tab(false),
            Command::GoToTab(8) => return shell.go_to_tab(usize::MAX),
            Command::GoToTab(index) => return shell.go_to_tab(index.into()),
            Command::AddProject => return shell.add_project(),
            Command::ToggleSoftWrap => return shell.toggle_soft_wrap(),
            Command::UseSystemAppearance => return shell.set_appearance(Appearance::System),
            Command::UseLightAppearance => return shell.set_appearance(Appearance::Light),
            Command::UseDarkAppearance => return shell.set_appearance(Appearance::Dark),
            _ => {}
        }
        let Some(ws) = shell.current() else {
            return;
        };
        match self {
            Command::Refresh => {
                ws.refresh();
                if ws.tab.get_untracked() == Tab::Machines {
                    super::machines::probe(ws, super::machines::How::FORCED);
                }
            }
            Command::ShowChanges => ws.set_tab(Tab::Changes),
            Command::ShowFiles => ws.set_tab(Tab::Files),
            Command::ShowHistory => ws.set_tab(Tab::History),
            Command::ShowStats => ws.set_tab(Tab::Stats),
            Command::ShowWorktrees => ws.set_tab(Tab::Worktrees),
            Command::ShowMachines => ws.set_tab(Tab::Machines),
            Command::ShowSearch => {
                ws.focus_search();
                ws.search.field.focus();
            }
            Command::Find => find_bar::open(ws, false),
            Command::FindAndReplace => find_bar::open(ws, true),
            Command::FindNext => find_bar::step(ws, true),
            Command::FindPrevious => find_bar::step(ws, false),
            Command::FindInProject => find_bar::focus_project_search(ws),
            Command::ToggleDiffMode => ws.toggle_diff_mode(),
            Command::NextChange => ws.step_hunk(true),
            Command::PreviousChange => ws.step_hunk(false),
            Command::NextFile => ws.step_file(true),
            Command::PreviousFile => ws.step_file(false),
            Command::Commit => ws.commit(),
            Command::NewBranch => ws.begin_branch_prompt(BranchPromptKind::Create { start: None }),
            Command::NewTag => ws.begin_branch_prompt(BranchPromptKind::Tag { start: None }),
            Command::Fetch => ws.sync(SyncKind::Fetch),
            Command::FetchAll => ws.fetch_all(),
            Command::Pull => ws.sync(SyncKind::Pull),
            Command::Push => ws.sync(SyncKind::Push),
            Command::SwitchRepository => ws.open_repo_menu(),
            Command::PreviousRepository => ws.step_repo(false),
            Command::NextRepository => ws.step_repo(true),
            Command::SwitchBranch => ws.open_branch_menu(),
            Command::SaveFile => ws.save(),
            Command::EditFile => ws.edit_shown(),
            Command::ToggleWholeFile => ws.toggle_whole_file(),
            // Esc closes the overview of repositories before anything else.
            Command::ClearSelection if ws.overview.get_untracked() => ws.show_overview(false),
            // Esc closes what the Machines tab inspects, back to its page.
            Command::ClearSelection
                if ws.tab.get_untracked() == Tab::Machines
                    && ws.machines.inspect.with_untracked(Option::is_some) =>
            {
                super::machines::close_inspect(ws)
            }
            Command::ClearSelection => ws.clear_picks(),
            Command::PickAll => {
                // In the editor ⌘A selects its text.
                if ws.editing.with_untracked(Option::is_some) {
                    return;
                }
                match ws.tab.get_untracked() {
                    Tab::Changes => ws.pick_whole_section(),
                    Tab::Files => ws.pick_whole_tree(),
                    Tab::History | Tab::Search | Tab::Stats | Tab::Worktrees | Tab::Machines => {}
                }
            }
            Command::ToggleTerminal => ws.toggle_terminal(),
            Command::NewTerminal => super::terminal_view::new_on_active_machine(ws),
            _ => {}
        }
    }
}

/// Whether the window is on macOS, where `mod` is ⌘ and leaves Control
/// free; off the engine's thread, whether the app was built for it.
fn on_mac() -> bool {
    try_os().map_or(cfg!(target_os = "macos"), |os| {
        os == nsh_core::platform::Os::MacOs
    })
}

/// Binds every command's keystroke for as long as the calling scope lives.
pub fn bind(shell: Shell) {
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
                | Command::FindNext
                | Command::FindPrevious
                | Command::NextFile
                | Command::PreviousFile
                | Command::NextRepository
                | Command::PreviousRepository
        );
        on_key_with(
            keystroke,
            KeyOptions {
                when,
                repeat,
                ..Default::default()
            },
            move |_| command.run(shell),
        );
    }
}
