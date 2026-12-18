//! Command lines for a machine's login shell that run its git (or a script
//! around it) with the environment and `-c` options git gets here
//! (`crate::git::ENV`, `crate::git::CONFIG`): without them a path such as
//! `a[1].log` would be read as a pattern, and a prompt could hang the call.
//!
//! On Unix git runs through `env` by its absolute path, every word quoted
//! with [`sh_quote`]; a script runs as `sh -c '<script>' sh <args>…`, so
//! the script is the same text whatever the arguments. On Windows each is
//! a PowerShell script ([`quote::powershell`]) that starts git with .NET's
//! `Process`, copying its stdout as bytes: PowerShell's own way of running
//! a program would re-encode its output and, in Windows PowerShell 5.1,
//! drop the quotes inside arguments.
//!
//! Each prints [`MARK`] on a line before its output: a login shell may
//! print first (bash reads `~/.bashrc` even for a command run over ssh,
//! and some print a greeting there), and [`after_mark`] drops that.

use super::quote::{self, ps_quote, sh_join, win_join};
use super::{Machine, MachineError, RemoteOs, Result};
use crate::git::{CONFIG, ENV};

/// What git on a machine gets besides `crate::git::ENV`: its messages in
/// English whatever the machine's language (ssh may pass on the user's
/// own), as they are read to tell what went wrong ([`super::ssh::classify`]).
/// Only for calls to a machine: git here speaks the user's language.
pub(crate) const MESSAGES: [(&str, &str); 1] = [("LC_ALL", "C")];

/// The line every command prints before its own output.
pub(crate) const MARK: &str = "@revdelta-output@";

/// A command's stdout after the [`MARK`] line, without what the machine's
/// shell printed before it.
pub(crate) fn after_mark(out: &[u8]) -> Result<&[u8]> {
    let mark = MARK.as_bytes();
    let at = out
        .windows(mark.len())
        .position(|window| window == mark)
        .ok_or_else(|| {
            let start = String::from_utf8_lossy(&out[..out.len().min(200)]).into_owned();
            MachineError::other(format!(
                "The machine answered something unexpected:\n{}",
                start.trim()
            ))
        })?;
    let rest = &out[at + mark.len()..];
    let rest = rest.strip_prefix(b"\r").unwrap_or(rest);
    Ok(rest.strip_prefix(b"\n").unwrap_or(rest))
}

/// What the machine runs a repository's git with: the path learned on
/// connecting, else whatever its `PATH` finds (Unix), or the first git
/// PowerShell finds (Windows).
fn git_program(machine: &Machine) -> &str {
    match (&machine.git, machine.os()) {
        (Some(git), _) => git,
        (None, RemoteOs::Unix) => "git",
        (None, RemoteOs::Windows) => "",
    }
}

/// The command line running git `args` in `dir` on `machine`, with `env`
/// set besides git's usual environment.
pub(crate) fn git(machine: &Machine, dir: &str, args: &[&str], env: &[(&str, &str)]) -> String {
    match machine.os() {
        RemoteOs::Unix => {
            let mut words = vec!["env".to_string()];
            words.extend(
                ENV.iter()
                    .chain(&MESSAGES)
                    .chain(env)
                    .map(|(key, value)| format!("{key}={value}")),
            );
            words.push(git_program(machine).to_string());
            words.extend(CONFIG.iter().map(|word| word.to_string()));
            words.push("-C".into());
            words.push(dir.to_string());
            words.extend(args.iter().map(|arg| arg.to_string()));
            format!("echo {MARK}; {}", sh_join(&words))
        }
        RemoteOs::Windows => {
            let body = format!("exit (G {} {})", ps_args(args), ps_quote(dir));
            windows_script(machine, env, &body)
        }
    }
}

/// The sh function `g` the Unix scripts run git with: git `$G` in folder
/// `$D`, with `env` set besides git's usual environment.
fn unix_git_function(env: &[(&str, &str)]) -> String {
    let env: Vec<String> = ENV
        .iter()
        .chain(&MESSAGES)
        .chain(env)
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    format!(
        "g() {{ env {} \"$G\" {} -C \"$D\" \"$@\"; }}\n",
        sh_join(&env),
        sh_join(&CONFIG)
    )
}

