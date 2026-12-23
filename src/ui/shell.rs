//! The window above its tabs: which tabs are open, which one shows, and
//! what they all share (the store, the appearance, the search for
//! repositories). Each project's tab has a `Ws` of its own and keeps it
//! while another tab shows.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nsh_core::element::create_root;
use nsh_core::prelude::*;

use super::kit::{Toasts, confirm};
use super::remote_repos::Listing;
use super::state::{Dialog, Ws};
use crate::app::display_name;
use crate::discover::discover_home;
use crate::machine::Machine;
use crate::machine::remote::Identity;
use crate::project::{self, RemoteProject};
use crate::store::{Appearance, Store, Waiting};

/// A tab: a project, or the New Tab page.
#[derive(Clone)]
pub struct Page {
    pub id: u64,
    pub project: Option<PathBuf>,
    pub ws: Option<Ws>,
    /// What owns the `Ws`; it goes with the tab.
    owner: Option<Owner>,
}

impl PartialEq for Page {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

/// The window's state above the tabs.
#[derive(Clone, Copy)]
pub struct Shell {
    store: Stored<Store>,
    store_path: Stored<Option<PathBuf>>,
    root: Stored<Owner>,
    /// Watch the projects for changes (tests refresh by hand).
    watch: Stored<bool>,
    /// Where repositories are looked for.
    pub home: Stored<Option<PathBuf>>,
    next_id: Stored<u64>,
    pub projects: Signal<Vec<PathBuf>>,
    pub appearance: Signal<Appearance>,
    /// Long lines wrap instead of scrolling sideways.
    pub soft_wrap: Signal<bool>,
    /// The open file's gutter marks each line's age.
    pub line_age: Signal<bool>,
    /// The tabs, in the order they show.
    pub pages: Signal<Vec<Page>>,
    /// The id of the tab that shows.
    pub active: Signal<u64>,
    /// The repositories found under the home folder, once searched.
    pub found: Signal<Option<Vec<PathBuf>>>,
    /// The other machines the user added, as the store keeps them.
    pub machines: Signal<Vec<Machine>>,
    /// When each machine (by id) last answered, in Unix seconds.
    pub machine_seen: Signal<HashMap<String, i64>>,
    /// What each machine (by id) had waiting for each repository, as last
    /// read: the New Tab page's badges.
    pub machine_waiting: Signal<HashMap<String, HashMap<PathBuf, Waiting>>>,
    /// The copy of each repository the user chose on each machine, as the
    /// store keeps them.
    pub machine_chosen: Signal<HashMap<String, HashMap<PathBuf, String>>>,
    /// Window-wide reachability of each machine (by id), shared across all
    /// open project tabs so an offline machine does not time out per tab.
    pub machine_reach: Signal<HashMap<String, super::machines::Reach>>,
    /// When each machine (by id) was last seen offline, in Unix seconds, for
    /// cross-tab backoff of automatic probes.
    pub machine_offline_at: Stored<HashMap<String, i64>>,
    /// The window has the keyboard's focus: the user is at it.
    pub focused: Signal<bool>,
    /// The machine (by id) whose repositories the New Tab page lists; this
    /// one when none.
    pub source: Signal<Option<String>>,
    /// The repositories found on each machine (by id) the user picked there.
    pub listings: Signal<HashMap<String, Listing>>,
    /// The dialog over the New Tab page, which is no project's.
    pub dialog: Signal<Option<Dialog>>,
    /// And its toasts.
    pub toasts: Toasts,
}

impl Shell {
    /// The state of a new window. `store_path` is where the project list
    /// lives; `open` is a project to show, besides the tabs that come back.
    pub fn new(
        store_path: Option<PathBuf>,
        open: Option<PathBuf>,
        home: Option<PathBuf>,
        watch: bool,
    ) -> Self {
        let mut store = store_path.as_deref().map(Store::load).unwrap_or_default();
        store.drop_unreachable();
        let mut tabs = store.tabs_to_restore();
        // One on another machine comes back whether that is on or not.
        tabs.retain(|path| project::is_remote(path) || path.is_dir());
        let open = open.filter(|path| path.is_dir());
        let show = open.clone().or_else(|| store.last_project.clone());
        let shell = Self {
            projects: signal(store.projects.clone()),
            machines: signal(store.machines.clone()),
            machine_seen: signal(store.machine_seen.clone()),
            machine_waiting: signal(store.machine_waiting.clone()),
            machine_chosen: signal(store.machine_chosen.clone()),
            machine_reach: signal(HashMap::new()),
            machine_offline_at: stored(HashMap::new()),
            focused: signal(true),
            source: signal(None),
            listings: signal(HashMap::new()),
            dialog: signal(None),
            toasts: Toasts::new(),
            appearance: signal(store.appearance),
            soft_wrap: signal(store.soft_wrap),
            line_age: signal(store.line_age),
            store: stored(store),
            store_path: stored(store_path),
            root: stored(Owner::current()),
            watch: stored(watch),
            home: stored(home),
            next_id: stored(0),
            pages: signal(Vec::new()),
            active: signal(0),
            found: signal(None),
        };
        if let Some(project) = open {
            shell.update_store(|store| store.remember(&project));
            if !tabs.contains(&project) {
                tabs.push(project);
            }
        }
        let pages: Vec<Page> = tabs
            .into_iter()
            .map(|project| shell.project_page(project))
            .collect();
        let shown = pages
            .iter()
            .find(|page| page.project == show)
            .or(pages.first())
            .map(|page| page.id);
        shell.pages.set(pages);
        match shown {
            Some(id) => shell.activate(id),
            None => shell.new_tab(),
        }
        shell
    }

