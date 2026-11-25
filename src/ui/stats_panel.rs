//! The Stats tab: numbers about the current branch of the shown repository
//! (the one the History tab shows). The sidebar part (`panel`) holds the
//! filters and the summary tiles; the page in the main pane (`page`) the
//! charts.
//!
//! The history is read once per repository and HEAD, off the engine
//! thread ([`git::stats::load`]), and kept for coming back; each change of
//! the filters summarizes it again, off the thread too
//! ([`git::stats::summarize`]). The charts are in `stats_charts`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{Local, TimeZone};
use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{
    Entry, Size, Tone, btn, c, empty_block, empty_state, icon, item, line as one_line, row_icon,
    tip,
};
use super::state::Ws;
use super::stats_charts::{
    authors_card, calendar_card, half, hotspots_card, kinds_card, lines_card, punch_card, two_up,
};
use super::workspace::menu_button;
use crate::git;
use crate::git::stats::{Filter, History, Progress, Span, Summary};

/// A history read, and what it was read for.
#[derive(Clone)]
pub struct Loaded {
    pub repo: PathBuf,
    /// HEAD as the repository's status gave it when the read began.
    pub head: String,
    pub history: Arc<History>,
    /// All of it: not a part read while git reads on.
    pub complete: bool,
}

/// The same read (a history is too big to compare).
impl PartialEq for Loaded {
    fn eq(&self, other: &Self) -> bool {
        self.repo == other.repo
            && self.head == other.head
            && self.complete == other.complete
            && Arc::ptr_eq(&self.history, &other.history)
    }
}

/// Histories kept for coming back: the repositories last shown.
const CACHED: usize = 4;

/// How many authors the author menu lists.
const MENU_AUTHORS: usize = 100;

/// The Stats tab's state, part of a project's [`Ws`].
#[derive(Clone, Copy)]
pub struct StatsState {
    pub span: Signal<Span>,
    /// The author picked, by name; everyone when `None`.
    pub author: Signal<Option<String>>,
    pub loaded: Signal<Option<Loaded>>,
    /// A history is being read.
    pub loading: Signal<bool>,
    pub error: Signal<Option<SharedString>>,
    /// Commits read of how many, while a big history is read.
    pub progress: Signal<Option<(usize, usize)>>,
    pub summary: Signal<Option<Arc<Summary>>>,
    cache: Stored<Vec<Loaded>>,
    /// Stops the read running.
    cancel: Stored<Option<Arc<AtomicBool>>>,
    loads: Stored<u64>,
    sums: Stored<u64>,
}

impl StatsState {
    pub fn new() -> Self {
        Self {
            span: signal(Span::default()),
            author: signal(None),
            loaded: signal(None),
            loading: signal(false),
            error: signal(None),
            progress: signal(None),
            summary: signal(None),
            cache: stored(Vec::new()),
            cancel: stored(None),
            loads: stored(0),
            sums: stored(0),
        }
    }

    /// Shows the history of `repo` at `head`: kept, or read now.
    fn ensure(self, ws: Ws, key: Option<(PathBuf, String)>) {
        let Some((repo, head)) = key else {
            self.loads.with(|n| *n += 1);
            self.stop();
            batch(|| {
                self.progress.set(None);
                self.loaded.set(None);
                self.summary.set(None);
                self.loading.set(false);
                self.error.set(None);
            });
            return;
        };
        let same = |loaded: &Loaded| loaded.repo == repo && loaded.head == head;
        if self.loaded.with_untracked(|l| l.as_ref().is_some_and(same)) {
            return;
        }
        if let Some(kept) = self
            .cache
            .with(|cache| cache.iter().find(|l| same(l)).cloned())
        {
            self.loads.with(|n| *n += 1);
            self.stop();
            self.loading.set(false);
            self.progress.set(None);
            self.show(kept);
            return;
        }
        let generation = self.loads.with(|n| {
            *n += 1;
            *n
        });
        // Another repository's numbers would read as this one's.
        let other_repo = self
            .loaded
            .with_untracked(|l| l.as_ref().is_some_and(|l| l.repo != repo));
        batch(|| {
            if other_repo {
                self.loaded.set(None);
                self.summary.set(None);
            }
            self.loading.set(true);
            self.progress.set(None);
            self.error.set(None);
        });
        // A read still running is of no use now.
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(old) = self.cancel.with(|slot| slot.replace(cancel.clone())) {
            old.store(true, Ordering::Relaxed);
        }
        ws.task(async move {
            let (sender, progress) = async_channel::unbounded::<Progress>();
            let path = repo.clone();
            let work = blocking(move || {
                git::stats::load_with(&path, &cancel, |step| {
                    sender.send_blocking(step).ok();
                })
            });
            // Partial histories while git reads on: the recent spans fill
            // in first.
            while let Ok(step) = progress.recv().await {
                if self.loads.with(|n| *n) != generation {
                    continue;
                }
                batch(|| {
                    self.progress.set(Some((step.read, step.total)));
                    if let Some(partial) = step.partial {
                        self.loaded.set(Some(Loaded {
                            repo: repo.clone(),
                            head: head.clone(),
                            history: Arc::new(partial),
                            complete: false,
                        }));
                    }
                });
            }
            let result = work.await.expect("background work panicked");
            if self.loads.with(|n| *n) != generation {
                return;
            }
            self.cancel.with(|slot| *slot = None);
            match result {
                Ok(history) => {
                    let loaded = Loaded {
                        repo,
                        head,
                        history: Arc::new(history),
                        complete: true,
                    };
                    self.cache.with(|cache| {
                        cache.retain(|l| l.repo != loaded.repo);
                        cache.insert(0, loaded.clone());
                        cache.truncate(CACHED);
                    });
                    batch(|| {
                        self.loading.set(false);
                        self.progress.set(None);
                        self.show(loaded);
                    });
                }
                Err(err) => batch(|| {
                    self.loading.set(false);
                    self.progress.set(None);
                    self.loaded.set(None);
                    self.summary.set(None);
                    self.error.set(Some(err.message.into()));
                }),
            }
        });
    }

