//! Numbers about a branch's history, for the Stats tab: one pass of
//! `git log --numstat` read into a compact [`History`] (streamed, so a big
//! repository is never held as text), then [`summarize`]d for a time span
//! and an author as often as the filters change, without git.
//!
//! Dates are the machine's own: each commit's author time is turned into
//! a local day, weekday and hour once, when the history is read, and every
//! bucket (the calendar, the weeks, the punch card) counts in those.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Days, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike};

use super::{Result, run, run_lines};

/// Marks the line that starts a commit in [`FORMAT`]'s output.
const START: char = '\x1e';

/// The commit's hash, author (as `.mailmap` names them) and author time.
const FORMAT: &str = "--format=%x1e%H%x1f%aN%x1f%aE%x1f%at";

/// Someone who wrote commits, and how many over the whole history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Author {
    pub name: String,
    /// The address of their newest commit.
    pub email: String,
    pub commits: u32,
}

/// A commit of the history, its author's time read as local time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Commit {
    /// Author time, seconds since the Unix epoch.
    pub time: i64,
    /// The local day, as days since the common era (`NaiveDate`'s
    /// `num_days_from_ce`).
    pub day: i32,
    /// 0 for Monday to 6 for Sunday.
    pub weekday: u8,
    pub hour: u8,
    /// Its index in [`History::authors`].
    pub author: u32,
    pub added: u32,
    pub removed: u32,
    /// Its files, a range of [`History::changes`].
    changes: (u32, u32),
}

/// A file a commit changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Change {
    /// Its index in [`History::paths`].
    path: u32,
    added: u32,
    removed: u32,
}

/// The non-merge commits reachable from HEAD, with the files each changed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    /// The commit the history was read from (empty before the first).
    pub head: String,
    /// Everyone who wrote a commit, most commits first.
    pub authors: Vec<Author>,
    /// Every path a commit changed (a renamed file under its new name).
    pub paths: Vec<String>,
    /// The kind of each path ([`kind_of`]), an index in `kinds`.
    path_kind: Vec<u32>,
    kinds: Vec<String>,
    /// Newest first, as git lists them.
    pub commits: Vec<Commit>,
    changes: Vec<Change>,
}

/// Reads the history of HEAD in `repo`, merges left out.
pub fn load(repo: &Path) -> Result<History> {
    load_with(repo, &AtomicBool::new(false), |_| {})
}

/// How far a [`load_with`] has come.
pub struct Progress {
    /// Commits read so far, of `total`.
    pub read: usize,
    pub total: usize,
    /// The history read so far, now and then: git lists the newest
    /// commits first, so the recent spans are whole long before the rest.
    pub partial: Option<History>,
}

/// The first partial history comes this soon; later ones this far apart.
const FIRST_PARTIAL: Duration = Duration::from_millis(700);
const NEXT_PARTIAL: Duration = Duration::from_millis(2500);

/// [`load`], telling `report` how far it has come, and stopping (with
/// what it read) once `cancel` is set.
pub fn load_with(
    repo: &Path,
    cancel: &AtomicBool,
    mut report: impl FnMut(Progress),
) -> Result<History> {
    let Ok(head) = run(repo, &["rev-parse", "--verify", "-q", "HEAD"]) else {
        return Ok(History::default());
    };
    let head = head.trim().to_string();
    let total = run(repo, &["rev-list", "--count", "--no-merges", &head])
        .ok()
        .and_then(|count| count.trim().parse().ok())
        .unwrap_or(0);
    let mut parser = Parser::default();
    let started = Instant::now();
    let mut next = started + FIRST_PARTIAL;
    run_lines(
        repo,
        &[
            "log",
            "--no-merges",
            "--numstat",
            "--no-color",
            "--no-show-signature",
            FORMAT,
            &head,
            "--",
        ],
        |line| {
            // Only at a commit's start, so a partial history holds whole
            // commits.
            if line.starts_with(START) && Instant::now() >= next {
                next = Instant::now() + NEXT_PARTIAL;
                let mut partial = parser.snapshot(&Local);
                partial.head = head.clone();
                report(Progress {
                    read: parser.commits.len(),
                    total,
                    partial: Some(partial),
                });
            }
            parser.feed(line);
            !cancel.load(Ordering::Relaxed)
        },
    )?;
    let mut history = parser.finish(&Local);
    history.head = head;
    Ok(history)
}

/// Reads `git log` output ([`FORMAT`] with `--numstat`) a line at a time.
#[derive(Default)]
pub struct Parser {
    authors: Vec<Author>,
    author_ids: HashMap<String, u32>,
    paths: Vec<String>,
    path_ids: HashMap<String, u32>,
    /// Commits with their author time, not yet in local time.
    commits: Vec<Commit>,
    changes: Vec<Change>,
}

