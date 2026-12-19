//! The macOS menu bar: the app menu, File, Edit, View, Repository and
//! Window, built with NSH's application menu. A command's item runs it as
//! its shortcut does.
//!
//! The keymap sees a key before the menus' key equivalents do, so a
//! keystroke bound in `shortcuts` runs its command once, from the keymap;
//! an item's shortcut acts on its own only where the keymap leaves the
//! key (a text field keeping ⌘A for itself, say), as AppKit's would.

use nsh_core::desktop::MenuRole;
use nsh_core::element::desktop::{MenuItem, current_window, set_application_menu};
use nsh_core::platform::Os;
use nsh_core::prelude::*;

use super::shell::Shell;
use super::shortcuts::Command;
use crate::store::Appearance;

/// Sets the menus, made again when the appearance changes (its check
/// marks). Other desktops keep their windows' menu bars hidden with the
/// title bar, and their keys are the keymap's alone.
pub fn install(shell: Shell) {
    if os() != Os::MacOs {
        return;
    }
    effect(move || {
        let appearance = shell.appearance.get();
        set_application_menu(menus(shell, appearance));
    });
}

pub(crate) fn menus(shell: Shell, appearance: Appearance) -> Vec<MenuItem> {
    use Command::*;
    let item = |command: Command| command_item(shell, command);
    let check = |command: Command, on: bool| item(command).checked(on);
    let sep = MenuItem::separator;
    vec![
        // AppKit titles the first menu with the app's name.
        MenuItem::submenu(
            "RevDelta",
            [
                MenuItem::role(MenuRole::About),
                MenuItem::new("Check for Updates…")
                    .on_select(move || super::updates::check_now(shell)),
                sep(),
                MenuItem::role(MenuRole::Hide),
                MenuItem::role(MenuRole::HideOthers),
                sep(),
                MenuItem::role(MenuRole::Quit),
            ],
        ),
        MenuItem::submenu(
            "File",
            [
                item(NewTab),
                item(AddProject),
                item(CloseTab),
                sep(),
                item(Refresh),
                sep(),
                item(EditFile),
                item(SaveFile),
            ],
        ),
        MenuItem::submenu("Edit", edit_menu(shell)),
        MenuItem::submenu(
            "View",
            [
                item(ShowChanges),
                item(ShowFiles),
                item(ShowHistory),
                item(ShowSearch),
                item(ShowStats),
                item(ShowWorktrees),
                item(ShowMachines),
                sep(),
                item(ToggleDiffMode),
                item(ToggleSoftWrap),
                item(ToggleWholeFile),
                sep(),
                item(ToggleTerminal),
                item(NewTerminal),
                sep(),
                MenuItem::submenu(
                    "Appearance",
                    [
                        check(UseSystemAppearance, appearance == Appearance::System),
                        sep(),
                        check(UseLightAppearance, appearance == Appearance::Light),
                        check(UseDarkAppearance, appearance == Appearance::Dark),
                    ],
                ),
                sep(),
                item(NextChange),
                item(PreviousChange),
                item(NextFile),
                item(PreviousFile),
                sep(),
                item(NextTab),
                item(PreviousTab),
            ],
        ),
        MenuItem::submenu(
            "Repository",
            [
                item(Commit),
                item(NewBranch),
                item(NewTag),
                sep(),
                item(Fetch),
                item(FetchAll),
                item(Pull),
                item(Push),
                sep(),
                item(SwitchRepository),
                item(PreviousRepository),
                item(NextRepository),
                item(SwitchBranch),
            ],
        ),
        MenuItem::submenu(
            "Window",
            [
                MenuItem::role(MenuRole::Minimize),
                MenuItem::role(MenuRole::Zoom),
                MenuItem::role(MenuRole::ToggleFullScreen),
                sep(),
                // ⌘W closes a tab: the window's Close goes without a key
                // (a role would bring its ⌘W along).
                MenuItem::new("Close").on_select(|| current_window().close()),
            ],
        ),
    ]
}

/// The text commands, which the focused field carries out. In the
/// terminal Copy takes the text selected in it and Paste goes to the shell
/// (NSH's terminal keeps the keyboard in an input that lets both through).
fn edit_menu(shell: Shell) -> Vec<MenuItem> {
    vec![
        MenuItem::role(MenuRole::Undo),
        MenuItem::role(MenuRole::Redo),
        MenuItem::separator(),
        MenuItem::role(MenuRole::Cut),
        MenuItem::role(MenuRole::Copy),
        MenuItem::role(MenuRole::Paste),
        MenuItem::role(MenuRole::SelectAll),
        // The rows' Select All: ⌘A picks them where no text has the
        // keyboard; the item above is the text's.
        MenuItem::new(Command::PickAll.title()).on_select(move || Command::PickAll.run(shell)),
        MenuItem::separator(),
        MenuItem::submenu(
            "Find",
            [
                command_item(shell, Command::Find),
                command_item(shell, Command::FindAndReplace),
                command_item(shell, Command::FindNext),
                command_item(shell, Command::FindPrevious),
                MenuItem::separator(),
                command_item(shell, Command::FindInProject),
            ],
        ),
    ]
}

/// The item of `command`, with its shortcut shown when the menu may take
/// it.
fn command_item(shell: Shell, command: Command) -> MenuItem {
    let item = MenuItem::new(command.title()).on_select(move || command.run(shell));
    match command.keystroke().filter(|keystroke| shown(keystroke)) {
        Some(keystroke) => item.shortcut(keystroke),
        None => item,
    }
}

/// Whether a keystroke goes on its menu item. A key a text field or the
/// terminal types (Option letters, Escape, Return) is left to the window:
/// as a key equivalent it would be the menu's even where the keymap lets
/// the field have it.
fn shown(keystroke: &str) -> bool {
    let mut parts: Vec<&str> = keystroke.split('+').collect();
    let key = parts.pop().unwrap_or_default();
    let commands = parts
        .iter()
        .any(|part| matches!(*part, "mod" | "cmd" | "ctrl"));
    let function = matches!(key, "up" | "down" | "left" | "right")
        || key
            .strip_prefix('f')
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    commands || function
}

#[cfg(test)]
mod tests {
    use super::shown;
    use crate::ui::shortcuts::Command;

    #[test]
    fn keys_a_field_types_stay_off_the_menus() {
        assert!(shown("mod+t"));
        assert!(shown("shift+ctrl+tab"));
        assert!(shown("mod+alt+down"));
        assert!(shown("f7"));
        assert!(shown("shift+f7"));
        assert!(!shown("alt+z"));
        assert!(!shown("escape"));
        assert!(!shown("f"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn hints_read_the_bindings() {
        assert_eq!(
            Command::Fetch.hint("Fetch from the remote"),
            "Fetch from the remote (⇧⌘T)"
        );
        assert_eq!(Command::FetchAll.key_label().as_deref(), Some("⌥⇧⌘T"));
        assert_eq!(Command::NextRepository.key_label().as_deref(), Some("⌃⌘↓"));
        assert_eq!(
            Command::SwitchRepository.key_label().as_deref(),
            Some("⇧⌘R")
        );
        assert_eq!(Command::NewTag.hint("New Tag"), "New Tag");
    }

    #[test]
    fn every_shown_keystroke_is_a_menu_shortcut() {
        for command in Command::ALL {
            if let Some(keystroke) = command.keystroke().filter(|k| shown(k)) {
                nsh_core::desktop::Shortcut::parse(keystroke, true)
                    .unwrap_or_else(|e| panic!("{command:?}: {e}"));
            }
        }
    }
}
