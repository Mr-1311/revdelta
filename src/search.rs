//! Project search: files whose names fit the query, and the lines of text
//! that contain it. Ignored files (`.gitignore` and friends) are skipped.
//! Blocking: run on a background thread.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use regex::{Regex, RegexBuilder};

/// File names kept, best first.
pub const MAX_NAMES: usize = 50;
/// Matching lines kept across all files; the search stops past this.
pub const MAX_LINES: usize = 2000;
/// Larger files are not searched for text.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Characters of a matching line shown in its preview.
const PREVIEW_CHARS: usize = 160;
/// Characters kept before the first match when a line is cut.
const PREVIEW_LEAD: usize = 32;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// A file whose project-relative path fits the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameMatch {
    pub path: PathBuf,
    /// The path relative to the project, with `/` between folders.
    pub rel: String,
    /// Byte offsets into `rel` of the characters that matched.
    pub positions: Vec<usize>,
}

/// One line that contains the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineMatch {
    /// 0-based line number.
    pub line: usize,
    /// Byte range of the first match within the whole line.
    pub first: Range<usize>,
    /// The line, trimmed and cut to fit a row.
    pub preview: String,
    /// Byte ranges of the matches within `preview`.
    pub ranges: Vec<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMatches {
    pub path: PathBuf,
    pub rel: String,
    pub lines: Vec<LineMatch>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Results {
    /// The best `MAX_NAMES` file names.
    pub names: Vec<NameMatch>,
    /// How many file names fit, including those not kept.
    pub name_total: usize,
    pub files: Vec<FileMatches>,
    /// Matching lines across `files`.
    pub line_total: usize,
    /// The text search stopped at `MAX_LINES`.
    pub truncated: bool,
}

/// Searches the files under `root` for `query`. Returns early, with what
/// it has, once `cancelled` is set. An invalid regular expression is an
/// error; every other problem (an unreadable file) only skips that file.
pub fn search(
    root: &Path,
    query: &str,
    options: Options,
    cancelled: &AtomicBool,
) -> Result<Results, String> {
    search_under(root, root, query, options, cancelled)
}

/// [`search`] through the files under `under` alone (a folder inside
/// `root`), their paths still relative to `root`.
pub fn search_under(
    root: &Path,
    under: &Path,
    query: &str,
    options: Options,
    cancelled: &AtomicBool,
) -> Result<Results, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Results::default());
    }
    let pattern = text_pattern(query, options)?;
    let under = if under.starts_with(root) { under } else { root };
    let files = list_files(under, root, cancelled);

    let mut names = Vec::new();
    for (path, rel) in &files {
        if let Some((score, positions)) = match_name(query, rel, options, &pattern) {
            names.push((score, path.clone(), rel.clone(), positions));
        }
    }
    let name_total = names.len();
    names.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.2.len().cmp(&b.2.len()))
            .then_with(|| a.2.cmp(&b.2))
    });
    let names = names
        .into_iter()
        .take(MAX_NAMES)
        .map(|(_, path, rel, positions)| NameMatch {
            path,
            rel,
            positions,
        })
        .collect();

    let (files, line_total, truncated) = search_text(&files, &pattern, cancelled);
    Ok(Results {
        names,
        name_total,
        files,
        line_total,
        truncated,
    })
}

/// The regular expression that finds `query` in text.
pub fn text_pattern(query: &str, options: Options) -> Result<Regex, String> {
    let mut pattern = if options.regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    if options.whole_word {
        pattern = format!(r"\b(?:{pattern})\b");
    }
    RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        // Files are checked whole before line by line: `^` and `$` must
        // still mean a line's ends.
        .multi_line(true)
        .crlf(true)
        .build()
        .map_err(|err| match err {
            regex::Error::Syntax(message) => {
                // The parser's message ends with the bare reason.
                let reason = message.lines().last().unwrap_or_default().trim();
                let reason = reason.strip_prefix("error: ").unwrap_or(reason);
                format!("Invalid regular expression: {reason}")
            }
            _ => "Regular expression is too large.".to_string(),
        })
}

/// Every file under `under` that is not ignored, sorted by path, with its
/// path relative to the project's `root`.
fn list_files(under: &Path, root: &Path, cancelled: &AtomicBool) -> Vec<(PathBuf, String)> {
    let walk = ignore::WalkBuilder::new(under)
        .hidden(false)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .sort_by_file_path(Ord::cmp)
        .build();
    let mut files = Vec::new();
    for entry in walk.flatten() {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        if !entry.file_type().is_some_and(|kind| kind.is_file()) || entry.file_name() == ".DS_Store"
        {
            continue;
        }
        let path = entry.into_path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel = rel
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        files.push((path, rel));
    }
    files
}

