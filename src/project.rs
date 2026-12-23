//! A project that is only on another machine, reached over ssh: there is
//! no folder of it here. It is kept among the other projects as an address
//! written like a path, `machine:mac//Users/me/app` or
//! `machine:pc/D:\dev\app`: the machine's id, then the folder as that
//! machine names it. A project's folder here is always a full path, which
//! never reads as one.

use std::path::{Path, PathBuf};

use crate::app::matches_filter;
use crate::machine::Machine;

const SCHEME: &str = "machine:";

/// Where a project that is only on another machine is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteProject {
    /// The machine's id.
    pub machine: String,
    /// The folder there, as the machine names it.
    pub path: String,
}

impl RemoteProject {
    pub fn new(machine: &str, path: &str) -> Self {
        Self {
            machine: machine.to_string(),
            path: path.to_string(),
        }
    }

    /// The project `address` is of; none when it is a folder here.
    pub fn parse(address: &Path) -> Option<Self> {
        split(address).map(|(machine, path)| Self::new(machine, path))
    }

    /// How the project is written among the others.
    pub fn address(&self) -> PathBuf {
        PathBuf::from(format!("{SCHEME}{}/{}", self.machine, self.path))
    }
}

/// The machine's id and the folder on it that `address` names; none when
/// it is a folder here.
pub fn split(address: &Path) -> Option<(&str, &str)> {
    address.to_str()?.strip_prefix(SCHEME)?.split_once('/')
}

/// Whether `project` is only on another machine.
pub fn is_remote(project: &Path) -> bool {
    split(project).is_some()
}

/// Whether the repository at `repo` is one of `project`'s: in its folder
/// here, or itself for a project on another machine, which is one
/// repository.
pub fn holds(project: &Path, repo: &Path) -> bool {
    if is_remote(project) {
        repo == project
    } else {
        repo.starts_with(project)
    }
}

/// `path` on `machine` with its home folder written as `~`.
pub fn short_path(machine: Option<&Machine>, path: &str) -> String {
    let home = machine
        .and_then(|machine| machine.home.as_deref())
        .map(|home| home.trim_end_matches(['/', '\\']))
        .filter(|home| !home.is_empty());
    match home.and_then(|home| path.strip_prefix(home)) {
        Some("") => "~".to_string(),
        Some(rest) if rest.starts_with(['/', '\\']) => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// Whether `project` holds what was typed into a filter, in any case: its
/// folder's path, or the name of the machine it is on.
pub fn matches(project: &Path, machines: &[Machine], query: &str) -> bool {
    let Some((id, path)) = split(project) else {
        return matches_filter(project, query);
    };
    matches_filter(Path::new(path), query)
        || machines
            .iter()
            .any(|machine| machine.id == id && matches_filter(Path::new(&machine.name), query))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::display_name;

    #[test]
    fn a_project_on_another_machine_is_written_as_an_address_and_read_back() {
        for (machine, path, name) in [
            ("mac", "/Users/me/app", "app"),
            ("pc", r"D:\dev\app", "app"),
            ("box-2", "/srv/a b/é:x", "é:x"),
        ] {
            let project = RemoteProject::new(machine, path);
            let address = project.address();
            assert_eq!(RemoteProject::parse(&address), Some(project));
            assert_eq!(display_name(&address), name);
        }
        for here in ["/Users/me/app", r"C:\dev\app", "/home/me/machine:mac/x"] {
            assert!(!is_remote(Path::new(here)));
        }
    }

    #[test]
    fn a_folder_holds_its_repositories_and_an_address_only_itself() {
        let here = Path::new("/dev/app");
        assert!(holds(here, Path::new("/dev/app/lib")));
        assert!(!holds(here, Path::new("/dev/other")));
        let there = RemoteProject::new("mac", "/dev/app").address();
        assert!(holds(&there, &there));
        let inside = RemoteProject::new("mac", "/dev/app/lib").address();
        assert!(!holds(&there, &inside));
    }

    #[test]
    fn a_path_there_is_short_and_found_by_its_machines_name() {
        let mut mac = Machine::new("Mac", "me@mac", &[]);
        mac.home = Some("/Users/me".into());
        assert_eq!(short_path(Some(&mac), "/Users/me/dev/app"), "~/dev/app");
        assert_eq!(short_path(Some(&mac), "/Users/me"), "~");
        assert_eq!(short_path(Some(&mac), "/Users/mel/app"), "/Users/mel/app");
        assert_eq!(short_path(None, "/x"), "/x");
        mac.home = Some(r"C:\Users\me".into());
        assert_eq!(short_path(Some(&mac), r"C:\Users\me\app"), r"~\app");

        let project = RemoteProject::new("mac", "/srv/app").address();
        let machines = [mac];
        assert!(matches(&project, &machines, "SRV"));
        assert!(matches(&project, &machines, "mac"));
        // Not the way it is written.
        assert!(!matches(&project, &machines, "machine:"));
    }
}
