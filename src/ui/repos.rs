//! The project's repositories, for a project of several: the bar's button
//! that picks one (its menu lists them with their branches and counts), and
//! the overview of all of them that the main pane shows from that menu.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use nsh_core::prelude::*;

use super::history_panel::{ago, now};
use super::icons::Icon;
use super::kit::{
    Entry, Size, Tone, bare_line, btn, c, chip, count_pill, icon, icon_button, item, line,
    list_row, row_icon, tip, tok,
};
use super::shortcuts::Command;
use super::state::{SyncKind, Ws};
use super::workspace::{filter_menu_button, reveal, reveal_label};
use crate::app::{Repo, full_date, relative_time};

/// What the branch of `repo` reads as.
pub fn branch_name(repo: &Repo) -> String {
    match (&repo.status.branch, &repo.status.head) {
        (Some(branch), _) => branch.clone(),
        (None, Some(head)) => format!("detached {}", super::short(head)),
        (None, None) => "no commits".to_string(),
    }
}

/// How a repository stands with its remote.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Standing {
    /// Git could not read it.
    Failed(String),
    NoRemote,
    Detached,
    /// The upstream branch is gone from the remote.
    Gone(String),
    /// The branch tracks nothing yet: this many commits to publish.
    Unpublished(u32),
    /// Commits to push and to pull.
    Counts {
        ahead: u32,
        behind: u32,
    },
}

fn standing(repo: &Repo) -> Standing {
    let status = &repo.status;
    if let Some(error) = &repo.error {
        Standing::Failed(error.clone())
    } else if repo.remotes.is_empty() {
        Standing::NoRemote
    } else if status.detached {
        Standing::Detached
    } else if status.upstream_gone {
        Standing::Gone(status.upstream.clone().unwrap_or_default())
    } else if status.needs_publish() {
        Standing::Unpublished(status.unpublished)
    } else {
        Standing::Counts {
            ahead: status.ahead,
            behind: status.behind,
        }
    }
}