/// Whether a file's path fits the query: as a regular expression when
/// that is asked for, else by fuzzy matching.
fn match_name(
    query: &str,
    rel: &str,
    options: Options,
    pattern: &Regex,
) -> Option<(i64, Vec<usize>)> {
    if !options.regex {
        return fuzzy(query, rel, options.case_sensitive);
    }
    let found = pattern.find(rel)?;
    let positions = rel[found.range()]
        .char_indices()
        .map(|(ix, _)| found.start() + ix)
        .collect();
    let basename = rel.rfind('/').map_or(0, |ix| ix + 1);
    let score = if found.start() >= basename { 100 } else { 0 } - rel.len() as i64;
    Some((score, positions))
}

/// Fuzzy-matches `query` against a file's relative path: its characters
/// must appear in order. Spaces in the query are ignored. A higher score
/// is a better fit: matches in the file's own name, at word starts and in
/// runs beat scattered ones. Returns the byte offsets that matched.
pub fn fuzzy(query: &str, rel: &str, case_sensitive: bool) -> Option<(i64, Vec<usize>)> {
    let fold = |c: char| {
        if case_sensitive {
            c
        } else {
            c.to_lowercase().next().unwrap_or(c)
        }
    };
    let needle: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(fold)
        .collect();
    if needle.is_empty() {
        return None;
    }
    let hay: Vec<(usize, char)> = rel.char_indices().collect();
    let basename = rel.rfind('/').map_or(0, |ix| ix + 1);
    let base_start = hay.iter().position(|(ix, _)| *ix >= basename)?;

    // Best of: the whole query inside the file's own name, or anywhere.
    let in_name = align(&needle, &hay, base_start, fold);
    let anywhere = align(&needle, &hay, 0, fold);
    let mut best: Option<(i64, Vec<usize>)> = None;
    for found in [in_name, anywhere].into_iter().flatten() {
        let score = score(&found, &hay, base_start);
        if best.as_ref().is_none_or(|(top, _)| score > *top) {
            best = Some((score, found));
        }
    }
    let (score, found) = best?;
    let positions = found.into_iter().map(|ix| hay[ix].0).collect();
    Some((score - hay.len() as i64, positions))
}

/// Indices into `hay`, from `from` on, where `needle`'s characters match:
/// the tightest run that ends at the earliest possible place.
fn align(
    needle: &[char],
    hay: &[(usize, char)],
    from: usize,
    fold: impl Fn(char) -> char,
) -> Option<Vec<usize>> {
    // Forward: the earliest end of a match.
    let mut want = 0;
    let mut end = None;
    for (ix, (_, c)) in hay.iter().enumerate().skip(from) {
        if fold(*c) == needle[want] {
            want += 1;
            if want == needle.len() {
                end = Some(ix);
                break;
            }
        }
    }
    let end = end?;
    // Backward from there: the latest start, so the run is as tight as it gets.
    let mut want = needle.len();
    let mut start = end;
    for ix in (from..=end).rev() {
        if fold(hay[ix].1) == needle[want - 1] {
            want -= 1;
            if want == 0 {
                start = ix;
                break;
            }
        }
    }
    // Forward again inside the run, preferring word starts.
    let mut found = Vec::with_capacity(needle.len());
    let mut ix = start;
    for (n, &want) in needle.iter().enumerate() {
        let left = needle.len() - n - 1;
        // The last place this character may go and still leave room for
        // the rest of the needle.
        let mut candidates = (ix..=end).filter(|&at| fold(hay[at].1) == want);
        let first = candidates.next()?;
        let boundary = std::iter::once(first)
            .chain(candidates)
            .take_while(|&at| end - at >= left)
            .find(|&at| is_word_start(hay, at));
        let at = match boundary {
            Some(at) if at != first && remaining_fit(needle, n + 1, hay, at + 1, end, &fold) => at,
            _ => first,
        };
        found.push(at);
        ix = at + 1;
    }
    Some(found)
}

/// Whether `needle[from..]` still matches in order within `hay[start..=end]`.
fn remaining_fit(
    needle: &[char],
    from: usize,
    hay: &[(usize, char)],
    start: usize,
    end: usize,
    fold: &impl Fn(char) -> char,
) -> bool {
    let mut want = from;
    for (_, c) in hay.iter().take(end + 1).skip(start) {
        if want == needle.len() {
            break;
        }
        if fold(*c) == needle[want] {
            want += 1;
        }
    }
    want == needle.len()
}

