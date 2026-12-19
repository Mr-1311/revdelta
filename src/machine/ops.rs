//! Remote workspace operations over SSH: single-call repository loading,
//! directory listing, reading/writing/deleting files, untracked line counting,
//! and 1-call `git ls-files` + `git grep` search.

use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use super::command::{self, ps_args, unix_script, windows_script};
use super::quote::{ps_quote, sh_join};
use super::ssh;
use super::{ErrorKind, Machine, MachineError, RemoteOs, Result};
use crate::app::Repo;
use crate::git::merge::Operation;
use crate::git::status::RepoStatus;
use crate::search::{self, FileMatches, LineMatch, MAX_LINES, NameMatch, Options, Results};

const READING: Duration = Duration::from_secs(120);
const SEARCHING: Duration = Duration::from_secs(60);

/// Section boundary in batched remote scripts.
const SEC: &str = "@@REVDELTA_SEC@@";

/// One entry in a remote directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
}

// --- Batched load_repo -------------------------------------------------------

/// Reads a remote repository's full workspace state in ONE SSH roundtrip:
/// status, branches, remotes, worktrees, last commit time, FETCH_HEAD mtime,
/// unpublished count, in-progress merge/rebase operation, and MERGE_MSG.
const UNIX_LOAD_REPO: &str = r#"[ -d "$D" ] || { echo "fatal: cannot change to '$D': No such file or directory" >&2; exit 3; }
gd=$(g rev-parse --absolute-git-dir </dev/null) || exit 4
op=
if [ -d "$gd/rebase-merge" ] || [ -d "$gd/rebase-apply" ]; then op=rebase
elif [ -f "$gd/MERGE_HEAD" ]; then op=merge
elif [ -f "$gd/CHERRY_PICK_HEAD" ]; then op=cherry-pick
elif [ -f "$gd/REVERT_HEAD" ]; then op=revert
fi
ct=$(g log -1 --format=%ct </dev/null 2>/dev/null)
unpub=$(g rev-list --count HEAD --not --remotes </dev/null 2>/dev/null)
fh=
if [ -f "$gd/FETCH_HEAD" ]; then
  fh=$(stat -c %Y "$gd/FETCH_HEAD" 2>/dev/null || stat -f %m "$gd/FETCH_HEAD" 2>/dev/null || true)
fi
printf 'op=%s\nct=%s\nunpub=%s\nfh=%s\n' "$op" "$ct" "$unpub" "$fh"
printf '%s\n' '@@REVDELTA_SEC@@'
if [ -n "$op" ] && [ -f "$gd/MERGE_MSG" ]; then cat "$gd/MERGE_MSG" 2>/dev/null || true; fi
printf '\n%s\n' '@@REVDELTA_SEC@@'
g branch --format='%(refname:short)%1f%(HEAD)%1f%(upstream:short)' </dev/null 2>/dev/null || true
printf '\n%s\n' '@@REVDELTA_SEC@@'
g remote -v </dev/null 2>/dev/null || true
printf '\n%s\n' '@@REVDELTA_SEC@@'
g worktree list --porcelain -z </dev/null 2>/dev/null || true
printf '\n%s\n' '@@REVDELTA_SEC@@'
g status --porcelain=v2 -z --branch --untracked-files=all </dev/null
"#;