    /// Runs `future` as a task of the window, not of whatever started it.
    pub fn task(self, future: impl Future<Output = ()> + 'static) {
        let root = self.root.with(|root| *root);
        root.run(move || {
            spawn(future);
        });
    }

    pub fn watches(self) -> bool {
        self.watch.with(|watch| *watch)
    }

    /// Reads the store.
    pub fn read_store<R>(self, read: impl FnOnce(&Store) -> R) -> R {
        self.store.with(|store| read(store))
    }

    /// Changes the store and saves it.
    pub fn update_store(self, change: impl FnOnce(&mut Store)) {
        self.store.with(change);
        let path = self.store_path.with(|path| path.clone());
        if let Some(path) = path
            && let Err(err) = self.store.with(|store| store.save(&path))
            && let Some(ws) = self.current()
        {
            ws.error
                .set(Some(format!("Could not save project list: {err}").into()));
        }
        self.projects
            .set(self.store.with(|store| store.projects.clone()));
        // Only when they changed: rows of machines read them.
        let (machines, seen) = self
            .store
            .with(|store| (store.machines.clone(), store.machine_seen.clone()));
        if self.machines.with_untracked(|known| *known != machines) {
            self.machines.set(machines);
        }
        if self.machine_seen.with_untracked(|known| *known != seen) {
            self.machine_seen.set(seen);
        }
        let waiting = self.store.with(|store| store.machine_waiting.clone());
        if self
            .machine_waiting
            .with_untracked(|known| *known != waiting)
        {
            self.machine_waiting.set(waiting);
        }
        let chosen = self.store.with(|store| store.machine_chosen.clone());
        if self.machine_chosen.with_untracked(|known| *known != chosen) {
            self.machine_chosen.set(chosen);
        }
    }

    /// The tab that shows.
    pub fn page(self) -> Option<Page> {
        let active = self.active.get_untracked();
        self.pages
            .with_untracked(|pages| pages.iter().find(|page| page.id == active).cloned())
    }

    /// The state of the project that shows; none on the New Tab page.
    pub fn current(self) -> Option<Ws> {
        self.page().and_then(|page| page.ws)
    }

    /// Makes a tab for `project`, its state owned by the tab.
    fn project_page(self, project: PathBuf) -> Page {
        let root = self.root.with(|root| *root);
        let opened = project.clone();
        let (owner, ws) = root.run(move || create_root(move || Ws::new(self, opened)));
        Page {
            id: self.next_id(),
            project: Some(project),
            ws: Some(ws),
            owner: Some(owner),
        }
    }

    fn next_id(self) -> u64 {
        self.next_id.with(|next| {
            *next += 1;
            *next
        })
    }

    /// Keeps the tabs for the next launch.
    fn remember_tabs(self) {
        let open: Vec<PathBuf> = self.pages.with_untracked(|pages| {
            pages
                .iter()
                .filter_map(|page| page.project.clone())
                .collect()
        });
        let shown = self.page().and_then(|page| page.project);
        self.update_store(|store| {
            store.open_tabs = open;
            if shown.is_some() {
                store.last_project = shown;
            }
        });
    }

