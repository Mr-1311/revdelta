//! The single window: its state, the actions on it, and the outer layout.
//! The sidebar tabs are drawn in `changes_panel` and `files_panel`.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::diff::{Diff, DiffFile, DiffMode, DiffState};
use gpui_kit::component::input::{
    Editor, EditorState, InputEvent, InputState, Search, SelectAll, TextareaState,
};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, Theme,
    ThemeMode, TitleBar, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::actions;
use super::icons::Icons;
use super::media_panel::{MediaPanel, shown_media};
use super::preview::{Preview, shown_image};
use super::search_panel::{ProjectSearch, Reveal, reveals};
use super::terminal_view::TerminalView;
use super::{chip, divider, empty_block, empty_state, row_icon, toolbar};
use crate::app::{Repo, Selection, Shown, display_name, language_for, load_repos};
use crate::git;
use crate::git::branch::ResetMode;
use crate::git::log::Commit;
use crate::git::status::ChangeKind;
use crate::store::{Appearance, Store};
use crate::tree::{FileTree, read_text};
use crate::watcher::ProjectWatcher;

/// How often file-system changes are folded into one refresh.
const WATCH_INTERVAL: Duration = Duration::from_millis(300);

/// Commits fetched per page of history.
const HISTORY_PAGE: usize = 200;

/// Split view needs two sides: a diff that only adds or only removes lines is
/// shown unified, whatever the preference.
fn diff_mode(split: bool, files: &[DiffFile]) -> DiffMode {
    let two_sided = files
        .iter()
        .any(|file| file.additions() > 0 && file.deletions() > 0);
    if split && two_sided {
        DiffMode::Split
    } else {
        DiffMode::Unified
    }
}

/// A branch operation waiting for the user to type a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BranchPrompt {
    pub(super) repo: PathBuf,
    pub(super) kind: BranchPromptKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BranchPromptKind {
    /// Create a branch at this commit; at HEAD when `None`.
    Create {
        start: Option<String>,
    },
    Rename {
        old: String,
    },
}