    /// Stops the read running, if any.
    fn stop(self) {
        if let Some(cancel) = self.cancel.with(Option::take) {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    fn show(self, loaded: Loaded) {
        // An author of another repository picks nobody here.
        let known = self.author.with_untracked(|author| {
            author
                .as_ref()
                .is_none_or(|name| loaded.history.authors.iter().any(|a| &a.name == name))
        });
        if !known {
            self.author.set(None);
        }
        self.loaded.set(Some(loaded));
    }

    /// Summarizes the history shown for the filters, off the engine
    /// thread; the last summary stays until the new one is ready.
    fn summarize(self, ws: Ws, loaded: Option<Loaded>, filter: Filter) {
        let generation = self.sums.with(|n| {
            *n += 1;
            *n
        });
        let Some(loaded) = loaded else {
            return;
        };
        ws.task(async move {
            let history = loaded.history.clone();
            let summary = blocking(move || {
                git::stats::summarize(&history, &filter, Local::now().date_naive())
            })
            .await
            .expect("background work panicked");
            if self.sums.with(|n| *n) == generation {
                self.summary.set(Some(Arc::new(summary)));
            }
        });
    }

    /// Reads the history again (the refresh button).
    fn reload(self, ws: Ws) {
        let current = self.loaded.get_untracked();
        if let Some(current) = current {
            self.cache
                .with(|cache| cache.retain(|l| l.repo != current.repo));
            self.loaded.set(None);
            self.ensure(ws, Some((current.repo, current.head)));
        }
    }
}

impl Default for StatsState {
    fn default() -> Self {
        Self::new()
    }
}

/// Keeps the history and the summary in step with the shown repository,
/// its HEAD and the filters, while the tab shows.
fn follow(ws: Ws) {
    let stats = ws.stats;
    let key = computed(move || {
        ws.active()
            .map(|repo| (repo.path, repo.status.head.unwrap_or_default()))
    });
    effect(move || {
        let key = key.get();
        untracked(|| stats.ensure(ws, key));
    });
    effect(move || {
        let loaded = stats.loaded.get();
        let filter = Filter {
            span: stats.span.get(),
            author: stats.author.get(),
        };
        untracked(|| stats.summarize(ws, loaded, filter));
    });
}

// --- Formatting ---------------------------------------------------------------

/// `1234567` as `1,234,567`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// In full under ten thousand, then `12.9K`, `4.2M`.
pub fn compact(n: u64) -> String {
    let short = |value: f64, unit: &str| {
        let text = if value < 100.0 {
            format!("{value:.1}")
        } else {
            format!("{value:.0}")
        };
        format!("{}{unit}", text.trim_end_matches(".0"))
    };
    match n {
        0..10_000 => grouped(n),
        10_000..1_000_000 => short(n as f64 / 1e3, "K"),
        1_000_000..1_000_000_000 => short(n as f64 / 1e6, "M"),
        _ => short(n as f64 / 1e9, "B"),
    }
}

pub(super) fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", grouped(n), if n == 1 { one } else { many })
}

/// A commit time as the user reads dates: `2026-11-25 14:32:05 +03:00`.
pub fn full_date(time: i64) -> String {
    match Local.timestamp_opt(time, 0).earliest() {
        Some(at) => at.format("%Y-%m-%d %H:%M:%S %:z").to_string(),
        None => String::new(),
    }
}

/// Its day alone: `2026-11-25`.
pub(super) fn short_date(time: i64) -> String {
    match Local.timestamp_opt(time, 0).earliest() {
        Some(at) => at.format("%Y-%m-%d").to_string(),
        None => String::new(),
    }
}

// --- Sidebar ------------------------------------------------------------------

/// The sidebar while the Stats tab is open: the repository, the filters
/// and the numbers that sum the span up.
pub fn panel(ws: Ws) -> AnyElement {
    dynamic(move || {
        let Some(repo) = ws.active() else {
            return empty_state(
                Icon::ChartColumn,
                "No statistics to show",
                Some("Open a folder that holds a git repository.".into()),
            )
            .into_element();
        };
        let several = ws.repos.with(|repos| repos.len() > 1);
        let active = repo.path.clone();
        scroll()
            .flex_1()
            .min_h(px(0.0))
            .child(
                view()
                    .px_3()
                    .pt_1()
                    .pb_4()
                    .gap_4()
                    .child(several.then(|| {
                        view().flex_row().mx(px(-8.0)).child(menu_button(
                            Icon::FolderGit2,
                            repo.name.clone(),
                            "Repository",
                            move || {
                                let mut entries = vec![Entry::Label("Repositories".into())];
                                for repo in ws.repos.get_untracked() {
                                    let target = repo.path.clone();
                                    entries.push(
                                        item(repo.name.clone(), move || {
                                            ws.set_active_repo(target.clone())
                                        })
                                        .checked(repo.path == active),
                                    );
                                }
                                entries
                            },
                        ))
                    }))
                    .child(section("Time range", span_picker(ws)))
                    .child(section("Author", author_picker(ws)))
                    .child(section("Summary", tiles(ws)))
                    .child(footer(ws, repo.status.branch.clone())),
            )
            .into_element()
    })
}

/// A labeled group of the sidebar.
fn section(title: &'static str, body: impl IntoElement) -> View {
    view()
        .gap_2()
        .child(
            text(title)
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c("muted-foreground")),
        )
        .child(body)
}

