//! The repositories on the user's other machines, for the New Tab page to
//! add as projects: read over ssh once the user picks a machine there,
//! never before. One that is a copy of a project added already is told
//! apart, so that it opens as that project on its machine, not as another
//! project.

use std::path::{Path, PathBuf};

use nsh_core::prelude::*;

use super::machines::{machine_of, note_reach};
use super::shell::Shell;
use crate::app::display_name;
use crate::machine::remote::{self, Identity, Probe, RemoteRepo};
use crate::machine::{self, ErrorKind, Machine, MachineError};
use crate::project::{self, RemoteProject};

/// A repository found on a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub repo: RemoteRepo,
    /// The project added already it is a copy of, and which of that
    /// project's repositories.
    pub copy_of: Option<(PathBuf, PathBuf)>,
}

/// What looking through a machine found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listed {
    pub offers: Vec<Offer>,
    /// The folders looked through, as the machine names them.
    pub searched: Vec<String>,
}

/// How far looking through a machine has got.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub reading: bool,
    /// What was found last, which shows while it is read again.
    pub listed: Option<Listed>,
    /// Why the last look failed.
    pub error: Option<MachineError>,
}

/// A repository of a project added already.
struct Known {
    project: PathBuf,
    repo: PathBuf,
    identity: Identity,
}

/// The repositories of the projects added, and what tells their copies.
/// Blocking: run on a background thread.
fn identities(projects: Vec<PathBuf>, remotes: Vec<(PathBuf, Identity)>) -> Vec<Known> {
    let here = projects.into_iter().flat_map(|project| {
        crate::discover::discover(&project)
            .into_iter()
            .filter_map(|repo| {
                let identity = remote::identity(&repo).ok()?;
                Some(Known {
                    project: project.clone(),
                    repo,
                    identity,
                })
            })
            .collect::<Vec<_>>()
    });
    let there = remotes.into_iter().map(|(address, identity)| Known {
        project: address.clone(),
        repo: address,
        identity,
    });
    here.chain(there).collect()
}

/// The project among `known` that `repo` is a copy of.
fn copy_of(repo: &RemoteRepo, known: &[Known]) -> Option<(PathBuf, PathBuf)> {
    let identity = Identity::of(repo);
    known
        .iter()
        .find(|known| known.identity.same_project(&identity))
        .map(|known| (known.project.clone(), known.repo.clone()))
}

/// `found` as offered, by name. A linked worktree is left out: it is
/// listed with its repository's worktrees.
fn offers(found: Vec<RemoteRepo>, known: &[Known]) -> Vec<Offer> {
    let mut offers: Vec<Offer> = found
        .into_iter()
        .filter(|repo| !repo.linked)
        .map(|repo| Offer {
            copy_of: copy_of(&repo, known),
            repo,
        })
        .collect();
    offers.sort_by_cached_key(|offer| {
        (
            display_name(Path::new(&offer.repo.path)).to_lowercase(),
            offer.repo.path.clone(),
        )
    });
    offers
}

/// The projects added, as [`identities`] takes them.
fn added(shell: Shell) -> (Vec<PathBuf>, Vec<(PathBuf, Identity)>) {
    shell.read_store(|store| {
        let (there, here): (Vec<PathBuf>, Vec<PathBuf>) = store
            .projects
            .iter()
            .cloned()
            .partition(|project| project::is_remote(project));
        let there = there
            .into_iter()
            .filter_map(|address| {
                let identity = store.remote_identity.get(&address)?.clone();
                Some((address, identity))
            })
            .collect();
        (here, there)
    })
}

/// Connects to `machine` if its git is not known yet, then looks through
/// it, reading the projects here meanwhile.
fn read(
    mut machine: Machine,
    projects: Vec<PathBuf>,
    remotes: Vec<(PathBuf, Identity)>,
    force: bool,
) -> (Option<Probe>, machine::Result<Listed>) {
    std::thread::scope(|scope| {
        let known = scope.spawn(move || identities(projects, remotes));
        let mut learned = None;
        if machine.git.is_none() {
            match remote::connect(&machine) {
                Ok(probe) => {
                    machine.learn(&probe);
                    learned = Some(probe);
                }
                Err(err) => return (None, Err(err)),
            }
            if machine.git.is_none() {
                return (learned, Err(super::machines::git_missing()));
            }
        }
        let found = match remote::find_repos_cached(&machine, force) {
            Ok(found) => found,
            Err(err) => return (learned, Err(err)),
        };
        let known = known.join().unwrap_or_default();
        (
            learned,
            Ok(Listed {
                offers: offers(found.repos, &known),
                searched: found.searched,
            }),
        )
    })
}