/// The command line running sh `script` on a Unix machine, with `G` set to
/// the machine's git, `D` to `dir`, a function `g` running git there, and
/// `args` as the script's own arguments (`$1`…).
pub(crate) fn unix_script(
    machine: &Machine,
    dir: &str,
    env: &[(&str, &str)],
    script: &str,
    args: &[&str],
) -> String {
    let script = format!(
        "G=$1; D=$2; shift 2\n\
         command -v \"$G\" >/dev/null 2>&1 || {{ echo \"git not found: $G\" >&2; exit 127; }}\n\
         echo {MARK}\n\
         {}{script}",
        unix_git_function(env)
    );
    let mut words = vec!["sh", "-c", &script, "sh", git_program(machine), dir];
    words.extend(args);
    sh_join(&words)
}

/// What every Windows script starts with: `$git`, found or checked (exit
/// 127 when it is not there), and the functions the scripts use:
///
/// - `W text`: writes `text` to stdout as UTF-8.
/// - `G args dir`: runs git with `args` (one command line) in `dir`, its
///   stdout copied as bytes, stdin and stderr the script's own; returns its
///   exit code.
/// - `C args dir`: the same, returning git's stdout as text, and its exit
///   code in `$global:code`.
///
/// A `dir` that is not there ends the script with exit 3.
fn windows_prelude(machine: &Machine, env: &[(&str, &str)]) -> String {
    let env: String = ENV
        .iter()
        .chain(&MESSAGES)
        .chain(env)
        .map(|(key, value)| {
            format!(
                "$i.EnvironmentVariables[{}]={};",
                ps_quote(key),
                ps_quote(value)
            )
        })
        .collect();
    format!(
        "$ErrorActionPreference='Stop'\n\
         $git={git}\n\
         if(-not $git){{$git=(Get-Command git -CommandType Application -ErrorAction SilentlyContinue|Select-Object -First 1).Source}}\n\
         if(-not $git -or -not(Test-Path -LiteralPath $git -PathType Leaf)){{[Console]::Error.WriteLine(\"git not found: $git\");exit 127}}\n\
         $o=[Console]::OpenStandardOutput()\n\
         function W([string]$s){{$b=[Text.Encoding]::UTF8.GetBytes($s);$o.Write($b,0,$b.Length);$o.Flush()}}\n\
         function P([string]$a,[string]$d){{if(-not(Test-Path -LiteralPath $d -PathType Container)){{[Console]::Error.WriteLine(\"fatal: cannot change to '$d': No such file or directory\");exit 3}}\n\
         $i=New-Object Diagnostics.ProcessStartInfo($git,$a);$i.UseShellExecute=$false;$i.RedirectStandardOutput=$true;$i.StandardOutputEncoding=[Text.Encoding]::UTF8;$i.WorkingDirectory=$d;{env}\n\
         [Diagnostics.Process]::Start($i)}}\n\
         function G([string]$a,[string]$d){{$p=P $a $d;$p.StandardOutput.BaseStream.CopyTo($o);$p.WaitForExit();$o.Flush();$p.ExitCode}}\n\
         function C([string]$a,[string]$d){{$p=P $a $d;$s=$p.StandardOutput.ReadToEnd();$p.WaitForExit();$global:code=$p.ExitCode;$s}}\n",
        git = ps_quote(git_program(machine)),
    )
}

/// git `args` (after git's usual `-c` options) as the PowerShell string
/// `G` and `C` take: one Windows command line.
pub(crate) fn ps_args(args: &[&str]) -> String {
    let mut all: Vec<&str> = CONFIG.to_vec();
    all.extend(args);
    ps_quote(&win_join(&all))
}

/// The command line running PowerShell `body` on a Windows machine, after
/// [`windows_prelude`] and [`MARK`].
pub(crate) fn windows_script(machine: &Machine, env: &[(&str, &str)], body: &str) -> String {
    quote::powershell(&format!(
        "{}W \"{MARK}`n\"\n{body}",
        windows_prelude(machine, env)
    ))
}