fn windows_load_repo(dir: &str) -> String {
    let cfg = ps_quote(&super::quote::win_join(&crate::git::CONFIG));
    let raw = |args: &[&str]| ps_quote(&super::quote::win_join(args));
    format!(
        r#"$d={dir};$k={cfg}
$gd=(C "$k rev-parse --absolute-git-dir" $d).Trim();if($global:code){{exit 4}}
$op=''
if((Test-Path -LiteralPath "$gd/rebase-merge") -or (Test-Path -LiteralPath "$gd/rebase-apply")){{$op='rebase'}}elseif(Test-Path -LiteralPath "$gd/MERGE_HEAD"){{$op='merge'}}elseif(Test-Path -LiteralPath "$gd/CHERRY_PICK_HEAD"){{$op='cherry-pick'}}elseif(Test-Path -LiteralPath "$gd/REVERT_HEAD"){{$op='revert'}}
$ct=(C "$k log -1 --format=%ct" $d).Trim()
$unpub=(C "$k rev-list --count HEAD --not --remotes" $d).Trim()
$fh=''
if(Test-Path -LiteralPath "$gd/FETCH_HEAD"){{$fh=[DateTimeOffset]::new((Get-Item -LiteralPath "$gd/FETCH_HEAD").LastWriteTimeUtc).ToUnixTimeSeconds()}}
W "op=$op`nct=$ct`nunpub=$unpub`nfh=$fh`n{SEC}`n"
if($op -and (Test-Path -LiteralPath "$gd/MERGE_MSG")){{W (Get-Content -LiteralPath "$gd/MERGE_MSG" -Raw -ErrorAction SilentlyContinue)}}
W "`n{SEC}`n"
[void](G ("$k "+{branches}) $d)
W "`n{SEC}`n"
[void](G "$k remote -v" $d)
W "`n{SEC}`n"
[void](G "$k worktree list --porcelain -z" $d)
W "`n{SEC}`n"
exit (G "$k status --porcelain=v2 -z --branch --untracked-files=all" $d)
"#,
        dir = ps_quote(dir),
        branches = raw(&[
            "branch",
            "--format=%(refname:short)%1f%(HEAD)%1f%(upstream:short)"
        ]),
    )
}

/// Loads a complete [`Repo`] snapshot of `path` on `machine` in a single SSH
/// roundtrip. Blocking: run on a background thread.
pub fn load_repo(machine: &Machine, path: &str, name: String) -> Result<Repo> {
    let line = match machine.os() {
        RemoteOs::Unix => unix_script(machine, path, &[], UNIX_LOAD_REPO, &[]),
        RemoteOs::Windows => windows_script(machine, &[], &windows_load_repo(path)),
    };
    let output = ssh::run(&machine.target, &line, None, READING)?;
    let checked = ssh::check(output, &[0])?;
    let out = command::after_mark(&checked)?;
    parse_load_repo(out, path, name)
}

fn parse_load_repo(out: &[u8], path: &str, name: String) -> Result<Repo> {
    let text = String::from_utf8_lossy(out);
    let mut sections = split_sections(&text);
    let meta = sections
        .next()
        .ok_or_else(|| MachineError::other("The machine's answer was cut short"))?;
    let merge_msg = sections.next().unwrap_or_default();
    let branches_out = sections.next().unwrap_or_default();
    let remotes_out = sections.next().unwrap_or_default();
    let worktrees_out = sections.next().unwrap_or_default();
    let status_out = sections
        .next()
        .ok_or_else(|| MachineError::other("The machine's answer was cut short"))?;

    let mut operation = None;
    let mut last_commit_time = None;
    let mut unpub: u32 = 0;
    let mut fetch_head = None;
    for line in meta.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(op) = line.strip_prefix("op=") {
            operation = parse_operation(op.trim());
        } else if let Some(ct) = line.strip_prefix("ct=") {
            last_commit_time = ct.trim().parse::<i64>().ok();
        } else if let Some(n) = line.strip_prefix("unpub=") {
            unpub = n.trim().parse::<u32>().unwrap_or(0);
        } else if let Some(fh) = line.strip_prefix("fh=") {
            fetch_head = fh
                .trim()
                .parse::<u64>()
                .ok()
                .map(|secs| UNIX_EPOCH + Duration::from_secs(secs));
        }
    }

    let mut status: RepoStatus = crate::git::status::parse(status_out);
    let branches = crate::git::branch::parse(branches_out);
    let remotes = crate::git::remote::parse(remotes_out);
    if status.needs_publish() && status.head.is_some() && !remotes.is_empty() {
        status.unpublished = unpub;
    }
    let prepared_message =
        operation.and_then(|_| crate::git::merge::clean_prepared_message(merge_msg));
    let mut worktrees = crate::git::worktree::parse(worktrees_out);
    if worktrees.len() <= 1 {
        worktrees.clear();
    } else {
        let trimmed = path.trim_end_matches(['/', '\\']);
        if let Some(own) = worktrees
            .iter_mut()
            .find(|wt| wt.path.to_string_lossy().trim_end_matches(['/', '\\']) == trimmed)
        {
            own.path = PathBuf::from(path);
        }
    }

    Ok(Repo {
        path: PathBuf::from(path),
        name,
        status,
        branches,
        remotes,
        last_commit_time,
        fetch_head,
        error: None,
        operation,
        prepared_message,
        worktrees,
    })
}

