//! Remembered projects, kept as JSON in the OS config directory.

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
    /// Long lines wrap instead of scrolling sideways.
    pub soft_wrap: bool,
    /// The terminal panel was open when the app last ran.
    pub terminal_open: bool,
    pub terminal_height: f32,
    pub appearance: Appearance,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            last_project: None,
            soft_wrap: true,
            terminal_open: false,
            terminal_height: 260.,
            appearance: Appearance::System,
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
        if self.last_project.as_deref() == Some(project) {
            self.last_project = None;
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

        store.forget(Path::new("/a"));
        assert_eq!(store.projects, [PathBuf::from("/b")]);
        assert_eq!(store.last_project, None);
    }

    #[test]
    fn appearance_reads_as_a_word() {
        let store: Store = serde_json::from_str(r#"{"appearance": "light"}"#).unwrap();
        assert_eq!(store.appearance, Appearance::Light);
        // Older files without the field follow the system.
        let store: Store = serde_json::from_str("{}").unwrap();
        assert_eq!(store.appearance, Appearance::System);
    }
}