fn is_word_start(hay: &[(usize, char)], at: usize) -> bool {
    let Some(prev) = at.checked_sub(1).map(|ix| hay[ix].1) else {
        return true;
    };
    let c = hay[at].1;
    matches!(prev, '/' | '_' | '-' | '.' | ' ') || (prev.is_lowercase() && c.is_uppercase())
}

fn score(found: &[usize], hay: &[(usize, char)], base_start: usize) -> i64 {
    let mut score = 0;
    for (n, &at) in found.iter().enumerate() {
        score += 16;
        if is_word_start(hay, at) {
            score += if at == base_start { 40 } else { 24 };
        }
        match n.checked_sub(1).map(|prev| found[prev]) {
            Some(prev) if at == prev + 1 => score += 20,
            Some(prev) => score -= 3 + (at - prev - 1).min(12) as i64,
            None => {}
        }
        if at >= base_start {
            score += 12;
        }
    }
    score
}

/// Searches each file's text, several files at a time. Returns the files
/// with matches in path order, their line count, and whether the search
/// stopped early at `MAX_LINES`.
fn search_text(
    files: &[(PathBuf, String)],
    pattern: &Regex,
    cancelled: &AtomicBool,
) -> (Vec<FileMatches>, usize, bool) {
    let next = AtomicUsize::new(0);
    let lines = AtomicUsize::new(0);
    let found = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    if cancelled.load(Ordering::Relaxed)
                        || lines.load(Ordering::Relaxed) > MAX_LINES
                    {
                        break;
                    }
                    let ix = next.fetch_add(1, Ordering::Relaxed);
                    let Some((path, rel)) = files.get(ix) else {
                        break;
                    };
                    let matches = search_file(path, pattern);
                    if matches.is_empty() {
                        continue;
                    }
                    lines.fetch_add(matches.len(), Ordering::Relaxed);
                    let file = FileMatches {
                        path: path.clone(),
                        rel: rel.clone(),
                        lines: matches,
                    };
                    found.lock().unwrap().push((ix, file));
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap();
    found.sort_by_key(|(ix, _)| *ix);
    // Threads finish the file they hold, so keep only the first files'
    // worth of lines: the same ones a single thread would have found.
    let mut kept = Vec::new();
    let mut total = 0;
    let mut truncated = false;
    for (_, mut file) in found {
        if total >= MAX_LINES {
            truncated = true;
            break;
        }
        if total + file.lines.len() > MAX_LINES {
            file.lines.truncate(MAX_LINES - total);
            truncated = true;
        }
        total += file.lines.len();
        kept.push(file);
    }
    (kept, total, truncated)
}

