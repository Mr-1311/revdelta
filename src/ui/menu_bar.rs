//! The macOS menu bar: File, View and Repository menus beside the app,
//! Edit and Window menus NSH makes, and the window's minimum size.
//!
//! The menus are built with AppKit here (NSH had no Rust API for the
//! application menu when they were written). A chosen item sends its command over a channel
//! to a task on the engine's thread, which runs it as a shortcut would.

use std::sync::OnceLock;

use dispatch2::DispatchQueue;
use nsh_core::prelude::*;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, NSObjectProtocol, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{NSObject, NSSize, NSString};

use super::shell::Shell;
use super::shortcuts::Command;
use crate::store::Appearance;

/// The window is never smaller than this.
const MIN_SIZE: (f64, f64) = (720.0, 420.0);

/// What the menus ask the engine's thread to do.
#[derive(Debug, Clone, Copy)]
enum Message {
    Run(Command),
    Copy,
    Paste,
}

static SENDER: OnceLock<async_channel::Sender<Message>> = OnceLock::new();

fn send(message: Message) {
    if let Some(sender) = SENDER.get() {
        sender.try_send(message).ok();
    }
}

define_class!(
    /// The target of RevDelta's menu items.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RevDeltaMenuTarget"]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        /// A command's item: its tag is the command's index plus one.
        #[unsafe(method(revdeltaCommand:))]
        fn command(&self, item: &NSMenuItem) {
            if let Some(command) = usize::try_from(item.tag() - 1)
                .ok()
                .and_then(|index| Command::ALL.get(index))
            {
                send(Message::Run(*command));
            }
        }

        /// Copy: the terminal's selection while it has the keyboard, else
        /// AppKit's own.
        #[unsafe(method(revdeltaCopy:))]
        fn copy(&self, _item: &NSMenuItem) {
            send(Message::Copy);
        }

        #[unsafe(method(revdeltaPaste:))]
        fn paste(&self, _item: &NSMenuItem) {
            send(Message::Paste);
        }

        /// Select All: the text being edited's, else every row of the list.
        #[unsafe(method(revdeltaSelectAll:))]
        fn select_all(&self, _item: &NSMenuItem) {
            if editing_text(MainThreadMarker::from(self)) {
                forward(sel!(selectAll:));
            } else {
                send(Message::Run(Command::PickAll));
            }
        }
    }
);

/// Whether a text view has the keyboard focus.
fn editing_text(mtm: MainThreadMarker) -> bool {
    let app = NSApplication::sharedApplication(mtm);
    let Some(window) = app.keyWindow() else {
        return false;
    };
    let Some(responder) = window.firstResponder() else {
        return false;
    };
    AnyClass::get(c"NSText").is_some_and(|text| responder.isKindOfClass(text))
}

/// Sends a standard action down the responder chain.
fn forward(action: Sel) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: a standard action, sent to the first responder that answers.
    unsafe {
        app.sendAction_to_from(action, None, None);
    }
}

/// Builds the menus and starts the task that runs their commands.
pub fn install(shell: Shell) {
    let (sender, receiver) = async_channel::unbounded();
    if SENDER.set(sender).is_err() {
        // A second window shares the menus; the first one's task runs them.
        return;
    }
    shell.task(async move {
        while let Ok(message) = receiver.recv().await {
            match message {
                Message::Run(command) => command.run(shell),
                Message::Copy => {
                    if !super::terminal_view::copy_selection() {
                        DispatchQueue::main().exec_async(|| forward(sel!(copy:)));
                    }
                }
                Message::Paste => {
                    if !super::terminal_view::paste_clipboard() {
                        DispatchQueue::main().exec_async(|| forward(sel!(paste:)));
                    }
                }
            }
        }
    });
    let appearance = shell.appearance.get_untracked();
    DispatchQueue::main().exec_async(move || {
        if let Some(mtm) = MainThreadMarker::new() {
            build(mtm, appearance);
            set_min_size(mtm);
        }
    });
    // The window may come after the root is made.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(500));
        DispatchQueue::main().exec_async(|| {
            if let Some(mtm) = MainThreadMarker::new() {
                set_min_size(mtm);
            }
        });
    });
    // The check mark follows the chosen appearance.
    effect(move || {
        let appearance = shell.appearance.get();
        DispatchQueue::main().exec_async(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                check_appearance(mtm, appearance);
            }
        });
    });
}

