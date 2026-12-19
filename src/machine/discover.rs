//! Machines the user could add, found without contacting any: the hosts
//! named in `~/.ssh/config`, and the peers of this machine's tailnet when
//! Tailscale is installed. They are offered, never connected to: that
//! waits for the user.

use std::path::{Path, PathBuf};

/// Where a candidate was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    SshConfig,
    Tailscale,
}

/// A machine the user could add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// What to call it: the ssh alias, or the peer's host name.
    pub name: String,
    /// The ssh destination to add it with.
    pub target: String,
    pub source: Source,
    /// The host it reaches: `HostName` in the ssh config, the DNS name of
    /// a Tailscale peer.
    pub host: Option<String>,
    /// The system Tailscale reports (`macOS`, `linux`, `windows`).
    pub os: Option<String>,
    /// Whether Tailscale sees it online now.
    pub online: Option<bool>,
    /// When Tailscale last saw it (Unix seconds).
    pub last_seen: Option<i64>,
}

/// What discovery found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// The machines that could be added.
    pub candidates: Vec<Candidate>,
    /// This machine's name on the tailnet, which the others reach it by.
    pub here: Option<String>,
}

/// The machines `~/.ssh/config` names and the tailnet's peers, an ssh host
/// that is a Tailscale peer listed once with what Tailscale knows of it,
/// and this machine's own name on the tailnet. Contacts no machine.
/// Blocking: run on a background thread (it runs `tailscale status`).
pub fn candidates() -> Found {
    // Tests never read the developer's own ssh config or tailnet.
    if cfg!(test) {
        return Found::default();
    }
    let ssh = dirs::home_dir()
        .map(|home| home.join(".ssh"))
        .map(|dir| ssh_config_hosts(&dir.join("config"), &dir))
        .unwrap_or_default();
    let status = tailscale_status();
    let peers = status.as_deref().map(tailscale_peers).unwrap_or_default();
    Found {
        candidates: merge(ssh, peers),
        here: status.as_deref().and_then(tailscale_self),
    }
}

/// Joins the two lists: a peer an ssh host reaches gives that host its
/// state, and is not listed again.
pub fn merge(mut ssh: Vec<Candidate>, peers: Vec<Candidate>) -> Vec<Candidate> {
    let short = |name: &str| name.split('.').next().unwrap_or(name).to_lowercase();
    for peer in peers {
        let names: Vec<String> = [Some(peer.name.as_str()), peer.host.as_deref()]
            .into_iter()
            .flatten()
            .map(short)
            .collect();
        let same = ssh.iter_mut().find(|host| {
            let reaches = host.host.as_deref().unwrap_or(&host.name);
            names.contains(&short(reaches)) || names.contains(&short(&host.name))
        });
        match same {
            Some(host) => {
                host.os = peer.os;
                host.online = peer.online;
                host.last_seen = peer.last_seen;
            }
            None => ssh.push(peer),
        }
    }
    ssh
}

/// The hosts `config` names (its `Host` lines, and those of the files it
/// `Include`s), each with its `HostName`. Patterns (`*`, `?`, `!`) name no
/// machine and are left out.
pub fn ssh_config_hosts(config: &Path, ssh_dir: &Path) -> Vec<Candidate> {
    let mut hosts = Vec::new();
    read_ssh_config(config, ssh_dir, 0, &mut hosts);
    hosts
}

fn read_ssh_config(path: &Path, ssh_dir: &Path, depth: usize, hosts: &mut Vec<Candidate>) {
    // ssh itself allows 16 levels; a loop must end somewhere.
    if depth > 8 {
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    // The hosts of the current `Host` block, which a `HostName` applies to.
    let mut block: Vec<usize> = Vec::new();
    for line in text.lines() {
        let Some((keyword, args)) = ssh_config_line(line) else {
            continue;
        };
        match keyword.as_str() {
            "host" => {
                block.clear();
                for alias in &args {
                    if alias.contains(['*', '?', '!']) {
                        continue;
                    }
                    if let Some(known) = hosts.iter().position(|host| host.name == *alias) {
                        block.push(known);
                        continue;
                    }
                    block.push(hosts.len());
                    hosts.push(Candidate {
                        name: alias.clone(),
                        target: alias.clone(),
                        source: Source::SshConfig,
                        host: None,
                        os: None,
                        online: None,
                        last_seen: None,
                    });
                }
            }
            "match" => block.clear(),
            "hostname" => {
                for &ix in &block {
                    // ssh takes a setting's first value.
                    if hosts[ix].host.is_none() {
                        hosts[ix].host = args.first().cloned();
                    }
                }
            }
            "include" => {
                for pattern in &args {
                    for file in include_files(pattern, ssh_dir) {
                        read_ssh_config(&file, ssh_dir, depth + 1, hosts);
                    }
                }
            }
            _ => {}
        }
    }
}

/// A line's keyword, in lowercase, and its arguments (`"…"` quoting one
/// with spaces); `None` for a blank line or a comment.
fn ssh_config_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let split = line.find(|ch: char| ch.is_whitespace() || ch == '=')?;
    let keyword = line[..split].to_lowercase();
    let rest = line[split..].trim_start_matches(|ch: char| ch.is_whitespace() || ch == '=');
    let mut args = Vec::new();
    let mut chars = rest.chars().peekable();
    while chars.peek().is_some() {
        while chars.peek().is_some_and(|ch| ch.is_whitespace()) {
            chars.next();
        }
        let mut arg = String::new();
        let quoted = chars.peek() == Some(&'"');
        if quoted {
            chars.next();
        }
        for ch in chars.by_ref() {
            if (quoted && ch == '"') || (!quoted && ch.is_whitespace()) {
                break;
            }
            arg.push(ch);
        }
        if !arg.is_empty() {
            args.push(arg);
        }
    }
    Some((keyword, args))
}