/// [`windows_script`] without [`MARK`], for a stream nothing may come
/// before (git's protocol, for a fetch).
pub(crate) fn windows_stream_script(machine: &Machine, env: &[(&str, &str)], body: &str) -> String {
    quote::powershell(&format!("{}{body}", windows_prelude(machine, env)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(os: RemoteOs) -> Machine {
        Machine {
            os: Some(os),
            git: Some(match os {
                RemoteOs::Unix => "/opt/homebrew/bin/git".into(),
                RemoteOs::Windows => r"C:\Program Files\Git\cmd\git.exe".into(),
            }),
            ..Machine::new("box", "me@box", &[])
        }
    }

    #[test]
    fn unix_git_keeps_the_local_environment_and_options() {
        let line = git(
            &machine(RemoteOs::Unix),
            "/home/me/my app",
            &["status", "--", "a[1].log"],
            &[],
        );
        assert_eq!(
            line,
            "echo @revdelta-output@; env GIT_LITERAL_PATHSPECS=1 GIT_TERMINAL_PROMPT=0 GIT_EDITOR=true \
             GIT_OPTIONAL_LOCKS=0 LC_ALL=C /opt/homebrew/bin/git -c core.quotePath=false \
             -c diff.mnemonicPrefix=false -c diff.noprefix=false -c diff.srcPrefix=a/ \
             -c diff.dstPrefix=b/ -C '/home/me/my app' status -- 'a[1].log'"
        );
    }

    fn decoded(line: &str) -> String {
        use base64::Engine as _;
        let encoded = line.rsplit(' ').next().unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let units: Vec<u16> = bytes
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn windows_git_is_a_powershell_script_with_the_same_environment() {
        let line = git(
            &machine(RemoteOs::Windows),
            r"C:\Users\me\it's here",
            &["diff", "--", "say \"hi\".txt"],
            &[("GCM_INTERACTIVE", "never")],
        );
        assert!(line.starts_with("powershell -NoLogo -NoProfile -NonInteractive -EncodedCommand "));
        // Within cmd.exe's limit of 8191 characters.
        assert!(line.len() < 8000, "{}", line.len());
        let script = decoded(&line);
        assert!(
            script.contains(r"$git='C:\Program Files\Git\cmd\git.exe'"),
            "{script}"
        );
        for (key, value) in ENV
            .iter()
            .chain(&MESSAGES)
            .chain(&[("GCM_INTERACTIVE", "never")])
        {
            assert!(
                script.contains(&format!("$i.EnvironmentVariables['{key}']='{value}';")),
                "{key}: {script}"
            );
        }
        assert!(
            script.ends_with(
                r#"exit (G '-c core.quotePath=false -c diff.mnemonicPrefix=false -c diff.noprefix=false -c diff.srcPrefix=a/ -c diff.dstPrefix=b/ diff -- "say \"hi\".txt"' 'C:\Users\me\it''s here')"#
            ),
            "{script}"
        );
    }

    #[test]
    fn what_a_login_shell_prints_first_is_dropped() {
        let out = b"Welcome to box!\n@revdelta-output@\nsubject x\n\0data";
        assert_eq!(after_mark(out).unwrap(), b"subject x\n\0data");
        assert_eq!(after_mark(b"@revdelta-output@\r\n").unwrap(), b"");
        let err = after_mark(b"nothing of ours").unwrap_err();
        assert!(err.message.contains("nothing of ours"), "{err}");
    }

    #[test]
    fn unix_scripts_take_their_arguments_apart_from_their_text() {
        let line = unix_script(
            &machine(RemoteOs::Unix),
            "/srv/x",
            &[],
            "printf '%s\\n' \"$1\"",
            &["$HOME 'q'"],
        );
        assert!(
            line.starts_with("sh -c 'G=$1; D=$2; shift 2\ncommand -v "),
            "{line}"
        );
        assert!(
            line.ends_with(" sh /opt/homebrew/bin/git /srv/x '$HOME '\\''q'\\'''"),
            "{line}"
        );
    }
}