impl Parser {
    pub fn feed(&mut self, line: &str) {
        if let Some(header) = line.strip_prefix(START) {
            self.start_commit(header);
        } else if !line.is_empty() {
            self.add_change(line);
        }
    }

    fn start_commit(&mut self, header: &str) {
        let mut fields = header.split('\x1f');
        let (Some(_hash), Some(name), Some(email), Some(time)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return;
        };
        let Ok(time) = time.trim().parse::<i64>() else {
            return;
        };
        let author = match self.author_ids.get(name) {
            Some(&id) => id,
            None => {
                let id = self.authors.len() as u32;
                self.authors.push(Author {
                    name: name.to_string(),
                    email: email.to_string(),
                    commits: 0,
                });
                self.author_ids.insert(name.to_string(), id);
                id
            }
        };
        self.authors[author as usize].commits += 1;
        let at = self.changes.len() as u32;
        self.commits.push(Commit {
            time,
            day: 0,
            weekday: 0,
            hour: 0,
            author,
            added: 0,
            removed: 0,
            changes: (at, at),
        });
    }

    /// `added\tremoved\tpath`; `-\t-\tpath` for a binary file.
    fn add_change(&mut self, line: &str) {
        let Some(commit) = self.commits.last_mut() else {
            return;
        };
        let mut parts = line.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            return;
        };
        // A binary file has no lines to count.
        let added = added.parse::<u32>().unwrap_or(0);
        let removed = removed.parse::<u32>().unwrap_or(0);
        let path = new_path(path);
        let id = match self.path_ids.get(&path) {
            Some(&id) => id,
            None => {
                let id = self.paths.len() as u32;
                self.paths.push(path.clone());
                self.path_ids.insert(path, id);
                id
            }
        };
        commit.added = commit.added.saturating_add(added);
        commit.removed = commit.removed.saturating_add(removed);
        self.changes.push(Change {
            path: id,
            added,
            removed,
        });
        commit.changes.1 = self.changes.len() as u32;
    }

    /// What is read so far, as [`Parser::finish`] makes it.
    fn snapshot<Tz: TimeZone>(&self, tz: &Tz) -> History {
        Parser {
            authors: self.authors.clone(),
            paths: self.paths.clone(),
            commits: self.commits.clone(),
            changes: self.changes.clone(),
            ..Parser::default()
        }
        .finish(tz)
    }

    /// The history read, its commits placed in `tz`'s days and hours.
    pub fn finish<Tz: TimeZone>(self, tz: &Tz) -> History {
        let Parser {
            mut authors,
            paths,
            mut commits,
            changes,
            ..
        } = self;
        // Most commits first; ids follow.
        let mut order: Vec<u32> = (0..authors.len() as u32).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&authors[a as usize], &authors[b as usize]);
            b.commits.cmp(&a.commits).then_with(|| a.name.cmp(&b.name))
        });
        let mut new_id = vec![0u32; authors.len()];
        for (new, &old) in order.iter().enumerate() {
            new_id[old as usize] = new as u32;
        }
        let mut sorted: Vec<Option<Author>> = authors.drain(..).map(Some).collect();
        let authors: Vec<Author> = order
            .iter()
            .filter_map(|&old| sorted[old as usize].take())
            .collect();
        for commit in &mut commits {
            commit.author = new_id[commit.author as usize];
            let local = local_time(tz, commit.time);
            commit.day = local.date().num_days_from_ce();
            commit.weekday = local.weekday().num_days_from_monday() as u8;
            commit.hour = local.hour() as u8;
        }
        let mut kinds = Vec::new();
        let mut kind_ids: HashMap<String, u32> = HashMap::new();
        let path_kind = paths
            .iter()
            .map(|path| {
                let kind = kind_of(path);
                *kind_ids.entry(kind.clone()).or_insert_with(|| {
                    kinds.push(kind);
                    kinds.len() as u32 - 1
                })
            })
            .collect();
        History {
            head: String::new(),
            authors,
            paths,
            path_kind,
            kinds,
            commits,
            changes,
        }
    }
}

/// `t` (seconds since the epoch) in `tz`.
fn local_time<Tz: TimeZone>(tz: &Tz, t: i64) -> NaiveDateTime {
    match tz.timestamp_opt(t, 0).earliest() {
        Some(local) => local.naive_local(),
        None => DateTime::from_timestamp(t, 0)
            .unwrap_or_default()
            .naive_utc(),
    }
}

/// The path `--numstat` gives a file after a rename: `old => new`, or the
/// part that changed in braces, `src/{a => b}/x.rs`. Quotes around a path
/// with unusual characters come off.
fn new_path(path: &str) -> String {
    let path = path
        .strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(path);
    let Some(arrow) = path.find(" => ") else {
        return path.to_string();
    };
    if let (Some(open), Some(close)) = (path[..arrow].rfind('{'), path[arrow..].find('}')) {
        let close = arrow + close;
        let joined = format!(
            "{}{}{}",
            &path[..open],
            &path[arrow + 4..close],
            &path[close + 1..]
        );
        // `{old => }` leaves a doubled or leading slash.
        let joined = joined.replace("//", "/");
        return joined.trim_start_matches('/').to_string();
    }
    path[arrow + 4..].to_string()
}

