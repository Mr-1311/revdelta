//! Creating GitHub repositories through the GitHub CLI (`gh`), which owns
//! sign-in: RevDelta never sees a token. These calls reach the network;
//! never make them on the UI thread.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git::{self, GitError, Result};

/// Whether `gh` can be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cli {
    Missing,
    /// Installed but not signed in to github.com.
    SignedOut,
    Ready {
        login: String,
    },
}

/// `gh` from `PATH`, or where installers put it: apps opened from the Finder
/// do not get the shell's `PATH`.
fn gh_path() -> Option<PathBuf> {
    let from_path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    let extra = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/home/linuxbrew/.linuxbrew/bin",
        "/snap/bin",
    ]
    .map(PathBuf::from);
    let name = if cfg!(windows) { "gh.exe" } else { "gh" };
    from_path
        .into_iter()
        .chain(extra)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

fn gh(args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let path = gh_path().ok_or_else(|| GitError {
        message: "The GitHub CLI (gh) is not installed.".into(),
    })?;
    let mut cmd = Command::new(path);
    cmd.args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null());
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    let out = cmd.output().map_err(|err| GitError {
        message: format!("could not run gh: {err}"),
    })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(GitError {
            message: if stderr.is_empty() {
                "gh failed without saying why.".into()
            } else {
                stderr
            },
        })
    }
}

pub fn probe() -> Cli {
    if gh_path().is_none() {
        return Cli::Missing;
    }
    match gh(&["api", "user", "--jq", ".login"], None) {
        Ok(login) if !login.trim().is_empty() => Cli::Ready {
            login: login.trim().to_string(),
        },
        _ => Cli::SignedOut,
    }
}

/// The signed-in account, then the organizations it belongs to.
pub fn owners(login: &str) -> Vec<String> {
    let orgs = gh(&["api", "user/orgs", "--jq", ".[].login"], None).unwrap_or_default();
    std::iter::once(login.to_string())
        .chain(
            orgs.lines()
                .map(str::trim)
                .filter(|org| !org.is_empty())
                .map(String::from),
        )
        .collect()
}

pub fn gitignore_templates() -> Vec<String> {
    gh(&["api", "gitignore/templates", "--jq", ".[]"], None)
        .map(|out| out.lines().map(String::from).collect())
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct License {
    /// GitHub's key, e.g. `mit`.
    pub key: String,
    /// e.g. `MIT License`.
    pub name: String,
}

pub fn licenses() -> Vec<License> {
    gh(
        &["api", "licenses", "--jq", ".[] | .key + \"\\t\" + .name"],
        None,
    )
    .map(|out| {
        out.lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(key, name)| License {
                key: key.to_string(),
                name: name.to_string(),
            })
            .collect()
    })
    .unwrap_or_default()
}

/// GitHub's own rules: letters, digits, `-`, `_` and `.`, anything else
/// becoming `-`.
pub fn repo_name(folder: &str) -> String {
    let name: String = folder
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_matches('-');
    if name.is_empty() {
        "repository".into()
    } else {
        name.into()
    }
}

/// Everything GitHub's "Create a new repository" form asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRepo {
    pub owner: String,
    pub name: String,
    pub description: String,
    pub private: bool,
    pub readme: bool,
    /// A template name from `gitignore_templates`.
    pub gitignore: Option<String>,
    /// A key from `licenses`.
    pub license: Option<String>,
    /// The local name of the new remote.
    pub remote: String,
    /// Pushes the current branch once the repository exists.
    pub push: bool,
}

/// The files `NewRepo` asks for that the repository does not have yet,
/// with their contents.
fn starter_files(repo: &Path, new: &NewRepo) -> Result<Vec<(&'static str, String)>> {
    let mut files = Vec::new();
    if new.readme && !repo.join("README.md").exists() {
        let mut text = format!("# {}\n", new.name);
        if !new.description.trim().is_empty() {
            text.push_str(&format!("\n{}\n", new.description.trim()));
        }
        files.push(("README.md", text));
    }
    if let Some(template) = &new.gitignore
        && !repo.join(".gitignore").exists()
    {
        let text = gh(
            &[
                "api",
                &format!("gitignore/templates/{template}"),
                "--jq",
                ".source",
            ],
            None,
        )?;
        files.push((".gitignore", text));
    }
    if let Some(key) = &new.license
        && !repo.join("LICENSE").exists()
    {
        let body = gh(&["api", &format!("licenses/{key}"), "--jq", ".body"], None)?;
        files.push(("LICENSE", fill_license(&body, &author(repo))));
    }
    Ok(files)
}