/// The lines of one file that match. Binary, huge and non-UTF-8 files have
/// none.
fn search_file(path: &Path, pattern: &Regex) -> Vec<LineMatch> {
    if std::fs::metadata(path).map_or(true, |meta| meta.len() > MAX_FILE_BYTES) {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Vec::new();
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Vec::new();
    };
    if !pattern.is_match(text) {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (line_ix, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let ranges: Vec<Range<usize>> = pattern
            .find_iter(line)
            .filter(|found| !found.is_empty())
            .map(|found| found.range())
            .take(32)
            .collect();
        let Some(first) = ranges.first().cloned() else {
            continue;
        };
        let (preview, ranges) = preview(line, &ranges);
        found.push(LineMatch {
            line: line_ix,
            first,
            preview,
            ranges,
        });
    }
    found
}

/// A line cut to fit a row around its first match, with leading space
/// dropped, and `ranges` moved to match. `…` marks a cut.
pub(crate) fn preview_line(line: &str, ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    preview(line, ranges)
}

fn preview(line: &str, ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let indent = line.len() - line.trim_start().len();
    let first = ranges.first().map_or(indent, |range| range.start);
    let mut start = indent.min(first);
    // Too far right to be seen: start a little before the match.
    if line[start..first].chars().count() > PREVIEW_LEAD {
        start = line[..first]
            .char_indices()
            .rev()
            .nth(PREVIEW_LEAD - 1)
            .map_or(start, |(ix, _)| ix);
    }
    let end = line[start..]
        .char_indices()
        .nth(PREVIEW_CHARS)
        .map_or(line.len(), |(ix, _)| start + ix);
    let lead = if start > indent { "…" } else { "" };
    let tail = if end < line.len() { "…" } else { "" };
    let preview = format!("{lead}{}{tail}", line[start..end].trim_end());
    let shift = lead.len();
    let limit = preview.len() - tail.len();
    let ranges = ranges
        .iter()
        .filter(|range| range.start >= start && range.start < end)
        .map(|range| {
            let from = range.start - start + shift;
            let to = (range.end.min(end) - start + shift).min(limit);
            from..to
        })
        .filter(|range| range.start < range.end)
        .collect();
    (preview, ranges)
}

#[cfg(test)]
// One-element arrays of ranges are what the matches are compared with.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    fn run(root: &Path, query: &str, options: Options) -> Results {
        search(root, query, options, &AtomicBool::new(false)).unwrap()
    }

    fn rels(results: &Results) -> Vec<&str> {
        results.names.iter().map(|name| name.rel.as_str()).collect()
    }

    #[test]
    fn fuzzy_needs_the_letters_in_order() {
        assert!(fuzzy("wsp", "src/ui/workspace.rs", false).is_some());
        assert!(fuzzy("psw", "src/ui/workspace.rs", false).is_none());
        // Case and spaces do not matter, unless case is asked for.
        assert!(fuzzy("Work Space", "src/ui/workspace.rs", false).is_some());
        assert!(fuzzy("Work", "src/ui/workspace.rs", true).is_none());
        let (_, positions) = fuzzy("ui/ws", "src/ui/workspace.rs", false).unwrap();
        let rel = "src/ui/workspace.rs";
        let picked: String = positions.iter().map(|&ix| &rel[ix..ix + 1]).collect();
        assert_eq!(picked, "ui/ws");
    }

    #[test]
    fn fuzzy_prefers_names_word_starts_and_runs() {
        let score = |query, rel| fuzzy(query, rel, false).unwrap().0;
        // In the file's own name beats in a folder's.
        assert!(score("main", "src/main.rs") > score("main", "main/lib.rs"));
        // A run beats scattered letters.
        assert!(score("tree", "src/tree.rs") > score("tree", "src/the_redesign.rs"));
        // Word starts count: "cp" fits changes_panel better than chip.
        assert!(score("cp", "ui/changes_panel.rs") > score("cp", "ui/scope.rs"));
    }

    #[test]
    fn finds_names_and_text_but_not_ignored_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {\n    hello();\n}\n").unwrap();
        std::fs::write(root.join("src/hello.rs"), "pub fn hello() {}\n").unwrap();
        std::fs::write(root.join("target/hello.txt"), "hello\n").unwrap();
        std::fs::write(root.join("data.bin"), b"hello\0world").unwrap();

        let results = run(root, "hello", Options::default());
        assert_eq!(rels(&results), ["src/hello.rs"]);
        let found: Vec<(&str, usize)> = results
            .files
            .iter()
            .flat_map(|file| file.lines.iter().map(|line| (file.rel.as_str(), line.line)))
            .collect();
        assert_eq!(found, [("src/hello.rs", 0), ("src/main.rs", 1)]);
        assert_eq!(results.line_total, 2);
        let line = &results.files[1].lines[0];
        assert_eq!(line.preview, "hello();");
        assert_eq!(line.ranges, [0..5]);
        assert_eq!(line.first, 4..9);
    }

    #[test]
    fn options_change_what_matches() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.txt"), "Hello\nhello\nhelloworld\n").unwrap();
        let lines = |query, options| -> Vec<usize> {
            run(root, query, options)
                .files
                .iter()
                .flat_map(|file| file.lines.iter().map(|line| line.line))
                .collect()
        };
        assert_eq!(lines("hello", Options::default()), [0, 1, 2]);
        let case = Options {
            case_sensitive: true,
            ..Options::default()
        };
        assert_eq!(lines("Hello", case), [0]);
        let word = Options {
            whole_word: true,
            ..Options::default()
        };
        assert_eq!(lines("hello", word), [0, 1]);
        let regex = Options {
            regex: true,
            ..Options::default()
        };
        assert_eq!(lines("^hello$", regex), [0, 1]);
        let err = search(root, "(", regex, &AtomicBool::new(false)).unwrap_err();
        assert!(err.starts_with("Invalid regular expression"), "{err}");
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let line = format!("{}needle{}", "a".repeat(100), "b".repeat(300));
        let (preview, ranges) = preview(&line, &[100..106]);
        assert!(preview.starts_with('…') && preview.ends_with('…'));
        assert_eq!(&preview[ranges[0].clone()], "needle");
        assert!(preview.chars().count() <= PREVIEW_CHARS + 2);
        // Indentation is dropped, and nothing is cut from a short line.
        let (preview, ranges) = preview_of("    let x = 1;", 8..9);
        assert_eq!(preview, "let x = 1;");
        assert_eq!(ranges, [4..5]);
    }

    fn preview_of(line: &str, range: Range<usize>) -> (String, Vec<Range<usize>>) {
        preview(line, &[range])
    }
}