    /// Shows the tab `id`.
    pub fn activate(self, id: u64) {
        // A field on a hidden page would keep taking what is typed.
        if self.active.get_untracked() != id {
            dismiss_keyboard();
        }
        self.active.set(id);
        self.remember_tabs();
    }

    /// Shows the New Tab page: the one that is open, or a new one at the
    /// end of the tabs.
    pub fn new_tab(self) {
        let open = self.pages.with_untracked(|pages| {
            pages
                .iter()
                .find(|page| page.project.is_none())
                .map(|page| page.id)
        });
        let id = open.unwrap_or_else(|| {
            let id = self.next_id();
            self.pages.update(|pages| {
                pages.push(Page {
                    id,
                    project: None,
                    ws: None,
                    owner: None,
                })
            });
            id
        });
        self.activate(id);
    }

    /// Shows `project`: in its tab if it has one, else in the New Tab page
    /// that shows, else in a new tab after the one that shows.
    pub fn open(self, project: PathBuf) {
        let open = self.pages.with_untracked(|pages| {
            pages
                .iter()
                .find(|page| page.project.as_ref() == Some(&project))
                .map(|page| page.id)
        });
        if let Some(id) = open {
            self.activate(id);
            return;
        }
        self.update_store(|store| store.remember(&project));
        let page = self.project_page(project);
        let (id, active) = (page.id, self.active.get_untracked());
        batch(|| {
            self.pages.update(|pages| {
                let at = pages.iter().position(|page| page.id == active);
                match at {
                    Some(at) if pages[at].project.is_none() => pages[at] = page,
                    Some(at) => pages.insert(at + 1, page),
                    None => pages.push(page),
                }
            });
            self.activate(id);
        });
    }

    /// Shows the checkout at `path` (a worktree): selected in the tab that
    /// has it among its repositories, else in a tab of its own. That tab's
    /// state.
    pub fn open_checkout(self, path: PathBuf) -> Option<Ws> {
        let found = self.pages.with_untracked(|pages| {
            pages.iter().find_map(|page| {
                let ws = page.ws?;
                let repo = ws.repos.with_untracked(|repos| {
                    repos
                        .iter()
                        .find(|repo| crate::app::same_folder(&repo.path, &path))
                        .map(|repo| repo.path.clone())
                })?;
                Some((page.id, ws, repo))
            })
        });
        if let Some((id, ws, repo)) = found {
            self.activate(id);
            ws.set_active_repo(repo);
            return Some(ws);
        }
        // A tab still reading its repositories may be the one.
        let open = self.pages.with_untracked(|pages| {
            pages
                .iter()
                .find(|page| {
                    page.project
                        .as_deref()
                        .is_some_and(|project| crate::app::same_folder(project, &path))
                })
                .map(|page| page.project.clone().unwrap_or_default())
        });
        self.open(open.unwrap_or(path));
        self.current()
    }

    /// Closes the tab whose project is the folder `path`, once its unsaved
    /// edits are settled. False when the user kept it.
    pub async fn close_checkout(self, path: &Path) -> bool {
        let page = self.pages.with_untracked(|pages| {
            pages
                .iter()
                .find(|page| {
                    page.project
                        .as_deref()
                        .is_some_and(|project| crate::app::same_folder(project, path))
                })
                .cloned()
        });
        let Some(page) = page else {
            return true;
        };
        if !self.may_close(&page).await {
            return false;
        }
        self.drop_page(page.id);
        true
    }

    /// The state of every open project's tab.
    pub fn workspaces(self) -> Vec<Ws> {
        self.pages
            .with_untracked(|pages| pages.iter().filter_map(|page| page.ws).collect())
    }

    /// Adds the repository at `project`, on another machine, whose copies
    /// `identity` tells, and shows it.
    pub fn open_remote(self, project: &RemoteProject, identity: Identity) {
        let mut address = PathBuf::new();
        self.update_store(|store| address = store.remember_remote(project, identity));
        self.open(address);
    }

