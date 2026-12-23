//! Dialogs for the active repository's remotes: adding, changing and
//! renaming one, and creating a GitHub repository to push to. Also the
//! title bar's menu of remotes, which opens them.

use std::future::Future;
use std::path::PathBuf;

use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{
    Entry, Size, Toasts, Toggled as _, Tone, btn, c, checkbox_row, dropdown, field, icon, item,
    line, modal, sub,
};
use super::shell::Shell;
use super::state::{Dialog, RemoteFormKind, Ws};
use super::workspace::menu_button;
use crate::app::display_name;
use crate::git;
use crate::github::{self, Cli, License, NewRepo};

const DIALOG_WIDTH: f32 = 520.0;

/// What a dialog shows over: a project's tab, or the New Tab page, where
/// only those about machines do.
#[derive(Clone, Copy)]
pub struct Host {
    pub shell: Shell,
    /// The project's state; none over the New Tab page.
    pub ws: Option<Ws>,
    pub dialog: Signal<Option<Dialog>>,
    pub toasts: Toasts,
}

impl Host {
    pub fn tab(ws: Ws) -> Self {
        Self {
            shell: ws.shell,
            ws: Some(ws),
            dialog: ws.dialog,
            toasts: ws.toasts,
        }
    }

    pub fn window(shell: Shell) -> Self {
        Self {
            shell,
            ws: None,
            dialog: shell.dialog,
            toasts: shell.toasts,
        }
    }

    /// Runs `future` as a task of what the dialog is over.
    pub fn task(self, future: impl Future<Output = ()> + 'static) {
        match self.ws {
            Some(ws) => ws.task(future),
            None => self.shell.task(future),
        }
    }
}

/// The dialog shown over the window, if any.
pub fn overlay(host: Host) -> AnyElement {
    use super::copy_chooser::{self, Purpose};
    dynamic(move || {
        let dialog = host.dialog.get()?;
        let close = move || host.dialog.set(None);
        // Machines are added whatever the project holds.
        if let Dialog::AddMachine {
            name,
            target,
            error,
        } = dialog
        {
            return Some(
                modal(
                    "Add Machine",
                    DIALOG_WIDTH,
                    close,
                    machine_form(host, name, target, error, None),
                )
                .into_element(),
            );
        }
        if let Dialog::EditMachine { id, folders_first } = dialog {
            let machine = super::machines::machine_of(host.shell, &id)?;
            let title = format!("Edit {}", machine.name);
            return Some(
                modal(
                    title,
                    DIALOG_WIDTH,
                    close,
                    machine_form(
                        host,
                        machine.name.clone(),
                        machine.target.clone(),
                        None,
                        Some(Editing {
                            id,
                            folders: machine.roots.join(", "),
                            folders_first,
                        }),
                    ),
                )
                .into_element(),
            );
        }
        if let Dialog::BrowseMachine { id } = dialog {
            let machine = super::machines::machine_of(host.shell, &id)?;
            return Some(
                modal(
                    format!("Add a Project from {}", machine.name),
                    DIALOG_WIDTH,
                    close,
                    copy_chooser::form(host, machine, Purpose::Project),
                )
                .into_element(),
            );
        }
        if let Dialog::ChooseCopy { id, repo } = dialog {
            let machine = super::machines::machine_of(host.shell, &id)?;
            let title = format!(
                "Choose {}'s Folder on {}",
                display_name(&repo),
                machine.name
            );
            return Some(
                modal(
                    title,
                    DIALOG_WIDTH,
                    close,
                    copy_chooser::form(host, machine, Purpose::Copy(repo)),
                )
                .into_element(),
            );
        }
        if let Dialog::MachineAccess { id } = dialog {
            let machine = super::machines::machine_of(host.shell, &id)?;
            return Some(
                modal(
                    format!("Set Up Access to {}", machine.name),
                    DIALOG_WIDTH,
                    close,
                    access_form(host, machine),
                )
                .into_element(),
            );
        }
        let ws = host.ws?;
        let repo = untracked(|| ws.active())?;
        Some(match dialog {
            Dialog::Remote(kind) => {
                let title = match &kind {
                    RemoteFormKind::Add => format!("Add a Remote to {}", repo.name),
                    RemoteFormKind::ChangeUrl { name } => format!("Change the URL of “{name}”"),
                    RemoteFormKind::Rename { name } => format!("Rename “{name}”"),
                };
                let current_url = match &kind {
                    RemoteFormKind::ChangeUrl { name } => repo
                        .remotes
                        .iter()
                        .find(|remote| remote.name == *name)
                        .map(|remote| remote.url.clone())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                let taken = ws.active_remote_names();
                modal(
                    title,
                    DIALOG_WIDTH,
                    close,
                    remote_form(ws, repo.path.clone(), kind, current_url, taken),
                )
                .into_element()
            }
            Dialog::NewWorktree { start } => modal(
                "New Worktree",
                DIALOG_WIDTH,
                close,
                worktree_form(ws, repo, start),
            )
            .into_element(),
            Dialog::AddMachine { .. }
            | Dialog::MachineAccess { .. }
            | Dialog::EditMachine { .. }
            | Dialog::ChooseCopy { .. }
            | Dialog::BrowseMachine { .. } => return None,
            Dialog::Github => {
                let taken = ws.active_remote_names();
                modal(
                    format!("Create a GitHub Repository for {}", repo.name),
                    DIALOG_WIDTH,
                    close,
                    github_form(ws, repo.path.clone(), taken),
                )
                .into_element()
            }
        })
    })
}

/// A label above a field, with an optional hint below it.
fn labeled(label: &'static str, input_: impl IntoElement, hint: Option<SharedString>) -> View {
    view()
        .gap_1()
        .child(
            text(label)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(c("foreground")),
        )
        .child(input_)
        .child(hint.map(|hint| text(hint).text_xs().text_color(c("muted-foreground"))))
}

fn error_line(error: Signal<Option<SharedString>>) -> AnyElement {
    dynamic(move || {
        error.get().map(|error| {
            text(error)
                .text_sm()
                .selectable(true)
                .text_color(c("danger"))
        })
    })
}

/// The Cancel and confirm buttons at the bottom of a dialog.
fn buttons(
    close: impl Fn() + 'static,
    action: &'static str,
    busy: Signal<bool>,
    disabled: impl Fn() -> bool + 'static,
    submit: impl Fn() + 'static,
) -> View {
    view()
        .flex_row()
        .justify_end()
        .gap_2()
        .pt_2()
        .child(btn(
            Tone::Ghost,
            Size::Medium,
            None,
            Some("Cancel".into()),
            close,
        ))
        .child(
            btn(Tone::Primary, Size::Medium, None, None, submit)
                .disabled(move || busy.get() || disabled())
                .px(px(14.0))
                .w(auto())
                .label(action)
                .child(
                    text(move || if busy.get() { "Working…" } else { action })
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c("primary-foreground")),
                ),
        )
}