fn set_min_size(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    for window in app.windows().iter() {
        window.setContentMinSize(NSSize::new(MIN_SIZE.0, MIN_SIZE.1));
    }
}

thread_local! {
    /// The target of every item (menu items do not retain their targets).
    static TARGET: std::cell::RefCell<Option<Retained<Target>>> = const { std::cell::RefCell::new(None) };
}

fn target(mtm: MainThreadMarker) -> Retained<Target> {
    TARGET.with(|slot| {
        slot.borrow_mut()
            .get_or_insert_with(|| {
                let target = Target::alloc(mtm).set_ivars(());
                // SAFETY: NSObject's initializer.
                unsafe { msg_send![super(target), init] }
            })
            .clone()
    })
}

/// One entry of a menu.
enum Entry {
    Command(Command),
    Separator,
    Submenu(&'static str, Vec<Entry>),
}

fn build(mtm: MainThreadMarker, appearance: Appearance) {
    use Command::*;
    use Entry::{Command as C, Separator as S, Submenu};
    let app = NSApplication::sharedApplication(mtm);
    let Some(bar) = app.mainMenu() else {
        return;
    };
    let file = vec![
        C(NewTab),
        C(AddProject),
        C(CloseTab),
        S,
        C(Refresh),
        S,
        C(EditFile),
        C(SaveFile),
    ];
    let view = vec![
        C(ShowChanges),
        C(ShowFiles),
        C(ShowHistory),
        C(ShowSearch),
        C(FindInProject),
        S,
        C(ToggleDiffMode),
        C(ToggleSoftWrap),
        C(ToggleWholeFile),
        S,
        C(ToggleTerminal),
        S,
        Submenu(
            "Appearance",
            vec![
                C(UseSystemAppearance),
                S,
                C(UseLightAppearance),
                C(UseDarkAppearance),
            ],
        ),
        S,
        C(NextChange),
        C(PreviousChange),
        C(NextFile),
        C(PreviousFile),
        S,
        C(NextTab),
        C(PreviousTab),
    ];
    let repository = vec![
        C(Commit),
        C(NewBranch),
        C(NewTag),
        S,
        C(Fetch),
        C(Pull),
        C(Push),
    ];
    // After the app menu: File; after Edit: View and Repository.
    let edit_at = (0..bar.numberOfItems()).find(|&index| {
        bar.itemAtIndex(index)
            .and_then(|item| item.submenu())
            .is_some_and(|menu| menu.title().to_string() == "Edit")
    });
    bar.insertItem_atIndex(&holder(mtm, "File", &file), 1);
    let after_edit = edit_at.map_or(bar.numberOfItems(), |index| index + 2);
    bar.insertItem_atIndex(&holder(mtm, "View", &view), after_edit);
    bar.insertItem_atIndex(&holder(mtm, "Repository", &repository), after_edit + 1);
    take_over_edit_menu(mtm, &bar);
    free_close_key(&bar);
    check_appearance(mtm, appearance);
}

fn holder(mtm: MainThreadMarker, title: &str, entries: &[Entry]) -> Retained<NSMenuItem> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    for entry in entries {
        match entry {
            Entry::Separator => menu.addItem(&NSMenuItem::separatorItem(mtm)),
            Entry::Submenu(title, entries) => menu.addItem(&holder(mtm, title, entries)),
            Entry::Command(command) => {
                let (key, mask) = command
                    .keystroke()
                    .and_then(key_equivalent)
                    .unwrap_or_else(|| (String::new(), NSEventModifierFlags::empty()));
                // SAFETY: the action is the target's own.
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(command.title()),
                        Some(sel!(revdeltaCommand:)),
                        &NSString::from_str(&key),
                    )
                };
                if !key.is_empty() {
                    item.setKeyEquivalentModifierMask(mask);
                }
                let index = Command::ALL.iter().position(|c| c == command).unwrap_or(0);
                item.setTag(index as isize + 1);
                // SAFETY: the target answers the action and lives as long as
                // the app (it is kept in `TARGET`).
                unsafe { item.setTarget(Some(&target(mtm))) };
                menu.addItem(&item);
            }
        }
    }
    // SAFETY: an item with no action, holding the submenu.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            None,
            &NSString::from_str(""),
        )
    };
    item.setSubmenu(Some(&menu));
    item
}

