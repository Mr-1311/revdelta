//! Choosing the folder of a repository's copy on another machine, for when
//! looking through the machine's folders did not find it (it is on another
//! drive, deeper, or the search folders leave it out), or found the wrong
//! one. The user browses the machine's folders, or pastes a path, and the
//! folder is checked before it is kept: a copy of the repository is kept
//! at once; another repository only once the user says so; a folder that
//! holds the copy further in offers it.

use std::path::PathBuf;

use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{Size, Tone, btn, c, field, icon, line, list_row, mono, row_icon};
use super::machines::{self, Verdict};
use super::state::Ws;
use crate::app::display_name;
use crate::machine::{Machine, MachineError, RemoteOs};

/// The folders of the folder shown, as read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Listing {
    Reading,
    /// The folder's own folders (the drives, for the list of drives).
    Read(Vec<String>),
    Failed(String),
}

/// What checking the folder to use found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Check {
    Checking(String),
    Found(Verdict),
    Failed(String),
}

/// How paths are spelled on the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Paths {
    windows: bool,
}

impl Paths {
    fn of(machine: &Machine) -> Self {
        Self {
            windows: machine.os() == RemoteOs::Windows,
        }
    }

    fn separator(self) -> char {
        if self.windows { '\\' } else { '/' }
    }

    /// `name` in `dir`; in the list of drives (`dir` empty) the drive.
    fn join(self, dir: &str, name: &str) -> String {
        if dir.is_empty() {
            return name.to_string();
        }
        if dir.ends_with(['/', '\\']) {
            format!("{dir}{name}")
        } else {
            format!("{dir}{}{name}", self.separator())
        }
    }

    /// The folder `dir` is in; `None` at the top (`/`, or the list of
    /// drives, `""`, above a drive).
    fn parent(self, dir: &str) -> Option<String> {
        if dir.is_empty() {
            return None;
        }
        if self.windows {
            if is_drive(dir) {
                return Some(String::new());
            }
            let trimmed = dir.trim_end_matches(['\\', '/']);
            let (head, _) = trimmed.rsplit_once(['\\', '/'])?;
            return Some(if head.ends_with(':') {
                format!("{head}\\")
            } else {
                head.to_string()
            });
        }
        let trimmed = dir.trim_end_matches('/');
        if trimmed.is_empty() {
            return None;
        }
        match trimmed.rsplit_once('/') {
            Some(("", _)) => Some("/".to_string()),
            Some((head, _)) => Some(head.to_string()),
            None => None,
        }
    }

    /// `typed` with a leading `~` as the machine's `home`.
    fn expand(self, typed: &str, home: Option<&str>) -> String {
        let typed = typed.trim();
        let Some(home) = home else {
            return typed.to_string();
        };
        if typed == "~" {
            return home.to_string();
        }
        match typed
            .strip_prefix("~/")
            .or_else(|| typed.strip_prefix("~\\"))
        {
            Some(rest) => self.join(home, rest),
            None => typed.to_string(),
        }
    }
}

/// `C:\`, `D:`: a drive's top.
fn is_drive(dir: &str) -> bool {
    let bytes = dir.as_bytes();
    bytes.len() <= 3
        && bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes.get(2).is_none_or(|b| *b == b'\\' || *b == b'/')
}