/// Adds a remote, or changes one's URL or name.
fn remote_form(
    ws: Ws,
    repo: PathBuf,
    kind: RemoteFormKind,
    current_url: String,
    taken: Vec<String>,
) -> View {
    let initial_name = match &kind {
        // The usual name, unless the repository already has it.
        RemoteFormKind::Add if !taken.iter().any(|name| name == "origin") => "origin".into(),
        RemoteFormKind::Add => String::new(),
        RemoteFormKind::ChangeUrl { name } | RemoteFormKind::Rename { name } => name.clone(),
    };
    let name = signal(initial_name);
    let url = signal(current_url);
    let error = signal(None::<SharedString>);
    let busy = signal(false);
    let (show_name, show_url, action) = match kind {
        RemoteFormKind::Add => (true, true, "Add Remote"),
        RemoteFormKind::ChangeUrl { .. } => (false, true, "Change URL"),
        RemoteFormKind::Rename { .. } => (true, false, "Rename"),
    };
    let submit = std::rc::Rc::new(move || {
        if busy.get_untracked() {
            return;
        }
        let name = name.get_untracked().trim().to_string();
        let url = url.get_untracked().trim().to_string();
        let needs_url = !matches!(kind, RemoteFormKind::Rename { .. });
        if name.is_empty() || (needs_url && url.is_empty()) {
            error.set(Some("Fill in every field.".into()));
            return;
        }
        busy.set(true);
        error.set(None);
        let (target, kind) = (ws.target_for(&repo), kind.clone());
        ws.task(async move {
            let result = blocking(move || {
                #[cfg(test)]
                if let Some(local) = target.local_path() {
                    super::workspace::test_hook::wait_while_held(local);
                }
                match kind {
                    RemoteFormKind::Add => git::remote::add(&target, &name, &url),
                    RemoteFormKind::ChangeUrl { name: old } => {
                        git::remote::set_url(&target, &old, &url)
                    }
                    RemoteFormKind::Rename { name: old } => {
                        git::remote::rename(&target, &old, &name)
                    }
                }
            })
            .await
            .expect("git ran");
            // The dialog may have been closed meanwhile, and its fields with
            // it: what git did shows all the same.
            let open = busy.try_set(false);
            match result {
                Ok(()) => {
                    if open {
                        ws.dialog.set(None);
                    }
                    ws.refresh();
                }
                Err(err) => {
                    error.try_set(Some(err.message.into()));
                }
            }
        });
    });
    let first = element_ref();
    set_timeout(std::time::Duration::from_millis(50), move || first.focus());
    let (on_name, on_url, on_button) = (submit.clone(), submit.clone(), submit);
    view()
        .gap_3()
        .child(show_name.then(|| {
            labeled(
                "Name",
                field(name, "origin")
                    .element_ref(&first)
                    .test_id("remote-name")
                    .label("Name")
                    .on_submit(move |_: &str| on_name()),
                None,
            )
        }))
        .child(show_url.then(|| {
            let url_field = field(url, "https://github.com/owner/repository.git")
                .test_id("remote-url")
                .label("URL")
                .on_submit(move |_: &str| on_url());
            let url_field = if show_name {
                url_field
            } else {
                url_field.element_ref(&first)
            };
            labeled(
                "URL",
                url_field,
                Some("HTTPS or SSH, e.g. git@github.com:owner/repository.git".into()),
            )
        }))
        .child(error_line(error))
        .child(buttons(
            move || ws.dialog.set(None),
            action,
            busy,
            || false,
            move || on_button(),
        ))
}

