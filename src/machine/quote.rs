//! Writing commands for another machine's shell. ssh joins what it is given
//! into one string that the machine's login shell runs, so every word must
//! be quoted for that shell: a path with a space, a quote or a `$` must
//! reach git as it is.
//!
//! On Unix the login shell is `sh`, `bash`, `zsh` or `fish`: [`sh_quote`]
//! writes a word all of them read back the same. On Windows it is `cmd.exe`
//! or PowerShell, whose quoting rules differ; [`powershell`] sidesteps both
//! by sending a PowerShell script base64-encoded, which either shell passes
//! to `powershell.exe` untouched.

use base64::Engine as _;

/// `word` quoted for a POSIX shell (and for fish, which also reads `\\` and
/// `\'` inside single quotes): in single quotes, with each `'` and `\`
/// written outside them, escaped. A word of only safe characters is left
/// as it is, unless it starts with `=`, which zsh reads as the path of the
/// command named after it (`=notes.txt`).
pub fn sh_quote(word: &str) -> String {
    let safe = |ch: char| ch.is_ascii_alphanumeric() || "_-./=:@,+".contains(ch);
    if !word.is_empty() && !word.starts_with('=') && word.chars().all(safe) {
        return word.to_string();
    }
    let mut quoted = String::with_capacity(word.len() + 2);
    quoted.push('\'');
    for ch in word.chars() {
        match ch {
            '\'' => quoted.push_str("'\\''"),
            '\\' => quoted.push_str("'\\\\'"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('\'');
    quoted
}

/// `words` quoted for a POSIX shell and joined with spaces: a command line.
pub fn sh_join<S: AsRef<str>>(words: &[S]) -> String {
    words
        .iter()
        .map(|word| sh_quote(word.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `text` as a PowerShell string literal: in single quotes, which expand
/// nothing, with each quote doubled. PowerShell also ends a single-quoted
/// string at the typographic quotes (‘ ’ ‚ ‛), so those are doubled too.
pub fn ps_quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for ch in text.chars() {
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            quoted.push(ch);
        }
        quoted.push(ch);
    }
    quoted.push('\'');
    quoted
}

/// `arg` for a Windows command line, as the C runtime (and git for
/// Windows) splits one back into arguments: in double quotes when it has
/// a space, tab or quote, with a quote and the backslashes before it, or
/// before the closing quote, escaped.
pub fn win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        return arg.to_string();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                quoted.push(ch);
                backslashes = 0;
            }
        }
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

/// `args` as one Windows command line.
pub fn win_join<S: AsRef<str>>(args: &[S]) -> String {
    args.iter()
        .map(|arg| win_arg(arg.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A command that runs PowerShell `script` under either shell a Windows
/// ssh server may start: the script goes as base64 of its UTF-16LE text
/// (`-EncodedCommand`), made only of letters, digits, `+`, `/` and `=`,
/// which neither `cmd.exe` nor PowerShell reads anything into. No profile
/// is loaded, so nothing but the script prints.
pub fn powershell(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!(
        "powershell -NoLogo -NoProfile -NonInteractive -EncodedCommand {}",
        base64::engine::general_purpose::STANDARD.encode(utf16)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `sh` reads `line` as, one argument per entry.
    fn sh_words(line: &str) -> Vec<String> {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("for w in {line}; do printf '%s\\0' \"$w\"; done"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{line}");
        String::from_utf8(out.stdout)
            .unwrap()
            .split_terminator('\0')
            .map(str::to_string)
            .collect()
    }

    const AWKWARD: &[&str] = &[
        "plain",
        "",
        "with space",
        "it's",
        "say \"hi\"",
        "$HOME and `date` and $(id)",
        "a[1].log",
        "*.rs",
        "back\\slash\\",
        "\\'",
        "~/x",
        "tab\there",
        "new\nline",
        "ünïcødé 日本",
        "semi;colon & pipe | more > less",
        "-starts-with-dash",
        "%OS% !bang #hash",
        "=notes.txt",
        "~",
    ];

    #[cfg(unix)]
    #[test]
    fn sh_reads_quoted_words_back_whole() {
        let line = sh_join(AWKWARD);
        assert_eq!(sh_words(&line), AWKWARD);
        assert_eq!(sh_quote("refs/heads/main"), "refs/heads/main");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        // zsh would read a bare `=notes.txt` as a command's path.
        assert_eq!(sh_quote("=notes.txt"), "'=notes.txt'");
        assert_eq!(sh_quote("GIT_EDITOR=true"), "GIT_EDITOR=true");
        assert_eq!(sh_quote("~/x"), "'~/x'");
        // No backslash inside single quotes, where fish would read it.
        assert_eq!(sh_quote(r"a\b"), r"'a'\\'b'");
    }

    #[test]
    fn powershell_strings_double_every_kind_of_quote() {
        assert_eq!(ps_quote("plain"), "'plain'");
        assert_eq!(ps_quote("it's"), "'it''s'");
        assert_eq!(ps_quote("$env:OS `n"), "'$env:OS `n'");
        assert_eq!(ps_quote("‘curly’"), "'‘‘curly’’'");
        assert_eq!(ps_quote(""), "''");
    }

    /// Splits a command line as the C runtime does (the rules `win_arg`
    /// writes for), for checking it.
    fn msvc_split(line: &str) -> Vec<String> {
        let mut args = Vec::new();
        let mut chars = line.chars().peekable();
        loop {
            while chars.peek() == Some(&' ') {
                chars.next();
            }
            if chars.peek().is_none() {
                return args;
            }
            let (mut arg, mut quoted) = (String::new(), false);
            while let Some(&ch) = chars.peek() {
                if ch == ' ' && !quoted {
                    break;
                }
                chars.next();
                match ch {
                    '\\' => {
                        let mut count = 1;
                        while chars.peek() == Some(&'\\') {
                            chars.next();
                            count += 1;
                        }
                        if chars.peek() == Some(&'"') {
                            arg.extend(std::iter::repeat_n('\\', count / 2));
                            if count % 2 == 1 {
                                chars.next();
                                arg.push('"');
                            }
                        } else {
                            arg.extend(std::iter::repeat_n('\\', count));
                        }
                    }
                    '"' => quoted = !quoted,
                    _ => arg.push(ch),
                }
            }
            args.push(arg);
        }
    }

    #[test]
    fn windows_command_lines_split_back_whole() {
        let args = [
            "plain",
            "",
            "with space",
            "say \"hi\"",
            r"C:\Program Files\Git\",
            r#"trailing\\"quote"#,
            r"C:\path\no-space\",
            "ünïcødé 日本",
            "a[1].log",
            "%OS% & | < > ^",
        ];
        assert_eq!(msvc_split(&win_join(&args)), args);
        assert_eq!(win_arg(r"C:\x\y"), r"C:\x\y");
        assert_eq!(win_arg(r"C:\a b\"), r#""C:\a b\\""#);
    }

    #[test]
    fn powershell_scripts_go_encoded_in_safe_characters() {
        let script = "Write-Output 'it''s ünï 日本 \"q\" & | %OS%'";
        let line = powershell(script);
        let encoded = line.rsplit(' ').next().unwrap();
        assert!(
            encoded
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "+/=".contains(ch)),
            "{encoded}"
        );
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let units: Vec<u16> = bytes
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), script);
        // Nothing before the script that either shell would read into.
        assert!(line.starts_with("powershell -NoLogo -NoProfile -NonInteractive -EncodedCommand "));
    }
}