/// The files an `Include` names: `~/` is the home folder, a relative path
/// is in `ssh_dir`, and `*` and `?` in the file's own name match.
fn include_files(pattern: &str, ssh_dir: &Path) -> Vec<PathBuf> {
    let path = match pattern.strip_prefix("~/") {
        Some(rest) => match dirs::home_dir() {
            Some(home) => home.join(rest),
            None => return Vec::new(),
        },
        None if Path::new(pattern).is_absolute() => PathBuf::from(pattern),
        None => ssh_dir.join(pattern),
    };
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.contains(['*', '?']) {
        return vec![path];
    }
    let Some(dir) = path.parent() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| glob_match(&name, &entry.file_name().to_string_lossy()))
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    files
}

/// Whether `name` matches `pattern`, with `*` for any run of characters and
/// `?` for one.
fn glob_match(pattern: &str, name: &str) -> bool {
    let (pattern, name): (Vec<char>, Vec<char>) =
        (pattern.chars().collect(), name.chars().collect());
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if let Some((star_p, star_n)) = star {
            p = star_p + 1;
            n = star_n + 1;
            star = Some((star_p, star_n + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&ch| ch == '*')
}

/// `tailscale status --json`, when Tailscale is installed and running.
fn tailscale_status() -> Option<String> {
    let program = crate::app::find_program("tailscale").or_else(|| {
        let app = PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale");
        (cfg!(target_os = "macos") && app.is_file()).then_some(app)
    })?;
    let out = crate::app::background_command(program)
        .args(["status", "--json"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// This machine's name in `tailscale status --json`: the first label of
/// its DNS name, which MagicDNS resolves on the other machines.
pub fn tailscale_self(json: &str) -> Option<String> {
    let status = serde_json::from_str::<serde_json::Value>(json).ok()?;
    let dns = status.get("Self")?.get("DNSName")?.as_str()?;
    let name = dns.split('.').next().unwrap_or(dns);
    (!name.is_empty()).then(|| name.to_string())
}

/// The peers in `tailscale status --json`, without this machine (`Self`)
/// and without phones and tablets, which run no ssh server worth listing.
pub fn tailscale_peers(json: &str) -> Vec<Candidate> {
    let Ok(status) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(peers) = status.get("Peer").and_then(|peers| peers.as_object()) else {
        return Vec::new();
    };
    let text = |peer: &serde_json::Value, key: &str| {
        peer.get(key)
            .and_then(|value| value.as_str())
            .map(str::to_string)
            .filter(|value| !value.is_empty())
    };
    let mut found: Vec<Candidate> = peers
        .values()
        .filter_map(|peer| {
            let os = text(peer, "OS");
            if os
                .as_deref()
                .is_some_and(|os| ["ios", "android", "tvos"].contains(&os.to_lowercase().as_str()))
            {
                return None;
            }
            let dns = text(peer, "DNSName").map(|name| name.trim_end_matches('.').to_string());
            let ip = peer
                .get("TailscaleIPs")
                .and_then(|ips| ips.as_array())
                .and_then(|ips| ips.first())
                .and_then(|ip| ip.as_str())
                .map(str::to_string);
            let name = text(peer, "HostName").or_else(|| {
                dns.as_deref()
                    .map(|dns| dns.split('.').next().unwrap_or(dns).to_string())
            })?;
            let target = dns.clone().or(ip)?;
            Some(Candidate {
                name,
                target,
                source: Source::Tailscale,
                host: dns,
                os,
                online: peer.get("Online").and_then(|online| online.as_bool()),
                last_seen: text(peer, "LastSeen").and_then(|at| {
                    chrono::DateTime::parse_from_rfc3339(&at)
                        .ok()
                        .map(|at| at.timestamp())
                        // Go's zero time: never, or online now.
                        .filter(|&at| at > 0)
                }),
            })
        })
        .collect();
    found.sort_by_key(|peer| peer.name.to_lowercase());
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_config_hosts_and_their_includes() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path();
        std::fs::write(
            ssh.join("config"),
            "# mine\n\
             Include config.d/*.conf\n\
             Host mac macbook\n\
             \tHostName mac.tail1234.ts.net\n\
             \tUser me\n\
             Host *.internal !bad\n\
             \tUser admin\n\
             Host=pc\n\
             HostName = 100.64.0.3\n\
             HostName ignored-second\n\
             Match host x exec \"true\"\n\
             \tHostName not-for-pc\n\
             Host \"quoted name\"\n\
             Host *\n\
             \tServerAliveInterval 30\n",
        )
        .unwrap();
        std::fs::create_dir(ssh.join("config.d")).unwrap();
        std::fs::write(
            ssh.join("config.d/work.conf"),
            "Host build-box\n  hostname 10.0.0.5\n",
        )
        .unwrap();
        std::fs::write(ssh.join("config.d/skip.txt"), "Host nope\n").unwrap();

        let hosts = ssh_config_hosts(&ssh.join("config"), ssh);
        let named: Vec<(&str, Option<&str>)> = hosts
            .iter()
            .map(|host| (host.name.as_str(), host.host.as_deref()))
            .collect();
        assert_eq!(
            named,
            [
                ("build-box", Some("10.0.0.5")),
                ("mac", Some("mac.tail1234.ts.net")),
                ("macbook", Some("mac.tail1234.ts.net")),
                ("pc", Some("100.64.0.3")),
                ("quoted name", None),
            ]
        );
        assert!(hosts.iter().all(|host| host.target == host.name));
        // No file, no hosts.
        assert!(ssh_config_hosts(&ssh.join("missing"), ssh).is_empty());
    }

    #[test]
    fn globs_match_file_names() {
        assert!(glob_match("*.conf", "work.conf"));
        assert!(!glob_match("*.conf", "work.txt"));
        assert!(glob_match("h?st*", "host-1"));
        assert!(glob_match("*", ""));
        assert!(!glob_match("a*b", "acd"));
    }

    const STATUS: &str = r#"{
      "Version": "1.80.0",
      "Self": {"HostName": "m-linux", "DNSName": "m-linux.tail1234.ts.net.", "OS": "linux", "Online": true},
      "Peer": {
        "nodekey:aa": {"HostName": "Mac", "DNSName": "mac.tail1234.ts.net.", "OS": "macOS",
                       "TailscaleIPs": ["100.64.0.2", "fd7a::2"], "Online": true,
                       "LastSeen": "0001-01-01T00:00:00Z"},
        "nodekey:bb": {"HostName": "DESKTOP-PC", "DNSName": "windows.tail1234.ts.net.", "OS": "windows",
                       "TailscaleIPs": ["100.64.0.3"], "Online": false,
                       "LastSeen": "2026-12-17T08:30:00Z"},
        "nodekey:cc": {"HostName": "iPhone", "DNSName": "iphone.tail1234.ts.net.", "OS": "iOS",
                       "Online": true},
        "nodekey:dd": {"HostName": "pixel", "DNSName": "pixel.tail1234.ts.net.", "OS": "android"},
        "nodekey:ee": {"HostName": "", "DNSName": "", "OS": "linux", "TailscaleIPs": ["100.64.0.9"]}
      }
    }"#;

    #[test]
    fn tailscale_peers_without_this_machine_or_phones() {
        let peers = tailscale_peers(STATUS);
        let names: Vec<&str> = peers.iter().map(|peer| peer.name.as_str()).collect();
        assert_eq!(names, ["DESKTOP-PC", "Mac"]);
        let mac = &peers[1];
        assert_eq!(mac.target, "mac.tail1234.ts.net");
        assert_eq!(mac.os.as_deref(), Some("macOS"));
        assert_eq!((mac.online, mac.last_seen), (Some(true), None));
        let pc = &peers[0];
        assert_eq!(pc.online, Some(false));
        assert_eq!(pc.last_seen, Some(1_797_496_200));
        assert!(tailscale_peers("not json").is_empty());
        assert!(tailscale_peers("{}").is_empty());
    }

    #[test]
    fn this_machine_is_named_as_the_tailnet_reaches_it() {
        assert_eq!(tailscale_self(STATUS).as_deref(), Some("m-linux"));
        assert_eq!(tailscale_self(r#"{"Self": {"DNSName": ""}}"#), None);
        assert_eq!(tailscale_self("{}"), None);
    }

    #[test]
    fn an_ssh_host_that_is_a_peer_is_listed_once() {
        let ssh = vec![
            Candidate {
                name: "mac".into(),
                target: "mac".into(),
                source: Source::SshConfig,
                host: Some("mac.tail1234.ts.net".into()),
                os: None,
                online: None,
                last_seen: None,
            },
            Candidate {
                name: "svr".into(),
                target: "svr".into(),
                source: Source::SshConfig,
                host: Some("203.0.113.7".into()),
                os: None,
                online: None,
                last_seen: None,
            },
        ];
        let merged = merge(ssh, tailscale_peers(STATUS));
        let listed: Vec<(&str, Source, Option<bool>)> = merged
            .iter()
            .map(|machine| (machine.name.as_str(), machine.source, machine.online))
            .collect();
        assert_eq!(
            listed,
            [
                ("mac", Source::SshConfig, Some(true)),
                ("svr", Source::SshConfig, None),
                ("DESKTOP-PC", Source::Tailscale, Some(false)),
            ]
        );
    }
}