/// Makes a worktree for the selected repository: a branch of its own
/// (new, or one that exists and is checked out nowhere), in a folder
/// beside the repository unless another is typed.
fn worktree_form(ws: Ws, repo: crate::app::Repo, start: Option<String>) -> View {
    use super::worktrees::{default_folder, typed_folder};
    use git::worktree::NewBranch;
    let name = signal(String::new());
    let folder = signal(String::new());
    // Typing in the folder stops it following the branch's name.
    let folder_typed = signal(false);
    let open_after = signal(true);
    let error = signal(None::<SharedString>);
    let busy = signal(false);
    let current = repo.status.branch.clone();
    let mut starts: Vec<String> = Vec::new();
    starts.extend(start.clone());
    starts.extend(current.clone());
    for branch in &repo.branches {
        if !starts.contains(&branch.name) {
            starts.push(branch.name.clone());
        }
    }
    if starts.is_empty() {
        starts.push("HEAD".into());
    }
    let start_from = signal(starts[0].clone());
    let starts = signal(starts);
    let branches = repo.branches.clone();
    // What the typed name is: a branch to make, one to check out, or one
    // that is checked out already (in a worktree, or here).
    let kind = {
        let repo = repo.clone();
        computed(move || {
            let typed = name.get().trim().to_string();
            match branches.iter().find(|branch| branch.name == typed) {
                None => Ok(false),
                Some(branch) if branch.current => Err(format!("{typed} is checked out here.")),
                Some(_) => match repo.worktree_with(&typed) {
                    Some(worktree) => Err(format!(
                        "{typed} is checked out in the worktree “{}”.",
                        worktree.name()
                    )),
                    None => Ok(true),
                },
            }
        })
    };
    let picked_start = start.is_some();
    let submit = std::rc::Rc::new(move || {
        if busy.get_untracked() {
            return;
        }
        let typed = name.get_untracked().trim().to_string();
        let place = folder.get_untracked().trim().to_string();
        if typed.is_empty() || place.is_empty() {
            error.set(Some("Name the branch and its folder.".into()));
            return;
        }
        let existing = match kind.get_untracked() {
            Ok(existing) => existing,
            Err(why) => {
                error.set(Some(why.into()));
                return;
            }
        };
        let branch = if existing {
            NewBranch::Existing(typed)
        } else {
            let from = start_from.get_untracked();
            NewBranch::Create {
                name: typed,
                start: (from != "HEAD").then_some(from),
            }
        };
        let remote = ws.is_remote_untracked();
        let target_folder = if remote {
            super::worktrees::typed_remote_folder(
                &place,
                &repo.path,
                ws.active_machine_untracked().as_ref(),
            )
        } else {
            typed_folder(&place, &repo.path)
        };
        if !remote
            && target_folder.exists()
            && std::fs::read_dir(&target_folder).is_ok_and(|mut entries| entries.next().is_some())
        {
            error.set(Some("That folder exists and has files in it.".into()));
            return;
        }
        busy.set(true);
        error.set(None);
        let git_target = ws.target_for(&repo.path);
        let folder_path = target_folder.clone();
        let open = open_after.get_untracked();
        ws.task(async move {
            let result = blocking(move || {
                #[cfg(test)]
                if let Some(local) = git_target.local_path() {
                    super::workspace::test_hook::wait_while_held(local);
                }
                git::worktree::add(&git_target, &folder_path, &branch)
            })
            .await
            .expect("git ran");
            let shown = busy.try_set(false);
            match result {
                Ok(()) => {
                    if shown {
                        ws.dialog.set(None);
                    }
                    ws.toasts.push(format!(
                        "Made the worktree “{}”",
                        display_name(&target_folder)
                    ));
                    ws.refresh();
                    if open {
                        if remote {
                            ws.set_remote_copy(target_folder.to_string_lossy().into_owned());
                        } else {
                            ws.shell.open_checkout(target_folder);
                        }
                    }
                }
                Err(err) => {
                    error.try_set(Some(err.message.into()));
                }
            }
        });
    });
    let first = element_ref();
    set_timeout(std::time::Duration::from_millis(50), move || first.focus());
    let (on_name, on_folder, on_button) = (submit.clone(), submit.clone(), submit);
    let follow = move || {
        if !folder_typed.get_untracked() {
            folder.set(default_folder(ws, &name.get_untracked()));
        }
    };
    view()
        .gap_3()
        .child(labeled(
            "Branch",
            field(name, "feature-login")
                .element_ref(&first)
                .test_id("worktree-branch")
                .label("Branch")
                .on_change(move |text_: &str| {
                    name.set(text_.to_owned());
                    follow();
                })
                .on_submit(move |_: &str| on_name()),
            None,
        ))
        .child(dynamic(move || {
            let hint = match kind.get() {
                Ok(true) => "Checks out this existing branch.".to_string(),
                Ok(false) if name.with(|name| name.trim().is_empty()) => {
                    "A new branch, or one that exists.".to_string()
                }
                Ok(false) => "A new branch.".to_string(),
                Err(why) => why,
            };
            let bad = kind.get().is_err();
            Some(text(hint).text_xs().mt(px(-8.0)).text_color(if bad {
                c("danger")
            } else {
                c("muted-foreground")
            }))
        }))
        .child(dynamic(move || {
            // An existing branch starts where it is.
            if kind.get() == Ok(true) {
                return None;
            }
            Some(labeled(
                "Start From",
                chooser(starts, start_from, move || busy.get(), "worktree-start"),
                picked_start.then(|| "The commit picked in the History.".into()),
            ))
        }))
        .child(labeled(
            "Folder",
            field(folder, "~/dev/app.worktrees/feature-login")
                .test_id("worktree-folder")
                .label("Folder")
                .on_change(move |text_: &str| {
                    folder.set(text_.to_owned());
                    folder_typed.set(true);
                })
                .on_submit(move |_: &str| on_folder()),
            Some("Beside the repository, so nothing in it needs ignoring.".into()),
        ))
        .child(checkbox_row(
            "Open it when it is made",
            move || open_after.get(),
            move || busy.get(),
            move |on| open_after.set(on),
        ))
        .child(error_line(error))
        .child(buttons(
            move || ws.dialog.set(None),
            "Create Worktree",
            busy,
            || false,
            move || on_button(),
        ))
}

