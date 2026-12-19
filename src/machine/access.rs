//! Getting into a machine the first time, without a terminal. Every other
//! call runs ssh in batch mode ([`ssh::run`]), which refuses to ask
//! anything: a host key it has never seen fails it, and so does a machine
//! that wants a password. Here the user answers those questions in the
//! app instead:
//!
//! - A new host key is read into a file of its own ([`read_host_key`]),
//!   shown by its fingerprint, and written to the user's known hosts only
//!   once they trust it ([`trust`]). A key that *changed* is never offered:
//!   that is ssh's warning of a machine in between.
//! - A machine that refuses the user's key gets it, as `ssh-copy-id` does:
//!   signed in to once with a password the user types into the app
//!   ([`install_with_password`]), which ssh asks this program for through
//!   `SSH_ASKPASS` ([`answer_askpass`]) and nothing keeps; or through
//!   another machine that already gets in ([`install_through`]), for a
//!   machine with no password to type (Windows takes no empty one, nor a
//!   PIN). A key is made (`~/.ssh/id_ed25519`) when the user has none.
//!
//! After that, batch mode gets in like it would after a terminal session.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use sha2::{Digest as _, Sha256};

use super::quote::{powershell, ps_quote, sh_join, sh_quote};
use super::remote::{POLYGLOT, answered_windows};
use super::ssh::{self, Output};
use super::{Machine, MachineError, Result};

/// The environment variable holding the password while ssh runs this
/// program to ask for it.
const ASKPASS_SECRET: &str = "REVDELTA_ASKPASS_SECRET";

/// How long a first connection may take, a password sign-in included.
const SETTING_UP: Duration = Duration::from_secs(60);

// --- Answering ssh's password prompt -------------------------------------------

/// When ssh started this program to ask for a password (`SSH_ASKPASS`), it
/// prints the password it was given and the code to exit with is
/// returned; `None` when it was started as the app. Only a password is
/// answered: never whether to trust a host key, a key's passphrase, a new
/// password or a one-time code, which fail the sign-in instead.
pub fn answer_askpass() -> Option<i32> {
    let secret = std::env::var_os(ASKPASS_SECRET)?;
    let prompt = std::env::args().nth(1).unwrap_or_default();
    if !is_password_prompt(&prompt) {
        return Some(1);
    }
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    let written = out
        .write_all(secret.to_string_lossy().as_bytes())
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.flush());
    Some(if written.is_ok() { 0 } else { 1 })
}

/// Whether ssh's `prompt` asks for the account's password: `me@mac's
/// password:`, `(me@mac) Password:`.
fn is_password_prompt(prompt: &str) -> bool {
    let prompt = prompt.to_lowercase();
    prompt.contains("password")
        && !prompt.contains("passphrase")
        && !prompt.contains("new password")
        && !prompt.contains("yes/no")
}

// --- Host keys -------------------------------------------------------------------

/// A host key seen for the first time, not yet trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewHostKey {
    /// The destination it was read from.
    pub target: String,
    /// The key's kind and fingerprint, as ssh shows them: `ED25519`,
    /// `SHA256:…`.
    pub prints: Vec<(String, String)>,
    /// Its known-hosts lines, written as ssh wrote them (hashed when the
    /// user's config says so).
    lines: Vec<String>,
}

/// Whether a host key failure is a key that *changed*: unlike a new one,
/// it is never offered to trust.
pub fn host_key_changed(err: &MachineError) -> bool {
    let text = err.message.to_lowercase();
    text.contains("identification has changed")
        || text.contains("has changed and you have requested strict checking")
        || text.contains("differs from the key for the ip address")
}