/// 30 days, 90 days, a year or everything, side by side.
fn span_picker(ws: Ws) -> View {
    let stats = ws.stats;
    view()
        .flex_row()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded(px(7.0))
        .bg(c("segmented"))
        .children(Span::ALL.map(|span| {
            let on = move || stats.span.get() == span;
            btn(
                Tone::Ghost,
                Size::Small,
                None,
                Some(span.label().into()),
                move || stats.span.set(span),
            )
            .flex_1()
            .h(px(24.0))
            .label(span.describe())
            .test_id(&format!("stats-span-{}", span.label().to_lowercase()))
            .accessibility_state(move || AccessibilityState {
                selected: on(),
                ..AccessibilityState::default()
            })
        }))
}

/// Everyone, or one author, picked from a menu of the most active.
fn author_picker(ws: Ws) -> AnyElement {
    let stats = ws.stats;
    let trigger = view()
        .flex_row()
        .items_center()
        .h(px(30.0))
        .px_2p5()
        .gap_2()
        .rounded(px(6.0))
        .border_1()
        .border_color(c("input"))
        .bg(c("background"))
        .cursor(Cursor::Pointer)
        .test_id("stats-author")
        .child(row_icon(Icon::GitCommitVertical, c("muted-foreground")))
        .child(
            one_line(move || {
                SharedString::from(
                    stats
                        .author
                        .get()
                        .unwrap_or_else(|| "All authors".to_string()),
                )
            })
            .flex_1()
            .text_size(px(13.0))
            .text_color(c("foreground")),
        )
        .child(icon(Icon::ChevronsUpDown, 13.0, c("muted-foreground")));
    super::kit::dropdown(trigger, move || {
        let picked = stats.author.get_untracked();
        let mut entries =
            vec![item("All authors", move || stats.author.set(None)).checked(picked.is_none())];
        let authors = stats.loaded.with_untracked(|loaded| {
            loaded
                .as_ref()
                .map(|l| l.history.authors.clone())
                .unwrap_or_default()
        });
        if !authors.is_empty() {
            entries.push(Entry::Separator);
            entries.push(Entry::Label(
                if authors.len() > MENU_AUTHORS {
                    format!(
                        "Top {MENU_AUTHORS} of {} by commits",
                        grouped(authors.len() as u64)
                    )
                } else {
                    "By commits".to_string()
                }
                .into(),
            ));
        }
        for author in authors.into_iter().take(MENU_AUTHORS) {
            let name = author.name.clone();
            let on = picked.as_deref() == Some(name.as_str());
            entries.push(
                item(
                    format!("{}  ·  {}", author.name, grouped(author.commits.into())),
                    move || stats.author.set(Some(name.clone())),
                )
                .checked(on),
            );
        }
        entries
    })
    .into_element()
}