/// An added machine the machine form edits.
struct Editing {
    id: String,
    /// Its search folders, as the field shows them.
    folders: String,
    /// The Folders field takes the keyboard first.
    folders_first: bool,
}

/// Adds a machine, or edits one added (`editing`): what to call it, how
/// ssh reaches it, and where on it repositories are. A new destination is
/// connected to before it is kept, so a wrong one or a missing key shows
/// here.
fn machine_form(
    host: Host,
    name: String,
    target: String,
    failed: Option<crate::machine::MachineError>,
    editing: Option<Editing>,
) -> View {
    use super::machine_access;
    use super::machines::{join_target, split_target, this_user};
    use crate::machine::{ErrorKind, Machine, MachineError};
    let typed_target = !target.is_empty();
    let (user, address) = split_target(&target);
    let name = signal(name);
    let address = signal(address);
    let user = signal(user);
    let edited = editing.as_ref().map(|editing| editing.id.clone());
    let is_edit = edited.is_some();
    let folders_first = editing
        .as_ref()
        .is_some_and(|editing| editing.folders_first);
    let roots = signal(
        editing
            .as_ref()
            .map(|editing| editing.folders.clone())
            .unwrap_or_default(),
    );
    let error = signal(None::<SharedString>);
    let busy = signal(false);
    // What the machine asks of the user, when connecting failed for it:
    // the destination tried, and why.
    let need = signal(
        failed
            .filter(machine_access::offers)
            .map(|err| (target.trim().to_string(), err)),
    );
    // The user's key was put on the machine just now.
    let keyed = signal(false);
    let submit = std::rc::Rc::new(move || {
        if busy.get_untracked() {
            return;
        }
        if address.get_untracked().trim().is_empty() {
            error.set(Some(
                "Give the host: its name or address, or an alias from ~/.ssh/config.".into(),
            ));
            return;
        }
        let named = name.get_untracked();
        let reached = join_target(&user.get_untracked(), &address.get_untracked());
        let folders: Vec<String> = roots
            .get_untracked()
            .split([',', '\n'])
            .map(|root| root.trim().to_string())
            .filter(|root| !root.is_empty())
            .collect();
        busy.set(true);
        error.set(None);
        need.set(None);
        let edited = edited.clone();
        host.task(async move {
            let result = match edited {
                Some(id) => super::machines::save_machine(
                    host.shell,
                    id.clone(),
                    named.clone(),
                    reached.clone(),
                    folders,
                )
                .await
                .map(|()| None),
                None => super::machines::connect_and_add(
                    host.shell,
                    named.clone(),
                    reached.clone(),
                    folders,
                )
                .await
                .map(Some),
            };
            let open = busy.try_set(false);
            match result {
                Ok(added) => {
                    if open {
                        host.dialog.set(None);
                    }
                    match (added, host.ws) {
                        (Some(id), Some(ws)) => {
                            ws.set_tab(super::state::Tab::Machines);
                            super::machines::added(ws, &id);
                        }
                        // On the New Tab page its repositories show next.
                        (Some(id), None) => host.shell.source.set(Some(id)),
                        (None, _) => {}
                    }
                }
                Err(err) if machine_access::offers(&err) => {
                    // The key is there, yet refused: what is left is the
                    // user's to look into.
                    if err.kind == ErrorKind::Auth && keyed.get_untracked() {
                        let host = super::machines::name_from_target(&reached);
                        error.try_set(Some(
                            format!(
                                "Your key is on {host} now, but it still didn't let RevDelta in \
                                 with it. If your key has a passphrase, add it to your ssh agent \
                                 (ssh-add); otherwise check that {host} allows signing in with a \
                                 key.\n{}",
                                err.message
                            )
                            .into(),
                        ));
                    }
                    keyed.try_set(false);
                    need.try_set(Some((reached, err)));
                }
                Err(err) => {
                    keyed.try_set(false);
                    let machine =
                        Machine::new(&super::machines::name_from_target(&reached), &reached, &[]);
                    let (title, detail) = super::machines::explain(&machine, &err, None);
                    let words = if detail.is_empty() {
                        format!("{title}.\n{}", err.message)
                    } else {
                        format!("{title}. {detail}\n{}", err.message)
                    };
                    error.try_set(Some(words.into()));
                }
            }
        });
    });
    let first = element_ref();
    set_timeout(std::time::Duration::from_millis(50), move || first.focus());
    let again = submit.clone();
    let edited_id = editing.as_ref().map(|editing| editing.id.clone());
    let asked = dynamic(move || {
        let (target, err): (String, MachineError) = need.get()?;
        let again = again.clone();
        let done: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || {
            if need
                .get_untracked()
                .is_some_and(|(_, err)| err.kind == ErrorKind::Auth)
            {
                keyed.set(true);
            }
            again();
        });
        machine_access::panel(host, target, err, edited_id.clone(), done)
    });
    let (on_name, on_host, on_user, on_roots, on_button) = (
        submit.clone(),
        submit.clone(),
        submit.clone(),
        submit.clone(),
        submit,
    );
    let name_field = field(name, "mac")
        .test_id("machine-name")
        .label("Name")
        .on_submit(move |_: &str| on_name());
    let host_field = field(address, "mac.local")
        .test_id("machine-host")
        .label("Host")
        .on_submit(move |_: &str| on_host());
    let here = this_user();
    let user_field = field(user, "")
        .placeholder(here.clone())
        .test_id("machine-user")
        .label("User")
        .on_submit(move |_: &str| on_user());
    let folders_field = field(roots, "~/dev, D:\\dev")
        .test_id("machine-roots")
        .label("Folders")
        .on_submit(move |_: &str| on_roots());
    // The field to type in first: the host, unless a suggestion gave it;
    // the folders, when they are what the user came to change.
    let (name_field, host_field, folders_field) = if folders_first {
        (name_field, host_field, folders_field.element_ref(&first))
    } else if typed_target {
        (name_field.element_ref(&first), host_field, folders_field)
    } else {
        (name_field, host_field.element_ref(&first), folders_field)
    };
    let action = if is_edit { "Save" } else { "Connect and Add" };
    let user_hint = if here.is_empty() {
        "Your user name on that machine; empty for the one ~/.ssh/config gives, or yours here."
            .to_string()
    } else {
        format!(
            "Your user name on that machine; empty for the one ~/.ssh/config gives, or “{here}” as here."
        )
    };
    view()
        .gap_3()
        .child(
            view()
                .flex_row()
                .gap_3()
                .child(
                    labeled(
                        "Host",
                        host_field,
                        Some("Its name or address, or an alias from ~/.ssh/config.".into()),
                    )
                    .flex_1()
                    .min_w(px(0.0)),
                )
                .child(labeled("User", user_field, None).w(px(150.0)).flex_none()),
        )
        .child(text(user_hint).text_xs().text_color(c("muted-foreground")))
        .child(
            text(
                "RevDelta signs in with your ssh key. If the machine doesn't have it yet, you can \
                 set that up here with its password.",
            )
            .text_xs()
            .text_color(c("muted-foreground")),
        )
        .child(labeled(
            "Name",
            name_field,
            Some("What to call it here; its host name when empty.".into()),
        ))
        .child(labeled(
            "Folders",
            folders_field,
            Some(
                "Where to look for its repositories, separated by commas. Empty: its home \
                 folder, and on Windows every drive too. A repository elsewhere can also be \
                 chosen on the Machines tab."
                    .into(),
            ),
        ))
        .child(asked)
        .child(error_line(error))
        .child(buttons(
            move || host.dialog.set(None),
            action,
            busy,
            || false,
            move || on_button(),
        ))
}

