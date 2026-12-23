//! Remembered projects, kept as JSON in the OS config directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::machine::Machine;
use crate::machine::remote::Identity;
use crate::project::{self, RemoteProject};

/// Which theme the app uses.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// Light or dark, following the system as it changes.
    #[default]
    System,
    Light,
    Dark,
}

/// What a machine's copy of a repository had waiting when last read, kept
/// so the New Tab page can say so without asking the machine, also after
/// a restart. Only copies with commits waiting are kept.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Waiting {
    /// Commits the copy has that the repository here lacks.
    pub incoming: u32,
    /// The copy's uncommitted files.
    pub changed: u32,
    /// When it was read, in Unix seconds.
    pub at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Store {
    /// The projects added: folders here, and those only on another machine
    /// by their address ([`RemoteProject`]).
    pub projects: Vec<PathBuf>,
    pub last_project: Option<PathBuf>,
    /// The projects open in tabs, in the order of the tabs.
    pub open_tabs: Vec<PathBuf>,
    /// Long lines wrap instead of scrolling sideways.
    pub soft_wrap: bool,
    /// The terminal panel was open when the app last ran.
    pub terminal_open: bool,
    pub terminal_height: f32,
    pub appearance: Appearance,
    /// Each project's selected repository, for a project of several.
    pub selected_repo: HashMap<PathBuf, PathBuf>,
    /// The open file's gutter marks each line's age.
    pub line_age: bool,
    /// Each project's Stats time range, as `Span::key` writes it.
    pub stats_span: HashMap<PathBuf, String>,
    /// The other machines the user added, in the order they were added.
    pub machines: Vec<Machine>,
    /// When each machine (by id) last answered, in Unix seconds.
    pub machine_seen: HashMap<String, i64>,
    /// Where each machine (by id) has its copies of each repository here
    /// (by path), as found there, so reopening needs no new search.
    pub machine_repos: HashMap<String, HashMap<PathBuf, Vec<String>>>,
    /// The copy of each repository here (by path) the user chose on each
    /// machine (by id): it is the one shown, whatever a search finds.
    pub machine_chosen: HashMap<String, HashMap<PathBuf, String>>,
    /// What each machine (by id) had waiting for each repository here (by
    /// path), as last read.
    pub machine_waiting: HashMap<String, HashMap<PathBuf, Waiting>>,
    /// What tells the copies of each project that is only on another
    /// machine (by address) from other repositories: there is no copy here
    /// to ask.
    pub remote_identity: HashMap<PathBuf, Identity>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            last_project: None,
            open_tabs: Vec::new(),
            soft_wrap: true,
            terminal_open: false,
            terminal_height: 260.,
            appearance: Appearance::System,
            selected_repo: HashMap::new(),
            line_age: false,
            stats_span: HashMap::new(),
            machines: Vec::new(),
            machine_seen: HashMap::new(),
            machine_repos: HashMap::new(),
            machine_chosen: HashMap::new(),
            machine_waiting: HashMap::new(),
            remote_identity: HashMap::new(),
        }
    }
}

impl Store {
    /// `REVDELTA_CONFIG_DIR` overrides the OS config directory, so a test
    /// run does not touch the real project list.
    pub fn default_path() -> Option<PathBuf> {
        let dir = match std::env::var_os("REVDELTA_CONFIG_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => dirs::config_dir()?.join("RevDelta"),
        };
        Some(dir.join("projects.json"))
    }