/// The numbers of the span in tiles, two to a row.
fn tiles(ws: Ws) -> AnyElement {
    let stats = ws.stats;
    dynamic(move || {
        let summary = stats.summary.get();
        let loading = stats.loading.get();
        if summary.is_none() && stats.error.with(Option::is_some) {
            return text("The history could not be read.")
                .text_xs()
                .text_color(c("muted-foreground"))
                .into_element();
        }
        let Some(s) = summary else {
            let shown = if loading {
                "Reading the history…"
            } else {
                ""
            };
            return text(shown)
                .text_xs()
                .text_color(c("muted-foreground"))
                .into_element();
        };
        let dates = |time: Option<i64>| match time {
            Some(time) => (short_date(time), Some(full_date(time))),
            None => ("—".to_string(), None),
        };
        let (first, first_full) = dates(s.first);
        let (last, last_full) = dates(s.last);
        let per_week = if s.per_week >= 10.0 || s.per_week == 0.0 {
            format!("{:.0}", s.per_week)
        } else {
            format!("{:.1}", s.per_week)
        };
        view()
            .gap_2()
            .child(tile_row(
                tile(
                    "Commits",
                    grouped(s.commits.into()),
                    None,
                    None,
                    "stats-commits",
                ),
                tile(
                    "Authors",
                    grouped(s.authors.into()),
                    None,
                    None,
                    "stats-authors",
                ),
            ))
            .child(tile_row(
                tile(
                    "Lines added",
                    format!("+{}", compact(s.added)),
                    Some("green"),
                    Some(format!("{} lines added", grouped(s.added))),
                    "stats-added",
                ),
                tile(
                    "Lines removed",
                    format!("−{}", compact(s.removed)),
                    Some("red"),
                    Some(format!("{} lines removed", grouped(s.removed))),
                    "stats-removed",
                ),
            ))
            .child(tile_row(
                tile(
                    "Files changed",
                    grouped(s.files.into()),
                    None,
                    None,
                    "stats-files",
                ),
                tile("Commits / week", per_week, None, None, "stats-per-week"),
            ))
            .child(tile_row(
                tile("First commit", first, None, first_full, "stats-first"),
                tile("Last commit", last, None, last_full, "stats-last"),
            ))
            .into_element()
    })
    .into_element()
}

fn tile_row(a: View, b: View) -> View {
    view().flex_row().gap_2().child(a).child(b)
}

/// A number and what it counts, with the exact figure on hover when the
/// tile shows it shortened.
fn tile(
    label: &'static str,
    value: String,
    tone: Option<&'static str>,
    hint: Option<String>,
    id: &'static str,
) -> View {
    let body = view()
        .flex_1()
        .min_w(px(0.0))
        .gap_0p5()
        .px_2p5()
        .py_2()
        .rounded(px(8.0))
        .bg(c("background"))
        .border_1()
        .border_color(c("sidebar-border"))
        .child(
            one_line(label)
                .text_size(px(11.0))
                .text_color(c("muted-foreground")),
        )
        .child(
            one_line(value)
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(tone.unwrap_or("foreground")))
                .test_id(id),
        );
    match hint {
        Some(hint) => tip(body, hint),
        None => body,
    }
}

/// What the numbers are of, and a way to read the history again.
fn footer(ws: Ws, branch: Option<String>) -> View {
    let stats = ws.stats;
    view()
        .flex_row()
        .items_center()
        .gap_1p5()
        .child(row_icon(Icon::GitBranch, c("muted-foreground")))
        .child(
            one_line(move || {
                let branch = branch.clone().unwrap_or_else(|| "Detached HEAD".into());
                let head = stats.loaded.with(|l| {
                    l.as_ref()
                        .map(|l| super::short(&l.history.head).to_string())
                        .unwrap_or_default()
                });
                SharedString::from(if head.is_empty() {
                    branch
                } else {
                    format!("{branch} · {head}")
                })
            })
            .flex_1()
            .text_xs()
            .text_color(c("muted-foreground")),
        )
        .child(super::kit::icon_button(
            Icon::RefreshCw,
            "Read the History Again",
            move || stats.reload(ws),
        ))
}