/// Gets RevDelta into `machine`, added already, which refused it: what
/// it asks of the user, then connecting again.
fn access_form(host: Host, machine: crate::machine::Machine) -> AnyElement {
    use super::machines::Reach;
    let id = machine.id.clone();
    dynamic(move || {
        let failed = match super::machines::reach_of(host.shell, &id) {
            Some(Reach::Failed(err)) if super::machine_access::offers(&err) => Some(err),
            _ => None,
        };
        let close = move || host.dialog.set(None);
        let Some(err) = failed else {
            // Connected meanwhile, or failing for another reason, which
            // the Machines tab shows.
            return Some(
                view()
                    .gap_3()
                    .child(
                        text(format!("{} has nothing to set up now.", machine.name))
                            .text_sm()
                            .text_color(c("muted-foreground")),
                    )
                    .child(view().flex_row().justify_end().child(btn(
                        Tone::Primary,
                        Size::Medium,
                        None,
                        Some("Done".into()),
                        close,
                    )))
                    .into_element(),
            );
        };
        let retried = id.clone();
        let done: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || {
            host.dialog.set(None);
            match host.ws {
                Some(ws) => super::machines::retry(ws, &retried, None),
                None => super::remote_repos::list(host.shell, &retried, true),
            }
        });
        Some(
            view()
                .gap_3()
                .child(super::machine_access::panel(
                    host,
                    machine.target.clone(),
                    err,
                    Some(id.clone()),
                    done,
                ))
                .child(view().flex_row().justify_end().child(btn(
                    Tone::Ghost,
                    Size::Medium,
                    None,
                    Some("Cancel".into()),
                    close,
                )))
                .into_element(),
        )
    })
}