/// The chooser of `repo`'s copy on `machine`.
pub fn form(ws: Ws, machine: Machine, repo: PathBuf) -> View {
    let paths = Paths::of(&machine);
    let home = machine.home.clone();
    let shown = untracked(|| machines::known(ws, &repo, &machine.id).copy);
    // Where it starts: beside the copy shown, else in the home folder.
    let start = shown
        .as_deref()
        .and_then(|copy| paths.parent(copy))
        .or_else(|| home.clone())
        .unwrap_or_else(|| {
            if paths.windows {
                String::new()
            } else {
                "/".into()
            }
        });
    let dir = signal(start.clone());
    let typed = signal(shown.clone().unwrap_or_else(|| start.clone()));
    let listing = signal(Listing::Reading);
    let check = signal(None::<Check>);
    let reads = stored(0u64);

    let reader = machine.clone();
    let go = std::rc::Rc::new(move |to: String| {
        let at = reads.with(|reads| {
            *reads += 1;
            *reads
        });
        dir.set(to.clone());
        typed.set(to.clone());
        check.set(None);
        listing.set(Listing::Reading);
        let machine = reader.clone();
        ws.task(async move {
            let named = machine.clone();
            let read = blocking(move || {
                if to.is_empty() {
                    crate::machine::remote::drives(&machine)
                } else {
                    crate::machine::remote::read_dir(&machine, &to).map(|entries| {
                        entries
                            .into_iter()
                            // Not the system's own (`$RECYCLE.BIN`).
                            .filter(|entry| {
                                entry.is_dir
                                    && !entry.name.starts_with('$')
                                    && entry.name != "System Volume Information"
                            })
                            .map(|entry| entry.name)
                            .collect::<Vec<_>>()
                    })
                }
            })
            .await
            .expect("background work panicked");
            if reads.try_with(|reads| *reads) != Some(at) {
                return;
            }
            listing.try_set(match read {
                // Hidden ones (`.cache`) after the others.
                Ok(mut folders) => {
                    folders.sort_by_key(|name| name.starts_with('.'));
                    Listing::Read(folders)
                }
                Err(err) => Listing::Failed(words(&named, &err)),
            });
        });
    });
    go(start);

    let checker = machine.clone();
    let checked_repo = repo.clone();
    let use_folder = std::rc::Rc::new(move |folder: String| {
        let folder = paths.expand(&folder, checker.home.as_deref());
        if folder.is_empty() {
            return;
        }
        if matches!(check.get_untracked(), Some(Check::Checking(_))) {
            return;
        }
        check.set(Some(Check::Checking(folder.clone())));
        let (machine, repo) = (checker.clone(), checked_repo.clone());
        ws.task(async move {
            let named = machine.clone();
            let (asked, id) = (repo.clone(), machine.id.clone());
            let verdict = blocking(move || machines::check_folder(&asked, &machine, &folder))
                .await
                .expect("background work panicked");
            match verdict {
                Ok(Verdict::Same(copy)) => {
                    ws.dialog.set(None);
                    machines::choose_copy(ws, &id, &repo, copy);
                }
                Ok(verdict) => {
                    check.try_set(Some(Check::Found(verdict)));
                }
                Err(err) => {
                    check.try_set(Some(Check::Failed(words(&named, &err))));
                }
            }
        });
    });

    let repo_name = display_name(&repo);
    let name = machine.name.clone();
    let first = element_ref();
    set_timeout(std::time::Duration::from_millis(50), move || first.focus());
    let (go_typed, use_typed) = (go.clone(), use_folder.clone());
    view()
        .gap_3()
        .child(
            text(format!(
                "Pick the folder of {repo_name}'s copy on {name}, or paste its path. RevDelta \
                 remembers it for this project, whatever a search finds."
            ))
            .text_sm()
            .text_color(c("muted-foreground")),
        )
        .child(
            field(typed, "")
                .element_ref(&first)
                .font_family(mono())
                .test_id("copy-path")
                .label("Folder")
                .on_submit(move |_: &str| {
                    let to = paths.expand(&typed.get_untracked(), home.as_deref());
                    go_typed(to);
                }),
        )
        .child(places(paths, machine.home.clone(), dir, go.clone()))
        .child(folders(paths, dir, listing, go))
        .child(verdict_view(ws, &repo, &machine, check, use_folder.clone()))
        .child(
            view()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(btn(
                    Tone::Ghost,
                    Size::Medium,
                    None,
                    Some("Cancel".into()),
                    move || ws.dialog.set(None),
                ))
                .child(
                    btn(
                        Tone::Primary,
                        Size::Medium,
                        None,
                        Some("Use This Folder".into()),
                        move || use_typed(typed.get_untracked()),
                    )
                    .disabled(move || {
                        typed.with(|typed| typed.trim().is_empty())
                            || matches!(check.get(), Some(Check::Checking(_)))
                    })
                    .test_id("copy-use"),
                ),
        )
}

/// The calm words for why reading the machine failed.
fn words(machine: &Machine, err: &MachineError) -> String {
    // A folder that is not there says so itself.
    if err.kind == crate::machine::ErrorKind::NoRepository {
        return err.message.clone();
    }
    let (title, detail) = machines::explain(machine, err, None);
    if detail.is_empty() {
        format!("{title}. {}", err.message)
    } else {
        format!("{title}. {detail}")
    }
}