/// Reads the host key `target` shows, without trusting it: ssh accepts it
/// into a known-hosts file of its own, which is read back and deleted.
/// Blocking: run on a background thread.
pub fn read_host_key(target: &str) -> Result<NewHostKey> {
    ssh::check_target(target)?;
    let dir = scratch_dir();
    let file = dir.join(format!(
        "known-hosts-{}-{}",
        std::process::id(),
        super::now_nanos()
    ));
    std::fs::write(&file, "")
        .map_err(|err| MachineError::other(format!("Could not write {}: {err}", file.display())))?;
    let _gone = Remove(file.clone());
    // Forward slashes: ssh reads a backslash in a quoted option as an
    // escape, and Windows' OpenSSH takes either.
    let path = file.to_string_lossy().replace('\\', "/");
    let (program, _) = ssh::program();
    let args = options(&[
        "BatchMode=yes",
        "ConnectTimeout=10",
        "ControlMaster=no",
        "ControlPath=none",
        "StrictHostKeyChecking=accept-new",
        &format!("UserKnownHostsFile=\"{path}\""),
        // The key the connection was made with, not every one the
        // machine has (which it would send once signed in).
        "UpdateHostKeys=no",
    ]);
    // Signed in or not, the key is in the file by then.
    let output = ssh::run_with(target, &program, args, &[], "exit", None, SETTING_UP)?;
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect();
    if lines.is_empty() {
        return Err(ssh::error(&output));
    }
    let prints = lines.iter().filter_map(|line| fingerprint(line)).collect();
    Ok(NewHostKey {
        target: target.to_string(),
        prints,
        lines,
    })
}

/// Writes `key` into the user's known hosts, the first file their ssh
/// config names (`~/.ssh/known_hosts`): from now on ssh trusts it.
/// Blocking: run on a background thread.
pub fn trust(key: &NewHostKey) -> Result<()> {
    let file = known_hosts_file(&key.target)
        .ok_or_else(|| MachineError::other("Could not find your ~/.ssh folder"))?;
    if let Some(dir) = file.parent()
        && !dir.is_dir()
    {
        std::fs::create_dir_all(dir).map_err(|err| {
            MachineError::other(format!("Could not make {}: {err}", dir.display()))
        })?;
        ssh::private(dir);
    }
    append_lines(&file, &key.lines)
        .map_err(|err| MachineError::other(format!("Could not write {}: {err}", file.display())))
}

/// `line`'s key kind and SHA256 fingerprint, as `ssh-keygen -l` shows them.
fn fingerprint(line: &str) -> Option<(String, String)> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let at = words.iter().position(|word| is_key_type(word))?;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(words.get(at + 1)?)
        .ok()?;
    let digest = Sha256::digest(&blob);
    let print = base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest.as_slice());
    Some((key_kind(words[at]), format!("SHA256:{print}")))
}

fn is_key_type(word: &str) -> bool {
    word.starts_with("ssh-") || word.starts_with("ecdsa-") || word.starts_with("sk-")
}

/// `ssh-ed25519` as ssh names it to people: `ED25519`.
fn key_kind(kind: &str) -> String {
    let security_key = kind.starts_with("sk-");
    let name = if kind.contains("ed25519") {
        "ED25519"
    } else if kind.contains("ecdsa") {
        "ECDSA"
    } else if kind.contains("rsa") {
        "RSA"
    } else if kind.contains("dss") {
        "DSA"
    } else {
        return kind.to_string();
    };
    if security_key {
        format!("{name}-SK")
    } else {
        name.to_string()
    }
}

// --- The user's key --------------------------------------------------------------

/// The public key ssh signs in to a machine with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    /// Its line, as `authorized_keys` takes it.
    pub line: String,
    /// The `.pub` file it is in.
    pub path: PathBuf,
    /// Whether it was made just now.
    pub made: bool,
}

impl PublicKey {
    /// Its kind and base64 blob, which name it whatever its comment.
    fn blob(&self) -> String {
        let words: Vec<&str> = self.line.split_whitespace().collect();
        match words.iter().position(|word| is_key_type(word)) {
            Some(at) => words[at..(at + 2).min(words.len())].join(" "),
            None => self.line.clone(),
        }
    }
}

/// The public key ssh offers `target` first, of the user's key files (as
/// their ssh config lists them); a new one (`~/.ssh/id_ed25519`, with no
/// passphrase, as batch mode needs) when they have none.
/// Blocking: run on a background thread.
pub fn public_key(target: &str) -> Result<PublicKey> {
    let home = dirs::home_dir().ok_or_else(|| MachineError::other("No home folder"))?;
    let listed: Vec<PathBuf> = ssh_config(target)
        .into_iter()
        .filter(|(key, _)| key == "identityfile")
        .map(|(_, value)| expand_home(&value, &home))
        .collect();
    let candidates = if listed.is_empty() {
        ["id_ed25519", "id_ecdsa", "id_rsa"]
            .iter()
            .map(|name| home.join(".ssh").join(name))
            .collect()
    } else {
        listed
    };
    for private in &candidates {
        // A security key's needs a touch for every call.
        if private.to_string_lossy().ends_with("_sk") {
            continue;
        }
        let path = with_pub(private);
        if let Some(line) = read_public_key(&path) {
            return Ok(PublicKey {
                line,
                path,
                made: false,
            });
        }
    }
    let private = home.join(".ssh").join("id_ed25519");
    if private.exists() {
        return Err(MachineError::other(format!(
            "Your key {} has no public half beside it ({}.pub). Make it with “ssh-keygen -y -f {} > {}.pub”.",
            private.display(),
            private.display(),
            private.display(),
            private.display()
        )));
    }
    make_key(&private)?;
    let path = with_pub(&private);
    let line = read_public_key(&path)
        .ok_or_else(|| MachineError::other(format!("ssh-keygen made no {}", path.display())))?;
    Ok(PublicKey {
        line,
        path,
        made: true,
    })
}