/// What kind of file `path` is, as the File types chart groups them: its
/// extension (`.rs`), a dot file's own name (`.gitignore`), or `Makefile`
/// and other names without one as they are.
pub fn kind_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rfind('.') {
        Some(0) => name.to_string(),
        Some(dot) => name[dot..].to_ascii_lowercase(),
        None => name.to_string(),
    }
}

/// How far back the numbers go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Span {
    Month,
    Quarter,
    #[default]
    Year,
    All,
    /// The days from `from` to `to`, both counted.
    Custom {
        from: NaiveDate,
        to: NaiveDate,
    },
}

impl Span {
    /// The ready-made spans, as the sidebar lists them.
    pub const ALL: [Span; 4] = [Span::Month, Span::Quarter, Span::Year, Span::All];

    /// The days a preset covers, today among them; `None` for the whole
    /// history and a custom range.
    pub fn days(self) -> Option<u32> {
        match self {
            Span::Month => Some(30),
            Span::Quarter => Some(90),
            Span::Year => Some(365),
            Span::All | Span::Custom { .. } => None,
        }
    }

    /// The first day counted (`None`: from the first commit) and the last,
    /// as days since the common era, `today` being the local date now. A
    /// custom range ends today at the latest.
    pub fn window(self, today: NaiveDate) -> (Option<i32>, i32) {
        let today_n = today.num_days_from_ce();
        match self {
            Span::Custom { from, to } => {
                let end = to.num_days_from_ce().min(today_n);
                (Some(from.num_days_from_ce().min(end)), end)
            }
            span => (span.days().map(|days| today_n - days as i32 + 1), today_n),
        }
    }

    /// How the span is kept between runs: `30d`, `90d`, `1y`, `all`, or
    /// `2026-11-01..2026-11-20`.
    pub fn key(self) -> String {
        match self {
            Span::Custom { from, to } => {
                format!("{}..{}", from.format("%Y-%m-%d"), to.format("%Y-%m-%d"))
            }
            span => span.label().to_lowercase(),
        }
    }

    /// The span `key` names; `None` for anything else.
    pub fn from_key(key: &str) -> Option<Span> {
        if let Some(span) = Span::ALL.into_iter().find(|span| span.key() == key) {
            return Some(span);
        }
        let (from, to) = key.split_once("..")?;
        let date = |d: &str| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok();
        let (from, to) = (date(from)?, date(to)?);
        (from <= to).then_some(Span::Custom { from, to })
    }

    pub fn label(self) -> &'static str {
        match self {
            Span::Month => "30D",
            Span::Quarter => "90D",
            Span::Year => "1Y",
            Span::All => "All",
            Span::Custom { .. } => "Custom",
        }
    }

    pub fn describe(self) -> String {
        match self {
            Span::Month => "Last 30 days".into(),
            Span::Quarter => "Last 90 days".into(),
            Span::Year => "Last 12 months".into(),
            Span::All => "All time".into(),
            Span::Custom { from, to } if from == to => from.format("%Y-%m-%d").to_string(),
            Span::Custom { from, to } => {
                format!("{} – {}", from.format("%Y-%m-%d"), to.format("%Y-%m-%d"))
            }
        }
    }
}

/// Which commits count.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Filter {
    pub span: Span,
    /// Only this author's (by name); everyone's when `None`.
    pub author: Option<String>,
}

/// The calendar of commits: whole weeks, Monday first, up to today's.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Calendar {
    /// The Monday the first week starts on.
    pub start: NaiveDate,
    pub weeks: usize,
    /// Commits per day, `week * 7 + weekday`.
    pub days: Vec<u32>,
    /// The first day shown, from `start` (days before it are not in the
    /// span).
    pub first: usize,
    /// The span's last day (today, but for a custom range), from `start`;
    /// later days are not shown.
    pub today: usize,
    pub max: u32,
}

impl Calendar {
    pub fn date(&self, index: usize) -> NaiveDate {
        self.start
            .checked_add_days(Days::new(index as u64))
            .unwrap_or(self.start)
    }
}

/// How long a [`Bucket`] of the lines chart is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Unit {
    Day,
    #[default]
    Week,
    Month,
}

/// Lines added and removed over a day, a week or a month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bucket {
    /// Its first day: the day, a Monday, or the first of a month.
    pub start: NaiveDate,
    pub commits: u32,
    pub added: u64,
    pub removed: u64,
}

/// An author's share of the commits that count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorRow {
    pub name: String,
    pub email: String,
    pub commits: u32,
    pub added: u64,
    pub removed: u64,
}