/// Up, Home, and on Windows the list of drives.
fn places(
    paths: Paths,
    home: Option<String>,
    dir: Signal<String>,
    go: std::rc::Rc<dyn Fn(String)>,
) -> View {
    let (up, to_home, to_drives) = (go.clone(), go.clone(), go);
    view()
        .flex_row()
        .items_center()
        .gap_1p5()
        .child(
            btn(
                Tone::Secondary,
                Size::Tiny,
                Some(Icon::ChevronUp),
                Some("Up".into()),
                move || {
                    if let Some(parent) = paths.parent(&dir.get_untracked()) {
                        up(parent);
                    }
                },
            )
            .disabled(move || dir.with(|dir| paths.parent(dir).is_none()))
            .test_id("copy-up"),
        )
        .child(home.map(|home| {
            btn(
                Tone::Secondary,
                Size::Tiny,
                Some(Icon::House),
                Some("Home".into()),
                move || to_home(home.clone()),
            )
            .test_id("copy-home")
        }))
        .child(paths.windows.then(|| {
            btn(
                Tone::Secondary,
                Size::Tiny,
                Some(Icon::HardDrive),
                Some("Drives".into()),
                move || to_drives(String::new()),
            )
            .test_id("copy-drives")
        }))
        .child(
            line(move || -> SharedString {
                let dir = dir.get();
                if dir.is_empty() {
                    "Drives".into()
                } else {
                    dir.into()
                }
            })
            .flex_1()
            .pl_1()
            .font_family(mono())
            .text_size(px(12.0))
            .text_color(c("muted-foreground")),
        )
}