    /// Shows `project` with `repo` selected as machine `id` has it, at
    /// `copy` there.
    pub fn open_copy(self, project: PathBuf, repo: PathBuf, id: &str, copy: String) {
        // Picked by hand: it is the one shown from now on, unless it is
        // already.
        let shown = self.read_store(|store| {
            store
                .machine_copies(id, &repo)
                .is_some_and(|copies| copies.first() == Some(&copy))
        });
        if !shown {
            self.update_store(|store| store.set_chosen_copy(id, &repo, Some(copy.clone())));
        }
        self.open(project);
        if let Some(ws) = self.current() {
            // Before its repositories are read, the selection waits for them.
            if ws.home().is_none() {
                ws.set_active_repo(repo);
            }
            ws.set_active_machine(Some(id.to_string()), Some(copy));
        }
    }

    /// Says `message` in the tab that shows.
    pub fn toast(self, message: impl Into<SharedString>) {
        self.current()
            .map_or(self.toasts, |ws| ws.toasts)
            .push(message);
    }

    /// Forgets what was found on machine `id`, which was removed.
    pub fn forget_listing(self, id: &str) {
        if self
            .source
            .with_untracked(|source| source.as_deref() == Some(id))
        {
            self.source.set(None);
        }
        self.listings.update(|all| {
            all.remove(id);
        });
    }

    /// Asks for a folder and opens it as a project: here, or on the machine
    /// the New Tab page that shows lists.
    pub fn add_project(self) {
        if self.current().is_none()
            && let Some(id) = self.source.get_untracked()
        {
            self.dialog.set(Some(Dialog::BrowseMachine { id }));
            return;
        }
        self.task(async move {
            let dialog = nsh_core::file_dialog::OpenDialog::folders()
                .title("Add Project")
                .button_label("Add Project");
            match nsh_core::element::pick_paths(dialog).await {
                Ok(Some(paths)) => {
                    if let Some(path) = paths.into_iter().next() {
                        self.open(path);
                    }
                }
                Ok(None) => {}
                Err(err) => log::warn!("could not show the folder picker: {err}"),
            }
        });
    }

    /// Whether the tab may go: edits nobody saved ask first.
    async fn may_close(self, page: &Page) -> bool {
        let Some(ws) = page.ws else {
            return true;
        };
        let dirty = ws.editing.with_untracked(|editing| {
            editing
                .as_ref()
                .filter(|editing| editing.dirty)
                .map(|editing| display_name(&editing.path))
        });
        match dirty {
            Some(file) => {
                confirm(
                    format!("Close with unsaved changes to “{file}”?"),
                    "Closing the tab drops them.".to_owned(),
                    "Close Tab",
                    true,
                )
                .await
            }
            None => true,
        }
    }

    fn page_of(self, id: u64) -> Option<Page> {
        self.pages
            .with_untracked(|pages| pages.iter().find(|page| page.id == id).cloned())
    }

    /// Takes the tab away with its state. The next tab along shows in its
    /// place, and the New Tab page when it was the last.
    fn drop_page(self, id: u64) {
        let Some(page) = self.page_of(id) else {
            return;
        };
        batch(|| {
            let mut neighbor = None;
            self.pages.update(|pages| {
                if let Some(at) = pages.iter().position(|page| page.id == id) {
                    pages.remove(at);
                    neighbor = pages.get(at).or(pages.last()).map(|page| page.id);
                }
            });
            if self.active.get_untracked() == id {
                match neighbor {
                    Some(next) => self.activate(next),
                    None => self.new_tab(),
                }
            } else {
                self.remember_tabs();
            }
        });
        // Once the views that read it have gone.
        if let Some(owner) = page.owner {
            self.task(async move {
                timer(Duration::ZERO).await;
                owner.dispose();
            });
        }
    }

    /// Closes the tab `id`. The project stays in the list. The New Tab page
    /// is left alone when nothing else is open.
    pub fn close(self, id: u64) {
        let Some(page) = self.page_of(id) else {
            return;
        };
        if page.project.is_none() && self.pages.with_untracked(Vec::len) == 1 {
            return;
        }
        self.task(async move {
            if self.may_close(&page).await {
                self.drop_page(id);
            }
        });
    }

    /// Closes every tab but `id`.
    pub fn close_others(self, id: u64) {
        let others: Vec<Page> = self
            .pages
            .with_untracked(|pages| pages.iter().filter(|page| page.id != id).cloned().collect());
        self.task(async move {
            self.activate(id);
            for page in others {
                if self.may_close(&page).await {
                    self.drop_page(page.id);
                }
            }
        });
    }