fn with_pub(private: &Path) -> PathBuf {
    let mut name = private.as_os_str().to_owned();
    name.push(".pub");
    PathBuf::from(name)
}

fn read_public_key(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    line.split_whitespace()
        .next()
        .is_some_and(is_key_type)
        .then(|| line.to_string())
}

/// Makes an ed25519 key with no passphrase at `private`.
fn make_key(private: &Path) -> Result<()> {
    if let Some(dir) = private.parent()
        && !dir.is_dir()
    {
        std::fs::create_dir_all(dir).map_err(|err| {
            MachineError::other(format!("Could not make {}: {err}", dir.display()))
        })?;
        ssh::private(dir);
    }
    let program = keygen_program();
    let output = crate::app::background_command(&program)
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(private)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| {
            MachineError::other(format!(
                "Could not run {}: {err}",
                program.to_string_lossy()
            ))
        })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(MachineError::other(format!(
            "ssh-keygen could not make a key: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

/// `ssh-keygen`, beside the ssh in use when that is a path.
fn keygen_program() -> OsString {
    let (ssh, _) = ssh::program();
    let ssh = PathBuf::from(ssh);
    if ssh.is_absolute()
        && let Some(dir) = ssh.parent()
    {
        let name = if cfg!(windows) {
            "ssh-keygen.exe"
        } else {
            "ssh-keygen"
        };
        let beside = dir.join(name);
        if beside.is_file() {
            return beside.into_os_string();
        }
    }
    crate::app::find_program("ssh-keygen")
        .map_or_else(|| OsString::from("ssh-keygen"), PathBuf::into_os_string)
}

// --- Putting the key on the machine ------------------------------------------------

/// What putting the key on a machine did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub key: PublicKey,
    /// The machine had it already.
    pub already: bool,
}

/// Signs in to `target` once with `password` and adds the user's public
/// key to the keys it lets in. The password goes to ssh only, through
/// this program ([`answer_askpass`]), and is kept nowhere.
/// Blocking: run on a background thread.
pub fn install_with_password(target: &str, password: &str) -> Result<Installed> {
    ssh::check_target(target)?;
    let key = public_key(target)?;
    let (program, _) = ssh::program();
    let exe = std::env::current_exe()
        .map_err(|err| MachineError::other(format!("Could not find RevDelta itself: {err}")))?;
    let mut envs: Vec<(&str, OsString)> = vec![
        ("SSH_ASKPASS", exe.into_os_string()),
        ("SSH_ASKPASS_REQUIRE", "force".into()),
        (ASKPASS_SECRET, password.into()),
    ];
    // ssh before 8.4 asks a program only with a display set.
    if std::env::var_os("DISPLAY").is_none() {
        envs.push(("DISPLAY", ":0".into()));
    }
    let args = options(&[
        "BatchMode=no",
        "ConnectTimeout=10",
        "ControlMaster=no",
        "ControlPath=none",
        // The host key is checked first, in the app ([`trust`]).
        "StrictHostKeyChecking=yes",
        "PubkeyAuthentication=no",
        "PreferredAuthentications=keyboard-interactive,password",
        "NumberOfPasswordPrompts=1",
    ]);
    let run = |command: &str, stdin: Option<&[u8]>| {
        ssh::run_with(
            target,
            &program,
            args.clone(),
            &envs,
            command,
            stdin,
            SETTING_UP,
        )
    };
    install(&key, run, "")
}

/// Adds the user's public key to the keys `target` lets in, through
/// `helper`, a Unix machine that gets in to `target` already: its own ssh
/// reaches `target` as it is written.
/// Blocking: run on a background thread.
pub fn install_through(helper: &Machine, target: &str) -> Result<Installed> {
    ssh::check_target(target)?;
    let key = public_key(target)?;
    let run = |command: &str, stdin: Option<&[u8]>| {
        let line = sh_join(&[
            "ssh",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-T",
            target,
            command,
        ]);
        ssh::run(&helper.target, &line, stdin, SETTING_UP)
    };
    install(&key, run, &format!("Through {}: ", helper.name))
}

/// Puts `key` on a machine with `run`, which runs a command line there:
/// the Unix script first, which says when the machine is Windows, then
/// the Windows one. `said` starts an error's message.
fn install(
    key: &PublicKey,
    run: impl Fn(&str, Option<&[u8]>) -> Result<Output>,
    said: &str,
) -> Result<Installed> {
    let fail = |err: MachineError| MachineError::new(err.kind, format!("{said}{}", err.message));
    let output = run(POLYGLOT, Some(unix_script(key).as_bytes())).map_err(fail)?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let windows = match mark(&text) {
        Some(Mark::Windows) => true,
        Some(mark) => return finish(key, mark, &output, said),
        None if output.code == Some(255) => return Err(fail(ssh::error(&output))),
        None => answered_windows(&text),
    };
    if !windows {
        return Err(fail(ssh::error(&output)));
    }
    let output = run(&powershell(&windows_script(key)), None).map_err(fail)?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    match mark(&text) {
        Some(mark) if mark != Mark::Windows => finish(key, mark, &output, said),
        _ => Err(fail(ssh::error(&output))),
    }
}

fn finish(key: &PublicKey, mark: Mark, output: &Output, said: &str) -> Result<Installed> {
    match mark {
        Mark::Added => Ok(Installed {
            key: key.clone(),
            already: false,
        }),
        Mark::Present => Ok(Installed {
            key: key.clone(),
            already: true,
        }),
        Mark::Failed(why) => Err(MachineError::other(format!(
            "{said}The key could not be added: {why}"
        ))),
        Mark::Windows => Err(MachineError::other(format!(
            "{said}{}",
            ssh::error(output).message
        ))),
    }
}

/// What the install scripts print.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mark {
    Added,
    Present,
    /// The Unix script ran in Git for Windows' `sh`.
    Windows,
    Failed(String),
}

fn mark(text: &str) -> Option<Mark> {
    text.lines().find_map(|line| {
        let line = line.trim();
        if let Some(why) = line.strip_prefix("revdelta-key-error=") {
            return Some(Mark::Failed(why.to_string()));
        }
        match line.strip_prefix("revdelta-key=")? {
            "added" => Some(Mark::Added),
            "present" => Some(Mark::Present),
            "windows" => Some(Mark::Windows),
            _ => None,
        }
    })
}

/// The script `sh -s` reads on a Unix machine, as `ssh-copy-id` does it:
/// `~/.ssh/authorized_keys` made private, the key added once. Every
/// command reads nothing from stdin, which is the script itself.
fn unix_script(key: &PublicKey) -> String {
    format!(
        r#"case $(uname -s </dev/null 2>/dev/null) in MINGW*|MSYS*|CYGWIN*) echo revdelta-key=windows; exit 0 ;; esac
umask 077
key={key}
blob={blob}
d="$HOME/.ssh"
f="$d/authorized_keys"
[ -d "$d" ] || mkdir -p "$d" </dev/null || {{ echo "revdelta-key-error=could not make $d"; exit 5; }}
[ -f "$f" ] || : > "$f" || {{ echo "revdelta-key-error=could not write $f"; exit 5; }}
chmod go-w "$d" "$f" </dev/null 2>/dev/null
if grep -qF -- "$blob" "$f" </dev/null; then echo revdelta-key=present; exit 0; fi
if [ -s "$f" ] && [ -n "$(tail -c 1 "$f" </dev/null)" ]; then echo >> "$f"; fi
printf '%s\n' "$key" >> "$f" || {{ echo "revdelta-key-error=could not write $f"; exit 5; }}
command -v restorecon >/dev/null 2>&1 && restorecon "$d" "$f" </dev/null >/dev/null 2>&1
echo revdelta-key=added
"#,
        key = sh_quote(&key.line),
        blob = sh_quote(&key.blob()),
    )
}

/// The PowerShell script for a Windows machine. Windows' OpenSSH reads an
/// administrator's keys from `administrators_authorized_keys` in
/// ProgramData (as its default `sshd_config` says), which must be
/// Administrators' and SYSTEM's alone; anyone else's from
/// `~\.ssh\authorized_keys`.
fn windows_script(key: &PublicKey) -> String {
    format!(
        r#"$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
try {{
$k={key};$b={blob}
$admin=[bool]([Security.Principal.WindowsIdentity]::GetCurrent().Groups|Where-Object {{ $_.Value -eq 'S-1-5-32-544' }})
$cfg=Join-Path $env:ProgramData 'ssh\sshd_config'
$shared=$false
if($admin -and (Test-Path -LiteralPath $cfg)){{$shared=[bool](Select-String -LiteralPath $cfg -Pattern '^\s*AuthorizedKeysFile\s+__PROGRAMDATA__/ssh/administrators_authorized_keys' -Quiet)}}
if($shared){{$f=Join-Path $env:ProgramData 'ssh\administrators_authorized_keys'}}else{{$d=Join-Path $env:USERPROFILE '.ssh';if(-not (Test-Path -LiteralPath $d)){{New-Item -ItemType Directory -Path $d|Out-Null}};$f=Join-Path $d 'authorized_keys'}}
$new=-not (Test-Path -LiteralPath $f)
$t=''
if(-not $new){{$t=[IO.File]::ReadAllText($f);if($t.Contains($b)){{Write-Output 'revdelta-key=present';exit 0}}}}
$pre='';if($t.Length -gt 0 -and -not $t.EndsWith("`n")){{$pre="`r`n"}}
[IO.File]::AppendAllText($f,$pre+$k+"`r`n",(New-Object Text.UTF8Encoding $false))
if($shared -and $new){{icacls.exe $f /inheritance:r /grant '*S-1-5-32-544:F' /grant '*S-1-5-18:F'|Out-Null}}
Write-Output 'revdelta-key=added'
}} catch {{ Write-Output ('revdelta-key-error='+$_.Exception.Message);exit 5 }}
"#,
        key = ps_quote(&key.line),
        blob = ps_quote(&key.blob()),
    )
}

// --- The user's ssh config ---------------------------------------------------------

/// `-o` and each of `values`.
fn options(values: &[&str]) -> Vec<String> {
    values
        .iter()
        .flat_map(|value| ["-o".to_string(), (*value).to_string()])
        .collect()
}

/// What the user's ssh config says for `target` (`ssh -G`), as lowercase
/// keys and their values; nothing when the ssh in use is not the system's
/// own (a test's stand-in).
fn ssh_config(target: &str) -> Vec<(String, String)> {
    let (program, real) = ssh::program();
    if !real || ssh::check_target(target).is_err() {
        return Vec::new();
    }
    let Ok(output) = crate::app::background_command(&program)
        .arg("-G")
        .arg(target)
        .stdin(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (key, value) = line.trim().split_once(' ')?;
            Some((key.to_lowercase(), value.trim().to_string()))
        })
        .collect()
}