/// "↑2 ↓1", or nothing when even.
fn counts(ahead: u32, behind: u32) -> Option<String> {
    let mut parts = Vec::new();
    if ahead > 0 {
        parts.push(format!("↑{ahead}"));
    }
    if behind > 0 {
        parts.push(format!("↓{behind}"));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

// --- The bar's button ---------------------------------------------------------

/// The selected repository's name, opening the list of the project's
/// repositories (with a filter once there are many).
pub fn repo_button(ws: Ws) -> AnyElement {
    let label = computed(move || ws.active().map(|repo| repo.name).unwrap_or_default());
    filter_menu_button(
        Icon::FolderGit2,
        move || SharedString::from(label.get()),
        Command::SwitchRepository.hint("Switch Repository"),
        "repo-button",
        ws.repo_menu,
        "Filter repositories",
        move || repo_items(ws),
        move || repo_footer(ws),
    )
}

/// A row per repository: its name, branch, how it stands with its remote
/// and its changes; the selected one checked.
fn repo_items(ws: Ws) -> Vec<Entry> {
    let chosen = ws.active().map(|repo| repo.path);
    let mut entries = vec![Entry::Label("Repositories".into())];
    for repo in ws.repos.get() {
        let target = repo.path.clone();
        let branch = branch_name(&repo);
        let checked = Some(&repo.path) == chosen.as_ref();
        entries.push(
            item(repo.name.clone(), move || {
                ws.set_active_repo(target.clone())
            })
            .checked(checked)
            .keywords(branch)
            .id(format!("repo-item-{}", repo.name))
            .detail(move || menu_detail(&repo)),
        );
    }
    entries
}

/// What a repository's row in the menu shows after its name.
fn menu_detail(repo: &Repo) -> AnyElement {
    let changed = repo.status.entries.len();
    let standing = match standing(repo) {
        Standing::Failed(_) => Some(icon(Icon::CircleAlert, 13.0, c("danger")).into_element()),
        Standing::Gone(_) => Some(icon(Icon::TriangleAlert, 13.0, c("yellow")).into_element()),
        Standing::Unpublished(_) => Some(chip("unpublished", "muted-foreground").into_element()),
        Standing::Counts { ahead, behind } => counts(ahead, behind).map(|counts| {
            text(counts)
                .flex_none()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(c("foreground"))
                .into_element()
        }),
        Standing::NoRemote | Standing::Detached => None,
    };
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .gap_1p5()
        .pl_4()
        .child(
            bare_line(branch_name(repo))
                .max_w(px(140.0))
                .text_xs()
                .text_color(c("muted-foreground")),
        )
        .child(standing)
        .child((changed > 0).then(|| count_pill(changed.to_string())))
        .into_element()
}

/// Under the repositories: the overview, Fetch All and the selected one's
/// folder.
fn repo_footer(ws: Ws) -> Vec<Entry> {
    let mut entries = vec![
        item("All Repositories", move || ws.show_overview(true))
            .icon(Icon::LayoutList)
            .id("all-repositories"),
        item("Fetch All", move || ws.fetch_all())
            .icon(Icon::RefreshCw)
            .keys(Command::FetchAll.key_label())
            .disabled(ws.fetching_all.get()),
    ];
    if let Some(repo) = ws.active() {
        let path = repo.path.clone();
        entries.push(item(reveal_label(), move || reveal(&path)).icon(Icon::FolderOpen));
    }
    entries
}

// --- The overview -------------------------------------------------------------

/// The columns' widths, past the name's.
const BRANCH: f32 = 150.0;
const CHANGES: f32 = 76.0;
const STANDING: f32 = 118.0;
const COMMITTED: f32 = 92.0;
const FETCHED: f32 = 112.0;
const ACTIONS: f32 = 100.0;
const OVERVIEW_ROW: f32 = 44.0;

/// Every repository of the project in a table, in the main pane: its
/// branch, changes, how it stands with its remote, its last commit and
/// fetch, and buttons that sync it. A press on one selects it.
pub fn overview(ws: Ws) -> AnyElement {
    let paths = move || {
        ws.repos.with(|repos| {
            repos
                .iter()
                .map(|repo| repo.path.clone())
                .collect::<Vec<_>>()
        })
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(c("background"))
        .test_id("repos-overview")
        .child(header(ws))
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                view()
                    .px_3()
                    .pt_1()
                    .pb_6()
                    .child(column_heads())
                    .child(each(
                        paths,
                        |path| path.clone(),
                        move |path, _| overview_row(ws, path.get_untracked()),
                    )),
            ),
        )
        .into_element()
}

/// The title, Fetch All and its progress, and the close button.
fn header(ws: Ws) -> View {
    let summary = computed(move || {
        ws.repos.with(|repos| {
            let changed = repos
                .iter()
                .filter(|repo| !repo.status.entries.is_empty())
                .count();
            let mut summary = format!("{} repositories", repos.len());
            if changed > 0 {
                summary.push_str(&format!(" · {changed} with changes"));
            }
            summary
        })
    });
    // While Fetch All runs: how many of the repositories it fetches are done.
    let progress = computed(move || {
        if !ws.fetching_all.get() {
            return None;
        }
        let total = ws
            .repos
            .with(|repos| repos.iter().filter(|repo| !repo.remotes.is_empty()).count());
        let left = ws.syncing.with(|syncing| {
            syncing
                .values()
                .filter(|kind| **kind == SyncKind::Fetch)
                .count()
        });
        Some((total.saturating_sub(left), total.max(1)))
    });
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .border_b_1()
        .border_color(c("border"))
        .child(
            view()
                .flex_none()
                .p_1p5()
                .rounded(px(6.0))
                .bg(c("row-active"))
                .child(icon(Icon::FolderGit2, 16.0, c("row-active-border"))),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    line("All Repositories")
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(
                    text(move || summary.get())
                        .text_xs()
                        .text_color(c("muted-foreground")),
                ),
        )
        .child(dynamic(move || {
            let (done, total) = progress.get()?;
            Some(
                view()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .test_id("fetch-all-progress")
                    .child(
                        text(format!("Fetching {done} of {total}"))
                            .text_xs()
                            .text_color(c("muted-foreground")),
                    )
                    .child(
                        view()
                            .w(px(90.0))
                            .h(px(4.0))
                            .rounded_full()
                            .bg(c("muted"))
                            .overflow_hidden()
                            .child(
                                view()
                                    .h_full()
                                    .w(relative(done as f32 / total as f32))
                                    .rounded_full()
                                    .bg(c("primary")),
                            ),
                    ),
            )
        }))
        .child(tip(
            btn(
                Tone::Outline,
                Size::Small,
                Some(Icon::RefreshCw),
                Some("Fetch All".into()),
                move || ws.fetch_all(),
            )
            .disabled(move || ws.fetching_all.get())
            .test_id("overview-fetch-all"),
            Command::FetchAll.hint("Fetch every repository"),
        ))
        .child(
            icon_button(Icon::X, "Close (Esc)", move || ws.show_overview(false))
                .test_id("overview-close"),
        )
}

/// The names over the columns.
fn column_heads() -> View {
    let head = |label: &'static str, width: Option<f32>| {
        let cell = text(label)
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c("muted-foreground"))
            .number_of_lines(1);
        match width {
            Some(width) => cell.w(px(width)).flex_none(),
            None => cell.flex_1().min_w(px(0.0)),
        }
    };
    view()
        .flex_row()
        .items_center()
        .h(px(32.0))
        .pl(px(12.0 + 2.0))
        .pr_3()
        .gap_3()
        .border_b_1()
        .border_color(c("border"))
        .child(head("Repository", None))
        .child(head("Branch", Some(BRANCH)))
        .child(head("Changes", Some(CHANGES)))
        .child(head("Remote", Some(STANDING)))
        .child(head("Last commit", Some(COMMITTED)))
        .child(head("Last fetch", Some(FETCHED)))
        .child(view().w(px(ACTIONS)).flex_none())
}