/// A file and how often it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRow {
    pub path: String,
    pub commits: u32,
    pub added: u64,
    pub removed: u64,
}

/// A kind of file ([`kind_of`]) and the lines changed in files of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindRow {
    /// `.rs`, `Makefile`; `None` for the rest folded together.
    pub kind: Option<String>,
    pub lines: u64,
    pub files: u32,
}

/// The numbers of the days just before a span, as many as it has: what
/// the span's own are compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Previous {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub commits: u32,
    pub added: u64,
    pub removed: u64,
    /// Distinct files changed.
    pub files: u32,
}

/// Everything the Stats tab shows, for one [`Filter`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Summary {
    /// The filter these are the numbers of.
    pub filter: Filter,
    /// The period before the span, for a span of a set length (not the
    /// whole history).
    pub previous: Option<Previous>,
    pub commits: u32,
    pub authors: u32,
    pub added: u64,
    pub removed: u64,
    /// Distinct files changed.
    pub files: u32,
    pub first: Option<i64>,
    pub last: Option<i64>,
    /// Commits per week from the first commit in the span to today.
    pub per_week: f64,
    pub calendar: Calendar,
    pub unit: Unit,
    pub buckets: Vec<Bucket>,
    /// The ten authors with the most commits.
    pub top_authors: Vec<AuthorRow>,
    /// Commits per weekday and hour, `weekday * 24 + hour`.
    pub punch: Vec<u32>,
    /// The fifteen files changed most often.
    pub hotspots: Vec<FileRow>,
    /// Lines changed per kind of file, the most first; past the eighth,
    /// the rest as one.
    pub kinds: Vec<KindRow>,
}

const TOP_AUTHORS: usize = 10;
const HOTSPOTS: usize = 15;
const KINDS: usize = 8;

/// Spans shorter than this many days are charted by the day, shorter than
/// `WEEKLY_DAYS` by the week, longer by the month.
const DAILY_DAYS: i64 = 31;
const WEEKLY_DAYS: i64 = 2 * 366;

/// The numbers of the commits `filter` lets through, `today` being the
/// local date now.
pub fn summarize(history: &History, filter: &Filter, today: NaiveDate) -> Summary {
    Summary {
        filter: filter.clone(),
        ..count(history, filter, today)
    }
}