/// Points the Edit menu's Copy, Paste and Select All at the target, which
/// decides between the terminal or the lists and AppKit's own handling.
fn take_over_edit_menu(mtm: MainThreadMarker, bar: &NSMenu) {
    for index in 0..bar.numberOfItems() {
        let Some(menu) = bar.itemAtIndex(index).and_then(|item| item.submenu()) else {
            continue;
        };
        for index in 0..menu.numberOfItems() {
            let Some(item) = menu.itemAtIndex(index) else {
                continue;
            };
            let replacement = match item.action() {
                Some(action) if action == sel!(copy:) => sel!(revdeltaCopy:),
                Some(action) if action == sel!(paste:) => sel!(revdeltaPaste:),
                Some(action) if action == sel!(selectAll:) => sel!(revdeltaSelectAll:),
                _ => continue,
            };
            // SAFETY: the target answers the replacement actions.
            unsafe {
                item.setAction(Some(replacement));
                item.setTarget(Some(&target(mtm)));
            }
        }
    }
}

/// ⌘W closes a tab, not the window; the Window menu's Close keeps its name.
fn free_close_key(bar: &NSMenu) {
    for index in 0..bar.numberOfItems() {
        let Some(menu) = bar.itemAtIndex(index).and_then(|item| item.submenu()) else {
            continue;
        };
        for index in 0..menu.numberOfItems() {
            if let Some(item) = menu.itemAtIndex(index)
                && item.action() == Some(sel!(performClose:))
            {
                item.setKeyEquivalent(&NSString::from_str(""));
            }
        }
    }
}

fn check_appearance(mtm: MainThreadMarker, appearance: Appearance) {
    let app = NSApplication::sharedApplication(mtm);
    let Some(bar) = app.mainMenu() else {
        return;
    };
    for (command, on) in [
        (
            Command::UseSystemAppearance,
            appearance == Appearance::System,
        ),
        (Command::UseLightAppearance, appearance == Appearance::Light),
        (Command::UseDarkAppearance, appearance == Appearance::Dark),
    ] {
        let tag = Command::ALL.iter().position(|c| *c == command).unwrap_or(0) as isize + 1;
        if let Some(item) = find(&bar, tag) {
            item.setState(isize::from(on));
        }
    }
}

fn find(menu: &NSMenu, tag: isize) -> Option<Retained<NSMenuItem>> {
    if let Some(item) = menu.itemWithTag(tag)
        && item.submenu().is_none()
    {
        return Some(item);
    }
    (0..menu.numberOfItems()).find_map(|index| {
        let sub = menu.itemAtIndex(index)?.submenu()?;
        find(&sub, tag)
    })
}

/// A keystroke as AppKit's key equivalent and modifier mask. Keys a text
/// field or the terminal needs plain (Escape, Option letters) are left to
/// the window.
fn key_equivalent(keystroke: &str) -> Option<(String, NSEventModifierFlags)> {
    let mut mask = NSEventModifierFlags::empty();
    let mut parts: Vec<&str> = keystroke.split('+').collect();
    let key = parts.pop()?;
    for part in parts {
        mask |= match part {
            "mod" | "cmd" => NSEventModifierFlags::Command,
            "shift" => NSEventModifierFlags::Shift,
            "alt" => NSEventModifierFlags::Option,
            "ctrl" => NSEventModifierFlags::Control,
            _ => return None,
        };
    }
    let function = |code: u32| char::from_u32(code).map(String::from);
    let key = match key {
        "enter" => "\r".to_owned(),
        "tab" => "\t".to_owned(),
        "up" => function(0xF700)?,
        "down" => function(0xF701)?,
        "f7" => function(0xF70A)?,
        key if key.chars().count() == 1 => key.to_owned(),
        _ => return None,
    };
    let plain_or_option = !mask
        .intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control)
        && key.chars().all(|c| (c as u32) < 0xF700);
    if plain_or_option {
        return None;
    }
    Some((key, mask))
}