    /// A missing or unreadable file is an empty store, never an error: the
    /// app must always start. A file there but unreadable is kept beside it
    /// ([`Store::backup_path`]) before the empty store is saved over it.
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read(path) else {
            return Self::default();
        };
        match serde_json::from_slice(&text) {
            Ok(store) => store,
            Err(_) => {
                let _ = std::fs::write(Self::backup_path(path), &text);
                Self::default()
            }
        }
    }

    /// Where a store file that could not be read is kept.
    pub fn backup_path(path: &Path) -> PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".bad");
        path.with_file_name(name)
    }

    /// Writes the store beside `path`, then moves it over the old file: an
    /// app ended mid-write leaves the old file whole, never half a new one.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".tmp");
        let written = path.with_file_name(name);
        std::fs::write(&written, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&written, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&written);
        })
    }

    /// Adds `project` if new and marks it as the one to reopen.
    pub fn remember(&mut self, project: &Path) {
        if !self.projects.iter().any(|known| known == project) {
            self.projects.push(project.to_path_buf());
        }
        self.last_project = Some(project.to_path_buf());
    }

    /// Adds a project that is only on another machine, whose copies
    /// `identity` tells, and returns its address.
    pub fn remember_remote(&mut self, project: &RemoteProject, identity: Identity) -> PathBuf {
        let address = project.address();
        self.remember(&address);
        self.remote_identity.insert(address.clone(), identity);
        address
    }

    /// The projects that are only on machine `id`.
    pub fn projects_on(&self, id: &str) -> Vec<PathBuf> {
        self.projects
            .iter()
            .filter(|project| project::split(project).is_some_and(|(on, _)| on == id))
            .cloned()
            .collect()
    }

    /// Forgets the projects on machines that are no longer added: nothing
    /// says how to reach them.
    pub fn drop_unreachable(&mut self) {
        let lost: Vec<PathBuf> = self
            .projects
            .iter()
            .chain(&self.open_tabs)
            .chain(&self.last_project)
            .filter(|project| {
                project::split(project).is_some_and(|(id, _)| self.machine(id).is_none())
            })
            .cloned()
            .collect();
        for project in lost {
            self.forget(&project);
        }
    }

    pub fn forget(&mut self, project: &Path) {
        self.projects.retain(|known| known != project);
        self.open_tabs.retain(|open| open != project);
        self.selected_repo.remove(project);
        self.stats_span.remove(project);
        self.remote_identity.remove(project);
        for copies in self.machine_repos.values_mut() {
            copies.retain(|repo, _| !project::holds(project, repo));
        }
        for chosen in self.machine_chosen.values_mut() {
            chosen.retain(|repo, _| !project::holds(project, repo));
        }
        self.machine_chosen.retain(|_, chosen| !chosen.is_empty());
        for waiting in self.machine_waiting.values_mut() {
            waiting.retain(|repo, _| !project::holds(project, repo));
        }
        self.machine_waiting
            .retain(|_, waiting| !waiting.is_empty());
        if self.last_project.as_deref() == Some(project) {
            self.last_project = None;
        }
    }

    /// The machine with id `id`.
    pub fn machine(&self, id: &str) -> Option<&Machine> {
        self.machines.iter().find(|machine| machine.id == id)
    }

    pub fn machine_mut(&mut self, id: &str) -> Option<&mut Machine> {
        self.machines.iter_mut().find(|machine| machine.id == id)
    }

    /// Adds a machine called `name`, reached at `target`, with an id of
    /// its own, and returns it.
    pub fn add_machine(&mut self, name: &str, target: &str) -> &mut Machine {
        let machine = Machine::new(name, target, &self.machines);
        self.machines.push(machine);
        self.machines.last_mut().expect("just added")
    }

    /// Forgets machine `id`, what was learned of it and the projects that
    /// are only on it. Its fetched refs stay in each repository until
    /// `machine::fetch::remove_refs`.
    pub fn remove_machine(&mut self, id: &str) {
        for project in self.projects_on(id) {
            self.forget(&project);
        }
        self.machines.retain(|machine| machine.id != id);
        self.machine_seen.remove(id);
        self.machine_repos.remove(id);
        self.machine_chosen.remove(id);
        self.machine_waiting.remove(id);
    }

    /// Notes that machine `id` answered at `at` (Unix seconds).
    pub fn saw_machine(&mut self, id: &str, at: i64) {
        self.machine_seen.insert(id.to_string(), at);
    }

    /// Where machine `id` has its copies of the repository at `repo`: the
    /// one the user chose first, then those last found; `None` when none
    /// was chosen and it was never looked for there.
    pub fn machine_copies(&self, id: &str, repo: &Path) -> Option<Vec<String>> {
        let found = self
            .machine_repos
            .get(id)
            .and_then(|copies| copies.get(repo));
        let chosen = self.chosen_copy(id, repo);
        if found.is_none() && chosen.is_none() {
            return None;
        }
        let mut copies: Vec<String> = chosen.map(str::to_string).into_iter().collect();
        for copy in found.into_iter().flatten() {
            if !copies.contains(copy) {
                copies.push(copy.clone());
            }
        }
        Some(copies)
    }

    /// The copy of the repository at `repo` the user chose on machine `id`:
    /// for a project added from that machine, the folder it was added at
    /// until another is chosen.
    pub fn chosen_copy<'a>(&'a self, id: &str, repo: &'a Path) -> Option<&'a str> {
        self.machine_chosen
            .get(id)
            .and_then(|chosen| chosen.get(repo))
            .map(String::as_str)
            .or_else(|| {
                project::split(repo)
                    .filter(|(on, _)| *on == id)
                    .map(|(_, path)| path)
            })
    }

    /// Remembers `copy` as the one the user chose on machine `id` for the
    /// repository at `repo`; `None` forgets the choice.
    pub fn set_chosen_copy(&mut self, id: &str, repo: &Path, copy: Option<String>) {
        match copy {
            Some(copy) => {
                self.machine_chosen
                    .entry(id.to_string())
                    .or_default()
                    .insert(repo.to_path_buf(), copy);
            }
            None => {
                if let Some(all) = self.machine_chosen.get_mut(id) {
                    all.remove(repo);
                    if all.is_empty() {
                        self.machine_chosen.remove(id);
                    }
                }
            }
        }
    }

    /// Forgets the copies found on machine `id`, for every repository (its
    /// search folders changed); those the user chose stay.
    pub fn forget_found_copies(&mut self, id: &str) {
        self.machine_repos.remove(id);
    }

    /// Remembers where machine `id` has its copies of the repository at
    /// `repo` (none found is remembered too). A project added from that
    /// machine whose folder is not among them has moved to the first.
    pub fn set_machine_copies(&mut self, id: &str, repo: &Path, paths: Vec<String>) {
        let known = self
            .machine_chosen
            .get(id)
            .is_some_and(|chosen| chosen.contains_key(repo));
        if !known
            && project::is_remote(repo)
            && let Some(home) = self.chosen_copy(id, repo)
            && let Some(first) = paths.first().cloned()
            && !paths.iter().any(|path| path == home)
        {
            self.set_chosen_copy(id, repo, Some(first));
        }
        self.machine_repos
            .entry(id.to_string())
            .or_default()
            .insert(repo.to_path_buf(), paths);
    }

    /// Remembers what machine `id` has waiting for the repository at
    /// `repo`; nothing waiting (no commits) forgets it.
    pub fn set_machine_waiting(&mut self, id: &str, repo: &Path, waiting: Option<Waiting>) {
        match waiting.filter(|waiting| waiting.incoming > 0) {
            Some(waiting) => {
                self.machine_waiting
                    .entry(id.to_string())
                    .or_default()
                    .insert(repo.to_path_buf(), waiting);
            }
            None => {
                if let Some(all) = self.machine_waiting.get_mut(id) {
                    all.remove(repo);
                    if all.is_empty() {
                        self.machine_waiting.remove(id);
                    }
                }
            }
        }
    }

    /// The tabs to open on launch: the ones left open, or the last project
    /// for a file from before there were tabs.
    pub fn tabs_to_restore(&self) -> Vec<PathBuf> {
        if self.open_tabs.is_empty() {
            self.last_project.iter().cloned().collect()
        } else {
            self.open_tabs.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_file_is_kept_aside_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let mut store = Store::default();
        store.remember(Path::new("/a"));
        store.save(&path).unwrap();
        // Saving again replaces the file whole, and leaves nothing beside it.
        store.remember(Path::new("/b"));
        store.save(&path).unwrap();
        assert_eq!(Store::load(&path), store);
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["projects.json"]);

        // Cut short, as an app ended mid-write would have left it.
        let whole = std::fs::read_to_string(&path).unwrap();
        let cut = &whole[..whole.len() / 2];
        std::fs::write(&path, cut).unwrap();
        assert_eq!(Store::load(&path), Store::default());
        Store::default().save(&path).unwrap();
        assert_eq!(
            std::fs::read_to_string(Store::backup_path(&path)).unwrap(),
            cut
        );
    }

    #[test]
    fn round_trips_and_tolerates_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("projects.json");
        assert_eq!(Store::load(&path), Store::default());

        let mut store = Store::default();
        store.remember(Path::new("/a"));
        store.remember(Path::new("/b"));
        store.remember(Path::new("/a"));
        store.appearance = Appearance::Dark;
        assert_eq!(store.projects.len(), 2);
        store.save(&path).unwrap();
        assert_eq!(Store::load(&path), store);

        store
            .stats_span
            .insert(PathBuf::from("/a"), "2026-11-01..2026-11-20".into());
        store.save(&path).unwrap();
        assert_eq!(Store::load(&path), store);

        store.forget(Path::new("/a"));
        assert!(store.stats_span.is_empty());
        assert_eq!(store.projects, [PathBuf::from("/b")]);
        assert_eq!(store.last_project, None);
    }

    #[test]
    fn tabs_come_back_or_fall_back_to_the_last_project() {
        // A file from before there were tabs.
        let mut store: Store =
            serde_json::from_str(r#"{"projects": ["/a", "/b"], "last_project": "/b"}"#).unwrap();
        assert_eq!(store.tabs_to_restore(), [PathBuf::from("/b")]);

        store.open_tabs = vec![PathBuf::from("/b"), PathBuf::from("/a")];
        assert_eq!(store.tabs_to_restore(), store.open_tabs);

        store.forget(Path::new("/b"));
        assert_eq!(store.open_tabs, [PathBuf::from("/a")]);
        assert_eq!(Store::default().tabs_to_restore(), [] as [PathBuf; 0]);
    }

    #[test]
    fn appearance_reads_as_a_word() {
        let store: Store = serde_json::from_str(r#"{"appearance": "light"}"#).unwrap();
        assert_eq!(store.appearance, Appearance::Light);
        // Older files without the field follow the system.
        let store: Store = serde_json::from_str("{}").unwrap();
        assert_eq!(store.appearance, Appearance::System);
    }

    #[test]
    fn machines_round_trip_and_go_with_what_was_learned_of_them() {
        // Older files have no machines.
        let mut store: Store = serde_json::from_str(r#"{"projects": ["/p"]}"#).unwrap();
        assert!(store.machines.is_empty() && store.machine_repos.is_empty());

        let mac = store.add_machine("Mac", "me@mac").id.clone();
        let other = store.add_machine("Mac", "me@other-mac").id.clone();
        assert_eq!((mac.as_str(), other.as_str()), ("mac", "mac-2"));
        store.machine_mut(&mac).unwrap().os = Some(crate::machine::RemoteOs::Unix);
        store.saw_machine(&mac, 1_797_496_200);
        store.set_machine_copies(&mac, Path::new("/p/app"), vec!["/Users/me/app".into()]);
        store.set_machine_copies(&other, Path::new("/q/lib"), Vec::new());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        store.save(&path).unwrap();
        let back = Store::load(&path);
        assert_eq!(back, store);
        assert_eq!(
            back.machine_copies(&mac, Path::new("/p/app")),
            Some(vec!["/Users/me/app".to_string()])
        );
        assert_eq!(
            back.machine_copies(&other, Path::new("/q/lib")),
            Some(Vec::new())
        );
        assert_eq!(back.machine_copies(&mac, Path::new("/q/lib")), None);

        // A copy the user chose comes first, found or not, and stays when
        // the found ones are forgotten.
        store.set_chosen_copy(&mac, Path::new("/p/app"), Some("/Volumes/D/app".into()));
        store.set_chosen_copy(&mac, Path::new("/q/lib"), Some("/srv/lib".into()));
        assert_eq!(
            store.machine_copies(&mac, Path::new("/p/app")),
            Some(vec![
                "/Volumes/D/app".to_string(),
                "/Users/me/app".to_string()
            ])
        );
        store.forget_found_copies(&mac);
        assert_eq!(
            store.machine_copies(&mac, Path::new("/p/app")),
            Some(vec!["/Volumes/D/app".to_string()])
        );
        store.save(&path).unwrap();
        assert_eq!(Store::load(&path), store);
        store.set_chosen_copy(&mac, Path::new("/q/lib"), None);
        assert_eq!(store.chosen_copy(&mac, Path::new("/q/lib")), None);
        store.set_machine_copies(&mac, Path::new("/p/app"), vec!["/Users/me/app".into()]);

        let waiting = Waiting {
            incoming: 3,
            changed: 1,
            at: 1_797_496_200,
        };
        store.set_machine_waiting(&mac, Path::new("/p/app"), Some(waiting));
        store.set_machine_waiting(&other, Path::new("/q/lib"), Some(waiting));
        store.save(&path).unwrap();
        assert_eq!(Store::load(&path), store);
        // Nothing waiting is not kept.
        store.set_machine_waiting(
            &other,
            Path::new("/q/lib"),
            Some(Waiting {
                incoming: 0,
                ..waiting
            }),
        );
        assert!(!store.machine_waiting.contains_key(&other));
        store.set_machine_waiting(&other, Path::new("/q/lib"), Some(waiting));

        // Forgetting a project forgets where its repositories' copies are,
        // and what they had waiting.
        store.forget(Path::new("/p"));
        assert_eq!(store.machine_copies(&mac, Path::new("/p/app")), None);
        assert!(store.machine_chosen.is_empty());
        assert!(!store.machine_waiting.contains_key(&mac));
        store.remove_machine(&other);
        assert_eq!(store.machines.len(), 1);
        assert!(!store.machine_repos.contains_key(&other));
        assert!(store.machine_waiting.is_empty());
        store.remove_machine(&mac);
        assert!(store.machine_seen.is_empty() && store.machine(&mac).is_none());
    }

    #[test]
    fn projects_on_another_machine_go_with_it_and_follow_their_folder() {
        // Older files have none.
        let mut store: Store = serde_json::from_str(r#"{"projects": ["/p"]}"#).unwrap();
        let mac = store.add_machine("Mac", "me@mac").id.clone();
        let identity = Identity {
            urls: vec!["github.com/me/app".into()],
            roots: vec!["abc".into()],
        };
        let app = store.remember_remote(&RemoteProject::new(&mac, "/dev/app"), identity.clone());
        let inside = store.remember_remote(&RemoteProject::new(&mac, "/dev/app/lib"), identity);
        store.open_tabs = vec![PathBuf::from("/p"), app.clone()];
        let text = serde_json::to_string(&store).unwrap();
        assert_eq!(serde_json::from_str::<Store>(&text).unwrap(), store);

        // Its copy there is the folder it was added at, unasked.
        assert_eq!(store.chosen_copy(&mac, &app), Some("/dev/app"));
        assert_eq!(store.chosen_copy("pc", &app), None);
        store.set_machine_copies(&mac, &app, vec!["/old/app".into(), "/dev/app".into()]);
        assert_eq!(
            store.machine_copies(&mac, &app),
            Some(vec!["/dev/app".to_string(), "/old/app".to_string()])
        );
        // None found: it stays, to be chosen by hand.
        store.set_machine_copies(&mac, &app, Vec::new());
        assert_eq!(store.chosen_copy(&mac, &app), Some("/dev/app"));
        // Moved: it is followed.
        store.set_machine_copies(&mac, &app, vec!["/new/app".into()]);
        assert_eq!(store.chosen_copy(&mac, &app), Some("/new/app"));

        // Another project's address below it is not its own.
        store.set_chosen_copy(&mac, &inside, Some("/x".into()));
        store.forget(&app);
        assert_eq!(store.chosen_copy(&mac, &inside), Some("/x"));
        assert_eq!(store.projects_on(&mac), std::slice::from_ref(&inside));

        store.remove_machine(&mac);
        assert_eq!(store.projects, [PathBuf::from("/p")]);
        assert!(store.remote_identity.is_empty() && store.machine_chosen.is_empty());

        // A file naming a machine that is gone.
        store.projects.push(inside.clone());
        store.open_tabs = vec![inside];
        store.drop_unreachable();
        assert_eq!(store.projects, [PathBuf::from("/p")]);
        assert!(store.open_tabs.is_empty());
    }

    #[test]
    fn selected_repositories_round_trip_and_default_to_none() {
        let store: Store = serde_json::from_str(r#"{"projects": ["/p"]}"#).unwrap();
        assert!(store.selected_repo.is_empty());
        let mut store = store;
        store
            .selected_repo
            .insert(PathBuf::from("/p"), PathBuf::from("/p/beta"));
        let text = serde_json::to_string(&store).unwrap();
        let back: Store = serde_json::from_str(&text).unwrap();
        assert_eq!(
            back.selected_repo
                .get(Path::new("/p"))
                .map(PathBuf::as_path),
            Some(Path::new("/p/beta"))
        );
        store.forget(Path::new("/p"));
        assert!(store.selected_repo.is_empty());
    }
}