/// The known-hosts file ssh writes for `target`: the first its config
/// names, else `~/.ssh/known_hosts`.
fn known_hosts_file(target: &str) -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let named = ssh_config(target)
        .into_iter()
        .find(|(key, _)| key == "userknownhostsfile")
        .and_then(|(_, value)| value.split_whitespace().next().map(str::to_string))
        .filter(|path| path != "none" && path != "/dev/null");
    Some(match named {
        Some(path) => expand_home(&path, &home),
        None => home.join(".ssh").join("known_hosts"),
    })
}

fn expand_home(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        Some(rest) => home.join(rest),
        None if path == "~" => home.to_path_buf(),
        None => PathBuf::from(path),
    }
}

/// Adds `lines` to the end of `file`, on a line of their own.
fn append_lines(file: &Path, lines: &[String]) -> std::io::Result<()> {
    use std::io::Write as _;
    let before = std::fs::read(file).unwrap_or_default();
    let mut text = String::new();
    if before.last().is_some_and(|last| *last != b'\n') {
        text.push('\n');
    }
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?
        .write_all(text.as_bytes())
}

/// A folder only the user may enter, for files that live a moment.
fn scratch_dir() -> PathBuf {
    if let Some(dir) = dirs::cache_dir().map(|dir| dir.join("revdelta-ssh"))
        && std::fs::create_dir_all(&dir).is_ok()
        && ssh::private(&dir)
    {
        return dir;
    }
    std::env::temp_dir()
}

