//! Updates, through NSH's updater: a quiet check a little after the app
//! starts, and Check for Updates… in the macOS app menu.
//!
//! A release build knows where its updates are (`nsh.json`'s `"updater"`,
//! written into the app by `script/updater-files.sh`); a cargo run does not,
//! and checks for nothing. The quiet check shows nothing unless there is a
//! newer version: no network, a release that is not there yet, a private
//! repository and a skipped version are only logged. Asked from the menu,
//! every outcome is told.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nsh_core::prelude::*;
use nsh_core::runtime::{UpdatePromptOptions, prompt_for_update};

use super::shell::Shell;

/// How long after the window opens the app looks: its projects load first.
const START_DELAY: Duration = Duration::from_secs(5);

/// Checks once per run, quietly; a second window does not check again, nor
/// do the tests' windows.
pub fn check_on_start(shell: Shell) {
    static CHECKED: AtomicBool = AtomicBool::new(false);
    if cfg!(test) || CHECKED.swap(true, Ordering::Relaxed) {
        return;
    }
    shell.task(async {
        timer(START_DELAY).await;
        prompt_for_update(UpdatePromptOptions::default().quiet(true)).await;
    });
}

/// Check for Updates…: says what it found, an error or being up to date too.
pub fn check_now(shell: Shell) {
    shell.task(prompt_for_update(UpdatePromptOptions::default()));
}