fn split_sections(text: &str) -> impl Iterator<Item = &str> {
    // Handles both `\n@@REVDELTA_SEC@@\n` and `\r\n@@REVDELTA_SEC@@\r\n` as
    // well as a marker right at line start.
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(SEC) {
        let before = rest[..at].strip_suffix('\n').unwrap_or(&rest[..at]);
        let before = before.strip_suffix('\r').unwrap_or(before);
        parts.push(before);
        let after = &rest[at + SEC.len()..];
        let after = after.strip_prefix('\r').unwrap_or(after);
        rest = after.strip_prefix('\n').unwrap_or(after);
    }
    parts.push(rest);
    parts.into_iter()
}

pub(crate) fn parse_operation(name: &str) -> Option<Operation> {
    match name {
        "rebase" => Some(Operation::Rebase),
        "merge" => Some(Operation::Merge),
        "cherry-pick" => Some(Operation::CherryPick),
        "revert" => Some(Operation::Revert),
        _ => None,
    }
}

// --- Merge / git-dir helpers -------------------------------------------------

const UNIX_IN_PROGRESS: &str = r#"[ -d "$D" ] || exit 3
gd=$(g rev-parse --absolute-git-dir </dev/null) || exit 4
if [ -d "$gd/rebase-merge" ] || [ -d "$gd/rebase-apply" ]; then echo rebase
elif [ -f "$gd/MERGE_HEAD" ]; then echo merge
elif [ -f "$gd/CHERRY_PICK_HEAD" ]; then echo cherry-pick
elif [ -f "$gd/REVERT_HEAD" ]; then echo revert
fi
"#;

pub fn in_progress(machine: &Machine, path: &str) -> Result<Option<Operation>> {
    let line = match machine.os() {
        RemoteOs::Unix => unix_script(machine, path, &[], UNIX_IN_PROGRESS, &[]),
        RemoteOs::Windows => {
            let body = format!(
                r#"$d={dir}
$gd=(C {git_dir} $d).Trim();if($global:code){{exit 4}}
if((Test-Path -LiteralPath "$gd/rebase-merge") -or (Test-Path -LiteralPath "$gd/rebase-apply")){{W "rebase`n"}}elseif(Test-Path -LiteralPath "$gd/MERGE_HEAD"){{W "merge`n"}}elseif(Test-Path -LiteralPath "$gd/CHERRY_PICK_HEAD"){{W "cherry-pick`n"}}elseif(Test-Path -LiteralPath "$gd/REVERT_HEAD"){{W "revert`n"}}
"#,
                dir = ps_quote(path),
                git_dir = ps_args(&["rev-parse", "--absolute-git-dir"]),
            );
            windows_script(machine, &[], &body)
        }
    };
    let out = ssh::check(ssh::run(&machine.target, &line, None, READING)?, &[0])?;
    let text = String::from_utf8_lossy(command::after_mark(&out)?);
    Ok(parse_operation(text.trim()))
}

const UNIX_REBASE_HEAD: &str = r#"[ -d "$D" ] || exit 3
gd=$(g rev-parse --absolute-git-dir </dev/null) || exit 4
for f in rebase-merge rebase-apply; do
  if [ -f "$gd/$f/head-name" ]; then cat "$gd/$f/head-name"; exit 0; fi