const NONE: &str = "None";

/// What the GitHub CLI made of the attempt to sign in.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Account {
    Checking,
    Missing,
    SignedOut,
    Ready,
}

/// A button showing the choice made, opening the list to choose from.
fn chooser(
    choices: Signal<Vec<String>>,
    chosen: Signal<String>,
    disabled: impl Fn() -> bool + Copy + 'static,
    test_id: &'static str,
) -> AnyElement {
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
        .opacity(move || if disabled() { 0.5_f32 } else { 1.0 })
        .cursor(Cursor::Pointer)
        .test_id(test_id)
        .child(
            line(move || SharedString::from(chosen.get()))
                .flex_1()
                .text_size(px(13.0))
                .text_color(c("foreground")),
        )
        .child(icon(Icon::ChevronsUpDown, 13.0, c("muted-foreground")));
    dropdown(trigger, move || {
        if disabled() {
            return Vec::new();
        }
        let current = chosen.get_untracked();
        choices
            .get_untracked()
            .into_iter()
            .map(|choice| {
                let picked = choice.clone();
                item(choice.clone(), move || chosen.set(picked.clone())).checked(choice == current)
            })
            .collect()
    })
    .into_element()
}

/// GitHub's "Create a new repository" form, for the active repository.
fn github_form(ws: Ws, repo: PathBuf, taken: Vec<String>) -> View {
    let account = signal(Account::Checking);
    let owners = signal(Vec::<String>::new());
    let owner = signal(String::new());
    let name = signal(github::repo_name(&display_name(&repo)));
    let description = signal(String::new());
    let private = signal(true);
    let readme = signal(false);
    let templates = signal(vec![NONE.to_string()]);
    let gitignore = signal(NONE.to_string());
    let license_names = signal(vec![NONE.to_string()]);
    let license = signal(NONE.to_string());
    let licenses = stored(Vec::<License>::new());
    let remote = signal(
        if taken.iter().any(|name| name == "origin") {
            "github"
        } else {
            "origin"
        }
        .to_string(),
    );
    let push = signal(true);
    let has = |file: &str| repo.join(file).exists();
    let has_readme = has("README.md") || has("README");
    let has_gitignore = has(".gitignore");
    let has_license = has("LICENSE") || has("LICENSE.md") || has("LICENSE.txt");
    let error = signal(None::<SharedString>);
    let busy = signal(false);

    // Asks `gh` who is signed in, then for the lists the form offers.
    let load = move || {
        account.set(Account::Checking);
        ws.task(async move {
            let loaded = blocking(move || match github::probe() {
                Cli::Ready { login } => Ok((
                    github::owners(&login),
                    github::gitignore_templates(),
                    github::licenses(),
                )),
                other => Err(other),
            })
            .await
            .expect("gh ran");
            // Closed while gh was asked: nothing is left to fill in.
            if account.try_get().is_none() {
                return;
            }
            match loaded {
                Ok((found_owners, found_templates, found_licenses)) => batch(|| {
                    account.set(Account::Ready);
                    owner.set(found_owners.first().cloned().unwrap_or_default());
                    owners.set(found_owners);
                    templates.set(
                        std::iter::once(NONE.to_string())
                            .chain(found_templates)
                            .collect(),
                    );
                    license_names.set(
                        std::iter::once(NONE.to_string())
                            .chain(found_licenses.iter().map(|license| license.name.clone()))
                            .collect(),
                    );
                    licenses.with(|slot| *slot = found_licenses);
                }),
                Err(Cli::Missing) => account.set(Account::Missing),
                Err(_) => account.set(Account::SignedOut),
            }
        });
    };
    load();
    let ready = move || account.get() == Account::Ready;
    let chosen =
        |value: Signal<String>| Some(value.get_untracked()).filter(|v| v != NONE && !v.is_empty());
    let submit = move || {
        if busy.get_untracked() || !untracked(ready) {
            return;
        }
        let Some(owner) = chosen(owner) else {
            error.set(Some("Choose an owner.".into()));
            return;
        };
        let name = name.get_untracked().trim().to_string();
        let remote = remote.get_untracked().trim().to_string();
        if name.is_empty() || remote.is_empty() {
            error.set(Some(
                "A repository name and a remote name are needed.".into(),
            ));
            return;
        }
        let license = chosen(license).and_then(|picked| {
            licenses.with(|licenses| {
                licenses
                    .iter()
                    .find(|license| license.name == picked)
                    .map(|license| license.key.clone())
            })
        });
        let new = NewRepo {
            owner,
            name,
            description: description.get_untracked().trim().to_string(),
            private: private.get_untracked(),
            readme: readme.get_untracked() && !has_readme,
            gitignore: chosen(gitignore).filter(|_| !has_gitignore),
            license: license.filter(|_| !has_license),
            remote,
            push: push.get_untracked(),
        };
        busy.set(true);
        error.set(None);
        let repo = repo.clone();
        ws.task(async move {
            let result = blocking(move || github::create(&repo, &new))
                .await
                .expect("gh ran");
            // The dialog may have been closed meanwhile, and its fields with
            // it: what gh did shows all the same.
            let open = busy.try_set(false);
            match result {
                Ok(_) => {
                    if open {
                        ws.dialog.set(None);
                    }
                    ws.refresh();
                }
                Err(err) => {
                    error.try_set(Some(err.message.into()));
                    // Starter files may have been committed before gh failed.
                    ws.refresh();
                }
            }
        });
    };
    let problem = dynamic(move || {
        let (message, link): (&str, Option<&'static str>) = match account.get() {
            Account::Ready => return None,
            Account::Checking => ("Checking your GitHub account…", None),
            Account::Missing => (
                "Creating repositories needs the GitHub CLI. Install it, then sign in by running \
                 `gh auth login` in a terminal.",
                Some("https://cli.github.com"),
            ),
            Account::SignedOut => (
                "The GitHub CLI is not signed in. Run `gh auth login` in a terminal, then try \
                 again.",
                None,
            ),
        };
        let signed_out = account.get() == Account::SignedOut;
        Some(
            view()
                .gap_2()
                .p_3()
                .rounded(px(7.0))
                .bg(c("muted"))
                .child(text(message).text_sm().text_color(c("foreground")))
                .child(link.map(|link| {
                    view().flex_row().child(btn(
                        Tone::Secondary,
                        Size::Small,
                        None,
                        Some("Get the GitHub CLI".into()),
                        move || {
                            open_url(link);
                        },
                    ))
                }))
                .child(signed_out.then(|| {
                    view().flex_row().child(btn(
                        Tone::Secondary,
                        Size::Small,
                        None,
                        Some("Check Again".into()),
                        load,
                    ))
                })),
        )
    });
    let exists = |has: bool| has.then(|| SharedString::from("The repository already has one."));
    let visibility = |label: &'static str, value: bool| {
        btn(
            Tone::Ghost,
            Size::Small,
            None,
            Some(label.into()),
            move || private.set(value),
        )
        .toggled(move || private.get() == value)
        .flex_1()
    };
    view()
        .gap_3()
        .child(problem)
        .child(
            view()
                .flex_row()
                .gap_2()
                .items_start()
                .child(view().w(px(180.0)).child(labeled(
                    "Owner",
                    chooser(owners, owner, move || !ready(), "github-owner"),
                    None,
                )))
                .child(text("/").pt(px(28.0)).text_color(c("muted-foreground")))
                .child(view().flex_1().child(labeled(
                    "Repository name",
                    field(name, "repository").label("Repository name"),
                    None,
                ))),
        )
        .child(labeled(
            "Description",
            field(description, "Optional").label("Description"),
            None,
        ))
        .child(labeled(
            "Visibility",
            view()
                .flex_row()
                .gap_1()
                .p(px(2.0))
                .rounded(px(7.0))
                .bg(c("segmented"))
                .child(visibility("Public", false))
                .child(visibility("Private", true)),
            None,
        ))
        .child(dynamic(move || {
            text(if private.get() {
                "You choose who can see and commit to this repository."
            } else {
                "Anyone on the internet can see this repository."
            })
            .text_xs()
            .mt(px(-8.0))
            .text_color(c("muted-foreground"))
        }))
        .child(checkbox_row(
            "Add a README file",
            move || readme.get() && !has_readme,
            move || has_readme,
            move |on| readme.set(on),
        ))
        .child(
            view()
                .flex_row()
                .gap_2()
                .items_start()
                .child(view().flex_1().child(labeled(
                    "Add .gitignore",
                    chooser(
                        templates,
                        gitignore,
                        move || !ready() || has_gitignore,
                        "github-gitignore",
                    ),
                    exists(has_gitignore),
                )))
                .child(view().flex_1().child(labeled(
                    "Choose a license",
                    chooser(
                        license_names,
                        license,
                        move || !ready() || has_license,
                        "github-license",
                    ),
                    exists(has_license),
                ))),
        )
        .child(
            view()
                .flex_row()
                .gap_3()
                .items_end()
                .child(view().w(px(180.0)).child(labeled(
                    "Remote name",
                    field(remote, "origin").label("Remote name"),
                    None,
                )))
                .child(view().pb_1p5().child(checkbox_row(
                    "Push the current branch",
                    move || push.get(),
                    || false,
                    move |on| push.set(on),
                ))),
        )
        .child(
            text("A README, .gitignore or license is committed here before pushing.")
                .text_xs()
                .text_color(c("muted-foreground")),
        )
        .child(error_line(error))
        .child(buttons(
            move || ws.dialog.set(None),
            "Create Repository",
            busy,
            move || !ready(),
            submit,
        ))
}