/// Deletes a file when dropped.
struct Remove(PathBuf);

impl Drop for Remove {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIImbt1dspdkHMVZqJ3fojkCm3PHyvsQQON39nWm72u/K me@mac";

    #[test]
    fn only_a_password_prompt_is_answered() {
        for prompt in ["me@mac's password: ", "(me@mac) Password: ", "Password:"] {
            assert!(is_password_prompt(prompt), "{prompt}");
        }
        for prompt in [
            "Enter passphrase for key '/home/me/.ssh/id_ed25519': ",
            "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
            "Verification code: ",
            "New password: ",
            "",
        ] {
            assert!(!is_password_prompt(prompt), "{prompt}");
        }
    }

    #[test]
    fn fingerprints_read_as_ssh_keygen_shows_them() {
        // `ssh-keygen -lf` of the same key.
        let line = format!("|1|abc=|def= {}", &ED25519[..ED25519.rfind(' ').unwrap()]);
        assert_eq!(
            fingerprint(&line),
            Some((
                "ED25519".to_string(),
                "SHA256:ClR3/ysziNdI4YCLfySKgvbXNVyN3px94QVm8KScc4g".to_string()
            ))
        );
        assert_eq!(key_kind("ecdsa-sha2-nistp256"), "ECDSA");
        assert_eq!(key_kind("sk-ssh-ed25519@openssh.com"), "ED25519-SK");
        assert_eq!(fingerprint("@revoked host"), None);
    }