/// The file open in the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Editing {
    pub(super) path: PathBuf,
    /// The text last read from or written to disk.
    saved: SharedString,
    pub(super) dirty: bool,
    /// The file changed on disk while it had unsaved edits.
    pub(super) stale: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncKind {
    Fetch,
    Pull,
    Push,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarTab {
    Changes,
    Files,
    History,
    Search,
}

const TABS: [(SidebarTab, &str, &str); 4] = [
    (SidebarTab::Changes, "Changes", "⌘1"),
    (SidebarTab::Files, "Files", "⌘2"),
    (SidebarTab::History, "History", "⌘3"),
    (SidebarTab::Search, "Search", "⌘4"),
];

pub struct Workspace {
    store: Store,
    store_path: Option<PathBuf>,
    pub(super) project: Option<PathBuf>,
    pub(super) repos: Vec<Repo>,
    pub(super) loading: bool,
    tab: SidebarTab,
    pub(super) shown: Option<Shown>,
    /// Changed files picked for a bulk action, all from one section of one
    /// repository. The anchor is where a shift-click range starts.
    pub(super) picked: Vec<Selection>,
    pub(super) picked_anchor: Option<Selection>,
    /// Files and folders picked in the file tree.
    pub(super) tree_picked: Vec<PathBuf>,
    pub(super) tree_anchor: Option<PathBuf>,
    diff: Entity<DiffState>,
    pub(super) editor: Entity<EditorState>,
    pub(super) editing: Option<Editing>,
    /// The picture(s) shown instead of text, for image files.
    pub(super) preview: Option<Preview>,
    /// A PDF, sound or video file shown instead of text.
    pub(super) media: Option<MediaPanel>,
    /// Pictures at their own size instead of fitted to the pane.
    pub(super) actual_size: bool,
    /// Long lines wrap instead of scrolling sideways.
    pub(super) soft_wrap: bool,
    /// The user's choice of split over unified diffs.
    pub(super) split: bool,
    /// The diff shows every line of its files, not only the changed parts.
    pub(super) whole_file: bool,
    pub(super) window: AnyWindowHandle,
    /// Bumped per request so a slow, superseded result is dropped on arrival.
    repos_generation: u64,
    pub(super) diff_generation: u64,
    /// Why the shown file could not be displayed.
    pub(super) diff_error: Option<SharedString>,
    /// Git's message from the last failed action.
    pub(super) error: Option<SharedString>,
    /// The repository the commit box targets; the first one when unset.
    pub(super) active_repo: Option<PathBuf>,
    pub(super) commit_input: Entity<TextareaState>,
    pub(super) amend: bool,
    pub(super) tree: FileTree,
    /// History of the active repository, newest first.
    pub(super) history: Vec<Commit>,
    /// Whether older commits remain to be loaded.
    pub(super) history_more: bool,
    history_generation: u64,
    pub(super) branch_prompt: Option<BranchPrompt>,
    pub(super) branch_input: Entity<InputState>,
    /// The remote operation in flight, if any.
    pub(super) syncing: Option<SyncKind>,
    /// The shell in the project folder, started on first use.
    pub(super) terminal: Option<Entity<TerminalView>>,
    terminal_open: bool,
    terminal_height: Pixels,
    /// Writes the dragged terminal height once the drag settles.
    terminal_save: Option<Task<()>>,
    /// Polls the project's file watcher; replaced when the project changes.
    watch_task: Option<Task<()>>,
    pub(super) search: ProjectSearch,
    /// A search result's match, selected once its file is in the editor.
    pub(super) reveal: Option<Reveal>,
    pub(super) focus_handle: FocusHandle,
}

impl Workspace {
    /// `open` is a project folder to open right away (from the command
    /// line); otherwise the last project is reopened.
    pub fn new(
        store_path: Option<PathBuf>,
        open: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = store_path.as_deref().map(Store::load).unwrap_or_default();
        let last = open
            .or_else(|| store.last_project.clone())
            .filter(|path| path.is_dir());
        let soft_wrap = store.soft_wrap;
        let (terminal_open, terminal_height) = (store.terminal_open, px(store.terminal_height));
        let mut this = Self {
            store,
            store_path,
            project: None,
            repos: Vec::new(),
            loading: false,
            tab: SidebarTab::Changes,
            shown: None,
            picked: Vec::new(),
            picked_anchor: None,
            tree_picked: Vec::new(),
            tree_anchor: None,
            diff: cx.new(|cx| DiffState::new([], cx).with_mode(DiffMode::Split)),
            editor: cx.new(|cx| {
                EditorState::new(window, cx)
                    .soft_wrap(soft_wrap)
                    .searchable(true)
            }),
            editing: None,
            preview: None,
            media: None,
            actual_size: false,
            soft_wrap,
            split: true,
            whole_file: false,
            window: window.window_handle(),
            repos_generation: 0,
            diff_generation: 0,
            diff_error: None,
            error: None,
            active_repo: None,
            commit_input: cx.new(|cx| TextareaState::new(window, cx).placeholder("Commit message")),
            amend: false,
            tree: FileTree::default(),
            history: Vec::new(),
            history_more: false,
            history_generation: 0,
            branch_prompt: None,
            branch_input: cx.new(|cx| InputState::new(window, cx).placeholder("Branch name")),
            syncing: None,
            terminal: None,
            terminal_open,
            terminal_height,
            terminal_save: None,
            watch_task: None,
            search: ProjectSearch::new(window, cx),
            reveal: None,
            focus_handle: cx.focus_handle(),
        };
        // Shortcuts are handled on the focused path, so start with focus.
        this.focus_handle.focus(window, cx);
        this.apply_appearance(window, cx);
        actions::set_menus(this.store.appearance, cx);
        cx.observe_window_appearance(window, |this, window, cx| {
            if this.store.appearance == Appearance::System {
                Theme::sync_system_appearance(Some(window), cx);
            }
        })
        .detach();
        cx.subscribe(&this.editor, |this, editor, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(editing) = &mut this.editing
            {
                let dirty = editor.read(cx).value() != editing.saved;
                if dirty != editing.dirty {
                    editing.dirty = dirty;
                    cx.notify();
                }
            }
        })
        .detach();
        let closing = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            closing
                .update(cx, |this, cx| {
                    let clean = !this.is_dirty();
                    if !clean {
                        this.guard_unsaved(window, cx, |_, window, _| window.remove_window());
                    }
                    clean
                })
                .unwrap_or(true)
        });
        cx.subscribe_in(
            &this.search.input.clone(),
            window,
            |this, _, event, window, cx| this.search_input_event(event, window, cx),
        )
        .detach();
        cx.subscribe(&this.branch_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_branch_prompt(cx);
            }
        })
        .detach();
        // Coming back from the editor or terminal is when things have changed.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.refresh(cx);
            }
        })
        .detach();
        if let Some(project) = last {
            this.open_project(project, cx);
        }
        #[cfg(debug_assertions)]
        super::demo::run(window, cx);
        this
    }

    fn save_store(&mut self) {
        if let Some(path) = &self.store_path
            && let Err(err) = self.store.save(path)
        {
            self.error = Some(format!("Could not save project list: {err}").into());
        }
    }

    pub(super) fn add_project(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add Project".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update(cx, |this, cx| this.open_project(path, cx)).ok();
        })
        .detach();
    }

    /// Forgets everything about the open project's contents.
    fn clear_project_state(&mut self, cx: &mut Context<Self>) {
        self.repos.clear();
        self.shown = None;
        self.editing = None;
        self.preview = None;
        self.media = None;
        self.clear_picks();
        self.active_repo = None;
        self.amend = false;
        self.error = None;
        self.diff_error = None;
        self.history.clear();
        self.history_more = false;
        self.history_generation += 1;
        self.branch_prompt = None;
        self.repos_generation += 1;
        self.diff_generation += 1;
        self.diff.update(cx, |diff, cx| diff.set_files([], cx));
    }

    fn open_project(&mut self, project: PathBuf, cx: &mut Context<Self>) {
        self.store.remember(&project);
        self.save_store();
        self.clear_project_state(cx);
        self.tree.reset(&project);
        self.watch(&project, cx);
        // A shell belongs to its project; the next one starts in the new folder.
        if self
            .terminal
            .as_ref()
            .is_some_and(|terminal| terminal.read(cx).cwd() != project)
        {
            self.terminal = None;
        }
        if self.terminal_open && self.terminal.is_none() {
            let cwd = project.clone();
            self.terminal = Some(cx.new(|cx| TerminalView::new(cwd, cx)));
        }
        self.project = Some(project);
        self.loading = true;
        self.refresh(cx);
        self.schedule_search(false, cx);
    }

    fn remove_project(&mut self, project: PathBuf, cx: &mut Context<Self>) {
        self.store.forget(&project);
        self.save_store();
        if self.project.as_ref() == Some(&project) {
            self.project = None;
            self.watch_task = None;
            self.tree.clear();
            self.clear_project_state(cx);
            self.schedule_search(false, cx);
        }
        cx.notify();
    }

    /// Refreshes whenever files under `project` change. Without a watcher
    /// (it can fail on exotic file systems) the app still refreshes when its
    /// window is activated.
    fn watch(&mut self, project: &std::path::Path, cx: &mut Context<Self>) {
        // Headless tests drive refreshes themselves.
        if cfg!(test) {
            return;
        }
        let Ok(watcher) = ProjectWatcher::new(project) else {
            self.watch_task = None;
            return;
        };
        self.watch_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH_INTERVAL).await;
                if watcher.take_dirty() && this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    /// Re-reads repositories, status and the file tree, then the shown file.
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.project.clone() else {
            return;
        };
        self.tree.reload();
        // Saved edits and new files show up in the results.
        if self.tab == SidebarTab::Search && self.search.searched_any() {
            self.schedule_search(false, cx);
        }
        self.repos_generation += 1;
        let generation = self.repos_generation;
        cx.spawn(async move |this, cx| {
            let repos = cx
                .background_spawn(async move { load_repos(&project) })
                .await;
            this.update(cx, |this, cx| {
                if this.repos_generation != generation {
                    return;
                }
                this.repos = repos;
                this.loading = false;
                this.reconcile_shown();
                this.reconcile_picks();
                this.load_shown(cx);
                if this.tab == SidebarTab::History {
                    this.load_history(false, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Stops showing a change that no longer exists or a file that is gone.
    fn reconcile_shown(&mut self) {
        let still_there = match &self.shown {
            None => return,
            // Unsaved edits outlive the file; saving writes it again.
            Some(Shown::File(path)) => path.is_file() || self.is_dirty(),
            // A commit stays valid whatever the worktree does.
            Some(Shown::Commit { .. }) => return,
            Some(Shown::Change(selection)) => self
                .repos
                .iter()
                .filter(|repo| repo.path == selection.repo)
                .flat_map(|repo| &repo.status.entries)
                .any(|entry| {
                    entry.path == selection.path
                        && if selection.staged {
                            entry.staged.is_some()
                        } else {
                            entry.unstaged.is_some()
                        }
                }),
        };
        if !still_there {
            self.shown = None;
            self.editing = None;
        }
    }

    /// Forgets picked rows whose change or file is gone.
    fn reconcile_picks(&mut self) {
        let changes = self.change_selections();
        self.picked.retain(|selection| changes.contains(selection));
        if self
            .picked_anchor
            .as_ref()
            .is_some_and(|anchor| !changes.contains(anchor))
        {
            self.picked_anchor = None;
        }
        self.tree_picked.retain(|path| path.exists());
        if self.tree_anchor.as_ref().is_some_and(|path| !path.exists()) {
            self.tree_anchor = None;
        }
    }

    /// Narrows the picks back to what is shown (Esc).
    pub(super) fn clear_extra_picks(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown.clone();
        self.picked
            .retain(|selection| matches!(&shown, Some(Shown::Change(open)) if open == selection));
        self.tree_picked
            .retain(|path| matches!(&shown, Some(Shown::File(open)) if open == path));
        cx.notify();
    }

    pub(super) fn clear_picks(&mut self) {
        self.picked.clear();
        self.picked_anchor = None;
        self.tree_picked.clear();
        self.tree_anchor = None;
    }

    pub(super) fn active_repo(&self) -> Option<&Repo> {
        self.active_repo
            .as_ref()
            .and_then(|path| self.repos.iter().find(|repo| repo.path == *path))
            .or_else(|| self.repos.first())
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.editing.as_ref().is_some_and(|editing| editing.dirty)
    }

    /// Runs `then` right away, or after asking what to do with unsaved edits.
    /// It does not run when the user cancels or saving fails.
    pub(super) fn guard_unsaved(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(editing) = self.editing.as_ref().filter(|editing| editing.dirty) else {
            then(self, window, cx);
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Save changes to “{}”?", display_name(&editing.path)),
            Some("Your edits are lost if you don't save them."),
            &["Save", "Don't Save", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                match answer {
                    Ok(0) if this.save_file(cx) => {}
                    Ok(1) => this.editing = None,
                    _ => return,
                }
                then(this, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Shows `shown`, first settling any unsaved edits.
    pub(super) fn open(&mut self, shown: Shown, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown.as_ref() == Some(&shown) {
            return;
        }
        self.guard_unsaved(window, cx, move |this, _, cx| this.show(shown, cx));
    }

    /// Writes the editor's text to its file. False when that failed.
    pub(super) fn save_file(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(editing) = &mut self.editing else {
            return true;
        };
        let text = self.editor.read(cx).value();
        if let Err(err) = std::fs::write(&editing.path, text.as_ref()) {
            self.error = Some(format!("Could not save {}: {err}", editing.path.display()).into());
            cx.notify();
            return false;
        }
        editing.saved = text;
        editing.dirty = false;
        editing.stale = false;
        self.refresh(cx);
        true
    }

    /// Drops unsaved edits and loads the file from disk again.
    pub(super) fn revert_file(&mut self, cx: &mut Context<Self>) {
        if let Some(editing) = self.editing.take() {
            self.shown = Some(Shown::File(editing.path));
            self.load_shown(cx);
        }
    }

    /// The change, if any, that the file at `path` has; unstaged first.
    pub(super) fn change_for(&self, path: &std::path::Path) -> Option<Selection> {
        let mut selections = self.change_selections();
        selections.sort_by_key(|selection| selection.staged);
        selections
            .into_iter()
            .find(|selection| selection.repo.join(&selection.path) == path)
    }

    /// Switches between a change's diff and its working-tree file in the
    /// editor.
    pub(super) fn edit_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = match &self.shown {
            Some(Shown::Change(selection)) => {
                let path = selection.repo.join(&selection.path);
                path.is_file().then_some(Shown::File(path))
            }
            Some(Shown::File(path)) => self.change_for(path).map(Shown::Change),
            _ => None,
        };
        if let Some(target) = target {
            self.open(target, window, cx);
        }
    }

    /// Shows the terminal (starting a shell in the project folder) and
    /// focuses it, or hides it.
    pub(super) fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project.clone() else {
            self.error = Some("Add a project first: the terminal opens in its folder.".into());
            cx.notify();
            return;
        };
        self.terminal_open = !self.terminal_open;
        if self.terminal_open {
            let terminal = match &self.terminal {
                Some(terminal) => terminal.clone(),
                None => {
                    let terminal = cx.new(|cx| TerminalView::new(project, cx));
                    self.terminal = Some(terminal.clone());
                    terminal
                }
            };
            let focus = terminal.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        } else {
            self.focus_handle.focus(window, cx);
        }
        self.store.terminal_open = self.terminal_open;
        self.save_store();
        cx.notify();
    }

    /// Remembers a dragged terminal height, saving it once dragging stops.
    fn terminal_resized(&mut self, height: Pixels, cx: &mut Context<Self>) {
        if height == self.terminal_height {
            return;
        }
        self.terminal_height = height;
        self.terminal_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            this.update(cx, |this, _| {
                this.store.terminal_height = f32::from(this.terminal_height);
                this.save_store();
            })
            .ok();
        }));
    }

    /// The main pane, with the terminal under it when open.
    fn render_right_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let terminal = self.terminal.clone().filter(|_| self.terminal_open);
        let workspace = cx.entity().downgrade();
        let pane = self.render_diff_pane(cx).into_any_element();
        let Some(terminal) = terminal else {
            return pane;
        };
        v_resizable("right-pane")
            .on_resize(move |state, _, cx| {
                if let Some(height) = state.read(cx).sizes().last().copied() {
                    workspace
                        .update(cx, |this, cx| this.terminal_resized(height, cx))
                        .ok();
                }
            })
            .child(resizable_panel().child(pane))
            .child(
                resizable_panel()
                    .size(self.terminal_height)
                    .size_range(px(100.)..px(2000.))
                    .child(terminal),
            )
            .into_any_element()
    }

    /// Uses the light or dark theme, or follows the system, and remembers
    /// the choice.
    pub(super) fn set_appearance(
        &mut self,
        appearance: Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.store.appearance = appearance;
        self.save_store();
        self.apply_appearance(window, cx);
        actions::set_menus(appearance, cx);
        cx.notify();
    }

    fn apply_appearance(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.store.appearance {
            Appearance::System => Theme::sync_system_appearance(Some(window), cx),
            Appearance::Light => Theme::change(ThemeMode::Light, Some(window), cx),
            Appearance::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
        }
    }

    pub(super) fn toggle_soft_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.soft_wrap = !self.soft_wrap;
        let wrap = self.soft_wrap;
        self.editor
            .update(cx, |editor, cx| editor.set_soft_wrap(wrap, window, cx));
        self.store.soft_wrap = wrap;
        self.save_store();
        cx.notify();
    }

    fn show(&mut self, shown: Shown, cx: &mut Context<Self>) {
        self.whole_file = false;
        // The old picture would linger until the new one is read.
        self.preview = None;
        self.media = None;
        if !matches!(&shown, Shown::File(path) if self.editing.as_ref().is_some_and(|e| e.path == *path))
        {
            self.editing = None;
        }
        // What is shown counts as picked, so ⌘ and shift extend from it.
        if let Shown::Change(selection) = &shown {
            if !self.picked.contains(selection) {
                self.picked = vec![selection.clone()];
                self.picked_anchor = Some(selection.clone());
            }
        } else {
            self.picked.clear();
        }
        if let Shown::File(path) = &shown {
            if !self.tree_picked.contains(path) {
                self.tree_picked = vec![path.clone()];
                self.tree_anchor = Some(path.clone());
            }
        } else {
            self.tree_picked.clear();
        }
        match &shown {
            Shown::Change(selection) => self.active_repo = Some(selection.repo.clone()),
            Shown::File(path) => {
                // The deepest repository wins when they nest.
                let owner = self
                    .repos
                    .iter()
                    .filter(|repo| path.starts_with(&repo.path))
                    .max_by_key(|repo| repo.path.as_os_str().len());
                if let Some(repo) = owner {
                    self.active_repo = Some(repo.path.clone());
                }
            }
            Shown::Commit { .. } => {}
        }
        self.shown = Some(shown);
        self.load_shown(cx);
        cx.notify();
    }

    /// Loads what `shown` names into the diff view, off the UI thread.
    fn load_shown(&mut self, cx: &mut Context<Self>) {
        self.diff_generation += 1;
        let generation = self.diff_generation;
        let Some(shown) = self.shown.clone() else {
            self.diff_error = None;
            self.preview = None;
            self.media = None;
            self.diff.update(cx, |diff, cx| diff.set_files([], cx));
            return;
        };
        if let Some((path, kind)) = shown_media(&shown) {
            // A refresh keeps what is open (and playing).
            if self
                .media
                .as_ref()
                .is_none_or(|media| media.path(cx) != path)
            {
                self.media = Some(self.open_media(path, kind, cx));
            }
            self.diff_error = None;
            self.preview = None;
            cx.notify();
            return;
        }
        self.media = None;
        if let Some(format) = shown_image(&shown) {
            self.load_preview(shown, format, generation, cx);
            return;
        }
        self.preview = None;
        let untracked = matches!(&shown, Shown::Change(selection) if self
        .repos
        .iter()
        .filter(|repo| repo.path == selection.repo)
        .flat_map(|repo| &repo.status.entries)
        .any(|entry| {
            entry.path == selection.path && entry.unstaged == Some(ChangeKind::Untracked)
        }));
        if let Shown::File(path) = shown {
            self.load_file(path, generation, cx);
            return;
        }
        // One file is cheap to fetch whole, which lets its hidden parts be
        // revealed in place. A commit can span many files, so it is fetched
        // whole only on request.
        let context = match &shown {
            Shown::Commit { .. } if !self.whole_file => git::diff::Context::Hunks,
            _ => git::diff::Context::WholeFile,
        };
        cx.spawn(async move |this, cx| {
            let result: Result<Vec<DiffFile>, String> = cx
                .background_spawn(async move {
                    match shown {
                        Shown::Change(selection) => {
                            let patch = if selection.staged {
                                git::diff::staged(&selection.repo, &selection.path, context)
                            } else if untracked {
                                git::diff::untracked(&selection.repo, &selection.path)
                            } else {
                                git::diff::unstaged(&selection.repo, &selection.path, context)
                            }
                            .map_err(|err| err.message)?;
                            DiffFile::parse(&patch)
                                .map_err(|err| format!("Could not read diff: {err}"))
                        }
                        Shown::Commit { repo, hash, .. } => {
                            let patch = git::diff::commit(&repo, &hash, context)
                                .map_err(|err| err.message)?;
                            DiffFile::parse(&patch)
                                .map_err(|err| format!("Could not read diff: {err}"))
                        }
                        Shown::File(_) => Ok(Vec::new()),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.diff_generation != generation {
                    return;
                }
                let (files, error) = match result {
                    Ok(files) => (files, None),
                    Err(message) => (Vec::new(), Some(message.into())),
                };
                this.diff_error = error;
                let mode = diff_mode(this.split, &files);
                this.diff.update(cx, |diff, cx| {
                    // Mode first: rows are measured for the mode they load in.
                    if diff.mode() != mode {
                        diff.set_mode(mode, cx);
                    }
                    let first = files.first().map(|file| file.path().clone());
                    diff.set_files(files, cx);
                    if this.whole_file {
                        diff.expand_unchanged(cx);
                        // Expanding keeps the first line in place, which
                        // would leave the file's header scrolled out of view.
                        if let Some(first) = first {
                            diff.scroll_to_file(&first, cx);
                        }
                    }
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Reads `path` into the editor. A file already open keeps its unsaved
    /// edits; without any, it follows what is on disk.
    fn load_file(&mut self, path: PathBuf, generation: u64, cx: &mut Context<Self>) {
        let window = self.window;
        cx.spawn(async move |this, cx| {
            let read = path.clone();
            let result = cx.background_spawn(async move { read_text(&read) }).await;
            cx.update_window(window, |_, window, cx| {
                this.update(cx, |this, cx| {
                    if this.diff_generation != generation {
                        return;
                    }
                    cx.notify();
                    let text: SharedString = match result {
                        Ok(text) => text.into(),
                        Err(message) => {
                            if !this.is_dirty() {
                                this.editing = None;
                                this.diff_error = Some(message.into());
                            }
                            this.reveal = None;
                            return;
                        }
                    };
                    this.diff_error = None;
                    match &mut this.editing {
                        Some(editing) if editing.path == path => {
                            if editing.dirty {
                                editing.stale |= editing.saved != text;
                            } else if editing.saved != text {
                                editing.saved = text.clone();
                                this.editor
                                    .update(cx, |editor, cx| editor.set_value(text, window, cx));
                            }
                        }
                        _ => {
                            let language = language_for(&path);
                            // Matches stay marked only for a file opened from
                            // the search.
                            let from_search = reveals(&this.reveal, &path);
                            this.editor.update(cx, |editor, cx| {
                                editor.set_highlighter(language, cx);
                                editor.set_value(text.clone(), window, cx);
                                if !from_search {
                                    editor.close_search(cx);
                                }
                            });
                            this.editing = Some(Editing {
                                path: path.clone(),
                                saved: text,
                                dirty: false,
                                stale: false,
                            });
                        }
                    }
                    if reveals(&this.reveal, &path) {
                        this.apply_reveal(window, cx);
                    }
                })
                .ok();
            })
            .ok();
        })
        .detach();
    }

    /// Runs a git action in the background, then refreshes. A failure shows
    /// git's own message.
    pub(super) fn run_git(
        &mut self,
        cx: &mut Context<Self>,
        action: impl FnOnce() -> git::Result<()> + Send + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { action() }).await;
            this.update(cx, |this, cx| {
                this.error = result.err().map(|err| err.message.into());
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    /// A brief note in the corner that something went through.
    pub(super) fn toast(&self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        let (window, message) = (self.window, message.into());
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, cx| {
                    window.push_notification(Notification::success(message), cx)
                })
                .ok();
        });
    }

    /// Throws away the worktree changes of `files` (path, untracked) after
    /// the user confirms. Untracked files are deleted.
    pub(super) fn discard(
        &mut self,
        repo: PathBuf,
        files: Vec<(String, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let untracked = files.iter().filter(|(_, untracked)| *untracked).count();
        let (message, detail, confirm) = match files.as_slice() {
            [] => return,
            [(path, true)] => (
                format!("Delete “{path}”?"),
                "This cannot be undone.".to_string(),
                "Delete File",
            ),
            [(path, false)] => (
                format!("Discard changes to “{path}”?"),
                "This cannot be undone.".to_string(),
                "Discard Changes",
            ),
            _ if untracked > 0 => (
                format!("Discard changes to {} files?", files.len()),
                format!(
                    "{untracked} untracked {} deleted. This cannot be undone.",
                    if untracked == 1 {
                        "file is"
                    } else {
                        "files are"
                    }
                ),
                "Discard Changes",
            ),
            _ => (
                format!("Discard changes to {} files?", files.len()),
                "This cannot be undone.".to_string(),
                "Discard Changes",
            ),
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some(&detail),
            &[confirm, "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |this, cx| {
                this.picked.clear();
                this.run_git(cx, move || {
                    let (untracked, tracked): (Vec<_>, Vec<_>) =
                        files.into_iter().partition(|(_, untracked)| *untracked);
                    let paths = |files: Vec<(String, bool)>| -> Vec<String> {
                        files.into_iter().map(|(path, _)| path).collect()
                    };
                    git::commit::discard(&repo, &paths(tracked))?;
                    git::commit::discard_untracked(&repo, &paths(untracked))
                });
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo().map(|repo| repo.path.clone()) else {
            return;
        };
        let message = self.commit_input.read(cx).value().trim().to_string();
        if message.is_empty() {
            self.error = Some("Enter a commit message first.".into());
            cx.notify();
            return;
        }
        let amend = self.amend;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { git::commit::commit(&repo, &message, amend) })
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        this.error = None;
                        this.toast(
                            if this.amend {
                                "Amended the last commit"
                            } else {
                                "Committed"
                            },
                            cx,
                        );
                        this.amend = false;
                        this.commit_input
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    Err(err) => this.error = Some(err.message.into()),
                }
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Turning amend on with an empty box pre-fills the last commit's message.
    pub(super) fn toggle_amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.amend = !self.amend;
        cx.notify();
        let empty = self.commit_input.read(cx).value().trim().is_empty();
        let Some(repo) = self.active_repo().map(|repo| repo.path.clone()) else {
            return;
        };
        if !self.amend || !empty {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let message = cx
                .background_spawn(async move { git::commit::last_message(&repo) })
                .await;
            this.update_in(cx, |this, window, cx| match message {
                Ok(message) if this.amend => this
                    .commit_input
                    .update(cx, |input, cx| input.set_value(message, window, cx)),
                Ok(_) => {}
                Err(err) => {
                    this.amend = false;
                    this.error = Some(err.message.into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Makes `repo` the target of the commit box, branch menu and history.
    pub(super) fn set_active_repo(&mut self, repo: PathBuf, cx: &mut Context<Self>) {
        if self.active_repo().is_some_and(|active| active.path == repo) {
            return;
        }
        self.active_repo = Some(repo);
        self.history.clear();
        self.history_more = false;
        if self.tab == SidebarTab::History {
            self.load_history(false, cx);
        }
        cx.notify();
    }

    pub(super) fn set_tab(&mut self, tab: SidebarTab, cx: &mut Context<Self>) {
        let switched = self.tab != tab;
        self.tab = tab;
        if tab == SidebarTab::History {
            self.load_history(false, cx);
        }
        if switched && tab == SidebarTab::Search && self.search.searched_any() {
            self.schedule_search(false, cx);
        }
        cx.notify();
    }

    /// Loads the active repository's history: the next page when `more`,
    /// otherwise everything shown so far again.
    pub(super) fn load_history(&mut self, more: bool, cx: &mut Context<Self>) {
        self.history_generation += 1;
        let generation = self.history_generation;
        let Some(repo) = self.active_repo().map(|repo| repo.path.clone()) else {
            self.history.clear();
            self.history_more = false;
            return;
        };
        let (skip, limit) = if more {
            (self.history.len(), HISTORY_PAGE)
        } else {
            (0, self.history.len().max(HISTORY_PAGE))
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { git::log::log(&repo, skip, limit) })
                .await;
            this.update(cx, |this, cx| {
                if this.history_generation != generation {
                    return;
                }
                match result {
                    Ok(commits) => {
                        this.history_more = commits.len() == limit;
                        if more {
                            this.history.extend(commits);
                        } else {
                            this.history = commits;
                        }
                    }
                    Err(err) => this.error = Some(err.message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens the name field for a branch operation on the active repository.
    pub(super) fn begin_branch_prompt(
        &mut self,
        kind: BranchPromptKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo().map(|repo| repo.path.clone()) else {
            return;
        };
        let initial = match &kind {
            BranchPromptKind::Create { .. } => String::new(),
            BranchPromptKind::Rename { old } => old.clone(),
        };
        self.branch_prompt = Some(BranchPrompt { repo, kind });
        self.branch_input.update(cx, |input, cx| {
            input.set_value(initial, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn submit_branch_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.branch_prompt.clone() else {
            return;
        };
        let name = self.branch_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        self.branch_prompt = None;
        self.run_git(cx, move || match &prompt.kind {
            BranchPromptKind::Create { start } => {
                git::branch::create(&prompt.repo, &name, start.as_deref())
            }
            BranchPromptKind::Rename { old } => git::branch::rename(&prompt.repo, old, &name),
        });
    }

    /// Every change row in sidebar order, for stepping through files.
    pub(super) fn change_selections(&self) -> Vec<Selection> {
        let mut selections = Vec::new();
        for repo in &self.repos {
            for staged in [true, false] {
                selections.extend(
                    repo.status
                        .entries
                        .iter()
                        .filter(|entry| {
                            if staged {
                                entry.staged.is_some()
                            } else {
                                entry.unstaged.is_some()
                            }
                        })
                        .map(|entry| Selection {
                            repo: repo.path.clone(),
                            path: entry.path.clone(),
                            staged,
                        }),
                );
            }
        }
        selections
    }

    /// Shows the changed file after (or before) the current one, wrapping.
    fn step_file(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let selections = self.change_selections();
        if selections.is_empty() {
            return;
        }
        let current = match &self.shown {
            Some(Shown::Change(shown)) => selections.iter().position(|s| s == shown),
            _ => None,
        };
        let count = selections.len();
        let next = match (current, forward) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(ix), true) => (ix + 1) % count,
            (Some(ix), false) => (ix + count - 1) % count,
        };
        self.open(Shown::Change(selections[next].clone()), window, cx);
    }

    /// Moves the current branch to `hash`. A hard reset destroys uncommitted
    /// work, so it asks first.
    pub(super) fn reset_to(
        &mut self,
        repo: PathBuf,
        hash: String,
        mode: ResetMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if mode == ResetMode::Soft {
            self.run_git(cx, move || git::branch::reset(&repo, mode, &hash));
            return;
        }
        let short = hash[..hash.len().min(7)].to_string();
        let answer = window.prompt(
            PromptLevel::Critical,
            &format!("Hard reset to {short}?"),
            Some(
                "The branch moves to this commit and every uncommitted change is \
                 discarded. This cannot be undone.",
            ),
            &["Hard Reset", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |this, cx| {
                this.run_git(cx, move || git::branch::reset(&repo, mode, &hash));
            })
            .ok();
        })
        .detach();
    }

    /// Fetches, pulls or pushes the active repository.
    pub(super) fn sync(&mut self, kind: SyncKind, cx: &mut Context<Self>) {
        if self.syncing.is_some() {
            return;
        }
        let Some(repo) = self.active_repo() else {
            return;
        };
        let path = repo.path.clone();
        let branch = repo.status.branch.clone();
        let has_upstream = repo.status.upstream.is_some();
        let Some(remote) = repo.push_remote().map(|remote| remote.name.clone()) else {
            self.error =
                Some("This repository has no remote. Add one from the remote menu.".into());
            cx.notify();
            return;
        };
        let done = match (kind, &branch) {
            (SyncKind::Fetch, _) => format!("Fetched from {remote}"),
            (SyncKind::Pull, Some(branch)) => format!("Pulled {branch}"),
            (SyncKind::Pull, None) => "Pulled".to_string(),
            (SyncKind::Push, Some(branch)) => format!("Pushed {branch} to {remote}"),
            (SyncKind::Push, None) => format!("Pushed to {remote}"),
        };
        self.syncing = Some(kind);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    match kind {
                        SyncKind::Fetch => git::sync::fetch(&path),
                        SyncKind::Pull => git::sync::pull(&path),
                        SyncKind::Push => match branch {
                            Some(branch) => {
                                let upstream = if has_upstream {
                                    git::sync::Upstream::Tracking
                                } else {
                                    git::sync::Upstream::Publish { remote: &remote }
                                };
                                git::sync::push(&path, &branch, upstream)
                            }
                            None => Err(git::GitError {
                                message: "Check out a branch before pushing.".into(),
                            }),
                        },
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.syncing = None;
                match result {
                    Ok(()) => {
                        this.error = None;
                        this.toast(done, cx);
                    }
                    Err(err) => this.error = Some(err.message.into()),
                }
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Shows every line of the diffed files, or only the changed parts again.
    pub(super) fn toggle_whole_file(&mut self, cx: &mut Context<Self>) {
        self.whole_file = !self.whole_file;
        if matches!(self.shown, Some(Shown::Commit { .. })) {
            self.load_shown(cx);
        } else if self.whole_file {
            self.diff.update(cx, |diff, cx| diff.expand_unchanged(cx));
        } else {
            self.diff.update(cx, |diff, cx| diff.collapse_unchanged(cx));
        }
        cx.notify();
    }

    /// Folds every file of the diff to its header, or opens them all.
    pub(super) fn set_all_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        self.diff.update(cx, |diff, cx| {
            let paths: Vec<SharedString> = diff
                .files()
                .iter()
                .map(|file| file.path().clone())
                .collect();
            for path in paths {
                diff.set_file_collapsed(&path, collapsed, cx);
            }
        });
    }

    pub(super) fn toggle_diff_mode(&mut self, cx: &mut Context<Self>) {
        self.split = !self.split;
        self.apply_diff_mode(cx);
        cx.notify();
    }

    fn apply_diff_mode(&mut self, cx: &mut Context<Self>) {
        let split = self.split;
        self.diff.update(cx, |diff, cx| {
            let mode = diff_mode(split, diff.files());
            if diff.mode() != mode {
                diff.set_mode(mode, cx);
            }
        });
    }

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self
            .project
            .as_deref()
            .map(display_name)
            .unwrap_or_else(|| "Open Project".into());
        let projects = self.store.projects.clone();
        let current = self.project.clone();
        let workspace = cx.entity().downgrade();
        let branch_menu = self.render_branch_menu(cx);
        let sync_buttons = self.render_sync_buttons(cx);
        let remote_menu = self.render_remote_menu(cx);
        let has_project = self.project.is_some();
        let theme = cx.theme();

        TitleBar::new()
            .child(
                h_flex()
                    .gap_0p5()
                    .child(
                        Button::new("project-menu")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Folder).text_color(theme.muted_foreground))
                            .label(label)
                            .dropdown_caret(true)
                            .tooltip("Switch Project")
                            .dropdown_menu(move |mut menu, _, _| {
                                if !projects.is_empty() {
                                    menu = menu.label("Projects");
                                }
                                for project in &projects {
                                    let target = project.clone();
                                    let workspace = workspace.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(display_name(project))
                                            .checked(current.as_ref() == Some(project))
                                            .on_click(move |_, _, cx| {
                                                let target = target.clone();
                                                workspace
                                                    .update(cx, |this, cx| {
                                                        this.open_project(target, cx)
                                                    })
                                                    .ok();
                                            }),
                                    );
                                }
                                if !projects.is_empty() {
                                    menu = menu.separator();
                                }
                                let adder = workspace.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("Add Project…")
                                        .icon(IconName::Plus)
                                        .on_click(move |_, _, cx| {
                                            adder.update(cx, |this, cx| this.add_project(cx)).ok();
                                        }),
                                );
                                if let Some(current) = current.clone() {
                                    let revealed = current.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(if cfg!(target_os = "macos") {
                                            "Reveal in Finder"
                                        } else {
                                            "Show in File Manager"
                                        })
                                        .icon(IconName::FolderOpen)
                                        .on_click(move |_, _, cx| cx.reveal_path(&revealed)),
                                    );
                                    let remover = workspace.clone();
                                    menu =
                                        menu.separator().item(
                                            PopupMenuItem::new(format!(
                                                "Remove “{}” from List",
                                                display_name(&current)
                                            ))
                                            .icon(IconName::Close)
                                            .on_click(move |_, _, cx| {
                                                let current = current.clone();
                                                remover
                                                    .update(cx, |this, cx| {
                                                        this.remove_project(current, cx)
                                                    })
                                                    .ok();
                                            }),
                                        );
                                }
                                menu
                            }),
                    )
                    .children(branch_menu),
            )
            .child(
                h_flex()
                    .pr_2()
                    .gap_1()
                    .children(remote_menu)
                    .when(!sync_buttons.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .gap_0p5()
                                .p_0p5()
                                .rounded(theme.radius)
                                .bg(theme.secondary.opacity(0.6))
                                .children(sync_buttons),
                        )
                    })
                    .when(has_project, |this| this.child(divider(cx)))
                    .child(
                        Button::new("toggle-terminal")
                            .ghost()
                            .small()
                            .icon(IconName::SquareTerminal)
                            .selected(self.terminal_open)
                            .tooltip("Terminal (⌃`)")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_terminal(window, cx)),
                            ),
                    ),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let selected = TABS
            .iter()
            .position(|(tab, ..)| *tab == self.tab)
            .unwrap_or(0);
        let changes: usize = self
            .repos
            .iter()
            .map(|repo| repo.status.entries.len())
            .sum();
        let radius = theme.radius;
        // Only the open tab is labeled, which leaves room for all four in a
        // narrow sidebar; the others name themselves on hover.
        let tabs = TABS.iter().enumerate().map(|(ix, &(tab, label, keys))| {
            let icon = match tab {
                SidebarTab::Changes => Icons::GitCompare,
                SidebarTab::Files => Icons::Files,
                SidebarTab::History => Icons::GitCommitVertical,
                SidebarTab::Search => Icons::Search,
            };
            let active = ix == selected;
            h_flex()
                .id(ix)
                .test_support()
                .when(active, |this| this.flex_auto())
                .when(!active, |this| this.flex_1())
                .h(px(26.))
                .px_2()
                .gap_1p5()
                .justify_center()
                .rounded(radius - px(1.))
                .text_sm()
                .cursor_pointer()
                .map(|this| {
                    if active {
                        this.bg(theme.tab_active)
                            .text_color(theme.tab_active_foreground)
                            .font_weight(FontWeight::MEDIUM)
                            .shadow_xs()
                    } else {
                        this.text_color(theme.tab_foreground)
                            .hover(|this| this.text_color(theme.foreground))
                    }
                })
                .child(Icon::new(icon).small())
                .when(active, |this| this.child(label))
                .when(!active, |this| {
                    this.tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(format!("{label}  {keys}"))
                            .build(window, cx)
                    })
                })
                .when(tab == SidebarTab::Changes && changes > 0, |this| {
                    this.child(
                        div()
                            .px_1p5()
                            .rounded_full()
                            .bg(theme.list_active_border.opacity(0.2))
                            .text_color(theme.list_active_border)
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(changes.to_string()),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    if tab == SidebarTab::Search {
                        this.focus_search(window, cx)
                    } else {
                        this.set_tab(tab, cx)
                    }
                }))
        });
        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .child(
                div().flex_none().p_2().child(
                    h_flex()
                        .id("sidebar-tabs")
                        .test_support()
                        .p_0p5()
                        .gap_0p5()
                        .rounded(radius + px(1.))
                        .bg(theme.tab_bar_segmented)
                        .children(tabs),
                ),
            )
            .child(match self.tab {
                SidebarTab::Changes => self.render_changes(cx),
                SidebarTab::Files => self.render_files(cx),
                SidebarTab::History => self.render_history(cx),
                SidebarTab::Search => self.render_search(cx),
            })
            .when(self.tab == SidebarTab::Changes, |this| {
                this.children(self.render_commit_box(cx))
            })
    }

    /// The diff and wrap switches, shared by every toolbar that shows text.
    fn render_view_toggles(&self, diff: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut toggles = Vec::new();
        if diff {
            toggles.push(
                Button::new("whole-file")
                    .ghost()
                    .xsmall()
                    .icon(Icons::UnfoldVertical)
                    .selected(self.whole_file)
                    .tooltip("Show Whole File (⌘⇧W)")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_whole_file(cx)))
                    .into_any_element(),
            );
            toggles.push(
                h_flex()
                    .gap_0p5()
                    .child(
                        Button::new("diff-split")
                            .ghost()
                            .xsmall()
                            .icon(Icons::Columns2)
                            .selected(self.split)
                            .tooltip("Side by Side (⌘\\)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.split {
                                    this.toggle_diff_mode(cx)
                                }
                            })),
                    )
                    .child(
                        Button::new("diff-unified")
                            .ghost()
                            .xsmall()
                            .icon(Icons::Rows2)
                            .selected(!self.split)
                            .tooltip("Unified (⌘\\)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.split {
                                    this.toggle_diff_mode(cx)
                                }
                            })),
                    )
                    .into_any_element(),
            );
        }
        toggles.push(
            Button::new("soft-wrap")
                .ghost()
                .xsmall()
                .icon(Icons::TextWrap)
                .selected(self.soft_wrap)
                .tooltip("Wrap Long Lines (⌥Z)")
                .on_click(cx.listener(|this, _, window, cx| this.toggle_soft_wrap(window, cx)))
                .into_any_element(),
        );
        toggles
    }

    /// A project-relative path: the folder muted, the name in full.
    fn render_path(&self, path: &std::path::Path, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let rel = self
            .project
            .as_deref()
            .and_then(|project| path.strip_prefix(project).ok())
            .unwrap_or(path);
        let name = display_name(rel);
        let dir = rel
            .parent()
            .map(|dir| dir.display().to_string())
            .filter(|dir| !dir.is_empty());
        h_flex()
            .min_w_0()
            .gap_1p5()
            .child(row_icon(
                super::file_icon(path, false, false),
                theme.muted_foreground,
            ))
            .child(
                h_flex()
                    .min_w_0()
                    .overflow_hidden()
                    .when_some(dir, |this, dir| {
                        this.child(
                            div()
                                .flex_shrink(1.)
                                .min_w_0()
                                .truncate()
                                .text_color(theme.muted_foreground)
                                .child(format!("{dir}/")),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::MEDIUM)
                            .child(name),
                    ),
            )
            .into_any_element()
    }

    /// "2 of 5" and the arrows that step through the changed files.
    fn render_file_stepper(&self, selection: &Selection, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let selections = self.change_selections();
        let position = selections.iter().position(|row| row == selection);
        h_flex()
            .flex_none()
            .gap_0p5()
            .when_some(position, |this, ix| {
                this.child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("{} of {}", ix + 1, selections.len())),
                )
            })
            .child(
                Button::new("previous-file")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ChevronUp)
                    .disabled(selections.len() < 2)
                    .tooltip("Previous File (⌥⌘↑)")
                    .on_click(cx.listener(|this, _, window, cx| this.step_file(false, window, cx))),
            )
            .child(
                Button::new("next-file")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ChevronDown)
                    .disabled(selections.len() < 2)
                    .tooltip("Next File (⌥⌘↓)")
                    .on_click(cx.listener(|this, _, window, cx| this.step_file(true, window, cx))),
            )
            .into_any_element()
    }

    /// The strip above the main pane: what is shown, and what can be done
    /// with it.
    fn render_file_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open_externally = |path: PathBuf| {
            Button::new("open-externally")
                .ghost()
                .xsmall()
                .icon(IconName::ExternalLink)
                .tooltip("Open with Default App")
                .on_click(move |_, _, cx| cx.open_with_system(&path))
        };
        let status_chip = |staged: bool, cx: &App| {
            let theme = cx.theme();
            if staged {
                chip("Staged", theme.green)
            } else {
                chip("Unstaged", theme.yellow)
            }
        };
        let bar = toolbar(cx);
        match &self.shown {
            Some(shown) if self.media.is_some() => {
                let path = self.media.as_ref()?.path(cx);
                let staged = match shown {
                    Shown::Change(selection) => Some(selection.staged),
                    _ => None,
                };
                Some(
                    bar.child(self.render_path(&path, cx))
                        .children(staged.map(|staged| status_chip(staged, cx)))
                        .child(div().flex_1())
                        .child(open_externally(path))
                        .into_any_element(),
                )
            }
            Some(shown) if self.preview.is_some() => {
                let preview = self.preview.as_ref()?;
                let theme = cx.theme();
                let info = (!preview.compare)
                    .then(|| preview.after.as_ref().map(|side| side.info()))
                    .flatten();
                let (path, staged) = match shown {
                    Shown::File(path) => (path.clone(), None),
                    Shown::Change(selection) => {
                        (selection.repo.join(&selection.path), Some(selection.staged))
                    }
                    Shown::Commit { .. } => return None,
                };
                let changed = matches!(shown, Shown::File(path) if self.change_for(path).is_some());
                let compare = preview.compare;
                let external = self.preview_path();
                Some(
                    bar.child(self.render_path(&path, cx))
                        .children(staged.map(|staged| status_chip(staged, cx)))
                        .children(info.map(|info| {
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(info)
                        }))
                        .child(div().flex_1())
                        .child(
                            Button::new("actual-size")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Maximize)
                                .selected(self.actual_size)
                                .tooltip("Actual Size")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.actual_size = !this.actual_size;
                                    cx.notify();
                                })),
                        )
                        .when(compare, |this| {
                            this.child(
                                Button::new("diff-mode")
                                    .ghost()
                                    .xsmall()
                                    .icon(if self.split {
                                        Icons::Columns2
                                    } else {
                                        Icons::Rows2
                                    })
                                    .tooltip("Side by Side or Stacked (⌘\\)")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.toggle_diff_mode(cx)),
                                    ),
                            )
                        })
                        .when_some(external, |this, path| this.child(open_externally(path)))
                        .when(changed, |this| {
                            this.child(divider(cx)).child(
                                Button::new("show-diff")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icons::GitCompare)
                                    .label("Show Changes")
                                    .tooltip("Before and after (⌘E)")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.edit_shown(window, cx)
                                    })),
                            )
                        })
                        .into_any_element(),
                )
            }
            Some(Shown::File(path)) => {
                let editing = self.editing.as_ref()?;
                let theme = cx.theme();
                let state = match (editing.stale, editing.dirty) {
                    (true, _) => Some(chip("Changed on disk", theme.danger)),
                    (false, true) => Some(chip("Unsaved", theme.yellow)),
                    (false, false) => None,
                };
                let changed = self.change_for(path).is_some();
                let dirty = editing.dirty;
                Some(
                    bar.child(self.render_path(path, cx))
                        .children(state)
                        .child(div().flex_1())
                        .children(self.render_view_toggles(false, cx))
                        .child(divider(cx))
                        .when(changed, |this| {
                            this.child(
                                Button::new("show-diff")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icons::GitCompare)
                                    .label("Show Diff")
                                    .tooltip("Back to this file's changes (⌘E)")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.edit_shown(window, cx)
                                    })),
                            )
                        })
                        .when(dirty, |this| {
                            this.child(
                                Button::new("revert-file")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icons::RotateCcw)
                                    .label("Revert")
                                    .tooltip("Drop unsaved edits")
                                    .on_click(cx.listener(|this, _, _, cx| this.revert_file(cx))),
                            )
                        })
                        .child(
                            Button::new("save-file")
                                .primary()
                                .xsmall()
                                .icon(Icons::Save)
                                .label("Save")
                                .disabled(!dirty)
                                .tooltip("Save (⌘S)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_file(cx);
                                })),
                        )
                        .into_any_element(),
                )
            }
            Some(Shown::Commit { .. }) if self.diff_error.is_none() => {
                let theme = cx.theme();
                let files = self.diff.read(cx).files();
                let (additions, deletions) = files.iter().fold((0, 0), |(add, del), file| {
                    (add + file.additions(), del + file.deletions())
                });
                let label = match files.len() {
                    1 => "1 file changed".to_string(),
                    count => format!("{count} files changed"),
                };
                Some(
                    bar.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(label),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.green)
                            .child(format!("+{additions}")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.red)
                            .child(format!("−{deletions}")),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("collapse-all")
                            .ghost()
                            .xsmall()
                            .icon(Icons::ChevronsDownUp)
                            .tooltip("Collapse All Files (⌘[)")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.set_all_collapsed(true, cx)),
                            ),
                    )
                    .child(
                        Button::new("expand-all")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronsUpDown)
                            .tooltip("Expand All Files (⌘])")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.set_all_collapsed(false, cx)),
                            ),
                    )
                    .child(divider(cx))
                    .children(self.render_view_toggles(true, cx))
                    .into_any_element(),
                )
            }
            Some(Shown::Change(selection)) if self.diff_error.is_none() => {
                let exists = selection.repo.join(&selection.path).is_file();
                let stepper = self.render_file_stepper(selection, cx);
                Some(
                    bar.child(status_chip(selection.staged, cx))
                        .child(stepper)
                        .child(div().flex_1())
                        .children(self.render_view_toggles(true, cx))
                        .when(exists, |this| {
                            this.child(divider(cx)).child(
                                Button::new("edit-file")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icons::Pencil)
                                    .label("Edit File")
                                    .tooltip("Open the working-tree file in the editor (⌘E)")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.edit_shown(window, cx)
                                    })),
                            )
                        })
                        .into_any_element(),
                )
            }
            _ => None,
        }
    }

    /// Git's message from the last failed action, until dismissed.
    fn render_error_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let error = self.error.clone()?;
        let theme = cx.theme();
        Some(
            h_flex()
                .flex_none()
                .m_2()
                .mb_0()
                .pl_3()
                .pr_1()
                .py_1p5()
                .gap_2()
                .items_start()
                .rounded(theme.radius)
                .bg(theme.danger.opacity(0.1))
                .border_1()
                .border_color(theme.danger.opacity(0.35))
                .text_sm()
                .child(
                    div().pt(px(2.)).child(
                        Icon::new(IconName::CircleAlert)
                            .small()
                            .text_color(theme.danger),
                    ),
                )
                .child(
                    div()
                        .id("error-text")
                        .flex_1()
                        .min_w_0()
                        .max_h(px(120.))
                        .overflow_y_scroll()
                        .py(px(1.))
                        .child(error),
                )
                .child(
                    Button::new("dismiss-error")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip("Dismiss")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.error = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// What the main pane shows before anything is picked.
    fn render_placeholder(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        if self.project.is_none() {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_4()
                .child(empty_block(
                    Icons::FolderGit2,
                    "Open a project to get started",
                    Some(
                        "Pick any folder: every git repository inside it is listed, with its \
                         changes, files and history."
                            .into(),
                    ),
                    cx,
                ))
                .child(
                    Button::new("welcome-add-project")
                        .primary()
                        .icon(IconName::FolderOpen)
                        .label("Add Project…")
                        .tooltip("⌘O")
                        .on_click(cx.listener(|this, _, _, cx| this.add_project(cx))),
                )
                .child(div().h_16())
                .into_any_element();
        }
        let shortcut = |keys: &'static str, what: &'static str| {
            h_flex()
                .w(px(300.))
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(what),
                )
                .child(
                    div()
                        .px_1p5()
                        .py(px(1.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.muted)
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.foreground)
                        .child(keys),
                )
        };
        let (title, detail) = match self.tab {
            SidebarTab::Changes => (
                "Select a change to review it",
                "Diffs open here, side by side or unified.",
            ),
            SidebarTab::Files => ("Select a file to open it", "Text files open in the editor."),
            SidebarTab::History => (
                "Select a commit to see what it changed",
                "Right-click a commit to check it out, branch from it or reset to it.",
            ),
            SidebarTab::Search => (
                "Select a result to open it",
                "↑ and ↓ step through results; ↵ opens the file to edit.",
            ),
        };
        let icon = match self.tab {
            SidebarTab::Search => Icons::TextSearch,
            _ => Icons::GitCompare,
        };
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_5()
            .child(empty_block(icon, title, Some(detail.into()), cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(shortcut("⌘1 ⌘2 ⌘3", "Changes, Files, History"))
                    .child(shortcut("⌘P", "Search files and text"))
                    .child(shortcut("⌥⌘↓", "Next changed file"))
                    .child(shortcut("F7", "Next change in the file"))
                    .child(shortcut("⌘E", "Edit file / back to diff"))
                    .child(shortcut("⌘↵", "Commit"))
                    .child(shortcut("⌃`", "Terminal")),
            )
            .child(div().h_16())
            .into_any_element()
    }

    fn render_diff_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let error_banner = self.render_error_banner(cx);
        let new_branch_bar = self.render_branch_prompt_bar(cx);
        let commit_bar = self.render_commit_bar(cx);
        let file_bar = self.render_file_bar(cx);
        let content = match (&self.shown, &self.diff_error) {
            (None, _) => self.render_placeholder(cx),
            (Some(_), None) if self.media.is_some() => div()
                .flex_1()
                .min_h_0()
                .child(self.media.as_ref().unwrap().element())
                .into_any_element(),
            (Some(_), None) if self.preview.is_some() => {
                self.render_preview(self.preview.as_ref().unwrap(), cx)
            }
            (Some(_), Some(error)) => empty_state(
                IconName::TriangleAlert,
                "Can't show this file",
                Some(error.clone()),
                cx,
            ),
            (Some(Shown::File(_)), None) => div()
                .flex_1()
                .min_h_0()
                .when(self.editing.is_some(), |this| {
                    this.child(
                        Editor::new(&self.editor)
                            .appearance(false)
                            .bordered(false)
                            .size_full(),
                    )
                })
                .into_any_element(),
            (Some(_), None) => div()
                .flex_1()
                .min_h_0()
                .child(Diff::new(&self.diff).soft_wrap(self.soft_wrap).size_full())
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .children(error_banner)
            .children(new_branch_bar)
            .children(commit_bar)
            .children(file_bar)
            .child(content)
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &actions::AddProject, _, cx| this.add_project(cx)))
            .on_action(cx.listener(|this, _: &actions::Refresh, _, cx| this.refresh(cx)))
            .on_action(cx.listener(|this, _: &actions::ShowChanges, _, cx| {
                this.set_tab(SidebarTab::Changes, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::ShowFiles, _, cx| {
                this.set_tab(SidebarTab::Files, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::ShowHistory, _, cx| {
                this.set_tab(SidebarTab::History, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::ShowSearch, window, cx| {
                this.focus_search(window, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::FindInProject, window, cx| {
                this.focus_search(window, cx)
            }))
            // ⌘F in a field that has no find of its own.
            .on_action(cx.listener(|this, _: &Search, window, cx| this.focus_search(window, cx)))
            .on_action(
                cx.listener(|this, _: &actions::ToggleDiffMode, _, cx| this.toggle_diff_mode(cx)),
            )
            .on_action(cx.listener(|this, _: &actions::NextChange, _, cx| {
                this.diff.update(cx, |diff, cx| diff.next_change(cx))
            }))
            .on_action(cx.listener(|this, _: &actions::PreviousChange, _, cx| {
                this.diff.update(cx, |diff, cx| diff.previous_change(cx))
            }))
            .on_action(cx.listener(|this, _: &actions::NextFile, window, cx| {
                this.step_file(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::PreviousFile, window, cx| {
                this.step_file(false, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &actions::EditFile, window, cx| this.edit_shown(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &actions::ToggleWholeFile, _, cx| this.toggle_whole_file(cx)),
            )
            .on_action(
                cx.listener(|this, _: &actions::CollapseAll, _, cx| {
                    this.set_all_collapsed(true, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ExpandAll, _, cx| {
                    this.set_all_collapsed(false, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ClearSelection, _, cx| this.clear_extra_picks(cx)),
            )
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| match this.tab {
                SidebarTab::Changes => this.pick_whole_section(cx),
                SidebarTab::Files => this.pick_whole_tree(cx),
                SidebarTab::History | SidebarTab::Search => {}
            }))
            .on_action(
                cx.listener(|this, _: &actions::ToggleTerminal, window, cx| {
                    this.toggle_terminal(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::UseSystemAppearance, window, cx| {
                    this.set_appearance(Appearance::System, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::UseLightAppearance, window, cx| {
                    this.set_appearance(Appearance::Light, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::UseDarkAppearance, window, cx| {
                    this.set_appearance(Appearance::Dark, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &actions::SaveFile, _, cx| {
                this.save_file(cx);
            }))
            .on_action(
                cx.listener(|this, _: &actions::ToggleSoftWrap, window, cx| {
                    this.toggle_soft_wrap(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &actions::Quit, window, cx| {
                this.guard_unsaved(window, cx, |_, _, cx| cx.quit())
            }))
            .on_action(cx.listener(|this, _: &actions::Commit, window, cx| this.commit(window, cx)))
            .on_action(cx.listener(|this, _: &actions::NewBranch, window, cx| {
                this.begin_branch_prompt(BranchPromptKind::Create { start: None }, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &actions::Fetch, _, cx| this.sync(SyncKind::Fetch, cx)),
            )
            .on_action(cx.listener(|this, _: &actions::Pull, _, cx| this.sync(SyncKind::Pull, cx)))
            .on_action(cx.listener(|this, _: &actions::Push, _, cx| this.sync(SyncKind::Push, cx)))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_title_bar(cx))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("workspace")
                        .child(
                            resizable_panel()
                                .size(px(300.))
                                .size_range(px(200.)..px(600.))
                                .child(self.render_sidebar(cx)),
                        )
                        .child(resizable_panel().child(self.render_right_pane(cx))),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    // No glob imports here: with test-support, `gpui_kit::*` carries GPUI's
    // own `test` macro, which would shadow Rust's `#[test]`.
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Entity, Focusable as _, TestAppContext, WindowOptions,
    };

    use super::Workspace;
    use crate::app::Shown;
    use crate::git;
    use crate::git::status::ChangeKind;
    use crate::git::testing::{commit_all, repo, write};
    use crate::store::Store;

    fn open(
        project: &Path,
        config: &Path,
        cx: &mut TestAppContext,
    ) -> (AnyWindowHandle, Entity<Workspace>) {
        cx.update(gpui_kit::init);
        let config = config.to_path_buf();
        let project = project.to_path_buf();
        let opened = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Workspace::new(Some(config), Some(project), window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        opened
    }

    /// A left click on `id` with keys held, which `TestWindowExt` lacks.
    fn click_with(
        window: &mut gpui_kit::Window,
        id: &'static str,
        modifiers: gpui_kit::Modifiers,
        cx: &mut gpui_kit::App,
    ) {
        use gpui_kit::{InputEvent as _, MouseButton, MouseDownEvent, MouseUpEvent};
        window.render_frame(cx);
        let position = window.find(id).bounds().center();
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    }

    #[gpui_kit::test]
    fn shift_and_cmd_click_pick_several_changes(cx: &mut TestAppContext) {
        use gpui_kit::Modifiers;

        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            write(&root, name, "one\n");
        }
        commit_all(&root, "init");
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            write(&root, name, "two\n");
        }
        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("file-0-u-0", cx);
            click_with(window, "file-0-u-2", Modifiers::shift(), cx);
            click_with(window, "file-0-u-1", Modifiers::secondary_key(), cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            let picked: Vec<_> = this.picked.iter().map(|row| row.path.as_str()).collect();
            assert_eq!(picked, ["a.txt", "c.txt"]);
            // Picking more does not change what is shown.
            assert!(matches!(&this.shown, Some(Shown::Change(shown)) if shown.path == "a.txt"));
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("pick-stage", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            let staged: Vec<_> = this.repos[0]
                .status
                .entries
                .iter()
                .filter(|entry| entry.staged.is_some())
                .map(|entry| entry.path.as_str())
                .collect();
            assert_eq!(staged, ["a.txt", "c.txt"]);
            assert!(this.picked.len() <= 1);
        });
    }

    #[gpui_kit::test]
    fn picked_tree_rows_move_to_the_trash(cx: &mut TestAppContext) {
        use gpui_kit::Modifiers;

        // Not a repository: only the file tree matters here.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for name in ["one.txt", "two.txt", "three.txt"] {
            std::fs::write(root.join(name), "x\n").unwrap();
        }
        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.within("sidebar-tabs").click(1usize, cx);
            window.render_frame(cx);
            window.click("tree-one.txt", cx);
            click_with(window, "tree-two.txt", Modifiers::secondary_key(), cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            assert_eq!(
                this.tree_picked,
                [root.join("one.txt"), root.join("two.txt")]
            );
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("pick-trash", cx);
        })
        .unwrap();
        // The confirmation prompt is answered "Move to Trash".
        cx.simulate_prompt_answer("Move to Trash");
        cx.run_until_parked();
        assert!(!root.join("one.txt").exists());
        assert!(!root.join("two.txt").exists());
        assert!(root.join("three.txt").exists());
    }

    #[gpui_kit::test]
    fn adding_a_remote_through_its_dialog(cx: &mut TestAppContext) {
        use crate::ui::remote_dialogs::RemoteFormKind;

        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        write(&root, "a.txt", "one\n");
        commit_all(&root, "init");
        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);
        workspace.read_with(cx, |this, _| assert!(this.repos[0].remotes.is_empty()));

        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_remote_form(RemoteFormKind::Add, window, cx)
            });
        })
        .unwrap();
        // Let the dialog's entrance animation finish.
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("remote-url", cx);
            window.input("https://example.com/me/app.git", cx);
            window.click("remote-submit", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            let remotes = &this.repos[0].remotes;
            assert_eq!(remotes.len(), 1);
            assert_eq!(remotes[0].name, "origin");
            assert_eq!(remotes[0].url, "https://example.com/me/app.git");
        });
    }

    #[gpui_kit::test]
    fn changed_images_show_before_and_after(cx: &mut TestAppContext) {
        use image::ImageEncoder as _;
        let png = |size: u32| {
            let mut bytes = Vec::new();
            image::codecs::png::PngEncoder::new(&mut bytes)
                .write_image(
                    &vec![255; (size * size * 4) as usize],
                    size,
                    size,
                    image::ExtendedColorType::Rgba8,
                )
                .unwrap();
            bytes
        };
        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("logo.png"), png(4)).unwrap();
        commit_all(&root, "init");
        std::fs::write(root.join("logo.png"), png(8)).unwrap();
        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("file-0-u-0", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            let preview = this.preview.as_ref().expect("a picture, not a text diff");
            assert!(preview.compare);
            assert!(preview.before.as_ref().unwrap().info().starts_with("4 × 4"));
            assert!(preview.after.as_ref().unwrap().info().starts_with("8 × 8"));
        });

        // The same file from the tree is one picture.
        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |this, cx| {
                this.open(Shown::File(root.join("logo.png")), window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            let preview = this.preview.as_ref().unwrap();
            assert!(!preview.compare && preview.before.is_none());
            assert!(this.editing.is_none());
        });
    }

    #[gpui_kit::test]
    fn terminal_toggles_and_opens_in_the_project(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let config = tempfile::tempdir().unwrap();
        let store = config.path().join("projects.json");
        let (window, workspace) = open(&root, &store, cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("toggle-terminal", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            let terminal = workspace.read(cx).terminal.clone().expect("a terminal");
            assert_eq!(terminal.read(cx).cwd(), root);
            assert!(window.try_find("terminal").is_some());
            assert!(terminal.focus_handle(cx).is_focused(window));
        })
        .unwrap();
        assert!(Store::load(&store).terminal_open);

        cx.update_window(window, |_, window, cx| {
            window.click("toggle-terminal", cx);
            window.render_frame(cx);
            assert!(window.try_find("terminal").is_none());
        })
        .unwrap();
        // Hidden, the shell keeps running for next time.
        workspace.read_with(cx, |this, _| assert!(this.terminal.is_some()));
        assert!(!Store::load(&store).terminal_open);
    }

    #[gpui_kit::test]
    fn appearance_is_chosen_and_remembered(cx: &mut TestAppContext) {
        use crate::store::Appearance;
        use gpui_kit::component::Theme;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let config = tempfile::tempdir().unwrap();
        let store = config.path().join("projects.json");
        let (window, workspace) = open(&root, &store, cx);

        for (appearance, dark) in [(Appearance::Dark, true), (Appearance::Light, false)] {
            cx.update_window(window, |_, window, cx| {
                workspace.update(cx, |this, cx| this.set_appearance(appearance, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
            cx.update(|cx| assert_eq!(Theme::global(cx).is_dark(), dark));
            assert_eq!(Store::load(&store).appearance, appearance);
        }
    }

    #[gpui_kit::test]
    fn pdf_files_open_as_pages(cx: &mut TestAppContext) {
        use crate::ui::media_panel::MediaPanel;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("doc.pdf"), crate::pdf::tests::tiny_pdf()).unwrap();
        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);
        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |this, cx| {
                this.open(Shown::File(root.join("doc.pdf")), window, cx)
            });
        })
        .unwrap();
        // The PDF is parsed on another thread.
        for _ in 0..50 {
            cx.run_until_parked();
            let loaded = workspace.read_with(cx, |this, cx| match &this.media {
                Some(MediaPanel::Pdf(pdf)) => pdf.read(cx).page_count(),
                _ => panic!("a PDF viewer"),
            });
            if loaded == Some(1) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the PDF did not load");
    }

    #[gpui_kit::test]
    fn clicking_a_changed_file_shows_its_diff(cx: &mut TestAppContext) {
        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        write(&root, "a.txt", "one\n");
        commit_all(&root, "init");
        write(&root, "a.txt", "two\n");
        write(&root, "new.txt", "fresh\n");

        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);
        workspace.read_with(cx, |this, _| {
            assert_eq!(this.repos.len(), 1);
            assert_eq!(this.repos[0].status.entries.len(), 2);
            assert_eq!(this.shown, None);
        });

        for (id, path, additions, deletions) in [
            ("file-0-u-0", "a.txt", 1, 1),
            ("file-0-u-1", "new.txt", 1, 0),
        ] {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click(id, cx);
            })
            .unwrap();
            cx.run_until_parked();
            workspace.read_with(cx, |this, cx| {
                assert!(matches!(&this.shown, Some(Shown::Change(shown)) if shown.path == path));
                assert_eq!(this.diff_error, None);
                let files = this.diff.read(cx).files();
                assert_eq!(files.len(), 1);
                assert_eq!(files[0].path().as_ref(), path);
                assert_eq!(
                    (files[0].additions(), files[0].deletions()),
                    (additions, deletions)
                );
            });
        }
    }

    #[gpui_kit::test]
    fn folder_of_repos_lists_each_and_remembers_project(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for name in ["proj-1", "nested/proj-2"] {
            let path = root.join(name);
            std::fs::create_dir_all(&path).unwrap();
            git::run(&path, &["init", "-q", "-b", "main"]).unwrap();
        }
        let config = tempfile::tempdir().unwrap();
        let config = config.path().join("projects.json");
        let (_, workspace) = open(&root, &config, cx);
        workspace.read_with(cx, |this, _| {
            let names: Vec<_> = this.repos.iter().map(|repo| repo.name.as_str()).collect();
            assert_eq!(names, ["nested/proj-2", "proj-1"]);
        });
        let store = Store::load(&config);
        assert_eq!(store.last_project.as_deref(), Some(root.as_path()));
    }

    #[gpui_kit::test]
    fn stage_then_commit_from_the_sidebar(cx: &mut TestAppContext) {
        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        write(&root, "a.txt", "one\n");
        commit_all(&root, "init");
        write(&root, "a.txt", "two\n");

        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("stage-0-u-0", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            let entry = &this.repos[0].status.entries[0];
            assert_eq!(entry.staged, Some(ChangeKind::Modified));
            assert_eq!(entry.unstaged, None);
            // The button must not also select the row under it.
            assert_eq!(this.shown, None);
        });

        // An empty message is refused before git is asked.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("commit", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| assert!(this.error.is_some()));

        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |this, cx| {
                this.commit_input
                    .update(cx, |input, cx| input.set_value("second", window, cx));
            });
            window.render_frame(cx);
            window.click("commit", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, cx| {
            assert_eq!(this.error, None);
            assert!(this.repos[0].status.entries.is_empty());
            assert_eq!(this.commit_input.read(cx).value().as_ref(), "");
        });
        assert_eq!(git::commit::last_message(&root).unwrap(), "second");
    }

    #[gpui_kit::test]
    fn file_browser_opens_any_file(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root, "docs/guide.md", "# Guide\n");
        write(&root, "blob.bin", "");
        std::fs::write(root.join("blob.bin"), [0xff, 0x00]).unwrap();

        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.within("sidebar-tabs").click(1usize, cx);
            window.render_frame(cx);
            window.click("tree-docs", cx);
            window.render_frame(cx);
            window.click("tree-docs/guide.md", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, cx| {
            assert_eq!(this.shown, Some(Shown::File(root.join("docs/guide.md"))));
            assert_eq!(this.editor.read(cx).value().as_ref(), "# Guide\n");
            assert!(!this.is_dirty());
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("tree-blob.bin", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            assert!(this.diff_error.as_ref().unwrap().contains("Binary"));
        });
    }

    #[gpui_kit::test]
    fn editing_a_changed_file_and_saving_it(cx: &mut TestAppContext) {
        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        write(&root, "a.txt", "one\n");
        commit_all(&root, "init");
        write(&root, "a.txt", "two\n");

        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("file-0-u-0", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("edit-file", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, cx| {
            assert_eq!(this.shown, Some(Shown::File(root.join("a.txt"))));
            assert_eq!(this.editor.read(cx).value().as_ref(), "two\n");
        });

        // Typing marks the file unsaved; nothing reaches disk before a save.
        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |this, cx| {
                this.editor.update(cx, |editor, cx| {
                    editor.focus(window, cx);
                    editor.insert("zero\n", window, cx);
                });
            });
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| assert!(this.is_dirty()));
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "two\n"
        );

        // A change on disk must not clobber unsaved edits.
        write(&root, "a.txt", "elsewhere\n");
        workspace.update(cx, |this, cx| this.refresh(cx));
        cx.run_until_parked();
        workspace.read_with(cx, |this, cx| {
            assert!(this.editing.as_ref().unwrap().stale);
            assert_eq!(this.editor.read(cx).value().as_ref(), "zero\ntwo\n");
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("save-file", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "zero\ntwo\n"
        );
        workspace.read_with(cx, |this, _| {
            assert!(!this.is_dirty());
            assert!(!this.editing.as_ref().unwrap().stale);
        });

        // Clean again, so the editor follows the file on disk.
        write(&root, "a.txt", "three\n");
        workspace.update(cx, |this, cx| this.refresh(cx));
        cx.run_until_parked();
        workspace.read_with(cx, |this, cx| {
            assert_eq!(this.editor.read(cx).value().as_ref(), "three\n");
        });
    }

    #[gpui_kit::test]
    fn commit_diff_folds_and_shows_whole_files(cx: &mut TestAppContext) {
        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        let text = |last: &str| {
            let mut text: String = (1..=40).map(|n| format!("line {n}\n")).collect();
            text.push_str(last);
            text
        };
        write(&root, "a.txt", &text("old\n"));
        write(&root, "b.txt", "one\n");
        commit_all(&root, "init");
        write(&root, "a.txt", &text("new\n"));
        write(&root, "b.txt", "two\n");
        commit_all(&root, "second");

        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.within("sidebar-tabs").click(2usize, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(("commit", 0usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        for (id, collapsed) in [("collapse-all", true), ("expand-all", false)] {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click(id, cx);
            })
            .unwrap();
            workspace.read_with(cx, |this, cx| {
                let diff = this.diff.read(cx);
                assert_eq!(diff.is_file_collapsed("a.txt"), collapsed);
                assert_eq!(diff.is_file_collapsed("b.txt"), collapsed);
            });
        }

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("whole-file", cx);
        })
        .unwrap();
        cx.run_until_parked();
        // What git returns for each context is covered in `git::diff`.
        workspace.read_with(cx, |this, cx| {
            assert!(this.whole_file);
            assert_eq!(this.diff_error, None);
            assert_eq!(this.diff.read(cx).files().len(), 2);
        });
    }

    #[gpui_kit::test]
    fn history_shows_commits_and_goes_back_in_time(cx: &mut TestAppContext) {
        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        for n in 1..=3 {
            write(&root, "a.txt", &format!("{n}\n"));
            commit_all(&root, &format!("commit {n}"));
        }
        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.within("sidebar-tabs").click(2usize, cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            let subjects: Vec<_> = this.history.iter().map(|c| c.subject.as_str()).collect();
            assert_eq!(subjects, ["commit 3", "commit 2", "commit 1"]);
            assert!(!this.history_more);
        });

        // Open the middle commit: its patch fills the diff pane.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(("commit", 1usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, cx| {
            assert!(
                matches!(&this.shown, Some(Shown::Commit { subject, .. }) if subject == "commit 2")
            );
            let files = this.diff.read(cx).files();
            assert_eq!(files.len(), 1);
            assert_eq!((files[0].additions(), files[0].deletions()), (1, 1));
        });

        // Soft reset: the branch moves back, commit 3's change stays staged.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("reset-soft", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            assert_eq!(this.error, None);
            assert_eq!(this.history.len(), 2);
            assert_eq!(this.repos[0].status.branch.as_deref(), Some("main"));
            assert_eq!(
                this.repos[0].status.entries[0].staged,
                Some(ChangeKind::Modified)
            );
        });
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "3\n");

        // A dirty tree makes git refuse the checkout; its message is shown.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(("commit", 1usize), cx);
            window.render_frame(cx);
            window.click("checkout-commit", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            assert!(this.error.is_some());
            assert_eq!(this.repos[0].status.branch.as_deref(), Some("main"));
        });

        // Commit the staged change, then the checkout goes through.
        git::commit::commit(&root, "commit 3 again", false).unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("checkout-commit", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            assert_eq!(this.error, None);
            assert_eq!(this.repos[0].status.branch, None);
        });
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "1\n");
    }

    #[gpui_kit::test]
    fn new_branch_from_a_commit(cx: &mut TestAppContext) {
        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        for n in 1..=2 {
            write(&root, "a.txt", &format!("{n}\n"));
            commit_all(&root, &format!("commit {n}"));
        }
        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.within("sidebar-tabs").click(2usize, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(("commit", 1usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("branch-from-commit", cx);
            workspace.update(cx, |this, cx| {
                assert!(this.branch_prompt.is_some());
                this.branch_input
                    .update(cx, |input, cx| input.set_value("from-first", window, cx));
            });
            window.render_frame(cx);
            window.click("submit-branch", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            assert_eq!(this.error, None);
            assert_eq!(this.branch_prompt, None);
            let repo = &this.repos[0];
            assert_eq!(repo.status.branch.as_deref(), Some("from-first"));
            assert_eq!(repo.branches.len(), 2);
            assert_eq!(this.history.len(), 1);
        });
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "1\n");
    }

    #[gpui_kit::test]
    fn searching_names_and_text_and_stepping_through(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root, "notes.md", "say hello\n");
        write(&root, "src/greet.rs", "fn main() {}\n\npub fn hello() {}\n");
        write(&root, "src/hello_page.rs", "");

        let config = tempfile::tempdir().unwrap();
        cx.update(crate::ui::actions::init);
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);
        // ⌘F outside the editor searches the project.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.press("cmd-f", cx);
            window.input("hello", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            assert_eq!(this.tab, super::SidebarTab::Search);
            let results = &this.search.results;
            let names: Vec<&str> = results.names.iter().map(|n| n.rel.as_str()).collect();
            assert_eq!(names, ["src/hello_page.rs"]);
            let files: Vec<&str> = results.files.iter().map(|f| f.rel.as_str()).collect();
            assert_eq!(files, ["notes.md", "src/greet.rs"]);
        });

        // ↓ shows each result in turn: the file name first, then the lines.
        for expected in ["src/hello_page.rs", "notes.md", "src/greet.rs"] {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.press("down", cx);
            })
            .unwrap();
            cx.run_until_parked();
            workspace.read_with(cx, |this, _| {
                assert_eq!(this.shown, Some(Shown::File(root.join(expected))));
            });
        }
        // The match is selected, on its line, and ↵ goes on into the editor.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            workspace.read_with(cx, |this, cx| {
                let editor = this.editor.read(cx);
                assert_eq!(editor.cursor_position().line, 2);
                assert!(editor.focus_handle(cx).is_focused(window));
            });
        })
        .unwrap();

        // A query nothing matches says so; an empty one clears the results.
        workspace.update(cx, |this, cx| {
            this.search.options.regex = true;
            this.schedule_search(false, cx);
        });
        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |this, cx| {
                this.search
                    .input
                    .update(cx, |input, cx| input.set_value("(", window, cx));
                this.schedule_search(false, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            assert!(this.search.error.is_some());
            assert!(this.search.results.files.is_empty());
        });
    }

    #[gpui_kit::test]
    fn shortcuts_switch_tabs_and_step_through_files(cx: &mut TestAppContext) {
        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        write(&root, "a.txt", "one\n");
        write(&root, "b.txt", "one\n");
        commit_all(&root, "init");
        write(&root, "a.txt", "two\n");
        write(&root, "b.txt", "two\n");

        let config = tempfile::tempdir().unwrap();
        cx.update(crate::ui::actions::init);
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);
        let shown_path = |cx: &mut TestAppContext| {
            workspace.read_with(cx, |this, _| match &this.shown {
                Some(Shown::Change(shown)) => Some(shown.path.clone()),
                _ => None,
            })
        };

        for (key, expected) in [
            ("cmd-alt-down", "a.txt"),
            ("cmd-alt-down", "b.txt"),
            ("cmd-alt-down", "a.txt"),
            ("cmd-alt-up", "b.txt"),
        ] {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.press(key, cx);
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(shown_path(cx).as_deref(), Some(expected));
        }

        cx.update_window(window, |_, window, cx| window.press("cmd-3", cx))
            .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            assert_eq!(this.tab, super::SidebarTab::History);
            assert_eq!(this.history.len(), 1);
        });
    }

    #[gpui_kit::test]
    fn many_changed_files_stay_clickable(cx: &mut TestAppContext) {
        let dir = repo();
        let root = dir.path().canonicalize().unwrap();
        for n in 0..500 {
            write(&root, &format!("f{n:03}.txt"), "x\n");
        }
        let config = tempfile::tempdir().unwrap();
        let (window, workspace) = open(&root, &config.path().join("projects.json"), cx);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            // Only the rows in view are built.
            assert!(window.try_find("file-0-u-0").is_some());
            assert!(window.try_find("file-0-u-499").is_none());
            window.click("file-0-u-3", cx);
        })
        .unwrap();
        cx.run_until_parked();
        workspace.read_with(cx, |this, _| {
            assert!(matches!(&this.shown, Some(Shown::Change(s)) if s.path == "f003.txt"));
        });
    }
}