/// The menu of the active repository's remotes, left of Fetch. Without
/// one it offers to publish the repository.
pub fn remote_menu(ws: Ws) -> Option<AnyElement> {
    let repo = ws.active()?;
    let remotes = repo.remotes.clone();
    let (label, which): (String, Icon) = match repo.push_remote() {
        Some(remote) => (remote.name.clone(), Icon::Globe),
        None => ("Publish".into(), Icon::CloudUpload),
    };
    let hint = if remotes.is_empty() {
        "Add a remote or create a GitHub repository"
    } else {
        "Remotes"
    };
    Some(menu_button(which, label, hint, move || {
        let mut entries = Vec::new();
        if !remotes.is_empty() {
            entries.push(Entry::Label("Remotes".into()));
        }
        for remote in &remotes {
            let name = remote.name.clone();
            let mut items = vec![Entry::Label(remote.shown_url().into())];
            if let Some(web) = remote.web_url() {
                items.push(
                    item("Open in Browser", move || {
                        open_url(web.clone());
                    })
                    .icon(Icon::ExternalLink),
                );
            }
            let copied = remote.url.clone();
            items.push(
                item("Copy URL", move || {
                    drop(set_clipboard_text(copied.clone()));
                })
                .icon(Icon::Copy),
            );
            items.push(Entry::Separator);
            let changed = name.clone();
            items.push(
                item("Change URL…", move || {
                    ws.dialog
                        .set(Some(Dialog::Remote(RemoteFormKind::ChangeUrl {
                            name: changed.clone(),
                        })))
                })
                .icon(Icon::Pencil),
            );
            let renamed = name.clone();
            items.push(item("Rename…", move || {
                ws.dialog.set(Some(Dialog::Remote(RemoteFormKind::Rename {
                    name: renamed.clone(),
                })))
            }));
            let removed = name.clone();
            items
                .push(item("Remove…", move || ws.remove_remote(removed.clone())).icon(Icon::Trash));
            entries.push(sub(remote.name.clone(), items).icon(Icon::Globe));
        }
        if !remotes.is_empty() {
            entries.push(Entry::Separator);
        }
        entries.push(
            item("Add Remote…", move || {
                ws.dialog.set(Some(Dialog::Remote(RemoteFormKind::Add)))
            })
            .icon(Icon::Plus),
        );
        entries.push(
            item("Create GitHub Repository…", move || {
                ws.dialog.set(Some(Dialog::Github))
            })
            .icon(Icon::Github),
        );
        entries
    }))
}

/// Opens a web page in the browser. The platform checks it is a URL, not a
/// file or a program to run, and no shell reads it.
fn open_url(url: impl Into<String>) {
    drop(nsh_core::element::open_url(url));
}
