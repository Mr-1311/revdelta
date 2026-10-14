//! Dialogs for the active repository's remotes: adding, changing and
//! renaming one, and creating a GitHub repository to push to.

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Sizable as _, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::icons::Icons;
use super::workspace::Workspace;
use crate::app::display_name;
use crate::git;
use crate::github::{self, Cli, License, NewRepo};

const DIALOG_WIDTH: Pixels = px(520.);

/// A label above a field, with an optional hint below it.
fn field(
    label: &'static str,
    input: impl IntoElement,
    hint: Option<SharedString>,
    cx: &App,
) -> Div {
    v_flex()
        .gap_1()
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(label))
        .child(input)
        .when_some(hint, |this, hint| {
            this.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint),
            )
        })
}

fn error_line(error: &Option<SharedString>, cx: &App) -> Option<Div> {
    error
        .clone()
        .map(|error| div().text_sm().text_color(cx.theme().danger).child(error))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoteFormKind {
    Add,
    ChangeUrl { name: String },
    Rename { name: String },
}

/// Adds a remote, or changes one's URL or name.
pub(super) struct RemoteForm {
    workspace: WeakEntity<Workspace>,
    repo: PathBuf,
    kind: RemoteFormKind,
    name: Entity<InputState>,
    url: Entity<InputState>,
    error: Option<SharedString>,
    busy: bool,
}

impl RemoteForm {
    fn new(
        workspace: WeakEntity<Workspace>,
        repo: PathBuf,
        kind: RemoteFormKind,
        current_url: String,
        taken: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_name = match &kind {
            // The usual name, unless the repository already has it.
            RemoteFormKind::Add if !taken.iter().any(|name| name == "origin") => "origin".into(),
            RemoteFormKind::Add => String::new(),
            RemoteFormKind::ChangeUrl { name } | RemoteFormKind::Rename { name } => name.clone(),
        };
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("origin");
            input.set_value(initial_name, window, cx);
            input
        });
        let url = cx.new(|cx| {
            let mut input =
                InputState::new(window, cx).placeholder("https://github.com/owner/repository.git");
            input.set_value(current_url, window, cx);
            input
        });
        for input in [&name, &url] {
            cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            })
            .detach();
        }
        let focus = match kind {
            RemoteFormKind::ChangeUrl { .. } => &url,
            _ => &name,
        };
        focus.update(cx, |input, cx| input.focus(window, cx));
        Self {
            workspace,
            repo,
            kind,
            name,
            url,
            error: None,
            busy: false,
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let name = self.name.read(cx).value().trim().to_string();
        let url = self.url.read(cx).value().trim().to_string();
        let needs_url = !matches!(self.kind, RemoteFormKind::Rename { .. });
        if name.is_empty() || (needs_url && url.is_empty()) {
            self.error = Some("Fill in every field.".into());
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let (repo, kind) = (self.repo.clone(), self.kind.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    match kind {
                        RemoteFormKind::Add => git::remote::add(&repo, &name, &url),
                        RemoteFormKind::ChangeUrl { name: old } => {
                            git::remote::set_url(&repo, &old, &url)
                        }
                        RemoteFormKind::Rename { name: old } => {
                            git::remote::rename(&repo, &old, &name)
                        }
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        window.close_dialog(cx);
                        this.workspace
                            .update(cx, |workspace, cx| workspace.refresh(cx))
                            .ok();
                    }
                    Err(err) => this.error = Some(err.message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for RemoteForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (show_name, show_url, action) = match self.kind {
            RemoteFormKind::Add => (true, true, "Add Remote"),
            RemoteFormKind::ChangeUrl { .. } => (false, true, "Change URL"),
            RemoteFormKind::Rename { .. } => (true, false, "Rename"),
        };
        v_flex()
            .id("remote-form")
            .gap_3()
            .when(show_name, |this| {
                this.child(field(
                    "Name",
                    div()
                        .id("remote-name")
                        .test_support()
                        .child(Input::new(&self.name)),
                    None,
                    cx,
                ))
            })
            .when(show_url, |this| {
                this.child(field(
                    "URL",
                    div()
                        .id("remote-url")
                        .test_support()
                        .child(Input::new(&self.url)),
                    Some("HTTPS or SSH, e.g. git@github.com:owner/repository.git".into()),
                    cx,
                ))
            })
            .children(error_line(&self.error, cx))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .pt_2()
                    .child(
                        Button::new("remote-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("remote-submit")
                            .primary()
                            .label(action)
                            .loading(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

type Choices = Entity<SelectState<SearchableVec<SharedString>>>;

const NONE: &str = "None";

/// What the GitHub CLI made of the attempt to sign in.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Account {
    Checking,
    Missing,
    SignedOut,
    Ready,
}

/// GitHub's "Create a new repository" form, for the active repository.
pub(super) struct GithubForm {
    workspace: WeakEntity<Workspace>,
    repo: PathBuf,
    account: Account,
    owner: Choices,
    name: Entity<InputState>,
    description: Entity<InputState>,
    private: bool,
    readme: bool,
    gitignore: Choices,
    license: Choices,
    licenses: Vec<License>,
    remote: Entity<InputState>,
    push: bool,
    /// Files the repository already has, so their boxes are off.
    has_readme: bool,
    has_gitignore: bool,
    has_license: bool,
    error: Option<SharedString>,
    busy: bool,
}

impl GithubForm {
    fn new(
        workspace: WeakEntity<Workspace>,
        repo: PathBuf,
        taken: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let choices = |items: Vec<SharedString>, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                SelectState::new(
                    SearchableVec::new(items),
                    Some(IndexPath::new(0)),
                    window,
                    cx,
                )
                .searchable(true)
            })
        };
        let text = |placeholder: &'static str,
                    value: String,
                    window: &mut Window,
                    cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(placeholder);
                input.set_value(value, window, cx);
                input
            })
        };
        let remote_name = if taken.iter().any(|name| name == "origin") {
            "github"
        } else {
            "origin"
        };
        let has = |file: &str| repo.join(file).exists();
        let this = Self {
            workspace,
            account: Account::Checking,
            owner: choices(Vec::new(), window, cx),
            name: text(
                "repository",
                github::repo_name(&display_name(&repo)),
                window,
                cx,
            ),
            description: text("Optional", String::new(), window, cx),
            private: true,
            readme: false,
            gitignore: choices(vec![NONE.into()], window, cx),
            license: choices(vec![NONE.into()], window, cx),
            licenses: Vec::new(),
            remote: text("origin", remote_name.into(), window, cx),
            push: true,
            has_readme: has("README.md") || has("README"),
            has_gitignore: has(".gitignore"),
            has_license: has("LICENSE") || has("LICENSE.md") || has("LICENSE.txt"),
            repo,
            error: None,
            busy: false,
        };
        this.name.update(cx, |input, cx| input.focus(window, cx));
        this.load(window, cx);
        this
    }

    /// Asks `gh` who is signed in, then for the lists the form offers.
    fn load(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    match github::probe() {
                        Cli::Ready { login } => Ok((
                            github::owners(&login),
                            github::gitignore_templates(),
                            github::licenses(),
                        )),
                        other => Err(other),
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match loaded {
                    Ok((owners, templates, licenses)) => {
                        this.account = Account::Ready;
                        let owners: Vec<SharedString> =
                            owners.into_iter().map(SharedString::from).collect();
                        let templates: Vec<SharedString> = std::iter::once(NONE.to_string())
                            .chain(templates)
                            .map(SharedString::from)
                            .collect();
                        let names: Vec<SharedString> = std::iter::once(NONE.to_string())
                            .chain(licenses.iter().map(|license| license.name.clone()))
                            .map(SharedString::from)
                            .collect();
                        this.licenses = licenses;
                        for (select, items) in [
                            (&this.owner, owners),
                            (&this.gitignore, templates),
                            (&this.license, names),
                        ] {
                            select.update(cx, |select, cx| {
                                select.set_items(SearchableVec::new(items), window, cx);
                                select.set_selected_index(Some(IndexPath::new(0)), window, cx);
                            });
                        }
                    }
                    Err(Cli::Missing) => this.account = Account::Missing,
                    Err(_) => this.account = Account::SignedOut,
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn chosen(select: &Choices, cx: &App) -> Option<String> {
        select
            .read(cx)
            .selected_value()
            .map(|value| value.to_string())
            .filter(|value| value != NONE)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.account != Account::Ready {
            return;
        }
        let Some(owner) = Self::chosen(&self.owner, cx) else {
            self.error = Some("Choose an owner.".into());
            cx.notify();
            return;
        };
        let name = self.name.read(cx).value().trim().to_string();
        let remote = self.remote.read(cx).value().trim().to_string();
        if name.is_empty() || remote.is_empty() {
            self.error = Some("A repository name and a remote name are needed.".into());
            cx.notify();
            return;
        }
        let license = Self::chosen(&self.license, cx).and_then(|chosen| {
            self.licenses
                .iter()
                .find(|license| license.name == chosen)
                .map(|license| license.key.clone())
        });
        let new = NewRepo {
            owner,
            name,
            description: self.description.read(cx).value().trim().to_string(),
            private: self.private,
            readme: self.readme && !self.has_readme,
            gitignore: Self::chosen(&self.gitignore, cx).filter(|_| !self.has_gitignore),
            license: license.filter(|_| !self.has_license),
            remote,
            push: self.push,
        };
        self.busy = true;
        self.error = None;
        cx.notify();
        let repo = self.repo.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { github::create(&repo, &new) })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(_) => {
                        window.close_dialog(cx);
                        this.workspace
                            .update(cx, |workspace, cx| workspace.refresh(cx))
                            .ok();
                    }
                    Err(err) => {
                        this.error = Some(err.message.into());
                        // Starter files may have been committed before gh failed.
                        this.workspace
                            .update(cx, |workspace, cx| workspace.refresh(cx))
                            .ok();
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_account_problem(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (text, link): (&str, Option<&'static str>) = match self.account {
            Account::Ready => return None,
            Account::Checking => ("Checking your GitHub account…", None),
            Account::Missing => (
                "Creating repositories needs the GitHub CLI. Install it, then sign in by running `gh auth login` in a terminal.",
                Some("https://cli.github.com"),
            ),
            Account::SignedOut => (
                "The GitHub CLI is not signed in. Run `gh auth login` in a terminal, then try again.",
                None,
            ),
        };
        Some(
            v_flex()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(cx.theme().muted)
                .text_sm()
                .child(text)
                .when_some(link, |this, link| {
                    this.child(
                        Button::new("get-gh")
                            .small()
                            .label("Get the GitHub CLI")
                            .on_click(move |_, _, cx| cx.open_url(link)),
                    )
                })
                .when(self.account == Account::SignedOut, |this| {
                    this.child(
                        Button::new("recheck-gh")
                            .small()
                            .label("Check Again")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.account = Account::Checking;
                                this.load(window, cx);
                                cx.notify();
                            })),
                    )
                })
                .into_any_element(),
        )
    }
}

impl Render for GithubForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.account == Account::Ready;
        let exists = |has: bool| has.then(|| SharedString::from("The repository already has one."));
        v_flex()
            .id("github-form")
            .gap_3()
            .children(self.render_account_problem(cx))
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(div().w(px(180.)).child(field(
                        "Owner",
                        Select::new(&self.owner).disabled(!ready),
                        None,
                        cx,
                    )))
                    .child(
                        div()
                            .pt(px(26.))
                            .text_color(cx.theme().muted_foreground)
                            .child("/"),
                    )
                    .child(div().flex_1().child(field(
                        "Repository name",
                        Input::new(&self.name),
                        None,
                        cx,
                    ))),
            )
            .child(field(
                "Description",
                Input::new(&self.description),
                None,
                cx,
            ))
            .child(field(
                "Visibility",
                RadioGroup::horizontal("visibility")
                    .child(Radio::new("visibility-public").label("Public"))
                    .child(Radio::new("visibility-private").label("Private"))
                    .selected_index(Some(usize::from(self.private)))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.private = *ix == 1;
                        cx.notify();
                    })),
                Some(if self.private {
                    "You choose who can see and commit to this repository.".into()
                } else {
                    "Anyone on the internet can see this repository.".into()
                }),
                cx,
            ))
            .child(
                Checkbox::new("add-readme")
                    .label("Add a README file")
                    .checked(self.readme && !self.has_readme)
                    .disabled(self.has_readme)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.readme = *checked;
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(div().flex_1().child(field(
                        "Add .gitignore",
                        Select::new(&self.gitignore).disabled(!ready || self.has_gitignore),
                        exists(self.has_gitignore),
                        cx,
                    )))
                    .child(div().flex_1().child(field(
                        "Choose a license",
                        Select::new(&self.license).disabled(!ready || self.has_license),
                        exists(self.has_license),
                        cx,
                    ))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(div().w(px(180.)).child(field(
                        "Remote name",
                        Input::new(&self.remote),
                        None,
                        cx,
                    )))
                    .child(
                        div().pb_1p5().child(
                            Checkbox::new("push-branch")
                                .label("Push the current branch")
                                .checked(self.push)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.push = *checked;
                                    cx.notify();
                                })),
                        ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("A README, .gitignore or license is committed here before pushing."),
            )
            .children(error_line(&self.error, cx))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .pt_2()
                    .child(
                        Button::new("github-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("github-create")
                            .primary()
                            .label("Create Repository")
                            .loading(self.busy)
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

impl Workspace {
    fn active_remote_names(&self) -> Vec<String> {
        self.active_repo()
            .map(|repo| {
                repo.remotes
                    .iter()
                    .map(|remote| remote.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn open_remote_form(
        &mut self,
        kind: RemoteFormKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo() else {
            return;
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
        let title: SharedString = match &kind {
            RemoteFormKind::Add => format!("Add a Remote to {}", repo.name).into(),
            RemoteFormKind::ChangeUrl { name } => format!("Change the URL of “{name}”").into(),
            RemoteFormKind::Rename { name } => format!("Rename “{name}”").into(),
        };
        let (path, taken) = (repo.path.clone(), self.active_remote_names());
        let workspace = cx.entity().downgrade();
        let form =
            cx.new(|cx| RemoteForm::new(workspace, path, kind, current_url, &taken, window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(title.clone())
                .w(DIALOG_WIDTH)
                .child(form.clone())
        });
    }

    pub(super) fn open_github_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let title: SharedString = format!("Create a GitHub Repository for {}", repo.name).into();
        let (path, taken) = (repo.path.clone(), self.active_remote_names());
        let workspace = cx.entity().downgrade();
        let form = cx.new(|cx| GithubForm::new(workspace, path, &taken, window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(title.clone())
                .w(DIALOG_WIDTH)
                .child(form.clone())
        });
    }

    /// Removes a remote after the user confirms.
    pub(super) fn remove_remote(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo().map(|repo| repo.path.clone()) else {
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove the remote “{name}”?"),
            Some("Only the local link goes; the repository on the server stays."),
            &["Remove", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |this, cx| {
                this.run_git(cx, move || git::remote::remove(&repo, &name));
            })
            .ok();
        })
        .detach();
    }

    /// The menu of the active repository's remotes, left of Fetch. Without
    /// one it offers to publish the repository.
    pub(super) fn render_remote_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let repo = self.active_repo()?;
        let theme = cx.theme();
        let remotes = repo.remotes.clone();
        let (label, icon): (SharedString, Icons) = match repo.push_remote() {
            Some(remote) => (remote.name.clone().into(), Icons::Globe),
            None => ("Publish".into(), Icons::CloudUpload),
        };
        let workspace = cx.entity().downgrade();
        Some(
            Button::new("remote-menu")
                .ghost()
                .small()
                .icon(Icon::new(icon).text_color(theme.muted_foreground))
                .label(label)
                .dropdown_caret(true)
                .tooltip(if remotes.is_empty() {
                    "Add a remote or create a GitHub repository"
                } else {
                    "Remotes"
                })
                .dropdown_menu(move |mut menu, window, cx| {
                    if !remotes.is_empty() {
                        menu = menu.label("Remotes");
                    }
                    for remote in &remotes {
                        let name = remote.name.clone();
                        let url = remote.url.clone();
                        let web = remote.web_url();
                        let workspace = workspace.clone();
                        menu = menu.submenu_with_icon(
                            Some(Icon::new(Icons::Globe)),
                            remote.name.clone(),
                            window,
                            cx,
                            move |mut menu, _, _| {
                                menu = menu.label(url.clone());
                                if let Some(web) = web.clone() {
                                    menu = menu.item(
                                        PopupMenuItem::new("Open in Browser")
                                            .icon(IconName::ExternalLink)
                                            .on_click(move |_, _, cx| cx.open_url(&web)),
                                    );
                                }
                                let copied = url.clone();
                                menu = menu
                                    .item(
                                        PopupMenuItem::new("Copy URL")
                                            .icon(IconName::Copy)
                                            .on_click(move |_, _, cx| {
                                                super::copy_text(copied.clone(), cx)
                                            }),
                                    )
                                    .separator();
                                for (label, icon, action) in [
                                    ("Change URL…", Icon::from(Icons::Pencil), 0),
                                    ("Rename…", Icon::from(Icons::Pencil), 1),
                                    ("Remove…", Icon::from(Icons::Trash), 2),
                                ] {
                                    let (workspace, name) = (workspace.clone(), name.clone());
                                    menu = menu.item(
                                        PopupMenuItem::new(label)
                                            .when(action != 1, |this| this.icon(icon))
                                            .on_click(move |_, window, cx| {
                                                let name = name.clone();
                                                workspace
                                                    .update(cx, |this, cx| match action {
                                                        0 => this.open_remote_form(
                                                            RemoteFormKind::ChangeUrl { name },
                                                            window,
                                                            cx,
                                                        ),
                                                        1 => this.open_remote_form(
                                                            RemoteFormKind::Rename { name },
                                                            window,
                                                            cx,
                                                        ),
                                                        _ => this.remove_remote(name, window, cx),
                                                    })
                                                    .ok();
                                            }),
                                    );
                                }
                                menu
                            },
                        );
                    }
                    if !remotes.is_empty() {
                        menu = menu.separator();
                    }
                    let adder = workspace.clone();
                    menu = menu.item(
                        PopupMenuItem::new("Add Remote…")
                            .icon(IconName::Plus)
                            .on_click(move |_, window, cx| {
                                adder
                                    .update(cx, |this, cx| {
                                        this.open_remote_form(RemoteFormKind::Add, window, cx)
                                    })
                                    .ok();
                            }),
                    );
                    let creator = workspace.clone();
                    menu.item(
                        PopupMenuItem::new("Create GitHub Repository…")
                            .icon(IconName::Github)
                            .on_click(move |_, window, cx| {
                                creator
                                    .update(cx, |this, cx| this.open_github_form(window, cx))
                                    .ok();
                            }),
                    )
                })
                .into_any_element(),
        )
    }
}
