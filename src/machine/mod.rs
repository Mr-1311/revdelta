//! Other machines the user reaches over SSH, and the copies of a repository
//! on them: what branch each copy is on, what it has uncommitted, which
//! commits it has that this machine lacks and the other way round.
//!
//! Nothing here contacts a machine on its own: [`discover`] only reads
//! `~/.ssh/config` and Tailscale's list of peers. Every call that does goes
//! through [`ssh`], which runs the system's `ssh` (`REVDELTA_SSH` names
//! another program) in batch mode, so a machine that would ask for a
//! password or a new host key fails with an error saying so instead:
//! [`access`] asks the user those in the app, once.
//!
//! A machine's git runs by the absolute path learned when connecting
//! ([`remote::connect`]), never through a login shell, whose profile could
//! print into git's output, and with the same environment and `-c` options
//! as git here (`crate::git::ENV`, `crate::git::CONFIG`).
//!
//! Commits of another machine's copy are fetched into this repository
//! under `refs/machines/<machine>/<copy>/` ([`fetch`]), where the History,
//! the branch lists and the Stats never see them, so the diff code that
//! reads this repository's commits reads theirs too.

pub mod access;
mod command;
pub mod discover;
pub mod fetch;
pub mod ops;
pub mod quote;
pub mod remote;
// The ssh shim is a POSIX `sh` script.
#[cfg(all(test, unix))]
mod shim_tests;
pub mod ssh;
#[cfg(all(test, unix))]
pub(crate) mod testing;

use std::fmt;

use serde::{Deserialize, Serialize};

/// Which kind of system a machine runs, which decides how commands are
/// written for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteOs {
    /// Linux, macOS, the BSDs: a POSIX `sh` is there.
    Unix,
    /// Windows, whose ssh server starts `cmd.exe` or PowerShell.
    Windows,
}

/// A machine the user added, as kept in the store.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Machine {
    /// Stable and unique among the machines: names its refs
    /// (`refs/machines/<id>/…`) and its entries in the store.
    pub id: String,
    /// What the user calls it.
    pub name: String,
    /// The ssh destination as the user typed it: `user@host`, a host, an
    /// alias from `~/.ssh/config`, or `ssh://user@host:port`.
    pub target: String,
    /// Learned on connecting.
    #[serde(default)]
    pub os: Option<RemoteOs>,
    /// What the system calls itself (`Darwin`, `Linux`, `Windows`),
    /// learned on connecting.
    #[serde(default)]
    pub system: Option<String>,
    /// The absolute path of the machine's git, learned on connecting.
    #[serde(default)]
    pub git: Option<String>,
    /// The machine's home folder, learned on connecting.
    #[serde(default)]
    pub home: Option<String>,
    /// Folders to look for repositories in; none means the home folder.
    #[serde(default)]
    pub roots: Vec<String>,
}

impl Machine {
    /// A new machine, with an id none of `existing` has.
    pub fn new(name: &str, target: &str, existing: &[Machine]) -> Self {
        Self {
            id: unique_id(name, existing),
            name: name.trim().to_string(),
            target: target.trim().to_string(),
            os: None,
            system: None,
            git: None,
            home: None,
            roots: Vec::new(),
        }
    }

    /// The machine's system, Unix until a connection says otherwise.
    pub fn os(&self) -> RemoteOs {
        self.os.unwrap_or(RemoteOs::Unix)
    }

    /// What its system is called, for people: `macOS`, `Linux`,
    /// `Windows`; none before it is connected.
    pub fn system_name(&self) -> Option<String> {
        if self.os == Some(RemoteOs::Windows) {
            return Some("Windows".to_string());
        }
        let system = self.system.as_deref()?;
        Some(match system {
            "Darwin" => "macOS".to_string(),
            "Linux" => "Linux".to_string(),
            other => other.to_string(),
        })
    }

    /// The folders looked in for repositories: the roots set, else home.
    pub fn search_roots(&self) -> Vec<String> {
        if !self.roots.is_empty() {
            return self.roots.clone();
        }
        self.home.iter().cloned().collect()
    }

