//! The repository's remotes.

use super::{AsTarget, Result, run};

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

    /// The URL to show, with any password or token in it hidden.
    pub fn shown_url(&self) -> String {
        shown_url(&self.url)
    }
}

/// `url` without the secret an http(s) URL can carry before its host: a
/// password, or a token given as the user name.
pub fn shown_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return url.to_string();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let Some((userinfo, _)) = authority.rsplit_once('@') else {
        return url.to_string();
    };
    let hidden = match userinfo.split_once(':') {
        Some((user, _)) => format!("{user}:•••"),
        None => "•••".to_string(),
    };
    format!("{scheme}://{hidden}{}", &rest[userinfo.len()..])
}

pub fn list(repo: impl AsTarget) -> Result<Vec<Remote>> {
    let out = run(repo, &["remote", "-v"])?;
    Ok(parse(&out))
}

/// Parses `git remote -v` output.
pub(crate) fn parse(out: &str) -> Vec<Remote> {
    let mut remotes: Vec<Remote> = Vec::new();
    for line in out.lines() {
        let line = line.trim_end_matches('\r');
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
    remotes
}

pub fn add(repo: impl AsTarget, name: &str, url: &str) -> Result<()> {
    run(repo, &["remote", "add", "--", name, url]).map(drop)
}

pub fn set_url(repo: impl AsTarget, name: &str, url: &str) -> Result<()> {
    run(repo, &["remote", "set-url", "--", name, url]).map(drop)
}

pub fn rename(repo: impl AsTarget, old: &str, new: &str) -> Result<()> {
    run(repo, &["remote", "rename", "--", old, new]).map(drop)
}

pub fn remove(repo: impl AsTarget, name: &str) -> Result<()> {
    run(repo, &["remote", "remove", "--", name]).map(drop)
}

/// `https://host/owner/repo` for http(s), `ssh://` and scp-style
/// (`git@host:owner/repo.git`) URLs.
pub fn web_url(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let (scheme, host, path) = match url.split_once("://") {
        Some((scheme @ ("https" | "http"), rest)) => {
            let (host, path) = rest.split_once('/')?;
            (scheme, host, path)
        }
        Some(("ssh" | "git" | "git+ssh" | "ssh+git", rest)) => {
            let (host, path) = rest.split_once('/')?;
            // The ssh port is not the web server's.
            let host = match host.rsplit_once(':') {
                Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
                _ => host,
            };
            ("https", host, path)
        }
        Some(_) => return None,
        // scp-style, `[user@]host:path`. A colon after a slash, or after a
        // lone letter (a Windows drive), makes it a path on this machine.
        None => {
            let (host, path) = url.split_once(':')?;
            let drive = host.len() == 1 && host.bytes().all(|b| b.is_ascii_alphabetic());
            if drive || host.contains(['/', '\\']) {
                return None;
            }
            ("https", host, path)
        }
    };
    // Drop credentials or the ssh user.
    let host = host.rsplit('@').next()?;
    let path = path.trim_start_matches('/');
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host}/{path}"))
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
            (
                "https://git.corp:8443/team/app.git",
                Some("https://git.corp:8443/team/app"),
            ),
            (
                "http://localhost:3000/me/app",
                Some("http://localhost:3000/me/app"),
            ),
            (
                "git@host.dev:/srv/app.git",
                Some("https://host.dev/srv/app"),
            ),
            ("git://host.dev:9418/app", Some("https://host.dev/app")),
            ("/srv/git/app.git", None),
            ("file:///srv/git/app.git", None),
            ("C:\\repos\\app", None),
            ("C:/repos/app.git", None),
            ("..\\shared:x\\app", None),
        ] {
            assert_eq!(web_url(url).as_deref(), web, "{url}");
        }
    }

    #[test]
    fn shown_urls_hide_secrets() {
        for (url, shown) in [
            (
                "https://me:s3cret@host.dev/me/app.git",
                "https://me:•••@host.dev/me/app.git",
            ),
            (
                "https://ghp_token@github.com/me/app",
                "https://•••@github.com/me/app",
            ),
            ("https://host.dev/me/a@b.git", "https://host.dev/me/a@b.git"),
            ("git@github.com:me/app.git", "git@github.com:me/app.git"),
            ("ssh://git@host:22/app", "ssh://git@host:22/app"),
            ("/srv/git/app.git", "/srv/git/app.git"),
        ] {
            assert_eq!(shown_url(url), shown, "{url}");
        }
    }
}