fn count(history: &History, filter: &Filter, today: NaiveDate) -> Summary {
    let (since, end_n) = filter.span.window(today);
    let end = NaiveDate::from_num_days_from_ce_opt(end_n).unwrap_or(today);
    // The calendar shows the span, and a year for the whole history.
    let calendar_days = since.map_or(365, |since| (end_n - since + 1).clamp(1, 365) as u32);
    let author = match &filter.author {
        None => None,
        Some(name) => match history.authors.iter().position(|a| &a.name == name) {
            Some(id) => Some(id as u32),
            // Nobody of that name here: nothing counts.
            None => return empty_summary(end, calendar_days),
        },
    };
    let counts = |commit: &&Commit| {
        since.is_none_or(|since| commit.day >= since)
            && commit.day <= end_n
            && author.is_none_or(|author| commit.author == author)
    };

    let mut s = empty_summary(end, calendar_days);
    s.previous = since.map(|since| previous(history, since, end_n, author));
    let mut author_rows: Vec<(u32, u64, u64)> = vec![(0, 0, 0); history.authors.len()];
    let mut file_rows: Vec<(u32, u64, u64)> = vec![(0, 0, 0); history.paths.len()];
    let mut first_day = i32::MAX;
    for commit in history.commits.iter().filter(counts) {
        s.commits += 1;
        s.added += u64::from(commit.added);
        s.removed += u64::from(commit.removed);
        s.first = Some(s.first.map_or(commit.time, |t| t.min(commit.time)));
        s.last = Some(s.last.map_or(commit.time, |t| t.max(commit.time)));
        first_day = first_day.min(commit.day);
        let row = &mut author_rows[commit.author as usize];
        row.0 += 1;
        row.1 += u64::from(commit.added);
        row.2 += u64::from(commit.removed);
        s.punch[usize::from(commit.weekday) * 24 + usize::from(commit.hour)] += 1;
        let from_start = i64::from(commit.day) - i64::from(s.calendar.start.num_days_from_ce());
        if from_start >= s.calendar.first as i64 && from_start <= s.calendar.today as i64 {
            s.calendar.days[from_start as usize] += 1;
        }
        let (from, to) = commit.changes;
        for change in &history.changes[from as usize..to as usize] {
            let row = &mut file_rows[change.path as usize];
            row.0 += 1;
            row.1 += u64::from(change.added);
            row.2 += u64::from(change.removed);
        }
    }
    s.calendar.max = s.calendar.days.iter().copied().max().unwrap_or(0);
    s.authors = author_rows.iter().filter(|row| row.0 > 0).count() as u32;
    s.files = file_rows.iter().filter(|row| row.0 > 0).count() as u32;
    if s.commits == 0 {
        return s;
    }

    // From the span's start, or the first commit in it when later: a young
    // repository is not charted over a year of nothing. A range picked by
    // hand is charted whole.
    let start = match filter.span {
        Span::Custom { .. } => since.unwrap_or(first_day),
        _ => since.map_or(first_day, |since| since.max(first_day)),
    }
    .min(end_n);
    let weeks = f64::from(end_n - start + 1) / 7.0;
    s.per_week = f64::from(s.commits) / weeks.max(1.0);

    // The lines chart, to the span's end.
    let length = i64::from(end_n - start);
    s.unit = if length < DAILY_DAYS {
        Unit::Day
    } else if length < WEEKLY_DAYS {
        Unit::Week
    } else {
        Unit::Month
    };
    let start_date = NaiveDate::from_num_days_from_ce_opt(start).unwrap_or(end);
    let bucket_of = |date: NaiveDate| -> NaiveDate {
        match s.unit {
            Unit::Day => date,
            Unit::Week => monday_of(date),
            Unit::Month => date.with_day(1).unwrap_or(date),
        }
    };
    let mut at = bucket_of(start_date);
    let last = bucket_of(end);
    let mut index: HashMap<NaiveDate, usize> = HashMap::new();
    while at <= last {
        index.insert(at, s.buckets.len());
        s.buckets.push(Bucket {
            start: at,
            commits: 0,
            added: 0,
            removed: 0,
        });
        at = match s.unit {
            Unit::Day => at + Days::new(1),
            Unit::Week => at + Days::new(7),
            Unit::Month => at
                .checked_add_months(chrono::Months::new(1))
                .unwrap_or(last + Days::new(1)),
        };
    }
    for commit in history.commits.iter().filter(counts) {
        let Some(date) = NaiveDate::from_num_days_from_ce_opt(commit.day) else {
            continue;
        };
        if let Some(&i) = index.get(&bucket_of(date)) {
            let bucket = &mut s.buckets[i];
            bucket.commits += 1;
            bucket.added += u64::from(commit.added);
            bucket.removed += u64::from(commit.removed);
        }
    }

    let mut authors: Vec<(usize, &(u32, u64, u64))> = author_rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.0 > 0)
        .collect();
    // Authors come sorted by their commits overall; a stable sort keeps
    // that order between equals.
    authors.sort_by_key(|&(_, row)| std::cmp::Reverse(row.0));
    s.top_authors = authors
        .into_iter()
        .take(TOP_AUTHORS)
        .map(|(id, &(commits, added, removed))| AuthorRow {
            name: history.authors[id].name.clone(),
            email: history.authors[id].email.clone(),
            commits,
            added,
            removed,
        })
        .collect();

    let mut files: Vec<(usize, &(u32, u64, u64))> = file_rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.0 > 0)
        .collect();
    files.sort_by(|a, b| {
        b.1.0
            .cmp(&a.1.0)
            .then_with(|| (b.1.1 + b.1.2).cmp(&(a.1.1 + a.1.2)))
            .then_with(|| history.paths[a.0].cmp(&history.paths[b.0]))
    });
    s.hotspots = files
        .iter()
        .take(HOTSPOTS)
        .map(|&(id, &(commits, added, removed))| FileRow {
            path: history.paths[id].clone(),
            commits,
            added,
            removed,
        })
        .collect();

    let mut kinds: Vec<(u64, u32)> = vec![(0, 0); history.kinds.len()];
    for &(id, &(_, added, removed)) in &files {
        let kind = &mut kinds[history.path_kind[id] as usize];
        kind.0 += added + removed;
        kind.1 += 1;
    }
    let mut ranked: Vec<(usize, (u64, u32))> = kinds
        .into_iter()
        .enumerate()
        .filter(|(_, (lines, files))| *lines > 0 || *files > 0)
        .collect();
    ranked.sort_by(|a, b| {
        b.1.0
            .cmp(&a.1.0)
            .then_with(|| b.1.1.cmp(&a.1.1))
            .then_with(|| history.kinds[a.0].cmp(&history.kinds[b.0]))
    });
    let rest = ranked.split_off(ranked.len().min(KINDS));
    s.kinds = ranked
        .into_iter()
        .map(|(id, (lines, files))| KindRow {
            kind: Some(history.kinds[id].clone()),
            lines,
            files,
        })
        .collect();
    if !rest.is_empty() {
        s.kinds.push(KindRow {
            kind: None,
            lines: rest.iter().map(|(_, (lines, _))| lines).sum(),
            files: rest.iter().map(|(_, (_, files))| files).sum(),
        });
    }
    s
}