    /// Fills in what a connection learned.
    pub fn learn(&mut self, probe: &remote::Probe) {
        self.os = Some(probe.os);
        self.system = Some(probe.system.clone()).filter(|system| !system.is_empty());
        self.git = probe.git.clone();
        self.home = Some(probe.home.clone()).filter(|home| !home.is_empty());
    }

    /// Joins a slash-separated relative path `rel` onto a folder `root` on
    /// this machine, using the separator its OS expects.
    pub fn join_path(&self, root: &str, rel: &str) -> String {
        let rel = rel.trim_matches(['/', '\\']);
        if rel.is_empty() {
            return root.to_string();
        }
        let sep = match self.os() {
            RemoteOs::Unix => '/',
            RemoteOs::Windows => '\\',
        };
        let root = root.trim_end_matches(['/', '\\']);
        let rel = if sep == '\\' {
            rel.replace('/', "\\")
        } else {
            rel.replace('\\', "/")
        };
        if root.is_empty() {
            format!("{sep}{rel}")
        } else {
            format!("{root}{sep}{rel}")
        }
    }
}

/// `name` as an id: lowercase letters, digits and dashes, unique among
/// `existing` (a number is added when it is taken). It is a ref name's
/// part, so it is kept to what git takes anywhere.
pub fn unique_id(name: &str, existing: &[Machine]) -> String {
    let mut slug = String::new();
    for ch in name.trim().chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let slug = if slug.is_empty() { "machine" } else { slug };
    let taken = |id: &str| existing.iter().any(|machine| machine.id == id);
    if !taken(slug) {
        return slug.to_string();
    }
    (2..)
        .map(|n| format!("{slug}-{n}"))
        .find(|id| !taken(id))
        .expect("some number is free")
}

/// A number that differs from one call to the next, for a file's name.
pub(crate) fn now_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos())
}

/// Why a call to a machine failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The machine could not be reached: off, asleep, no network, or no
    /// such host.
    Offline,
    /// The machine answered but did not let us in without a password.
    Auth,
    /// The machine's host key is unknown here, or changed. A new one is
    /// shown for the user to trust ([`access`]); a changed one is never
    /// accepted for them.
    HostKey,
    /// The machine has no git where we looked.
    GitMissing,
    /// The folder is gone, or is no repository any more: look again.
    NoRepository,
    /// The machine's git could not sign in to its own remote (a push).
    RemoteAuth,
    /// Anything else; the message says what.
    Other,
}

/// A failed call to a machine, with ssh's or git's own message for
/// display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineError {
    pub kind: ErrorKind,
    pub message: String,
}

impl MachineError {
    pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(crate) fn other(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Other, message)
    }
}

impl fmt::Display for MachineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MachineError {}

impl From<crate::git::GitError> for MachineError {
    fn from(err: crate::git::GitError) -> Self {
        Self::other(err.message)
    }
}

pub type Result<T> = std::result::Result<T, MachineError>;

/// Now, in Unix seconds: when a machine was last seen.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_slugs_and_unique() {
        let mut machines = Vec::new();
        for (name, id) in [
            ("MacBook Pro", "macbook-pro"),
            ("macbook pro", "macbook-pro-2"),
            ("  Ünïcode box!! ", "n-code-box"),
            ("***", "machine"),
            ("", "machine-2"),
            ("user@host.local", "user-host-local"),
        ] {
            let machine = Machine::new(name, "host", &machines);
            assert_eq!(machine.id, id, "{name}");
            machines.push(machine);
        }
    }

    #[test]
    fn a_machine_from_before_it_connected_reads() {
        let machine: Machine =
            serde_json::from_str(r#"{"id": "mac", "name": "Mac", "target": "me@mac"}"#).unwrap();
        assert_eq!(machine.os(), RemoteOs::Unix);
        assert!(machine.search_roots().is_empty());
        let text = serde_json::to_string(&Machine {
            os: Some(RemoteOs::Windows),
            ..machine
        })
        .unwrap();
        assert!(text.contains(r#""os":"windows""#), "{text}");
    }
}
