//! What is asked of a machine over ssh: what it is ([`connect`]), where
//! its copies of a repository are ([`find_repos`], [`matching`]), what
//! state a copy is in ([`status`]), its uncommitted changes ([`diff`]),
//! and pushing its branch to its own remote ([`push`]). Each is one ssh
//! call.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Condvar, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::command::{self, ps_args, unix_script, windows_script};
use super::quote::ps_quote;
use super::ssh;
use super::{ErrorKind, Machine, MachineError, RemoteOs, Result};
use crate::git::diff::Context;
use crate::git::merge::Operation;
use crate::git::status::RepoStatus;

/// How long a call may take before it is stopped ([`ssh::run`]): a
/// connection, which may wait for the user's login shell to find git.
const CONNECTING: Duration = Duration::from_secs(60);
/// Reading a copy's state, a diff, a git command.
const READING: Duration = Duration::from_secs(120);
/// Looking through the machine's folders for repositories.
const FINDING: Duration = Duration::from_secs(300);
/// Pushing to the copy's remote, over the machine's own network.
const PUSHING: Duration = Duration::from_secs(600);

/// What connecting to a machine learned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub os: RemoteOs,
    /// `uname -s` on Unix (`Linux`, `Darwin`), `Windows` on Windows.
    pub system: String,
    pub home: String,
    /// The absolute path of git, when the machine has one.
    pub git: Option<String>,
    /// `git version 2.47.1`.
    pub git_version: Option<String>,
}

