//! Remembered projects, kept as JSON in the OS config directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Store {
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
    /// app must always start.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)
    }

    /// Adds `project` if new and marks it as the one to reopen.
    pub fn remember(&mut self, project: &Path) {
        if !self.projects.iter().any(|known| known == project) {
            self.projects.push(project.to_path_buf());
        }
        self.last_project = Some(project.to_path_buf());
    }

    pub fn forget(&mut self, project: &Path) {
        self.projects.retain(|known| known != project);
        self.open_tabs.retain(|open| open != project);
        self.selected_repo.remove(project);
        self.stats_span.remove(project);
        if self.last_project.as_deref() == Some(project) {
            self.last_project = None;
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