/// The name to put in a license: git's `user.name`, else the owner.
fn author(repo: &Path) -> String {
    git::run(repo, &["config", "user.name"])
        .map(|name| name.trim().to_string())
        .unwrap_or_default()
}

fn fill_license(body: &str, author: &str) -> String {
    let year = current_year().to_string();
    let mut text = body.replace("[year]", &year).replace("[yyyy]", &year);
    if !author.is_empty() {
        text = text
            .replace("[fullname]", author)
            .replace("[name of copyright owner]", author);
    }
    text
}

fn current_year() -> u64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    // Days to a civil year (Howard Hinnant's algorithm), to avoid a date crate.
    let days = secs / 86_400 + 719_468;
    let era = days / 146_097;
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    yoe + era * 400 + u64::from(month <= 2)
}

/// Creates the repository on GitHub, adds it as a remote and, when asked,
/// pushes the current branch. Starter files are committed first, on their
/// own, leaving whatever else is staged alone. Returns the new page.
pub fn create(repo: &Path, new: &NewRepo) -> Result<String> {
    commit_files(repo, &starter_files(repo, new)?)?;

    let full_name = format!("{}/{}", new.owner, new.name);
    let source = format!("--source={}", repo.display());
    let remote = format!("--remote={}", new.remote);
    let mut args = vec![
        "repo",
        "create",
        &full_name,
        if new.private { "--private" } else { "--public" },
        &source,
        &remote,
    ];
    let description = new.description.trim();
    if !description.is_empty() {
        args.extend(["--description", description]);
    }
    let has_commits = git::run(repo, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok();
    if new.push && has_commits {
        args.push("--push");
    }
    let out = gh(&args, Some(repo))?;
    Ok(out
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("https://"))
        .map(String::from)
        .unwrap_or_else(|| format!("https://github.com/{full_name}")))
}

/// Writes `files` and commits just them, leaving anything else staged alone.
fn commit_files(repo: &Path, files: &[(&'static str, String)]) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let mut paths = Vec::new();
    for (path, text) in files {
        std::fs::write(repo.join(path), text).map_err(|err| GitError {
            message: format!("could not write {path}: {err}"),
        })?;
        paths.push(*path);
    }
    git::commit::stage(repo, &paths)?;
    let mut args = vec!["commit", "-q", "-m", starter_message(&paths), "--"];
    args.extend(&paths);
    git::run(repo, &args).map(drop)
}

fn starter_message(paths: &[&str]) -> &'static str {
    match paths {
        ["README.md"] => "Add README",
        [".gitignore"] => "Add .gitignore",
        ["LICENSE"] => "Add license",
        _ => "Add starter files",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_github_rules() {
        assert_eq!(repo_name("my app (v2)"), "my-app--v2");
        assert_eq!(repo_name("rev_delta.rs"), "rev_delta.rs");
        assert_eq!(repo_name("ünï"), "n");
        assert_eq!(repo_name("ü ö"), "repository");
    }

    #[test]
    fn licenses_get_year_and_author() {
        let text = fill_license("Copyright (c) [year] [fullname]", "Ada");
        assert!(text.starts_with("Copyright (c) 20"), "{text}");
        assert!(text.ends_with(" Ada"), "{text}");
        assert!((2024..2200).contains(&current_year()));
    }

    #[test]
    fn starter_files_skip_what_exists() {
        let dir = crate::git::testing::repo();
        std::fs::write(dir.path().join("README.md"), "mine\n").unwrap();
        let new = NewRepo {
            owner: "me".into(),
            name: "app".into(),
            description: "An app".into(),
            private: true,
            readme: true,
            gitignore: None,
            license: None,
            remote: "origin".into(),
            push: true,
        };
        assert!(starter_files(dir.path(), &new).unwrap().is_empty());
        std::fs::remove_file(dir.path().join("README.md")).unwrap();
        let files = starter_files(dir.path(), &new).unwrap();
        assert_eq!(files, [("README.md", "# app\n\nAn app\n".to_string())]);
    }

    #[test]
    fn starter_files_are_committed_on_their_own() {
        use crate::git::status::status;
        let dir = crate::git::testing::repo();
        let root = dir.path();
        // Before the first commit, with something else staged.
        crate::git::testing::write(root, "work.txt", "wip\n");
        crate::git::commit::stage(root, &["work.txt"]).unwrap();

        commit_files(
            root,
            &[
                ("README.md", "# app\n".into()),
                (".gitignore", "target\n".into()),
            ],
        )
        .unwrap();
        let log = crate::git::log::log(root, 0, 10).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].subject, "Add starter files");
        let entries = status(root).unwrap().entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "work.txt");
        assert!(entries[0].staged.is_some());
    }
}