    /// Closes the tabs of `projects`, once every one's unsaved edits are
    /// settled. False when the user kept one: none is closed then.
    pub async fn close_projects(self, projects: &[PathBuf]) -> bool {
        let pages: Vec<Page> = self.pages.with_untracked(|pages| {
            pages
                .iter()
                .filter(|page| {
                    page.project
                        .as_ref()
                        .is_some_and(|project| projects.contains(project))
                })
                .cloned()
                .collect()
        });
        for page in &pages {
            if !self.may_close(page).await {
                return false;
            }
        }
        for page in pages {
            self.drop_page(page.id);
        }
        true
    }

    /// Forgets `project` and closes its tab.
    pub fn remove_project(self, project: PathBuf) {
        let page = self.pages.with_untracked(|pages| {
            pages
                .iter()
                .find(|page| page.project.as_ref() == Some(&project))
                .cloned()
        });
        self.task(async move {
            if let Some(page) = page {
                if !self.may_close(&page).await {
                    return;
                }
                self.drop_page(page.id);
            }
            self.update_store(|store| store.forget(&project));
        });
    }

    /// Shows the tab after (or before) the one that shows, wrapping around.
    pub fn step_tab(self, forward: bool) {
        let active = self.active.get_untracked();
        let next = self.pages.with_untracked(|pages| {
            let at = pages.iter().position(|page| page.id == active)?;
            let next = if forward {
                (at + 1) % pages.len()
            } else {
                (at + pages.len() - 1) % pages.len()
            };
            Some(pages[next].id)
        });
        if let Some(next) = next {
            self.activate(next);
        }
    }

    /// Shows the tab at `index`; the last one when there are fewer.
    pub fn go_to_tab(self, index: usize) {
        let id = self
            .pages
            .with_untracked(|pages| pages.get(index).or(pages.last()).map(|page| page.id));
        if let Some(id) = id {
            self.activate(id);
        }
    }

    /// Moves the tab `id` to `index`.
    pub fn move_tab(self, id: u64, index: usize) {
        self.pages.update(|pages| {
            if let Some(at) = pages.iter().position(|page| page.id == id) {
                let page = pages.remove(at);
                pages.insert(index.min(pages.len()), page);
            }
        });
    }

    /// Keeps the order tabs were dragged into.
    pub fn tabs_moved(self) {
        self.remember_tabs();
    }

    /// Looks for repositories under the home folder, off the engine's
    /// thread. What was found last time shows until the new list comes.
    pub fn scan(self) {
        let Some(home) = self.home.with(|home| home.clone()) else {
            self.found.set(Some(Vec::new()));
            return;
        };
        self.task(async move {
            let found = blocking(move || discover_home(&home))
                .await
                .expect("background work panicked");
            self.found.set(Some(found));
        });
    }

    /// Uses the light or dark theme, or follows the system, and remembers
    /// the choice.
    pub fn set_appearance(self, appearance: Appearance) {
        self.appearance.set(appearance);
        set_color_scheme(match appearance {
            Appearance::System => nsh_core::element::Appearance::System,
            Appearance::Light => nsh_core::element::Appearance::Light,
            Appearance::Dark => nsh_core::element::Appearance::Dark,
        });
        self.update_store(|store| store.appearance = appearance);
    }

    pub fn toggle_line_age(self) {
        let on = !self.line_age.get_untracked();
        self.line_age.set(on);
        self.update_store(|store| store.line_age = on);
    }

    pub fn toggle_soft_wrap(self) {
        let wrap = !self.soft_wrap.get_untracked();
        self.soft_wrap.set(wrap);
        self.update_store(|store| store.soft_wrap = wrap);
    }

    /// Shows `project` on its Machines tab, with machine `id` picked and
    /// `repo` selected: what a New Tab badge points at.
    pub fn open_machines(self, project: PathBuf, id: String, repo: PathBuf) {
        self.open(project);
        let Some(ws) = self.current() else {
            return;
        };
        // Before its repositories are read, the selection waits for them.
        ws.set_active_repo(repo);
        ws.machines.picked.set(Some(id));
        super::machines::close_inspect(ws);
        ws.set_tab(super::state::Tab::Machines);
    }

    /// Whether `project` has a tab.
    pub fn is_open(self, project: &Path) -> bool {
        self.pages.with(|pages| {
            pages
                .iter()
                .any(|page| page.project.as_deref() == Some(project))
        })
    }
}
