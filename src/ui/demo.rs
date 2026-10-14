//! Debug builds only: replays the steps in `REVDELTA_DEMO` after startup, so
//! a given screen can be reached (and captured) without touching the mouse.
//!
//! Steps are separated by `;`, for example
//! `REVDELTA_DEMO="change 1; edit; type hello"`.

use std::time::Duration;

use gpui_kit::InputEvent as _;
use gpui_kit::*;

use super::remote_dialogs::RemoteFormKind;
use super::workspace::{BranchPromptKind, SidebarTab, Workspace};
use crate::app::Shown;

const STEP_DELAY: Duration = Duration::from_millis(600);

pub(super) fn run(window: &mut Window, cx: &mut Context<Workspace>) {
    let Ok(script) = std::env::var("REVDELTA_DEMO") else {
        return;
    };
    cx.spawn_in(window, async move |this, cx| {
        for step in script.split(';') {
            cx.background_executor().timer(STEP_DELAY).await;
            let step = step.trim().to_string();
            this.update_in(cx, |this, window, cx| this.demo_step(&step, window, cx))
                .ok();
        }
    })
    .detach();
}

fn mouse(
    window: &mut Window,
    position: Point<Pixels>,
    button: MouseButton,
    hover: bool,
    cx: &mut App,
) {
    window.dispatch_event(
        MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers: Modifiers::none(),
        }
        .to_platform_input(),
        cx,
    );
    if hover {
        return;
    }
    window.dispatch_event(
        MouseDownEvent {
            button,
            position,
            modifiers: Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        }
        .to_platform_input(),
        cx,
    );
    window.dispatch_event(
        MouseUpEvent {
            button,
            position,
            modifiers: Modifiers::none(),
            click_count: 1,
        }
        .to_platform_input(),
        cx,
    );
}

impl Workspace {
    fn demo_step(&mut self, step: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (name, argument) = step.split_once(' ').unwrap_or((step, ""));
        match name {
            "changes" => self.set_tab(SidebarTab::Changes, cx),
            "files" => self.set_tab(SidebarTab::Files, cx),
            "history" => self.set_tab(SidebarTab::History, cx),
            "change" => {
                let index = argument.parse().unwrap_or(0);
                if let Some(selection) = self.change_selections().into_iter().nth(index) {
                    self.open(Shown::Change(selection), window, cx);
                }
            }
            // Adds change N to the picked rows, as ⌘-click does.
            "pick" => {
                let index = argument.parse().unwrap_or(0);
                if let Some(selection) = self.change_selections().into_iter().nth(index)
                    && !self.picked.contains(&selection)
                {
                    self.picked.push(selection);
                    cx.notify();
                }
            }
            // Adds a project-relative path to the picked tree rows.
            "pick-file" => {
                if let Some(project) = &self.project {
                    self.tree_picked.push(project.join(argument));
                    cx.notify();
                }
            }
            "add-remote" => self.open_remote_form(RemoteFormKind::Add, window, cx),
            "github" => self.open_github_form(window, cx),
            "terminal" => self.toggle_terminal(window, cx),
            // Runs a command in the open terminal.
            "term" => {
                if let Some(terminal) = &self.terminal {
                    terminal.read(cx).run_command(argument);
                }
            }
            // Plays or pauses the open sound or video.
            "play" => {
                if let Some(super::media_panel::MediaPanel::Player(player)) = &self.media {
                    player.update(cx, |player, cx| player.toggle_play(window, cx));
                }
            }
            "file" => {
                if let Some(project) = &self.project {
                    self.open(Shown::File(project.join(argument)), window, cx);
                }
            }
            "expand" => {
                if let Some(project) = &self.project {
                    self.tree.toggle(&project.join(argument));
                }
            }
            "commit" => {
                let index: usize = argument.parse().unwrap_or(0);
                let repo = self.active_repo().map(|repo| repo.path.clone());
                if let (Some(repo), Some(commit)) = (repo, self.history.get(index)) {
                    let shown = Shown::Commit {
                        repo,
                        hash: commit.hash.clone(),
                        subject: commit.subject.clone(),
                    };
                    self.open(shown, window, cx);
                }
            }
            "edit" => self.edit_shown(window, cx),
            "type" => {
                let text = argument.replace("\\n", "\n");
                self.editor.update(cx, |editor, cx| {
                    editor.focus(window, cx);
                    editor.insert(text, window, cx);
                });
            }
            "save" => {
                self.save_file(cx);
            }
            // Types a query into the Search tab.
            "search" => {
                self.focus_search(window, cx);
                self.search.input.update(cx, |input, cx| {
                    input.set_value(argument.to_string(), window, cx)
                });
                self.schedule_search(false, cx);
            }
            "search-next" => self.step_search(true, window, cx),
            "wrap" => self.toggle_soft_wrap(window, cx),
            "mode" => self.toggle_diff_mode(cx),
            "whole" => self.toggle_whole_file(cx),
            "collapse" => self.set_all_collapsed(true, cx),
            "expand-all" => self.set_all_collapsed(false, cx),
            "branch" => {
                self.begin_branch_prompt(BranchPromptKind::Create { start: None }, window, cx)
            }
            // Clicks (or right-clicks, or points at) window coordinates,
            // e.g. "click 120 16", to open a menu for a capture.
            "click" | "rclick" | "hover" => {
                let mut numbers = argument.split_whitespace().filter_map(|n| n.parse().ok());
                if let (Some(x), Some(y)) = (numbers.next(), numbers.next()) {
                    let button = if name == "rclick" {
                        MouseButton::Right
                    } else {
                        MouseButton::Left
                    };
                    mouse(window, point(px(x), px(y)), button, name == "hover", cx);
                }
            }
            // Overrides the system appearance until it next changes.
            "light" => {
                gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Light, None, cx)
            }
            "dark" => {
                gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Dark, None, cx)
            }
            _ => eprintln!("unknown demo step: {step}"),
        }
        cx.notify();
    }
}