/// The Unix half of the first call to a machine, sent on stdin to `sh -s`
/// (so the machine's login shell only reads a line it cannot mistake).
/// git is looked for where `PATH` finds it, where package managers put
/// it, and last where the user's login shell finds it, and must run: on a
/// Mac `/usr/bin/git` is only a stub until the developer tools are in.
/// Every command reads nothing from stdin, which is the script itself.
const UNIX_PROBE: &str = r#"echo os=unix
echo "system=$(uname -s </dev/null)"
echo "home=$HOME"
v= g=
for c in "$(command -v git 2>/dev/null)" /opt/homebrew/bin/git /usr/local/bin/git /usr/bin/git login; do
  if [ "$c" = login ]; then c=$("${SHELL:-sh}" -lc 'command -v git' </dev/null 2>/dev/null | tail -n 1); fi
  case $c in /*) ;; *) continue ;; esac
  [ -x "$c" ] || continue
  v=$("$c" --version </dev/null 2>/dev/null) || continue
  g=$c
  break
done
echo "git=$g"
echo "version=$v"
"#;

/// The Windows connect script, in PowerShell.
const WINDOWS_PROBE: &str = r#"$o=[Console]::OpenStandardOutput()
function W([string]$s){$b=[Text.Encoding]::UTF8.GetBytes($s+"`n");$o.Write($b,0,$b.Length);$o.Flush()}
$g='';$v=''
foreach($c in @((Get-Command git -CommandType Application -ErrorAction SilentlyContinue|Select-Object -First 1).Source,"$env:ProgramFiles\Git\cmd\git.exe","$env:LOCALAPPDATA\Programs\Git\cmd\git.exe")){if($c -and (Test-Path -LiteralPath $c -PathType Leaf)){$v=(& $c --version 2>$null|Out-String).Trim();if($v){$g=$c;break}}}
W 'os=windows';W 'system=Windows';W "home=$env:USERPROFILE";W "git=$g";W "version=$v"
"#;

/// The line the first call sends, whichever shell reads it: `sh`, `bash`,
/// `zsh` and `fish` print it and run `sh -s`, which reads [`UNIX_PROBE`];
/// `cmd.exe` prints it all with `%OS%` filled in (`Windows_NT`), and
/// PowerShell prints each word on a line of its own.
pub(super) const POLYGLOT: &str = "echo revdelta-probe %OS% ; sh -s";

/// Connects to `machine` and learns what it is: one call on Unix; on
/// Windows a second one, unless `machine.os` already says Windows.
/// Blocking: run on a background thread.
pub fn connect(machine: &Machine) -> Result<Probe> {
    if machine.os == Some(RemoteOs::Windows) {
        return windows_probe(&machine.target);
    }
    let output = ssh::run(
        &machine.target,
        POLYGLOT,
        Some(UNIX_PROBE.as_bytes()),
        CONNECTING,
    )?;
    if output.code == Some(255) {
        return Err(ssh::error(&output));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    if let Some(probe) = parse_probe(&text)
        && probe.os == RemoteOs::Unix
    {
        // Git for Windows' sh answers too where PowerShell is the shell.
        let windows = ["MINGW", "MSYS", "CYGWIN"]
            .iter()
            .any(|prefix| probe.system.starts_with(prefix));
        if !windows {
            return Ok(probe);
        }
        return windows_probe(&machine.target);
    }
    if answered_windows(&text) {
        return windows_probe(&machine.target);
    }
    Err(MachineError::other(if text.trim().is_empty() {
        ssh::error(&output).message
    } else {
        format!(
            "The machine answered something unexpected:\n{}",
            text.trim()
        )
    }))
}

/// Whether the polyglot line was read by `cmd.exe` or PowerShell.
pub(super) fn answered_windows(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    lines
        .iter()
        .any(|line| line.starts_with("revdelta-probe") && line.contains("Windows_NT"))
        || lines
            .windows(2)
            .any(|pair| pair == ["revdelta-probe", "%OS%"])
}

fn windows_probe(target: &str) -> Result<Probe> {
    let output = ssh::run(
        target,
        &super::quote::powershell(WINDOWS_PROBE),
        None,
        CONNECTING,
    )?;
    let stdout = ssh::check(output, &[0])?;
    parse_probe(&String::from_utf8_lossy(&stdout))
        .ok_or_else(|| MachineError::other("The machine did not say what it is"))
}

/// The `key=value` lines of a probe.
fn parse_probe(text: &str) -> Option<Probe> {
    let value = |key: &str| {
        text.lines()
            .find_map(|line| line.trim_end_matches('\r').strip_prefix(key))
            .map(str::to_string)
    };
    let os = match value("os=")?.as_str() {
        "unix" => RemoteOs::Unix,
        "windows" => RemoteOs::Windows,
        _ => return None,
    };
    let nonempty = |text: Option<String>| text.filter(|text| !text.trim().is_empty());
    Some(Probe {
        os,
        system: value("system=").unwrap_or_default(),
        home: value("home=").unwrap_or_default(),
        git: nonempty(value("git=")),
        git_version: nonempty(value("version=")),
    })
}

/// What a look through a machine's folders found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Found {
    pub repos: Vec<RemoteRepo>,
    /// The folders looked through, as the machine names them: its home
    /// expanded, and on Windows the drives found.
    pub searched: Vec<String>,
}

/// A repository found on a machine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RemoteRepo {
    /// Its folder there.
    pub path: String,
    /// Its remotes' URLs.
    pub urls: Vec<String>,
    /// Its first commits (more than one when histories were joined).
    pub roots: Vec<String>,
    /// It is a linked worktree of another repository.
    pub linked: bool,
}

/// Looks through the folders of a machine's Unix shell for repositories,
/// as the New Tab page does here: three folders deep, skipping hidden
/// folders, links and what never holds one, and not inside a repository
/// found. On a Mac the folders of home the system guards (Documents,
/// Desktop, …) are skipped too: reading them over ssh fails, or asks. A
/// folder given as `~` or `~/…` is in the home folder: it comes quoted, so
/// the shell would not read the `~` itself.
const UNIX_FIND: &str = r#"[ $# -gt 0 ] || set -- "$HOME"
mac=; [ "$(uname -s </dev/null)" = Darwin ] && mac=1
rep() {
  D=$1
  printf 'R\t%s\n' "$D"
  [ -f "$D/.git" ] && grep -q /worktrees/ "$D/.git" && printf 'W\t1\n'
  g config --get-regexp '^remote\..*\.url$' </dev/null 2>/dev/null | while read -r k u; do printf 'U\t%s\n' "$u"; done
  g rev-list --max-parents=0 HEAD </dev/null 2>/dev/null | while read -r c; do printf 'C\t%s\n' "$c"; done
}
walk() {
  if [ -e "$1/.git" ]; then rep "$1"; return; fi
  [ "$2" -ge 3 ] && return
  for c in "$1"/*; do
    [ -d "$c" ] && [ ! -L "$c" ] || continue
    case ${c##*/} in node_modules|target|vendor|dist|build) continue ;; esac
    if [ "$2" = 0 ] && [ -n "$top" ]; then
      case " $top " in *" ${c##*/} "*) continue ;; esac
    fi
    walk "$c" $(($2 + 1))
  done
}
for r in "$@"; do
  case $r in "~") r=$HOME ;; "~/"*) r=$HOME/${r#"~/"} ;; esac
  top=
  if [ -n "$mac" ] && [ "${r%/}" = "${HOME%/}" ]; then
    top='Applications Desktop Documents Downloads Library Movies Music Pictures Public'
  fi
  [ -d "$r" ] || continue
  printf 'S\t%s\n' "${r%/}"
  walk "${r%/}" 0
done
exit 0
"#;

/// [`UNIX_FIND`] for Windows: `$roots` is set before it. With none set it
/// looks through the profile and every fixed drive (repositories are often
/// kept on `D:\`, or in `C:\dev`), where the system's own folders, the
/// users' and the profile (looked through already) are skipped. Hidden
/// folders are passed over (`Get-ChildItem` without `-Force`), and a folder
/// that cannot be read is too, not the end of the search (the script stops
/// at any error otherwise); the profile's own heavy folders are skipped
/// only where the search starts there. It must fit, with the prelude, in
/// cmd's command line, base64-encoded: short aliases (`gci`, `-ea 0`).
/// A function's name must not be one of PowerShell's aliases, which come
/// first (`r` runs `Invoke-History`, `h` `Get-History`).
fn windows_find() -> String {
    format!(
        r#"$h=$env:USERPROFILE.TrimEnd('\')
if(-not $roots){{$roots=@($h)+@([IO.DriveInfo]::GetDrives()|?{{$_.DriveType -eq 'Fixed' -and $_.IsReady}}|%{{$_.Name}})}}
$skip=@('node_modules','target','vendor','dist','build')
$top=@('AppData','Music','Pictures','Videos')
$sys=@('Windows','Program Files','Program Files (x86)','Users','PerfLogs')
function Found([string]$d){{W "R`t$d`n";$g=Join-Path $d '.git';if((Test-Path -Li $g -PathType Leaf) -and (gc -Li $g) -match '/worktrees/'){{W "W`t1`n"}};foreach($l in ((C {urls} $d) -split "`n")){{$k,$u=$l.Trim().Split(' ',2);if($u){{W "U`t$u`n"}}}};foreach($l in ((C {roots} $d) -split "`n")){{if($l.Trim()){{W "C`t$($l.Trim())`n"}}}}}}
function F([string]$d,[int]$n){{if(Test-Path -Li (Join-Path $d '.git') -ea 0){{Found $d;return}};if($n -ge 3){{return}};foreach($c in @(gci -Li $d -Directory -ea 0)){{if($c.Name -match '^[.$]' -or $skip -contains $c.Name -or $c.Attributes -band 1024 -or ($n -eq 0 -and $t -contains $c.Name) -or $c.FullName.TrimEnd('\') -eq $h){{continue}};F $c.FullName ($n+1)}}}}
foreach($r in $roots){{if($r -eq '~'){{$r=$h}}elseif($r -match '^~[/\\]'){{$r=Join-Path $h $r.Substring(2)}}
$t=if($r.TrimEnd('\','/') -eq $h){{$top}}elseif($r -match '^[A-Za-z]:[\\/]?$'){{$sys}}else{{@()}}
if(Test-Path -Li $r -PathType Container -ea 0){{W "S`t$r`n";F $r 0}}}}
exit 0
"#,
        urls = ps_args(&["config", "--get-regexp", r"^remote\..*\.url$"]),
        roots = ps_args(&["rev-list", "--max-parents=0", "HEAD"]),
    )
}

/// How long a repository scan of a machine is reused across open tabs and
/// repositories before walking its home folder again.
const FIND_CACHE_TTL: Duration = Duration::from_secs(60);

type FindKey = (String, Vec<String>);

enum FindEntry {
    Running,
    Done(Instant, Found),
}

struct FindCache {
    entries: Mutex<HashMap<FindKey, FindEntry>>,
    done: Condvar,
}

static FIND_CACHE: LazyLock<FindCache> = LazyLock::new(|| FindCache {
    entries: Mutex::new(HashMap::new()),
    done: Condvar::new(),
});

/// The repositories under `machine`'s search roots ([`Machine::search_roots`]),
/// reusing a recent scan (within [`FIND_CACHE_TTL`]) and coalescing
/// concurrent scans from multiple open tabs or repositories into one SSH call.
/// Pass `force = true` to bypass the cache (e.g. "Look Again").
/// Blocking: run on a background thread.
pub fn find_repos_cached(machine: &Machine, force: bool) -> Result<Found> {
    let key: FindKey = (machine.target.clone(), machine.roots.clone());
    if !force {
        let mut guard = FIND_CACHE
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            match guard.get(&key) {
                Some(FindEntry::Done(at, repos)) if at.elapsed() < FIND_CACHE_TTL => {
                    return Ok(repos.clone());
                }
                Some(FindEntry::Running) => {
                    guard = FIND_CACHE
                        .done
                        .wait(guard)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                _ => {
                    guard.insert(key.clone(), FindEntry::Running);
                    break;
                }
            }
        }
    }
    let result = find_repos(machine);
    let mut guard = FIND_CACHE
        .entries
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match &result {
        Ok(repos) => {
            guard.insert(key, FindEntry::Done(Instant::now(), repos.clone()));
        }
        Err(_) => {
            if matches!(guard.get(&key), Some(FindEntry::Running)) {
                guard.remove(&key);
            }
        }
    }
    FIND_CACHE.done.notify_all();
    result
}

/// The repositories under `machine`'s search folders ([`Machine::roots`];
/// none: its home, and on Windows its drives too), each with its remotes'
/// URLs and first commits, for [`matching`].
/// Blocking: run on a background thread.
pub fn find_repos(machine: &Machine) -> Result<Found> {
    find_repos_in(machine, &machine.roots)
}

/// [`find_repos`] under `roots` (none: the machine's default places).
/// Blocking: run on a background thread.
pub fn find_repos_in(machine: &Machine, roots: &[String]) -> Result<Found> {
    let roots: Vec<&str> = roots.iter().map(String::as_str).collect();
    let line = match machine.os() {
        RemoteOs::Unix => unix_script(machine, "", &[], UNIX_FIND, &roots),
        RemoteOs::Windows => {
            let list: Vec<String> = roots.iter().map(|root| ps_quote(root)).collect();
            let body = format!("$roots=@({})\n{}", list.join(","), windows_find());
            windows_script(machine, &[], &body)
        }
    };
    let output = ssh::run(&machine.target, &line, None, FINDING)?;
    let out = ssh::check(output, &[0])?;
    Ok(parse_found(&String::from_utf8_lossy(command::after_mark(
        &out,
    )?)))
}

fn parse_found(text: &str) -> Found {
    let mut searched: Vec<String> = Vec::new();
    let mut repos: Vec<RemoteRepo> = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let Some((kind, value)) = line.split_once('\t') else {
            continue;
        };
        match (kind, repos.last_mut()) {
            ("R", _) => repos.push(RemoteRepo {
                path: value.to_string(),
                ..RemoteRepo::default()
            }),
            ("U", Some(repo)) if !repo.urls.iter().any(|url| url == value) => {
                repo.urls.push(value.to_string())
            }
            ("W", Some(repo)) => repo.linked = true,
            ("C", Some(repo)) => repo.roots.push(value.to_string()),
            ("S", _) if !searched.iter().any(|known| known == value) => {
                searched.push(value.to_string())
            }
            _ => {}
        }
    }
    Found { repos, searched }
}

/// What tells a repository's copies apart from other repositories: its
/// remotes' URLs, as [`normalize_url`] writes them, and its first commits.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Identity {
    pub urls: Vec<String>,
    pub roots: Vec<String>,
}

impl Identity {
    /// The identity of a repository found on a machine.
    pub fn of(repo: &RemoteRepo) -> Self {
        Self {
            urls: repo
                .urls
                .iter()
                .filter_map(|url| normalize_url(url))
                .collect(),
            roots: repo.roots.clone(),
        }
    }

    /// Whether `other` is a copy of this very project: a remote in common,
    /// or, when one of them has no remote, a first commit. Stricter than
    /// [`matching`], which looks for the best there is: two forks, or two
    /// projects begun from one template, are projects of their own.
    pub fn same_project(&self, other: &Identity) -> bool {
        if self.urls.is_empty() || other.urls.is_empty() {
            self.roots.iter().any(|root| other.roots.contains(root))
        } else {
            self.urls.iter().any(|url| other.urls.contains(url))
        }
    }
}

/// The identity of the repository at `repo`, here.
/// Blocking: run on a background thread.
pub fn identity(repo: &Path) -> Result<Identity> {
    let urls = crate::git::run_allowing(
        repo,
        &["config", "--get-regexp", r"^remote\..*\.url$"],
        &[0, 1],
    )?;
    let roots =
        crate::git::run_allowing(repo, &["rev-list", "--max-parents=0", "HEAD"], &[0, 128])?;
    Ok(Identity {
        urls: urls
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter_map(|(_, url)| normalize_url(url))
            .collect(),
        roots: roots.lines().map(|root| root.trim().to_string()).collect(),
    })
}

/// A remote URL in one form for comparing: the host in lowercase, without
/// the user or ssh port, the path without `.git` or a trailing slash, so
/// `git@github.com:me/app.git`, `ssh://git@GitHub.com/me/app` and
/// `https://github.com/me/app/` are the same. A path on the machine itself
/// (`/srv/git/app.git`, `file://…`) is kept as a path.
pub fn normalize_url(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    if let Some(web) = crate::git::remote::web_url(url) {
        let rest = web.split_once("://").map_or(web.as_str(), |(_, rest)| rest);
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        return Some(format!("{}/{path}", host.to_lowercase()));
    }
    let path = url.strip_prefix("file://").unwrap_or(url);
    let path = path.trim_end_matches(['/', '\\']);
    let path = path.strip_suffix(".git").unwrap_or(path);
    let path = path.trim_end_matches(['/', '\\']);
    (!path.is_empty()).then(|| format!("path:{path}"))
}

/// The copies among `found` of the repository `identity` names: those
/// sharing a remote URL with it, else (none sharing one) those sharing a
/// first commit. A machine can hold several copies (clones, worktrees).
pub fn matching<'a>(identity: &Identity, found: &'a [RemoteRepo]) -> Vec<&'a RemoteRepo> {
    let by_url: Vec<&RemoteRepo> = found
        .iter()
        .filter(|repo| {
            repo.urls
                .iter()
                .filter_map(|url| normalize_url(url))
                .any(|url| identity.urls.contains(&url))
        })
        .collect();
    if !by_url.is_empty() {
        return by_url;
    }
    found
        .iter()
        .filter(|repo| repo.roots.iter().any(|root| identity.roots.contains(root)))
        .collect()
}

/// The state of a copy of a repository on a machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteStatus {
    /// Branch (or detached HEAD), HEAD's commit, the upstream and how far
    /// apart they are, and the uncommitted files, as `git status` gives
    /// them here.
    pub status: RepoStatus,
    /// HEAD's commit's subject.
    pub subject: Option<String>,
    /// A merge, rebase, cherry-pick or revert in progress.
    pub operation: Option<Operation>,
}

/// One call reading a copy's state: its HEAD's subject, what is in
/// progress, then `git status`'s own output, which may hold any byte.
const UNIX_STATUS: &str = r#"[ -d "$D" ] || { echo "fatal: cannot change to '$D': No such file or directory" >&2; exit 3; }
gd=$(g rev-parse --absolute-git-dir </dev/null) || exit 4
printf 'subject %s\n' "$(g log -1 --format=%s </dev/null 2>/dev/null)"
op=
if [ -d "$gd/rebase-merge" ] || [ -d "$gd/rebase-apply" ]; then op=rebase
elif [ -f "$gd/MERGE_HEAD" ]; then op=merge
elif [ -f "$gd/CHERRY_PICK_HEAD" ]; then op=cherry-pick
elif [ -f "$gd/REVERT_HEAD" ]; then op=revert
fi
printf 'op %s\nstatus\n' "$op"
g status --porcelain=v2 -z --branch --untracked-files=all </dev/null
"#;

fn windows_status(dir: &str) -> String {
    format!(
        r#"$d={dir}
$gd=(C {git_dir} $d).Trim();if($global:code){{exit 4}}
$s=(C {subject} $d).TrimEnd("`r","`n")
W "subject $s`n"
$op=''
if((Test-Path -LiteralPath "$gd/rebase-merge") -or (Test-Path -LiteralPath "$gd/rebase-apply")){{$op='rebase'}}elseif(Test-Path -LiteralPath "$gd/MERGE_HEAD"){{$op='merge'}}elseif(Test-Path -LiteralPath "$gd/CHERRY_PICK_HEAD"){{$op='cherry-pick'}}elseif(Test-Path -LiteralPath "$gd/REVERT_HEAD"){{$op='revert'}}
W "op $op`nstatus`n"
exit (G {status} $d)
"#,
        dir = ps_quote(dir),
        git_dir = ps_args(&["rev-parse", "--absolute-git-dir"]),
        subject = ps_args(&["log", "-1", "--format=%s"]),
        status = ps_args(&[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all"
        ]),
    )
}

/// The state of the copy at `path` on `machine`, in one call. A copy that
/// is gone fails with [`ErrorKind::NoRepository`]: look for it again.
/// Blocking: run on a background thread.
pub fn status(machine: &Machine, path: &str) -> Result<RemoteStatus> {
    let line = match machine.os() {
        RemoteOs::Unix => unix_script(machine, path, &[], UNIX_STATUS, &[]),
        RemoteOs::Windows => windows_script(machine, &[], &windows_status(path)),
    };
    let output = ssh::run(&machine.target, &line, None, READING)?;
    parse_status(command::after_mark(&ssh::check(output, &[0])?)?)
}

fn parse_status(out: &[u8]) -> Result<RemoteStatus> {
    let text = String::from_utf8_lossy(out);
    let unexpected = || MachineError::other("The machine's answer was cut short");
    let mut rest: &str = &text;
    let subject = next_line(&mut rest)
        .and_then(|line| line.strip_prefix("subject "))
        .ok_or_else(unexpected)?
        .to_string();
    let operation = match next_line(&mut rest)
        .and_then(|line| line.strip_prefix("op"))
        .ok_or_else(unexpected)?
        .trim()
    {
        "rebase" => Some(Operation::Rebase),
        "merge" => Some(Operation::Merge),
        "cherry-pick" => Some(Operation::CherryPick),
        "revert" => Some(Operation::Revert),
        _ => None,
    };
    if next_line(&mut rest) != Some("status") {
        return Err(unexpected());
    }
    let status = crate::git::status::parse(rest);
    Ok(RemoteStatus {
        subject: (status.head.is_some() && !subject.is_empty()).then_some(subject),
        status,
        operation,
    })
}

/// The line `rest` starts with (without its `\r`), moving `rest` past it.
fn next_line<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let (line, after) = rest.split_once('\n')?;
    *rest = after;
    Some(line.trim_end_matches('\r'))
}

/// Pushes the copy's current branch to its upstream; a branch tracking
/// none is published to `origin` (else its first remote) and set to track
/// it. Fails when HEAD is detached or there is no remote; a remote that
/// refuses the machine's credentials fails with [`ErrorKind::RemoteAuth`].
const UNIX_PUSH: &str = r#"[ -d "$D" ] || { echo "fatal: cannot change to '$D': No such file or directory" >&2; exit 3; }
b=$(g symbolic-ref -q --short HEAD </dev/null) || { echo "HEAD is detached: there is no branch to push" >&2; exit 2; }
if g rev-parse -q --verify '@{upstream}' </dev/null >/dev/null 2>&1; then
  g push -q </dev/null
else
  r=$(g remote </dev/null | grep -x origin)
  [ -n "$r" ] || r=$(g remote </dev/null | head -n 1)
  [ -n "$r" ] || { echo "$b has no remote to push to" >&2; exit 2; }
  g push -q -u "$r" HEAD </dev/null
fi
"#;

fn windows_push(dir: &str) -> String {
    format!(
        r#"$d={dir}
$b=(C {branch} $d).Trim();if($global:code -or -not $b){{[Console]::Error.WriteLine('HEAD is detached: there is no branch to push');exit 2}}
[void](C {upstream} $d);if($global:code -eq 0){{exit (G {push} $d)}}
$rs=@(((C {remotes} $d) -split "`n")|ForEach-Object{{$_.Trim()}}|Where-Object{{$_}})
$r=if($rs -contains 'origin'){{'origin'}}else{{$rs|Select-Object -First 1}}
if(-not $r){{[Console]::Error.WriteLine("$b has no remote to push to");exit 2}}
exit (G ({publish}+' "'+$r.Replace('"','\"')+'" HEAD') $d)
"#,
        dir = ps_quote(dir),
        branch = ps_args(&["symbolic-ref", "-q", "--short", "HEAD"]),
        upstream = ps_args(&["rev-parse", "-q", "--verify", "@{upstream}"]),
        push = ps_args(&["push", "-q"]),
        remotes = ps_args(&["remote"]),
        publish = ps_args(&["push", "-q", "-u"]),
    )
}

/// What git on a machine gets besides its usual environment when it may
/// have to sign in somewhere: Git Credential Manager must not open a
/// window on the machine's screen, where nobody may be to answer it.
const SIGN_IN_ENV: [(&str, &str); 1] = [("GCM_INTERACTIVE", "never")];

/// Runs `git push` in the copy at `path` on `machine`, for the branch it
/// has checked out (see [`UNIX_PUSH`]). The local pull that follows is the
/// caller's.
/// Blocking: run on a background thread.
pub fn push(machine: &Machine, path: &str) -> Result<()> {
    let line = match machine.os() {
        RemoteOs::Unix => unix_script(machine, path, &SIGN_IN_ENV, UNIX_PUSH, &[]),
        RemoteOs::Windows => windows_script(machine, &SIGN_IN_ENV, &windows_push(path)),
    };
    let output = ssh::run(&machine.target, &line, None, PUSHING)?;
    ssh::check(output, &[0]).map(drop)
}

/// Which of a remote file's uncommitted changes a diff shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change<'a> {
    /// The worktree against the index.
    Unstaged,
    /// The index against HEAD; a file staged as renamed names its old path.
    Staged { orig_path: Option<&'a str> },
    /// A file git does not track, shown as all added.
    Untracked,
}

/// The patch of `file`'s uncommitted `change` in the copy at `path` on
/// `machine`, as `crate::git::diff` gives one here (`a/`, `b/` prefixes),
/// for the same diff view. Read only: nothing on the machine changes.
/// Blocking: run on a background thread.
pub fn diff(
    machine: &Machine,
    path: &str,
    file: &str,
    change: Change<'_>,
    context: Context,
) -> Result<String> {
    let null = match machine.os() {
        RemoteOs::Unix => "/dev/null",
        RemoteOs::Windows => "NUL",
    };
    let mut args = vec!["diff"];
    let mut ok_codes = vec![0];
    match change {
        Change::Unstaged => args.extend([context.flag(), "--"]),
        Change::Staged { orig_path } => {
            args.extend(["--cached", "-M", context.flag(), "--"]);
            args.extend(orig_path);
        }
        Change::Untracked => {
            args.extend(["--no-index", "--", null]);
            // Differences found are its success.
            ok_codes.push(1);
        }
    }
    args.push(file);
    let line = command::git(machine, path, &args, &[]);
    let output = ssh::run(&machine.target, &line, None, READING)?;
    let out = ssh::check(output, &ok_codes)?;
    Ok(String::from_utf8_lossy(command::after_mark(&out)?).into_owned())
}

pub use super::ops::{
    DirEntry, count_untracked_lines, delete_paths, drives, in_progress, load_repo, path_exists,
    read_dir, read_file, read_file_if_exists, read_text, rebase_head_name, search_repo, write_file,
};

/// Runs git `args` in the copy at `path` on `machine`, returning stdout:
/// for what the calls above do not cover.
/// Blocking: run on a background thread.
pub fn git(machine: &Machine, path: &str, args: &[&str]) -> Result<Vec<u8>> {
    git_allowing(machine, path, args, &[0], None)
}

/// Runs git `args` in `path` on `machine`, allowing any exit code in
/// `ok_codes` and optionally sending `stdin`.
pub fn git_allowing(
    machine: &Machine,
    path: &str,
    args: &[&str],
    ok_codes: &[i32],
    stdin: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let output = ssh::run(
        &machine.target,
        &command::git(machine, path, args, &[]),
        stdin,
        READING,
    )?;
    Ok(command::after_mark(&ssh::check(output, ok_codes)?)?.to_vec())
}

/// Runs git `args` in `path` on `machine` and streams stdout lines after
/// [`command::MARK`] to `on_line` (stopping cleanly if `on_line` returns false).
pub fn git_lines(
    machine: &Machine,
    path: &str,
    args: &[&str],
    mut on_line: impl FnMut(&str) -> bool,
) -> Result<()> {
    let mut saw_mark = false;
    ssh::run_lines(
        &machine.target,
        &command::git(machine, path, args, &[]),
        FINDING,
        |line| {
            if !saw_mark {
                if line == command::MARK {
                    saw_mark = true;
                }
                return true;
            }
            on_line(line)
        },
    )
}

/// Runs a git sync command (`fetch`/`pull`/`push --progress`) in `path` on
/// `machine`, streaming progress lines from stderr to `on_progress`.
pub fn git_progress(
    machine: &Machine,
    path: &str,
    args: &[&str],
    on_progress: impl FnMut(crate::git::Progress),
) -> Result<()> {
    ssh::run_progress(
        &machine.target,
        &command::git(machine, path, args, &SIGN_IN_ENV),
        PUSHING,
        on_progress,
    )
}

/// Whether `err` means the machine could not be reached at all.
pub fn is_offline(err: &MachineError) -> bool {
    err.kind == ErrorKind::Offline
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_parse_from_either_system() {
        let unix = parse_probe(
            "os=unix\nsystem=Darwin\nhome=/Users/me\ngit=/opt/homebrew/bin/git\nversion=git version 2.47.1\n",
        )
        .unwrap();
        assert_eq!(unix.os, RemoteOs::Unix);
        assert_eq!(unix.system, "Darwin");
        assert_eq!(unix.home, "/Users/me");
        assert_eq!(unix.git.as_deref(), Some("/opt/homebrew/bin/git"));
        let windows = parse_probe(
            "os=windows\r\nsystem=Windows\r\nhome=C:\\Users\\me\r\ngit=\r\nversion=\r\n",
        )
        .unwrap();
        assert_eq!(windows.os, RemoteOs::Windows);
        assert_eq!(windows.home, r"C:\Users\me");
        assert_eq!((windows.git, windows.git_version), (None, None));
        assert_eq!(parse_probe("Last login: today\n"), None);
    }

    #[test]
    fn the_first_line_tells_windows_shells_apart() {
        // cmd.exe fills in %OS% and prints the rest as it is.
        assert!(answered_windows("revdelta-probe Windows_NT ; sh -s\r\n"));
        // PowerShell prints each word on a line, and cannot find sh.
        assert!(answered_windows("revdelta-probe\r\n%OS%\r\n"));
        assert!(!answered_windows("revdelta-probe %OS%\nos=unix\n"));
    }

    #[test]
    fn urls_compare_in_one_form() {
        for (url, normal) in [
            ("git@github.com:me/app.git", Some("github.com/me/app")),
            ("ssh://git@GitHub.com/me/app", Some("github.com/me/app")),
            (
                "ssh://git@github.com:22/me/app.git/",
                Some("github.com/me/app"),
            ),
            ("https://github.com/me/app/", Some("github.com/me/app")),
            (
                "https://token@GITHUB.com/me/app.git",
                Some("github.com/me/app"),
            ),
            ("/srv/git/app.git", Some("path:/srv/git/app")),
            ("file:///srv/git/app.git/", Some("path:/srv/git/app")),
            ("C:\\repos\\app\\", Some("path:C:\\repos\\app")),
            ("", None),
        ] {
            assert_eq!(normalize_url(url).as_deref(), normal, "{url}");
        }
    }

    #[test]
    fn copies_match_by_url_else_by_first_commit() {
        let found = parse_found(
            "S\t/home/me\nR\t/home/me/app\nU\tgit@github.com:me/app.git\nC\taaa\n\
             R\t/home/me/app.worktrees/topic\nU\thttps://github.com/me/app\nC\taaa\n\
             R\t/home/me/fork\nU\tgit@github.com:other/app.git\nC\taaa\n\
             R\t/home/me/notes\nC\tbbb\n",
        );
        assert_eq!(found.searched, ["/home/me"]);
        let found = found.repos;
        assert_eq!(found.len(), 4);
        let app = Identity {
            urls: vec!["github.com/me/app".into()],
            roots: vec!["aaa".into()],
        };
        let paths = |matched: Vec<&RemoteRepo>| -> Vec<String> {
            matched.iter().map(|repo| repo.path.clone()).collect()
        };
        assert_eq!(
            paths(matching(&app, &found)),
            ["/home/me/app", "/home/me/app.worktrees/topic"]
        );
        // No remote here: the first commit finds the copies (and the fork).
        let local_only = Identity {
            urls: Vec::new(),
            roots: vec!["aaa".into()],
        };
        assert_eq!(matching(&local_only, &found).len(), 3);
        let notes = Identity {
            urls: vec!["github.com/me/notes".into()],
            roots: vec!["bbb".into()],
        };
        assert_eq!(paths(matching(&notes, &found)), ["/home/me/notes"]);
        assert!(matching(&Identity::default(), &found).is_empty());
    }

    #[test]
    fn a_cut_short_status_is_an_error() {
        assert!(parse_status(b"subject x\n").is_err());
        let status = parse_status(
            b"subject Fix it\nop merge\nstatus\n# branch.oid abc\0# branch.head main\0? new file\0",
        )
        .unwrap();
        assert_eq!(status.subject.as_deref(), Some("Fix it"));
        assert_eq!(status.operation, Some(Operation::Merge));
        assert_eq!(status.status.branch.as_deref(), Some("main"));
        assert_eq!(status.status.entries[0].path, "new file");
    }

    #[cfg(unix)]
    #[test]
    fn folders_given_from_home_are_looked_in() {
        let home = tempfile::tempdir().unwrap();
        let app = home.path().join("code").join("app");
        std::fs::create_dir_all(&app).unwrap();
        crate::git::run(&app, &["init", "-q"]).unwrap();
        // `g` as the scripts get it, without the environment.
        let script = format!("g() {{ git -C \"$D\" \"$@\"; }}\n{UNIX_FIND}");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .args(["sh", "~/code", "~/nowhere"])
            .env("HOME", home.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let found = parse_found(&String::from_utf8_lossy(&out.stdout));
        let paths: Vec<&str> = found.repos.iter().map(|repo| repo.path.as_str()).collect();
        assert_eq!(paths, [app.to_str().unwrap()]);
        // Where it looked, the home spelled out; not where nothing is.
        let code = home.path().join("code");
        assert_eq!(found.searched, [code.to_str().unwrap()]);
    }

    #[test]
    fn windows_scripts_fit_cmds_line_limit() {
        let machine = Machine {
            os: Some(RemoteOs::Windows),
            git: Some(r"C:\Program Files\Git\cmd\git.exe".into()),
            ..Machine::new("pc", "me@pc", &[])
        };
        let long = format!(r"C:\Users\me\{}", "deep\\".repeat(20));
        for line in [
            windows_script(&machine, &[], &windows_status(&long)),
            windows_script(&machine, &SIGN_IN_ENV, &windows_push(&long)),
            windows_script(&machine, &[], &format!("$roots=@()\n{}", windows_find())),
            super::super::quote::powershell(WINDOWS_PROBE),
        ] {
            assert!(line.len() < 8000, "{}", line.len());
        }
    }
}
