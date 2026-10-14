//! The repository's remotes.

use std::path::Path;

use super::{Result, run};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    /// Where fetches come from; pushes go here too unless set apart.
    pub url: String,
}

impl Remote {
    /// The page to open in a browser, for remotes on a web host.
    pub fn web_url(&self) -> Option<String> {
        web_url(&self.url)
    }
}

pub fn list(repo: &Path) -> Result<Vec<Remote>> {
    let out = run(repo, &["remote", "-v"])?;
    let mut remotes: Vec<Remote> = Vec::new();
    for line in out.lines() {
        // "origin\thttps://example.com/repo.git (fetch)"
        let Some((name, rest)) = line.split_once('\t') else {
            continue;
        };
        let Some(url) = rest.strip_suffix(" (fetch)") else {
            continue;
        };
        if !remotes.iter().any(|remote| remote.name == name) {
            remotes.push(Remote {
                name: name.to_string(),
                url: url.to_string(),
            });
        }
    }
    Ok(remotes)
}

pub fn add(repo: &Path, name: &str, url: &str) -> Result<()> {
    run(repo, &["remote", "add", "--", name, url]).map(drop)
}

pub fn set_url(repo: &Path, name: &str, url: &str) -> Result<()> {
    run(repo, &["remote", "set-url", "--", name, url]).map(drop)
}

pub fn rename(repo: &Path, old: &str, new: &str) -> Result<()> {
    run(repo, &["remote", "rename", "--", old, new]).map(drop)
}

pub fn remove(repo: &Path, name: &str) -> Result<()> {
    run(repo, &["remote", "remove", "--", name]).map(drop)
}

/// `https://host/owner/repo` for http(s), `ssh://` and scp-style
/// (`git@host:owner/repo.git`) URLs.
pub fn web_url(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let (host, path) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("ssh://"))
        .or_else(|| url.strip_prefix("git://"))
    {
        rest.split_once('/')?
    } else if !url.contains("://") {
        url.split_once(':')?
    } else {
        return None;
    };
    // Drop credentials or the ssh user, and an ssh port.
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?;
    if host.is_empty() || path.is_empty() || host.contains('/') {
        return None;
    }
    Some(format!("https://{host}/{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::repo;

    #[test]
    fn add_change_rename_remove() {
        let dir = repo();
        let root = dir.path();
        assert!(list(root).unwrap().is_empty());

        add(root, "origin", "https://example.com/a.git").unwrap();
        set_url(root, "origin", "git@example.com:me/b.git").unwrap();
        rename(root, "origin", "upstream").unwrap();
        assert_eq!(
            list(root).unwrap(),
            [Remote {
                name: "upstream".into(),
                url: "git@example.com:me/b.git".into(),
            }]
        );
        assert!(add(root, "upstream", "https://example.com/c.git").is_err());
        remove(root, "upstream").unwrap();
        assert!(list(root).unwrap().is_empty());
    }

    #[test]
    fn web_urls() {
        for (url, web) in [
            (
                "https://github.com/me/app.git",
                Some("https://github.com/me/app"),
            ),
            (
                "git@github.com:me/app.git",
                Some("https://github.com/me/app"),
            ),
            (
                "ssh://git@gitlab.com:22/me/app",
                Some("https://gitlab.com/me/app"),
            ),
            (
                "https://user:token@host.dev/me/app/",
                Some("https://host.dev/me/app"),
            ),
            ("/srv/git/app.git", None),
            ("file:///srv/git/app.git", None),
        ] {
            assert_eq!(web_url(url).as_deref(), web, "{url}");
        }
    }
}