/// The folders in the folder shown: pressing one goes into it.
fn folders(
    paths: Paths,
    dir: Signal<String>,
    listing: Signal<Listing>,
    go: std::rc::Rc<dyn Fn(String)>,
) -> View {
    view()
        .h(px(220.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(c("border"))
        .bg(c("background"))
        .test_id("copy-folders")
        .child(dynamic(move || {
            let go = go.clone();
            match listing.get() {
                Listing::Reading => note(
                    Some(
                        icon(Icon::LoaderCircle, 13.0, c("muted-foreground"))
                            .animate_spin()
                            .into_element(),
                    ),
                    "Reading…".to_string(),
                    "muted-foreground",
                ),
                Listing::Failed(why) => note(None, why, "danger"),
                Listing::Read(found) if found.is_empty() => {
                    note(None, "No folders in here.".to_string(), "muted-foreground")
                }
                Listing::Read(found) => scroll()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(view().py_1().children(found.into_iter().map(|name| {
                        let go = go.clone();
                        let into = name.clone();
                        let drive = dir.with_untracked(String::is_empty);
                        list_row(|| false)
                            .px_2()
                            .gap_2()
                            .role(AccessibilityRole::Button)
                            .label(name.clone())
                            .test_id(&format!("copy-folder-{name}"))
                            .on_press(move || go(paths.join(&dir.get_untracked(), &into)))
                            .child(row_icon(
                                if drive { Icon::HardDrive } else { Icon::Folder },
                                c("muted-foreground"),
                            ))
                            .child(line(name).text_sm().text_color(c("foreground")))
                            .into_element()
                    })))
                    .into_element(),
            }
        }))
}

fn note(lead: Option<AnyElement>, words: String, color: &'static str) -> AnyElement {
    view()
        .flex_row()
        .items_start()
        .gap_2()
        .p_3()
        .child(lead)
        .child(
            text(words)
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .selectable(true)
                .text_color(c(color)),
        )
        .into_element()
}

/// What checking the folder found, when it is not kept at once: another
/// repository, the copy further in, nothing; or why it could not be read.
fn verdict_view(
    ws: Ws,
    repo: &std::path::Path,
    machine: &Machine,
    check: Signal<Option<Check>>,
    use_folder: std::rc::Rc<dyn Fn(String)>,
) -> AnyElement {
    let repo = repo.to_path_buf();
    let repo_name = display_name(&repo);
    let id = machine.id.clone();
    dynamic(move || {
        let check = check.get()?;
        let (repo, id) = (repo.clone(), id.clone());
        let body = match check {
            Check::Checking(folder) => view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(icon(Icon::LoaderCircle, 13.0, c("muted-foreground")).animate_spin())
                .child(
                    line(format!("Checking {folder}…"))
                        .text_sm()
                        .text_color(c("muted-foreground")),
                ),
            Check::Failed(why) => {
                view().child(text(why).text_sm().selectable(true).text_color(c("danger")))
            }
            Check::Found(Verdict::Other(folder)) => view()
                .gap_2()
                .child(
                    text(format!(
                        "{folder} is a git repository, but not a copy of {repo_name}: it has no \
                         remote or first commit in common with it."
                    ))
                    .text_sm()
                    .text_color(c("yellow")),
                )
                .child(
                    view().flex_row().child(
                        btn(
                            Tone::Secondary,
                            Size::Tiny,
                            None,
                            Some("Use Anyway".into()),
                            move || {
                                ws.dialog.set(None);
                                machines::choose_copy(ws, &id, &repo, folder.clone());
                            },
                        )
                        .test_id("copy-use-anyway"),
                    ),
                ),
            Check::Found(Verdict::Inside(copies)) => view()
                .gap_1p5()
                .child(
                    text(format!(
                        "This folder is no repository, but {repo_name}'s copy is inside it:"
                    ))
                    .text_sm()
                    .text_color(c("foreground")),
                )
                .children(copies.into_iter().map(|copy| {
                    let use_folder = use_folder.clone();
                    let picked = copy.clone();
                    view()
                        .flex_row()
                        .child(
                            btn(
                                Tone::Secondary,
                                Size::Tiny,
                                Some(Icon::FolderGit2),
                                Some(format!("Use {copy}").into()),
                                move || use_folder(picked.clone()),
                            )
                            .test_id("copy-use-found"),
                        )
                        .into_element()
                })),
            Check::Found(Verdict::Nothing { others }) => {
                let words = match others {
                    0 => "There's no git repository in this folder.".to_string(),
                    n => format!(
                        "No copy of {repo_name} is in this folder ({} of other projects {}).",
                        if n == 1 {
                            "one repository".to_string()
                        } else {
                            format!("{n} repositories")
                        },
                        if n == 1 { "is" } else { "are" }
                    ),
                };
                view().child(text(words).text_sm().text_color(c("yellow")))
            }
            Check::Found(Verdict::Same(_)) => return None,
        };
        Some(body.test_id("copy-verdict"))
    })
}

#[cfg(test)]
mod tests {
    use super::{Paths, is_drive};

    #[test]
    fn paths_go_up_and_in_on_either_kind_of_machine() {
        let unix = Paths { windows: false };
        assert_eq!(unix.parent("/home/me/dev").as_deref(), Some("/home/me"));
        assert_eq!(unix.parent("/home/me/dev/").as_deref(), Some("/home/me"));
        assert_eq!(unix.parent("/home").as_deref(), Some("/"));
        assert_eq!(unix.parent("/"), None);
        assert_eq!(unix.join("/", "home"), "/home");
        assert_eq!(unix.join("/home/me", "dev"), "/home/me/dev");
        assert_eq!(unix.expand("~/dev", Some("/home/me")), "/home/me/dev");
        assert_eq!(unix.expand("~", Some("/home/me")), "/home/me");
        assert_eq!(unix.expand(" /srv ", Some("/home/me")), "/srv");

        let windows = Paths { windows: true };
        assert_eq!(windows.parent(r"D:\dev\app").as_deref(), Some(r"D:\dev"));
        assert_eq!(windows.parent(r"D:\dev").as_deref(), Some(r"D:\"));
        assert_eq!(windows.parent(r"D:\").as_deref(), Some(""));
        assert_eq!(windows.parent(""), None);
        assert_eq!(windows.join("", r"D:\"), r"D:\");
        assert_eq!(windows.join(r"D:\", "dev"), r"D:\dev");
        assert_eq!(windows.join(r"D:\dev", "app"), r"D:\dev\app");
        assert_eq!(
            windows.expand(r"~\dev", Some(r"C:\Users\me")),
            r"C:\Users\me\dev"
        );
        assert!(is_drive("C:\\") && is_drive("d:") && !is_drive(r"C:\dev"));
    }
}