/// The numbers of the days before `since` (to `end`'s length), of
/// `author`'s commits or everyone's.
fn previous(history: &History, since: i32, end: i32, author: Option<u32>) -> Previous {
    let length = end - since + 1;
    let (from, to) = (since - length, since - 1);
    let date = |n: i32| NaiveDate::from_num_days_from_ce_opt(n).unwrap_or_default();
    let mut p = Previous {
        from: date(from),
        to: date(to),
        commits: 0,
        added: 0,
        removed: 0,
        files: 0,
    };
    let mut files = std::collections::HashSet::new();
    let counted = history.commits.iter().filter(|commit| {
        (from..=to).contains(&commit.day) && author.is_none_or(|author| commit.author == author)
    });
    for commit in counted {
        p.commits += 1;
        p.added += u64::from(commit.added);
        p.removed += u64::from(commit.removed);
        let (start, stop) = commit.changes;
        files.extend(
            history.changes[start as usize..stop as usize]
                .iter()
                .map(|change| change.path),
        );
    }
    p.files = files.len() as u32;
    p
}

/// The Monday of `date`'s week.
fn monday_of(date: NaiveDate) -> NaiveDate {
    date - Days::new(u64::from(date.weekday().num_days_from_monday()))
}

/// A summary with no commits: the calendar laid out for the `days` up to
/// `end`, empty.
fn empty_summary(end: NaiveDate, days: u32) -> Summary {
    let first_day = end - Days::new(u64::from(days.max(1) - 1));
    let start = monday_of(first_day);
    let today_at = (end - start).num_days() as usize;
    let weeks = today_at / 7 + 1;
    Summary {
        calendar: Calendar {
            start,
            weeks,
            days: vec![0; weeks * 7],
            first: (first_day - start).num_days() as usize,
            today: today_at,
            max: 0,
        },
        punch: vec![0; 7 * 24],
        ..Summary::default()
    }
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, Utc};

    use super::*;
    use crate::git::testing::{commit_all, repo, write};

    /// Seconds since the epoch of `date` at `hour`:00 UTC.
    fn at(date: &str, hour: u32) -> i64 {
        NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .unwrap()
            .and_hms_opt(hour, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp()
    }

    fn day(date: &str) -> NaiveDate {
        NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap()
    }

    fn header(name: &str, time: i64) -> String {
        format!(
            "\x1eabc\x1f{name}\x1f{}@example.com\x1f{time}",
            name.to_lowercase()
        )
    }

    fn parse(text: &str) -> History {
        let mut parser = Parser::default();
        for line in text.lines() {
            parser.feed(line);
        }
        parser.finish(&Utc)
    }

    /// Three commits: Ada twice (a rename, a binary file), Bob once, a year
    /// before.
    fn sample() -> History {
        parse(
            &[
                header("Ada", at("2026-11-24", 9)),
                String::new(),
                "3\t1\tsrc/main.rs".into(),
                "0\t0\tsrc/{old => new}/lib.rs".into(),
                "-\t-\tlogo.png".into(),
                header("Bob", at("2026-11-20", 22)),
                String::new(),
                "10\t0\tsrc/main.rs".into(),
                "2\t2\tREADME.md".into(),
                header("Ada", at("2025-11-01", 12)),
                String::new(),
                "5\t0\tsrc/old/lib.rs".into(),
            ]
            .join("\n"),
        )
    }

    #[test]
    fn reads_commits_files_renames_and_binaries() {
        let history = sample();
        assert_eq!(history.commits.len(), 3);
        // Ada has more commits: she comes first.
        assert_eq!(
            history
                .authors
                .iter()
                .map(|a| (a.name.as_str(), a.commits))
                .collect::<Vec<_>>(),
            [("Ada", 2), ("Bob", 1)]
        );
        assert_eq!(history.commits[0].author, 0);
        assert_eq!(history.commits[1].author, 1);
        assert_eq!(
            (history.commits[0].added, history.commits[0].removed),
            (3, 1)
        );
        assert!(history.paths.contains(&"src/new/lib.rs".to_string()));
        assert!(history.paths.contains(&"logo.png".to_string()));
        assert_eq!(history.commits[0].weekday, 1);
        assert_eq!(history.commits[1].hour, 22);
    }

    #[test]
    fn renamed_paths_take_their_new_name() {
        assert_eq!(new_path("a.txt"), "a.txt");
        assert_eq!(new_path("old.txt => new.txt"), "new.txt");
        assert_eq!(new_path("src/{a => b}/x.rs"), "src/b/x.rs");
        assert_eq!(new_path("src/{ => sub}/x.rs"), "src/sub/x.rs");
        assert_eq!(new_path("src/{sub => }/x.rs"), "src/x.rs");
        assert_eq!(new_path("{a => b}/x.rs"), "b/x.rs");
        assert_eq!(new_path("\"odd\\tname\""), "odd\\tname");
    }

    #[test]
    fn kinds_go_by_extension() {
        assert_eq!(kind_of("src/main.RS"), ".rs");
        assert_eq!(kind_of(".gitignore"), ".gitignore");
        assert_eq!(kind_of("a/Makefile"), "Makefile");
        assert_eq!(kind_of("archive.tar.gz"), ".gz");
    }

    #[test]
    fn sums_everything_in_the_span() {
        let history = sample();
        let today = day("2026-11-25");
        let all = summarize(
            &history,
            &Filter {
                span: Span::All,
                author: None,
            },
            today,
        );
        assert_eq!((all.commits, all.authors, all.files), (3, 2, 5));
        assert_eq!((all.added, all.removed), (20, 3));
        assert_eq!(all.first, Some(at("2025-11-01", 12)));
        assert_eq!(all.last, Some(at("2026-11-24", 9)));
        // Under two years: by the week, from the first commit's.
        assert_eq!(all.unit, Unit::Week);
        assert_eq!(all.buckets.first().unwrap().start, day("2025-10-27"));
        assert_eq!(all.buckets.iter().map(|b| b.commits).sum::<u32>(), 3);
        assert_eq!(all.top_authors[0].name, "Ada");
        assert_eq!(
            (all.top_authors[0].added, all.top_authors[0].removed),
            (8, 1)
        );
        // main.rs changed twice; the renamed lib.rs keeps one name.
        assert_eq!(all.hotspots[0].path, "src/main.rs");
        assert_eq!(all.hotspots[0].commits, 2);
        assert_eq!(
            all.kinds
                .iter()
                .map(|k| (k.kind.as_deref(), k.lines))
                .collect::<Vec<_>>(),
            [(Some(".rs"), 19), (Some(".md"), 4), (Some(".png"), 0)]
        );
        assert_eq!(all.punch[24 + 9], 1);
        assert_eq!(all.punch[4 * 24 + 22], 1);
    }

    #[test]
    fn spans_and_authors_narrow_it() {
        let history = sample();
        let today = day("2026-11-25");
        let month = summarize(
            &history,
            &Filter {
                span: Span::Month,
                author: None,
            },
            today,
        );
        assert_eq!(month.commits, 2);
        assert_eq!(month.first, Some(at("2026-11-20", 22)));
        // By the day, from the first commit in the span's (November 20)
        // to today.
        assert_eq!(month.unit, Unit::Day);
        assert_eq!(month.buckets.len(), 6);
        assert_eq!(month.buckets[0].start, day("2026-11-20"));
        assert_eq!(month.buckets[4].start, day("2026-11-24"));
        assert_eq!(month.buckets[4].added, 3);
        assert_eq!(month.buckets.last().unwrap().added, 0);
        let bob = summarize(
            &history,
            &Filter {
                span: Span::All,
                author: Some("Bob".into()),
            },
            today,
        );
        assert_eq!((bob.commits, bob.authors, bob.added), (1, 1, 12));
        let nobody = summarize(
            &history,
            &Filter {
                span: Span::All,
                author: Some("Eve".into()),
            },
            today,
        );
        assert_eq!(nobody.commits, 0);
        assert!(nobody.hotspots.is_empty());
    }

    #[test]
    fn a_custom_range_counts_its_days_only() {
        let history = sample();
        let today = day("2026-11-25");
        let custom = |from: &str, to: &str| {
            summarize(
                &history,
                &Filter {
                    span: Span::Custom {
                        from: day(from),
                        to: day(to),
                    },
                    author: None,
                },
                today,
            )
        };
        // Bob's commit alone: Ada's are a day later and a year before.
        let one = custom("2026-11-01", "2026-11-23");
        assert_eq!((one.commits, one.added), (1, 12));
        assert_eq!(one.unit, Unit::Day);
        // The chart and the calendar cover the range, not today.
        assert_eq!(one.buckets.first().unwrap().start, day("2026-11-01"));
        assert_eq!(one.buckets.last().unwrap().start, day("2026-11-23"));
        assert_eq!(one.buckets.len(), 23);
        assert_eq!(one.calendar.date(one.calendar.today), day("2026-11-23"));
        assert_eq!(one.calendar.date(one.calendar.first), day("2026-11-01"));
        // One day, both ends counted.
        let single = custom("2026-11-24", "2026-11-24");
        assert_eq!(single.commits, 1);
        assert_eq!(single.buckets.len(), 1);
        // Past today, the range ends today.
        let ahead = custom("2025-10-01", "2027-01-01");
        assert_eq!(ahead.commits, 3);
        assert_eq!(ahead.calendar.date(ahead.calendar.today), today);
        assert_eq!(ahead.unit, Unit::Week);
        assert_eq!(
            Span::Custom {
                from: day("2026-11-01"),
                to: day("2026-11-23")
            }
            .describe(),
            "2026-11-01 – 2026-11-23"
        );
    }

    #[test]
    fn a_span_is_compared_with_the_days_before_it() {
        let history = sample();
        let today = day("2026-11-25");
        // November 24 alone, then the 23rd before it: nothing.
        let day_span = Span::Custom {
            from: day("2026-11-24"),
            to: day("2026-11-24"),
        };
        let one = summarize(
            &history,
            &Filter {
                span: day_span,
                author: None,
            },
            today,
        );
        let previous = one.previous.unwrap();
        assert_eq!(
            (previous.from, previous.to),
            (day("2026-11-23"), day("2026-11-23"))
        );
        assert_eq!(previous.commits, 0);
        // November 21–24, then 17–20: Bob's commit.
        let four = summarize(
            &history,
            &Filter {
                span: Span::Custom {
                    from: day("2026-11-21"),
                    to: day("2026-11-24"),
                },
                author: None,
            },
            today,
        );
        let previous = four.previous.unwrap();
        assert_eq!(
            (
                previous.commits,
                previous.added,
                previous.removed,
                previous.files
            ),
            (1, 12, 2, 2)
        );
        assert_eq!(previous.from, day("2026-11-17"));
        // The whole history has nothing before it.
        let all = summarize(
            &history,
            &Filter {
                span: Span::All,
                author: None,
            },
            today,
        );
        assert_eq!(all.previous, None);
    }

    #[test]
    fn spans_are_kept_by_their_keys() {
        let custom = Span::Custom {
            from: day("2026-11-01"),
            to: day("2026-11-20"),
        };
        for span in [Span::Month, Span::Quarter, Span::Year, Span::All, custom] {
            assert_eq!(Span::from_key(&span.key()), Some(span));
        }
        assert_eq!(custom.key(), "2026-11-01..2026-11-20");
        assert_eq!(Span::from_key("2026-11-20..2026-11-01"), None);
        assert_eq!(Span::from_key("soon"), None);
    }

    #[test]
    fn the_calendar_counts_days_up_to_today() {
        let history = sample();
        // A Wednesday.
        let today = day("2026-11-25");
        let year = summarize(&history, &Filter::default(), today);
        let calendar = &year.calendar;
        assert_eq!(calendar.start.weekday(), chrono::Weekday::Mon);
        assert_eq!(calendar.weeks, 53);
        assert_eq!(calendar.date(calendar.today), today);
        assert_eq!(calendar.date(calendar.first), day("2025-11-26"));
        // November 1st 2025 is before the year shown.
        assert_eq!(calendar.days.iter().sum::<u32>(), 2);
        let tuesday = (day("2026-11-24") - calendar.start).num_days() as usize;
        assert_eq!(calendar.days[tuesday], 1);
        assert_eq!(calendar.max, 1);
        let month = summarize(
            &history,
            &Filter {
                span: Span::Month,
                author: None,
            },
            today,
        );
        assert_eq!(month.calendar.weeks, 5);
        // Each summary says which filter it counted.
        assert_eq!(month.filter.span, Span::Month);
        assert_eq!(year.filter, Filter::default());
    }

    #[test]
    fn long_histories_are_charted_by_the_month() {
        let history = parse(
            &[
                header("Ada", at("2026-11-02", 9)),
                "1\t0\ta.txt".into(),
                header("Ada", at("2020-01-15", 9)),
                "1\t0\ta.txt".into(),
            ]
            .join("\n"),
        );
        let all = summarize(
            &history,
            &Filter {
                span: Span::All,
                author: None,
            },
            day("2026-11-25"),
        );
        assert_eq!(all.unit, Unit::Month);
        assert_eq!(all.buckets.first().unwrap().start, day("2020-01-01"));
        assert_eq!(all.buckets.last().unwrap().start, day("2026-11-01"));
        assert_eq!(all.buckets.len(), 6 * 12 + 11);
        // Seven years and more, two commits.
        assert!(all.per_week > 0.0 && all.per_week < 0.01);
    }

    #[test]
    fn local_time_decides_the_day() {
        // 23:00 UTC on a Monday is Tuesday 02:00 three hours east.
        let mut parser = Parser::default();
        parser.feed(&header("Ada", at("2026-11-23", 23)));
        let east = FixedOffset::east_opt(3 * 3600).unwrap();
        let history = parser.finish(&east);
        assert_eq!(history.commits[0].weekday, 1);
        assert_eq!(history.commits[0].hour, 2);
    }

    #[test]
    fn loads_a_real_repository() {
        let dir = repo();
        let root = dir.path();
        assert!(load(root).unwrap().commits.is_empty());
        write(root, "a.txt", "one\ntwo\n");
        commit_all(root, "init");
        write(root, "a.txt", "one\n2\n");
        write(root, "b.bin", "\0\x01");
        commit_all(root, "second");
        let history = load(root).unwrap();
        assert_eq!(history.head.len(), 40);
        assert_eq!(history.commits.len(), 2);
        assert_eq!(
            (history.commits[0].added, history.commits[0].removed),
            (1, 1)
        );
        assert_eq!(history.authors[0].name, "Test");
        assert_eq!(history.paths.len(), 2);
    }
}