/// Looks through machine `id` for repositories; again, though it was a
/// moment ago, when `force`.
pub fn list(shell: Shell, id: &str, force: bool) {
    let Some(asked) = machine_of(shell, id) else {
        return;
    };
    let reading = shell
        .listings
        .with_untracked(|all| all.get(id).is_some_and(|listing| listing.reading));
    if reading {
        return;
    }
    shell.listings.update(|all| {
        let listing = all.entry(id.to_string()).or_default();
        listing.reading = true;
        listing.error = None;
    });
    let (projects, remotes) = added(shell);
    let id = id.to_string();
    shell.task(async move {
        let machine = asked.clone();
        let (learned, result) = blocking(move || read(machine, projects, remotes, force))
            .await
            .expect("background work panicked");
        // Removed or edited meanwhile: the page asks it as it is now.
        if machine_of(shell, &id)
            .is_none_or(|now| now.target != asked.target || now.roots != asked.roots)
        {
            shell.listings.update(|all| {
                all.remove(&id);
            });
            return;
        }
        let err = result.as_ref().err().cloned();
        note_reach(shell, &id, err.as_ref());
        let answered = err
            .as_ref()
            .is_none_or(|err| err.kind != ErrorKind::Offline);
        shell.update_store(|store| {
            if let Some(probe) = &learned
                && let Some(machine) = store.machine_mut(&id)
            {
                machine.learn(probe);
            }
            if answered {
                store.saw_machine(&id, machine::now());
            }
        });
        shell.listings.update(|all| {
            let listing = all.entry(id).or_default();
            listing.reading = false;
            listing.error = err;
            if let Ok(listed) = result {
                listing.listed = Some(listed);
            }
        });
    });
}

/// Asks machine `id` again with `git` as its git.
pub fn list_with_git(shell: Shell, id: &str, git: String) {
    shell.update_store(|store| {
        if let Some(machine) = store.machine_mut(id) {
            machine.git = Some(git).filter(|git| !git.is_empty());
        }
    });
    list(shell, id, true);
}

/// Opens `offer` on machine `id`: as the project it is a copy of, showing
/// that machine's copy, else as a project of its own, added.
pub fn open(shell: Shell, id: &str, offer: Offer) {
    let path = offer.repo.path.clone();
    match offer.copy_of {
        Some((project, repo)) => shell.open_copy(project, repo, id, path),
        None => {
            let project = RemoteProject::new(id, &path);
            shell.open_remote(&project, Identity::of(&offer.repo));
        }
    }
}

/// Opens the repository the user chose by its folder on machine `id`, as
/// [`open`] does one listed.
pub fn open_chosen(shell: Shell, id: String, repo: RemoteRepo) {
    let (projects, remotes) = added(shell);
    shell.task(async move {
        let asked = repo.clone();
        let copy_of = blocking(move || copy_of(&asked, &identities(projects, remotes)))
            .await
            .expect("background work panicked");
        let Some(machine) = machine_of(shell, &id) else {
            return;
        };
        let said = copy_of.as_ref().map(|(project, _)| {
            format!(
                "{} is one of your projects: this is its copy on {}",
                display_name(project),
                machine.name
            )
        });
        // The project itself, opened again, needs no words.
        let itself = RemoteProject::new(&id, &repo.path).address();
        let said = said.filter(|_| copy_of.as_ref().is_some_and(|(of, _)| *of != itself));
        open(shell, &id, Offer { repo, copy_of });
        if let Some(said) = said {
            shell.toast(said);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(path: &str, url: &str, root: &str) -> RemoteRepo {
        RemoteRepo {
            path: path.into(),
            urls: vec![url.to_string()]
                .into_iter()
                .filter(|url| !url.is_empty())
                .collect(),
            roots: vec![root.into()],
            linked: false,
        }
    }

    #[test]
    fn a_copy_of_a_project_added_is_told_from_forks_and_others() {
        let known = [Known {
            project: "/dev".into(),
            repo: "/dev/app".into(),
            identity: Identity {
                urls: vec!["github.com/me/app".into()],
                roots: vec!["r1".into()],
            },
        }];
        let mut worktree = found("/u/wt", "", "r9");
        worktree.linked = true;
        let offers = offers(
            vec![
                found("/u/Zed", "https://github.com/me/zed", "r2"),
                worktree,
                // Begun from the same commit, with a remote of its own.
                found("/u/fork", "git@github.com:you/app.git", "r1"),
                found("/u/app", "git@github.com:me/app.git", "r1"),
                // Never published: its first commit tells.
                found("/u/bare", "", "r1"),
            ],
            &known,
        );
        let listed: Vec<(&str, bool)> = offers
            .iter()
            .map(|offer| (offer.repo.path.as_str(), offer.copy_of.is_some()))
            .collect();
        assert_eq!(
            listed,
            [
                ("/u/app", true),
                ("/u/bare", true),
                ("/u/fork", false),
                ("/u/Zed", false)
            ]
        );
        assert_eq!(
            offers[0].copy_of,
            Some(("/dev".into(), PathBuf::from("/dev/app")))
        );
    }
}
