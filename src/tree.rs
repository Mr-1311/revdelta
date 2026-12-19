//! The file browser's model: which folders are open and what they hold.
//! Folders are read only when opened, so a huge project costs nothing.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    path: PathBuf,
    name: String,
    is_dir: bool,
}

/// One visible line of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
    pub loading: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileTree {
    expanded: HashSet<PathBuf>,
    children: HashMap<PathBuf, Vec<Entry>>,
    loading: HashSet<PathBuf>,
}

impl FileTree {
    /// Starts over with only `root` open (local filesystem).
    pub fn reset(&mut self, root: &Path) {
        self.expanded.clear();
        self.children.clear();
        self.loading.clear();
        self.expand(root);
    }

    /// Starts over for a remote root whose entries will be supplied by
    /// [`set_children`].
    pub fn reset_remote(&mut self, root: &Path) {
        self.expanded.clear();
        self.children.clear();
        self.loading.clear();
        self.expanded.insert(root.to_path_buf());
        self.loading.insert(root.to_path_buf());
    }

    pub fn toggle(&mut self, dir: &Path) {
        if self.expanded.remove(dir) {
            self.children.remove(dir);
            self.loading.remove(dir);
        } else {
            self.expand(dir);
        }
    }

    /// Toggles a remote folder; returns `true` when it was just expanded and
    /// needs its children fetched over SSH.
    pub fn toggle_remote(&mut self, dir: &Path) -> bool {
        if self.expanded.remove(dir) {
            self.children.remove(dir);
            self.loading.remove(dir);
            false
        } else {
            self.expanded.insert(dir.to_path_buf());
            self.loading.insert(dir.to_path_buf());
            true
        }
    }

    /// Stores asynchronously fetched children for `dir` (only if still expanded).
    pub fn set_children(&mut self, dir: &Path, entries: Vec<(PathBuf, String, bool)>) {
        self.loading.remove(dir);
        if !self.expanded.contains(dir) {
            return;
        }
        self.children.insert(
            dir.to_path_buf(),
            entries
                .into_iter()
                .map(|(path, name, is_dir)| Entry { path, name, is_dir })
                .collect(),
        );
    }

    /// Stops showing a folder as loading after a failed remote read.
    pub fn finish_loading(&mut self, dir: &Path) {
        self.loading.remove(dir);
    }

    pub fn is_loading(&self, dir: &Path) -> bool {
        self.loading.contains(dir)
    }

    /// All currently expanded directories.
    pub fn expanded_dirs(&self) -> Vec<PathBuf> {
        self.expanded.iter().cloned().collect()
    }

    fn expand(&mut self, dir: &Path) {
        self.expanded.insert(dir.to_path_buf());
        self.children.insert(dir.to_path_buf(), read_dir(dir));
    }

    /// Re-reads every open folder, closing those that have disappeared.
    pub fn reload(&mut self) {
        self.expanded.retain(|dir| dir.is_dir());
        self.loading.clear();
        self.children = self
            .expanded
            .iter()
            .map(|dir| (dir.clone(), read_dir(dir)))
            .collect();
    }

    /// The visible lines under `root`, top to bottom.
    pub fn rows(&self, root: &Path) -> Vec<TreeRow> {
        let mut rows = Vec::new();
        self.push_rows(root, 0, &mut rows);
        rows
    }

    fn push_rows(&self, dir: &Path, depth: usize, rows: &mut Vec<TreeRow>) {
        let Some(entries) = self.children.get(dir) else {
            return;
        };
        for entry in entries {
            let expanded = entry.is_dir && self.expanded.contains(&entry.path);
            let loading = entry.is_dir && self.loading.contains(&entry.path);
            rows.push(TreeRow {
                path: entry.path.clone(),
                name: entry.name.clone(),
                depth,
                is_dir: entry.is_dir,
                expanded,
                loading,
            });
            if expanded {
                self.push_rows(&entry.path, depth + 1, rows);
            }
        }
    }
}

/// Folders first, then files, each by name. `.git` is never listed.
fn read_dir(dir: &Path) -> Vec<Entry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == ".DS_Store" {
                return None;
            }
            // Follows symlinks, so a linked folder can be opened like any other.
            let is_dir = entry.path().is_dir();
            Some(Entry {
                path: entry.path(),
                name,
                is_dir,
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    entries
}

/// Largest file the viewer will load.
pub const MAX_VIEW_BYTES: u64 = 2 * 1024 * 1024;

/// Reads a file for viewing, refusing what cannot be shown as text.
pub fn read_text(path: &Path) -> Result<String, String> {
    let size = std::fs::metadata(path)
        .map_err(|err| format!("Could not open file: {err}"))?
        .len();
    if size > MAX_VIEW_BYTES {
        return Err(format!(
            "File is too large to show ({:.1} MB).",
            size as f64 / (1024. * 1024.)
        ));
    }
    let bytes = std::fs::read(path).map_err(|err| format!("Could not open file: {err}"))?;
    String::from_utf8(bytes).map_err(|_| "Binary file; nothing to show.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(tree: &FileTree, root: &Path) -> Vec<String> {
        tree.rows(root)
            .iter()
            .map(|row| format!("{}{}", "  ".repeat(row.depth), row.name))
            .collect()
    }

    #[test]
    fn expands_lazily_sorts_and_hides_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("b.txt"), "").unwrap();
        std::fs::write(root.join("A.txt"), "").unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();

        let mut tree = FileTree::default();
        tree.reset(root);
        assert_eq!(names(&tree, root), ["src", "A.txt", "b.txt"]);

        tree.toggle(&root.join("src"));
        assert_eq!(
            names(&tree, root),
            ["src", "  deep", "  lib.rs", "A.txt", "b.txt"]
        );

        std::fs::write(root.join("src/new.rs"), "").unwrap();
        std::fs::remove_file(root.join("b.txt")).unwrap();
        tree.reload();
        assert_eq!(
            names(&tree, root),
            ["src", "  deep", "  lib.rs", "  new.rs", "A.txt"]
        );

        tree.toggle(&root.join("src"));
        assert_eq!(names(&tree, root), ["src", "A.txt"]);
    }

    #[test]
    fn read_text_refuses_binary() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("a.txt");
        let binary = dir.path().join("a.bin");
        std::fs::write(&text, "hello\n").unwrap();
        std::fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(read_text(&text).unwrap(), "hello\n");
        assert!(read_text(&binary).unwrap_err().contains("Binary"));
    }
}