done
"#;

pub fn rebase_head_name(machine: &Machine, path: &str) -> Result<Option<String>> {
    let line = match machine.os() {
        RemoteOs::Unix => unix_script(machine, path, &[], UNIX_REBASE_HEAD, &[]),
        RemoteOs::Windows => {
            let body = format!(
                r#"$d={dir}
$gd=(C {git_dir} $d).Trim();if($global:code){{exit 4}}
foreach($f in @('rebase-merge','rebase-apply')){{$p="$gd/$f/head-name";if(Test-Path -LiteralPath $p){{W (Get-Content -LiteralPath $p -Raw);exit 0}}}}
"#,
                dir = ps_quote(path),
                git_dir = ps_args(&["rev-parse", "--absolute-git-dir"]),
            );
            windows_script(machine, &[], &body)
        }
    };
    let out = ssh::check(ssh::run(&machine.target, &line, None, READING)?, &[0])?;
    let text = String::from_utf8_lossy(command::after_mark(&out)?)
        .trim()
        .to_string();
    Ok((!text.is_empty()).then_some(text))
}

pub fn path_exists(machine: &Machine, full_path: &str) -> Result<bool> {
    let line = match machine.os() {
        RemoteOs::Unix => {
            let script = format!(
                "echo {}; if [ -e \"$1\" ]; then echo 1; else echo 0; fi",
                command::MARK
            );
            sh_join(&["sh", "-c", &script, "sh", full_path])
        }
        RemoteOs::Windows => {
            let body = format!(
                "W \"{}\\n\"\nif(Test-Path -LiteralPath {}){{W \"1\\n\"}}else{{W \"0\\n\"}}",
                command::MARK,
                ps_quote(full_path)
            );
            super::quote::powershell(&format!(
                "$o=[Console]::OpenStandardOutput();function W([string]$s){{$b=[Text.Encoding]::UTF8.GetBytes($s);$o.Write($b,0,$b.Length);$o.Flush()}}\n{body}"
            ))
        }
    };
    let out = ssh::check(ssh::run(&machine.target, &line, None, READING)?, &[0])?;
    let text = String::from_utf8_lossy(command::after_mark(&out)?);
    Ok(text.trim() == "1")
}

// --- Remote filesystem operations --------------------------------------------

const UNIX_READ_DIR: &str = r#"d=$1
[ -d "$d" ] || exit 3
for p in "$d"/* "$d"/.*; do
  [ -e "$p" ] || [ -L "$p" ] || continue
  n=${p##*/}
  case "$n" in .|..|.git|.DS_Store) continue ;; esac
  if [ -d "$p" ]; then printf 'D\t%s\n' "$n"; else printf 'F\t%s\n' "$n"; fi
done
exit 0
"#;