    #[test]
    fn only_a_changed_key_counts_as_changed() {
        let changed = MachineError::other(
            "@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\nHost key verification failed.",
        );
        let new = MachineError::other(
            "No ED25519 host key is known for box and you have requested strict checking.\nHost key verification failed.",
        );
        assert!(host_key_changed(&changed));
        assert!(!host_key_changed(&new));
    }

    #[test]
    fn marks_are_read() {
        assert_eq!(mark("noise\nrevdelta-key=added\n"), Some(Mark::Added));
        assert_eq!(mark("revdelta-key=present\r\n"), Some(Mark::Present));
        assert_eq!(
            mark("revdelta-key-error=Access is denied.\r\n"),
            Some(Mark::Failed("Access is denied.".to_string()))
        );
        assert_eq!(mark("revdelta-probe Windows_NT ; sh -s"), None);
    }

    /// The Unix script, run here as `sh -s` with a home of its own: the
    /// key is added once, after a last line with no newline, and the
    /// files are private.
    #[cfg(unix)]
    #[test]
    fn the_unix_script_adds_the_key_once() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".ssh")).unwrap();
        let keys = home.path().join(".ssh/authorized_keys");
        std::fs::write(&keys, "ssh-rsa AAAA other").unwrap();
        let key = PublicKey {
            line: format!("{ED25519} it's"),
            path: PathBuf::from("/x.pub"),
            made: false,
        };
        let run = || {
            let mut child = std::process::Command::new("sh")
                .arg("-s")
                .env("HOME", home.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(unix_script(&key).as_bytes())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        assert_eq!(mark(&run()), Some(Mark::Added));
        assert_eq!(mark(&run()), Some(Mark::Present));
        assert_eq!(
            std::fs::read_to_string(&keys).unwrap(),
            format!("ssh-rsa AAAA other\n{ED25519} it's\n")
        );
        let mode = std::fs::metadata(&keys).unwrap().permissions().mode();
        assert_eq!(mode & 0o022, 0, "{mode:o}");
    }

    #[test]
    fn lines_are_appended_on_lines_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("known_hosts");
        append_lines(&file, &["a key".to_string()]).unwrap();
        std::fs::write(&file, "a key\nno newline").unwrap();
        append_lines(&file, &["b key".to_string(), "c key".to_string()]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "a key\nno newline\nb key\nc key\n"
        );
    }

    #[test]
    fn a_key_is_named_by_its_kind_and_blob() {
        let key = PublicKey {
            line: ED25519.to_string(),
            path: PathBuf::new(),
            made: false,
        };
        assert_eq!(key.blob(), ED25519[..ED25519.rfind(' ').unwrap()]);
    }
}