/// The row of the repository at `path`, following it as it changes.
fn overview_row(ws: Ws, path: PathBuf) -> AnyElement {
    let found = path.clone();
    let repo = computed(move || {
        ws.repos
            .with(|repos| repos.iter().find(|repo| repo.path == found).cloned())
    });
    // The line under it is its own: the row's border is its selection bar.
    view()
        .border_b_1()
        .border_color(c("border"))
        .child(dynamic(move || {
            let repo = repo.get()?;
            Some(row_of(ws, repo))
        }))
        .into_element()
}

fn row_of(ws: Ws, repo: Repo) -> View {
    let path = repo.path.clone();
    let chosen = path.clone();
    let selected = computed(move || ws.active().is_some_and(|active| active.path == chosen));
    let busy = ws.sync_state(&path);
    let standing = standing(&repo);
    let failed = matches!(standing, Standing::Failed(_));
    let changed = repo.status.entries.len();
    let pressed = path.clone();
    let has_remote = !repo.remotes.is_empty();
    let status = repo.status.clone();
    let can_pull =
        has_remote && !status.detached && !status.needs_publish() && !status.upstream_gone;
    let can_push = has_remote && !status.detached && status.branch.is_some();
    let action = move |which: Icon, hint: String, kind: SyncKind, enabled: bool| {
        let target = path.clone();
        icon_button(which, hint, move || ws.sync_repo(&target, kind))
            .disabled(!enabled || busy.is_some())
    };
    let revealed = repo.path.clone();
    let fetched = ws.last_fetched(&repo.path);
    list_row(move || selected.get())
        .h(px(OVERVIEW_ROW))
        .pl_3()
        .pr_3()
        .gap_3()
        .test_id(&format!("overview-{}", repo.name))
        .label(repo.name.clone())
        .on_press(move || {
            ws.set_active_repo(pressed.clone());
            ws.show_overview(false);
        })
        // The name, and git's complaint under it.
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(0.0))
                .gap_2()
                .child(row_icon(
                    if failed {
                        Icon::CircleAlert
                    } else {
                        Icon::FolderGit2
                    },
                    move || {
                        if failed {
                            tok("danger")
                        } else if selected.get() {
                            tok("row-active-border")
                        } else {
                            tok("muted-foreground")
                        }
                    },
                ))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(
                            line(repo.name.clone())
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .style_when(
                                    move || selected.get(),
                                    |s| s.font_weight(FontWeight::SEMIBOLD),
                                ),
                        )
                        .child(match &standing {
                            Standing::Failed(error) => {
                                Some(line(error.clone()).text_xs().text_color(c("danger")))
                            }
                            _ => None,
                        }),
                ),
        )
        .child(
            view()
                .flex_row()
                .flex_none()
                .items_center()
                .w(px(BRANCH))
                .gap_1()
                .child(icon(Icon::GitBranch, 12.0, c("muted-foreground")))
                .child(
                    line(branch_name(&repo))
                        .text_xs()
                        .text_color(c("muted-foreground")),
                ),
        )
        .child(
            view()
                .flex_row()
                .flex_none()
                .w(px(CHANGES))
                .child(if changed > 0 {
                    count_pill(changed.to_string()).into_element()
                } else {
                    text("clean")
                        .text_xs()
                        .text_color(c("muted-foreground"))
                        .into_element()
                }),
        )
        .child(
            view()
                .flex_row()
                .flex_none()
                .items_center()
                .w(px(STANDING))
                .child(standing_cell(ws, &repo, &standing, busy)),
        )
        .child(
            view()
                .flex_none()
                .w(px(COMMITTED))
                .child(match repo.last_commit_time {
                    Some(at) => tip(
                        text(relative_time(at, now()))
                            .text_xs()
                            .text_color(c("muted-foreground")),
                        full_date(at),
                    ),
                    None => text("no commits")
                        .text_xs()
                        .text_color(c("muted-foreground")),
                }),
        )
        .child(
            view().flex_none().w(px(FETCHED)).child(match fetched {
                Some(at) => tip(
                    text(format!("fetched {}", ago(at)))
                        .text_xs()
                        .text_color(c("muted-foreground")),
                    full_date(unix(at)),
                ),
                None => text(if has_remote { "never" } else { "—" })
                    .text_xs()
                    .text_color(c("muted-foreground")),
            }),
        )
        .child(
            view()
                .flex_row()
                .flex_none()
                .justify_end()
                .w(px(ACTIONS))
                .gap_0p5()
                .child(action(
                    Icon::RefreshCw,
                    "Fetch".into(),
                    SyncKind::Fetch,
                    has_remote,
                ))
                .child(action(
                    Icon::ArrowDownToLine,
                    "Pull".into(),
                    SyncKind::Pull,
                    can_pull,
                ))
                .child(action(
                    Icon::ArrowUpFromLine,
                    if status.needs_publish() {
                        "Publish Branch".into()
                    } else {
                        "Push".into()
                    },
                    SyncKind::Push,
                    can_push,
                ))
                .child(icon_button(Icon::FolderOpen, reveal_label(), move || {
                    reveal(&revealed)
                })),
        )
}