/// Lists direct children of `dir` on `machine` (folders first, case-insensitive
/// alphabetical), skipping `.git` and `.DS_Store`.
pub fn read_dir(machine: &Machine, dir: &str) -> Result<Vec<DirEntry>> {
    let line = match machine.os() {
        RemoteOs::Unix => {
            let script = format!("echo {}\n{UNIX_READ_DIR}", command::MARK);
            sh_join(&["sh", "-c", &script, "sh", dir])
        }
        RemoteOs::Windows => {
            let body = format!(
                r#"$o=[Console]::OpenStandardOutput()
function W([string]$s){{$b=[Text.Encoding]::UTF8.GetBytes($s);$o.Write($b,0,$b.Length);$o.Flush()}}
W "{mark}`n"
$d={dir}
if(-not(Test-Path -LiteralPath $d -PathType Container)){{exit 3}}
foreach($c in @(Get-ChildItem -LiteralPath $d -Force -ErrorAction SilentlyContinue)){{
  if($c.Name -eq '.git' -or $c.Name -eq '.DS_Store'){{continue}}
  $k=if($c.PSIsContainer){{'D'}}else{{'F'}}
  W "$k`t$($c.Name)`n"
}}
exit 0"#,
                mark = command::MARK,
                dir = ps_quote(dir),
            );
            super::quote::powershell(&body)
        }
    };
    let output = ssh::run(&machine.target, &line, None, READING)?;
    let out = ssh::check(output, &[0])?;
    let text = String::from_utf8_lossy(command::after_mark(&out)?);
    let mut entries: Vec<DirEntry> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            let (kind, name) = line.split_once('\t')?;
            if name.is_empty() {
                return None;
            }
            Some(DirEntry {
                name: name.to_string(),
                is_dir: kind == "D",
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

/// The drives of a Windows machine that can be read (`C:\`, `D:\`); `/`
/// on any other.
pub fn drives(machine: &Machine) -> Result<Vec<String>> {
    if machine.os() != RemoteOs::Windows {
        return Ok(vec!["/".to_string()]);
    }
    let body = format!(
        r#"$o=[Console]::OpenStandardOutput()
function W([string]$s){{$b=[Text.Encoding]::UTF8.GetBytes($s);$o.Write($b,0,$b.Length);$o.Flush()}}
W "{mark}`n"
foreach($d in [IO.DriveInfo]::GetDrives()){{if($d.IsReady){{W "$($d.Name)`n"}}}}
exit 0"#,
        mark = command::MARK,
    );
    let line = super::quote::powershell(&body);
    let out = ssh::check(ssh::run(&machine.target, &line, None, READING)?, &[0])?;
    let text = String::from_utf8_lossy(command::after_mark(&out)?);
    Ok(text
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect())
}

const UNIX_READ_FILE: &str = r#"p=$1; max=$2
[ -f "$p" ] || { echo "No such file" >&2; exit 3; }
sz=$(wc -c < "$p" 2>/dev/null | tr -d ' \t') || { echo "Could not read file" >&2; exit 1; }
if [ "$sz" -gt "$max" ]; then
  echo "$sz" >&2
  exit 5
fi
printf '%s\n' '@@MARK@@'
cat -- "$p"
"#;

/// Reads raw bytes of `full_path` on `machine`, refusing files larger than
/// `max_bytes`.
pub fn read_file(machine: &Machine, full_path: &str, max_bytes: u64) -> Result<Vec<u8>> {
    match read_file_inner(machine, full_path, max_bytes) {
        Ok(Some(bytes)) => Ok(bytes),
        Ok(None) => Err(MachineError::new(
            ErrorKind::NoRepository,
            "Could not open file: No such file or directory",
        )),
        Err(err) => Err(err),
    }
}

/// Like [`read_file`], returning `Ok(None)` when the file does not exist.
pub fn read_file_if_exists(
    machine: &Machine,
    full_path: &str,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>> {
    read_file_inner(machine, full_path, max_bytes)
}

fn read_file_inner(machine: &Machine, full_path: &str, max_bytes: u64) -> Result<Option<Vec<u8>>> {
    let max_s = max_bytes.to_string();
    let line = match machine.os() {
        RemoteOs::Unix => {
            let script = UNIX_READ_FILE.replace("@@MARK@@", command::MARK);
            sh_join(&["sh", "-c", &script, "sh", full_path, &max_s])
        }
        RemoteOs::Windows => {
            let body = format!(
                r#"$p={path};$max=[int64]{max}
if(-not(Test-Path -LiteralPath $p -PathType Leaf)){{[Console]::Error.WriteLine('No such file');exit 3}}
$fi=Get-Item -LiteralPath $p
if($fi.Length -gt $max){{[Console]::Error.WriteLine($fi.Length);exit 5}}
$o=[Console]::OpenStandardOutput()
$m=[Text.Encoding]::UTF8.GetBytes("{mark}`n");$o.Write($m,0,$m.Length)
$fs=[IO.File]::OpenRead($p);try{{$fs.CopyTo($o)}}finally{{$fs.Dispose()}}
$o.Flush()
exit 0"#,
                path = ps_quote(full_path),
                max = max_bytes,
                mark = command::MARK,
            );
            super::quote::powershell(&body)
        }
    };
    let output = ssh::run(&machine.target, &line, None, READING)?;
    match output.code {
        Some(0) => Ok(Some(command::after_mark(&output.stdout)?.to_vec())),
        Some(3) => Ok(None),
        Some(5) => {
            let size = output.stderr.trim().parse::<u64>().unwrap_or(max_bytes + 1);
            Err(MachineError::other(format!(
                "File is too large to show ({:.1} MB).",
                size as f64 / (1024. * 1024.)
            )))
        }
        _ => Err(ssh::error(&output)),
    }
}

/// Reads a remote UTF-8 text file for the editor, matching `crate::tree::read_text`.
pub fn read_text(machine: &Machine, full_path: &str, max_bytes: u64) -> Result<String> {
    let bytes = read_file(machine, full_path, max_bytes)?;
    String::from_utf8(bytes).map_err(|_| MachineError::other("Binary file; nothing to show."))
}

const UNIX_WRITE_FILE: &str = r#"p=$1
tmp="${p}.revdelta.tmp.$$"
if cat > "$tmp" 2>/dev/null && mv -f -- "$tmp" "$p" 2>/dev/null; then
  exit 0
fi
rm -f -- "$tmp" 2>/dev/null || true
cat > "$p"
"#;

/// Writes `bytes` to `full_path` on `machine` over SSH stdin (atomic temp+mv
/// on Unix where permitted).
pub fn write_file(machine: &Machine, full_path: &str, bytes: &[u8]) -> Result<()> {
    let line = match machine.os() {
        RemoteOs::Unix => sh_join(&["sh", "-c", UNIX_WRITE_FILE, "sh", full_path]),
        RemoteOs::Windows => {
            let body = format!(
                r#"$p={path}
$in=[Console]::OpenStandardInput()
$fs=[IO.File]::Create($p);try{{$in.CopyTo($fs)}}finally{{$fs.Dispose()}}
exit 0"#,
                path = ps_quote(full_path),
            );
            super::quote::powershell(&body)
        }
    };
    let output = ssh::run(&machine.target, &line, Some(bytes), READING)?;
    ssh::check(output, &[0]).map(drop)
}

/// Permanently removes `paths` on `machine` (used after explicit confirmation
/// since there is no portable remote Trash over SSH).
pub fn delete_paths(machine: &Machine, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let line = match machine.os() {
        RemoteOs::Unix => {
            let mut words = vec!["rm", "-rf", "--"];
            words.extend(paths.iter().map(String::as_str));
            sh_join(&words)
        }
        RemoteOs::Windows => {
            let list: Vec<String> = paths.iter().map(|p| ps_quote(p)).collect();
            let body = format!(
                "$ErrorActionPreference='Stop'\nforeach($p in @({})){{Remove-Item -LiteralPath $p -Recurse -Force}}",
                list.join(",")
            );
            super::quote::powershell(&body)
        }
    };
    let output = ssh::run(&machine.target, &line, None, READING)?;
    ssh::check(output, &[0]).map(drop)
}

// --- Untracked line counting (for Stats) -------------------------------------

const UNIX_COUNT_UNTRACKED: &str = r#"max=$1; shift
cd -- "$D" || exit 3
for p in "$@"; do
  if [ ! -f "$p" ]; then echo S; continue; fi
  sz=$(wc -c < "$p" 2>/dev/null | tr -d ' \t') || { echo S; continue; }
  if [ "$sz" -gt "$max" ]; then echo S; continue; fi
  if [ "$sz" -eq 0 ]; then echo 0; continue; fi
  if LC_ALL=C grep -qU "$(printf '\0')" "$p" 2>/dev/null; then
    echo B
  else
    n=$(wc -l < "$p" 2>/dev/null | tr -d ' \t')
    last=$(tail -c 1 "$p" 2>/dev/null | od -An -tx1 | tr -d ' \t\n')
    if [ "$last" != "0a" ]; then n=$((n + 1)); fi
    echo "$n"
  fi
done
exit 0
"#;

/// Counts lines of up to `rel_paths` untracked files on `machine` in batched
/// calls (returning `Some(Some(lines))` for text, `Some(None)` for binary,
/// `None` for skipped/missing/too large).
pub fn count_untracked_lines(
    machine: &Machine,
    root: &str,
    rel_paths: &[String],
    max_read: u64,
) -> Result<Vec<Option<Option<u32>>>> {
    let mut results = Vec::with_capacity(rel_paths.len());
    // Chunk arguments so command lines always stay well within OS limits.
    for chunk in rel_paths.chunks(80) {
        let max_s = max_read.to_string();
        let line = match machine.os() {
            RemoteOs::Unix => {
                let mut args = vec![max_s.as_str()];
                args.extend(chunk.iter().map(String::as_str));
                unix_script(machine, root, &[], UNIX_COUNT_UNTRACKED, &args)
            }
            RemoteOs::Windows => {
                let list: Vec<String> = chunk.iter().map(|p| ps_quote(p)).collect();
                let body = format!(
                    r#"$d={dir};$max=[int64]{max}
foreach($r in @({list})){{
  $p=Join-Path $d $r
  if(-not(Test-Path -LiteralPath $p -PathType Leaf)){{W "S`n";continue}}
  $fi=Get-Item -LiteralPath $p
  if($fi.Length -gt $max){{W "S`n";continue}}
  $b=[IO.File]::ReadAllBytes($p)
  if($b -contains 0){{W "B`n";continue}}
  if($b.Length -eq 0){{W "0`n";continue}}
  $n=0;foreach($x in $b){{if($x -eq 10){{$n++}}}}
  if($b[$b.Length-1] -ne 10){{$n++}}
  W "$n`n"
}}
exit 0"#,
                    dir = ps_quote(root),
                    max = max_read,
                    list = list.join(","),
                );
                windows_script(machine, &[], &body)
            }
        };
        let out = ssh::check(ssh::run(&machine.target, &line, None, READING)?, &[0])?;
        let text = String::from_utf8_lossy(command::after_mark(&out)?);
        for line in text.lines() {
            let line = line.trim();
            match line {
                "S" | "" => results.push(None),
                "B" => results.push(Some(None)),
                num => results.push(num.parse::<u32>().ok().map(Some)),
            }
        }
    }
    Ok(results)
}

// --- Remote Search (1 SSH roundtrip: git ls-files + git grep) ----------------

/// Searches files and text inside `root` on `machine` in ONE SSH roundtrip
/// using `git ls-files` (fuzzy-matched locally) and `git grep` (for line
/// matches).
pub fn search_repo(
    machine: &Machine,
    root: &str,
    query: &str,
    options: Options,
) -> Result<Results> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Results::default());
    }
    // Validate regex locally before spending an SSH roundtrip so errors
    // surface instantaneously.
    let pattern = search::text_pattern(query, options).map_err(MachineError::other)?;

    let mut grep_args: Vec<&str> = vec!["grep", "-n", "-I", "--no-color", "--untracked", "-z"];
    if !options.case_sensitive {
        grep_args.push("-i");
    }
    if options.whole_word {
        grep_args.push("-w");
    }
    if options.regex {
        grep_args.push("-E");
    } else {
        grep_args.push("-F");
    }
    grep_args.push("-e");
    grep_args.push(query);

    let line = match machine.os() {
        RemoteOs::Unix => {
            let script = r#"[ -d "$D" ] || exit 3
g ls-files --cached --others --exclude-standard -z </dev/null 2>/dev/null || true
printf '\n@@REVDELTA_SEC@@\n'
g "$@" </dev/null 2>/dev/null
rc=$?
[ "$rc" -eq 0 ] || [ "$rc" -eq 1 ] && exit 0
exit "$rc"
"#;
            unix_script(machine, root, &[], script, &grep_args)
        }
        RemoteOs::Windows => {
            let body = format!(
                r#"$d={dir}
[void](G {ls} $d)
W "`n{SEC}`n"
$rc=(G {grep} $d)
if($rc -eq 0 -or $rc -eq 1){{exit 0}}
exit $rc
"#,
                dir = ps_quote(root),
                ls = ps_args(&[
                    "ls-files",
                    "--cached",
                    "--others",
                    "--exclude-standard",
                    "-z"
                ]),
                grep = ps_args(&grep_args),
            );
            windows_script(machine, &[], &body)
        }
    };

    let output = ssh::run(&machine.target, &line, None, SEARCHING)?;
    let out = ssh::check(output, &[0])?;
    let text = String::from_utf8_lossy(command::after_mark(&out)?);
    let mut sections = split_sections(&text);
    let ls_out = sections.next().unwrap_or_default();
    let grep_out = sections.next().unwrap_or_default();

    // 1. Fuzzy file-name matches (identical scoring to local search.rs).
    let mut names: Vec<(i64, NameMatch)> = ls_out
        .split('\0')
        .filter(|rel| !rel.is_empty())
        .filter_map(|rel| {
            let (score, positions) = search::fuzzy(query, rel, options.case_sensitive)?;
            Some((
                score,
                NameMatch {
                    path: PathBuf::from(rel),
                    rel: rel.to_string(),
                    positions,
                },
            ))
        })
        .collect();
    let name_total = names.len();
    names.sort_by(|(sa, a), (sb, b)| sb.cmp(sa).then_with(|| a.rel.cmp(&b.rel)));
    let names: Vec<NameMatch> = names.into_iter().take(60).map(|(_, m)| m).collect();

    // 2. Parse `git grep -n -I -z` output: `<path>\0<line_no>\0<line_text>\n`.
    let mut files: Vec<FileMatches> = Vec::new();
    let mut line_total = 0usize;
    let mut truncated = false;
    for raw in grep_out.split('\n') {
        if raw.is_empty() {
            continue;
        }
        let mut parts = raw.splitn(3, '\0');
        let (Some(rel), Some(line_no), Some(line_text)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(line_1based) = line_no.parse::<usize>() else {
            continue;
        };
        let line_text = line_text.trim_end_matches('\r');
        let ranges: Vec<std::ops::Range<usize>> = pattern
            .find_iter(line_text)
            .map(|m| m.start()..m.end())
            .collect();
        if ranges.is_empty() {
            continue;
        }
        if line_total >= MAX_LINES {
            truncated = true;
            break;
        }
        let (preview, preview_ranges) = search::preview_line(line_text, &ranges);
        let hit = LineMatch {
            line: line_1based.saturating_sub(1),
            first: ranges[0].clone(),
            preview,
            ranges: preview_ranges,
        };
        if files.last().is_some_and(|f| f.rel == rel) {
            files.last_mut().unwrap().lines.push(hit);
        } else {
            files.push(FileMatches {
                path: PathBuf::from(rel),
                rel: rel.to_string(),
                lines: vec![hit],
            });
        }
        line_total += 1;
    }

    Ok(Results {
        names,
        name_total,
        files,
        line_total,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_ops_scripts_fit_cmds_line_limit() {
        let machine = Machine {
            os: Some(RemoteOs::Windows),
            git: Some(r"C:\Program Files\Git\cmd\git.exe".into()),
            ..Machine::new("pc", "me@pc", &[])
        };
        let long = format!(r"C:\Users\me\{}", "deep\\".repeat(12));
        let load = windows_script(&machine, &[], &windows_load_repo(&long));
        assert!(load.len() < 8000, "load_repo: {}", load.len());
    }
}