// --- Page ---------------------------------------------------------------------

/// The main pane while the Stats tab is open, in place of the diff or the
/// editor (which stay mounted underneath, hidden, and come back as they
/// were).
pub fn page(ws: Ws) -> AnyElement {
    follow(ws);
    let stats = ws.stats;
    view()
        .flex_1()
        .min_h(px(0.0))
        .test_id("stats-page")
        .child(dynamic(move || {
            if ws.active().is_none() {
                return centered(empty_block(
                    Icon::ChartColumn,
                    "Statistics",
                    Some("Commits, authors and files over time, for the shown repository.".into()),
                ));
            }
            if let Some(error) = stats.error.get() {
                return centered(empty_block(
                    Icon::TriangleAlert,
                    "Can't read the history",
                    Some(error.to_string()),
                ));
            }
            match stats.summary.get() {
                None => centered(empty_block(
                    Icon::LoaderCircle,
                    "Reading the history…",
                    Some("Every commit of the branch is counted once, then kept.".into()),
                )),
                Some(summary) => charts(ws, summary),
            }
        }))
        .into_element()
}

fn centered(block: View) -> AnyElement {
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .child(block)
        // The same lift as the other empty pages.
        .child(view().h(px(64.0)))
        .into_element()
}

/// Every chart of `s`, in cards that wrap to the pane's width.
fn charts(ws: Ws, s: Arc<Summary>) -> AnyElement {
    let stats = ws.stats;
    let repo_name = ws.active().map(|repo| repo.name).unwrap_or_default();
    let span = stats.span.get_untracked();
    let who = stats
        .author
        .get_untracked()
        .map(|name| format!(" · {name}"))
        .unwrap_or_default();
    let subtitle = format!(
        "{repo_name} · {}{who} · {}",
        span.describe(),
        plural(s.commits.into(), "commit", "commits")
    );
    let header = view()
        .flex_row()
        .items_end()
        .gap_3()
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text("Statistics")
                        .text_size(px(20.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c("foreground")),
                )
                .child(
                    one_line(subtitle)
                        .text_sm()
                        .text_color(c("muted-foreground")),
                ),
        )
        .child(when(
            move || stats.loading.get(),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(row_icon(Icon::LoaderCircle, c("muted-foreground")))
                    .child(
                        text(move || {
                            SharedString::from(match stats.progress.get() {
                                Some((read, total)) if total > 0 => format!(
                                    "Reading the history: {} of {} commits",
                                    grouped(read as u64),
                                    grouped(total as u64)
                                ),
                                _ => "Reading the history…".to_string(),
                            })
                        })
                        .text_xs()
                        .text_color(c("muted-foreground"))
                        .test_id("stats-progress"),
                    )
            },
        ));
    let body: AnyElement = if s.commits == 0 {
        let none_yet = stats.loaded.with_untracked(|l| {
            l.as_ref()
                .is_some_and(|l| l.complete && l.history.commits.is_empty())
        });
        let (title, detail) = if none_yet {
            (
                "No commits yet",
                "Statistics show up here once the branch has a commit.",
            )
        } else {
            (
                "No commits in this span",
                "No commits match the time range and author. Try a longer range or all authors.",
            )
        };
        view()
            .py_12()
            .items_center()
            .rounded(px(10.0))
            .border_1()
            .border_color(c("border"))
            .child(empty_block(
                Icon::GitCommitVertical,
                title,
                Some(detail.into()),
            ))
            .test_id("stats-empty")
            .into_element()
    } else {
        view()
            .gap_4()
            .child(calendar_card(&s))
            .child(lines_card(&s))
            .child(
                two_up()
                    .child(half(authors_card(ws, &s)))
                    .child(half(punch_card(&s))),
            )
            .child(
                two_up()
                    .child(half(hotspots_card(ws, &s)))
                    .child(half(kinds_card(&s))),
            )
            .into_element()
    };
    scroll()
        .flex_1()
        .test_id("stats-charts")
        .child(
            view()
                .w_full()
                .max_w(px(1180.0))
                .self_center()
                .px_6()
                .pt_5()
                .pb_8()
                .gap_4()
                .child(header)
                .child(body),
        )
        .into_element()
}

#[cfg(test)]
mod tests {
    use super::{compact, grouped};

    #[test]
    fn numbers_read_short() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(1284), "1,284");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(compact(9_999), "9,999");
        assert_eq!(compact(12_900), "12.9K");
        assert_eq!(compact(120_000), "120K");
        assert_eq!(compact(4_200_000), "4.2M");
        assert_eq!(compact(10_000), "10K");
    }
}