/// How the repository stands with its remote, in its column.
fn standing_cell(ws: Ws, repo: &Repo, standing: &Standing, busy: Option<SyncKind>) -> AnyElement {
    let quiet = |label: String| {
        text(label)
            .text_xs()
            .text_color(c("muted-foreground"))
            .into_element()
    };
    if let Some(kind) = busy {
        let verb = match kind {
            SyncKind::Fetch => "Fetching…",
            SyncKind::Pull => "Pulling…",
            SyncKind::Push => "Pushing…",
        };
        let path = repo.path.clone();
        return view()
            .flex_row()
            .items_center()
            .gap_1()
            .child(icon(Icon::LoaderCircle, 12.0, c("muted-foreground")).animate_spin())
            .child(dynamic(move || {
                // How far, once git says.
                let percent = ws.sync_step(&path).and_then(|step| step.percent);
                quiet(match percent {
                    Some(percent) => format!("{verb} {percent}%"),
                    None => verb.to_string(),
                })
            }))
            .into_element();
    }
    match standing {
        Standing::Failed(_) => quiet("—".into()),
        Standing::NoRemote => quiet("no remote".into()),
        Standing::Detached => quiet("detached".into()),
        Standing::Gone(upstream) => tip(
            view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(icon(Icon::TriangleAlert, 12.0, c("yellow")))
                .child(text("upstream gone").text_xs().text_color(c("yellow"))),
            format!("{upstream} is gone from the remote"),
        )
        .into_element(),
        Standing::Unpublished(_) => {
            let path = repo.path.clone();
            tip(
                btn(
                    Tone::Outline,
                    Size::Tiny,
                    Some(Icon::CloudUpload),
                    Some("Publish".into()),
                    move || ws.sync_repo(&path, SyncKind::Push),
                ),
                "Publish the branch to the remote",
            )
            .into_element()
        }
        Standing::Counts { ahead, behind } => match counts(*ahead, *behind) {
            Some(counts) => text(counts)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(c("foreground"))
                .into_element(),
            None => quiet("up to date".into()),
        },
    }
}

/// Unix seconds of a time of the system's clock.
fn unix(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}
