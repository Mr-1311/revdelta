//! The window, driven as a user would: headless (`nsh_testing`), with real
//! repositories in temporary folders. Steps press, type and send keys to
//! what the window shows; what they did is read back from the window's
//! state on the engine's thread, from git and from disk.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nsh_base::rich_editor::state::TextSelection;
use nsh_base::{DiffViewApi, EditorApi};
use nsh_core::file_dialog::FileRequest;
use nsh_core::keymap::Modifiers;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::{DialogAnswer, DragOptions, Headless};

use super::shell::Shell;
use super::state::{BranchPromptKind, Dialog, Look, RemoteFormKind, Tab, Ws};
use super::workspace::{App, AppProps, test_hook};
use crate::app::{Selection, Shown};
use crate::git;
use crate::git::status::ChangeKind;
use crate::git::testing::{commit_all, repo, write};
use crate::store::{Appearance, Store};

/// How long a step waits for the window (git runs off the engine's thread).
const PATIENCE: Duration = Duration::from_secs(10);

struct Ui {
    app: Headless,
    store: PathBuf,
    _config: tempfile::TempDir,
    /// The window's engine thread, once a job ran on it.
    engine: Option<std::thread::ThreadId>,
}

/// The panics of engine threads, by thread. The engine carries on after
/// one, but a release build (`panic = "abort"`) dies: the test that caused
/// it fails when its window closes.
static ENGINE_PANICS: std::sync::Mutex<Vec<(std::thread::ThreadId, String)>> =
    std::sync::Mutex::new(Vec::new());

/// Records the panics of engine threads in [`ENGINE_PANICS`].
fn watch_engine_panics() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            if thread.name() == Some("nsh-engine") {
                ENGINE_PANICS
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((thread.id(), info.to_string()));
            }
            before(info);
        }));
    });
}

impl Drop for Ui {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let Some(engine) = self.engine else {
            return;
        };
        let panics: Vec<String> = ENGINE_PANICS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(thread, _)| *thread == engine)
            .map(|(_, panic)| panic.clone())
            .collect();
        assert!(
            panics.is_empty(),
            "the window panicked (a release build would crash):\n{}",
            panics.join("\n")
        );
    }
}

/// Opens `project` in a window of its own, with a store of its own.
fn open(project: &Path) -> Ui {
    let config = tempfile::tempdir().unwrap();
    let mut ui = start(Some(project), config, None);
    // The project's repositories are read off the engine's thread.
    ui.until("the project loads", |ws| !ws.loading.get_untracked());
    ui
}

/// Opens a window on the store in `config`, looking for repositories in
/// `home`.
fn start(project: Option<&Path>, config: tempfile::TempDir, home: Option<&Path>) -> Ui {
    start_on(Os::MacOs, project, config, home)
}

/// As [`start`], on the desktop `os`.
fn start_on(os: Os, project: Option<&Path>, config: tempfile::TempDir, home: Option<&Path>) -> Ui {
    let store = config.path().join("projects.json");
    let project_arg = project.map(|project| project.display().to_string());
    let home_arg = home.unwrap_or(config.path()).display().to_string();
    let store_arg = store.display().to_string();
    let theme = nsh_base::Theme::from_json(crate::THEME).unwrap();
    let root = Root::new::<App>(move || AppProps {
        project: project_arg.clone().map(SharedString::from).into(),
        store: Some(SharedString::from(store_arg.clone())).into(),
        no_watch: true.into(),
        home: Some(SharedString::from(home_arg.clone())).into(),
    })
    .tokens(theme.into_tokens());
    let mut engine = EngineConfig::new(root);
    engine.viewport = size(px(1280.0), px(800.0));
    engine.ui_sets = vec![nsh_base::registry(), crate::registry()];
    engine.environment.os = os;
    engine.environment.apple_keyboard = os == Os::MacOs;
    watch_engine_panics();
    let mut app = Headless::start(engine).unwrap();
    app.first_render().unwrap();
    Ui {
        app,
        store,
        _config: config,
        engine: None,
    }
}

impl Ui {
    /// Runs `f` with the window on the engine's thread.
    fn shell<R: Send + 'static>(&mut self, f: impl FnOnce(Shell) -> R + Send + 'static) -> R {
        let deadline = Instant::now() + PATIENCE;
        let sender = loop {
            if let Some(sender) = test_hook::JOBS.lock().unwrap().get(&self.store).cloned() {
                break sender;
            }
            assert!(Instant::now() < deadline, "the window never served jobs");
            std::thread::sleep(Duration::from_millis(10));
        };
        let (tx, rx) = std::sync::mpsc::channel();
        sender
            .send_blocking(Box::new(move |shell| {
                tx.send((f(shell), std::thread::current().id())).ok();
            }))
            .unwrap();
        let (answer, engine) = rx.recv_timeout(PATIENCE).expect("the job ran");
        self.engine = Some(engine);
        self.app.idle(Duration::from_millis(30)).ok();
        answer
    }

    /// Runs `f` with the state of the project that shows.
    fn ws<R: Send + 'static>(&mut self, f: impl FnOnce(Ws) -> R + Send + 'static) -> R {
        self.shell(|shell| f(shell.current().expect("a project shows")))
    }

    /// The projects of the tabs, in order; `None` for the New Tab page.
    fn tabs(&mut self) -> Vec<Option<PathBuf>> {
        self.shell(|shell| {
            shell
                .pages
                .with_untracked(|pages| pages.iter().map(|page| page.project.clone()).collect())
        })
    }

    /// The project of the tab that shows.
    fn showing(&mut self) -> Option<PathBuf> {
        self.shell(|shell| shell.page().and_then(|page| page.project))
    }

    /// Opens `project` as picking it does, and waits for it.
    fn open_tab(&mut self, project: &Path) {
        let project = project.to_path_buf();
        self.shell(move |shell| shell.open(project));
        self.until("the project loads", |ws| !ws.loading.get_untracked());
    }

    /// Waits until `check` holds.
    fn until(&mut self, what: &str, check: impl Fn(Ws) -> bool + Send + Clone + 'static) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let check = check.clone();
            if self.ws(move |ws| untracked(|| check(ws))) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting until {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits for the dialog that work off the engine's thread shows, and
    /// presses `button` in it. Steps return before such a dialog shows, so
    /// `on_dialog` never sees it: the test answers dialogs itself
    /// (`answer_dialogs_myself`) before the step that starts the work.
    fn answer_dialog(&mut self, button: &str) {
        let deadline = Instant::now() + PATIENCE;
        while self.app.pending_dialog().is_none() {
            assert!(Instant::now() < deadline, "no dialog showed");
            self.app.next_change(Duration::from_millis(50)).unwrap();
        }
        self.app
            .answer_dialog(DialogAnswer::Press(button.into()))
            .unwrap();
    }

    /// Presses what `selector` names once it shows.
    fn press(&mut self, selector: &str) {
        self.app.wait_for(selector).unwrap();
        self.app.press(selector).unwrap();
    }

    fn key(&mut self, keys: &str) {
        self.app.press_key(keys).unwrap();
    }

    fn type_into(&mut self, selector: &str, text: &str) {
        self.app.wait_for(selector).unwrap();
        self.app.type_text(selector, text).unwrap();
    }

    fn shown(&mut self) -> Option<Shown> {
        self.ws(|ws| ws.shown.get_untracked())
    }

    fn shown_path(&mut self) -> Option<String> {
        match self.shown() {
            Some(Shown::Change(selection)) => Some(selection.path),
            _ => None,
        }
    }

    /// The working tree's entries of the first repository: path, staged
    /// and unstaged change.
    fn entries(&mut self) -> Vec<(String, Option<ChangeKind>, Option<ChangeKind>)> {
        self.ws(|ws| {
            ws.repos.with_untracked(|repos| {
                repos[0]
                    .status
                    .entries
                    .iter()
                    .map(|entry| (entry.path.clone(), entry.staged, entry.unstaged))
                    .collect()
            })
        })
    }

    fn picked(&mut self) -> Vec<String> {
        self.ws(|ws| {
            ws.picked
                .with_untracked(|picked| picked.iter().map(|s| s.path.clone()).collect())
        })
    }

    fn diff_files(&mut self) -> Vec<(String, u32, u32, bool)> {
        self.ws(|ws| {
            ws.diff_view
                .api::<DiffViewApi>()
                .map(|api| {
                    api.files()
                        .into_iter()
                        .map(|file| {
                            (
                                file.path.to_string(),
                                file.added,
                                file.deleted,
                                file.collapsed,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    fn error(&mut self) -> Option<String> {
        self.ws(|ws| ws.error.get_untracked().map(|e| e.to_string()))
    }

    fn history(&mut self) -> Vec<String> {
        self.ws(|ws| {
            ws.history
                .with_untracked(|h| h.iter().map(|c| c.subject.clone()).collect())
        })
    }

    fn branch(&mut self) -> Option<String> {
        self.ws(|ws| {
            ws.repos
                .with_untracked(|repos| repos[0].status.branch.clone())
        })
    }
}

fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

fn change(root: &Path, path: &str, staged: bool) -> Selection {
    Selection {
        repo: root.to_path_buf(),
        path: path.to_string(),
        staged,
    }
}

/// The key held to add a row to a pick: ⌘ on a Mac, Ctrl elsewhere.
fn adding() -> Modifiers {
    if cfg!(target_os = "macos") {
        Modifiers {
            cmd: true,
            ..Modifiers::default()
        }
    } else {
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        }
    }
}

#[test]
fn shift_and_cmd_click_pick_several_changes() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        write(&root, name, "one\n");
    }
    commit_all(&root, "init");
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        write(&root, name, "two\n");
    }
    let mut ui = open(&root);
    ui.press("id:change-u-a.txt");
    // Headless presses carry no keys held: these clicks go in as the row
    // hears them.
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let cmd = adding();
    let (c, b) = (change(&root, "c.txt", false), change(&root, "b.txt", false));
    ui.ws(move |ws| {
        ws.click_change(c, shift);
        ws.click_change(b, cmd);
    });
    assert_eq!(ui.picked(), ["a.txt", "c.txt"]);
    // Picking more does not change what is shown.
    assert_eq!(ui.shown_path().as_deref(), Some("a.txt"));

    // The pick bar stages them all.
    ui.press("text:Stage");
    ui.until("the picked rows are staged", |ws| {
        ws.repos.with(|repos| {
            repos[0]
                .status
                .entries
                .iter()
                .filter(|e| e.staged.is_some())
                .count()
                == 2
        })
    });
    let staged: Vec<String> = ui
        .entries()
        .into_iter()
        .filter(|(_, staged, _)| staged.is_some())
        .map(|(path, _, _)| path)
        .collect();
    assert_eq!(staged, ["a.txt", "c.txt"]);
    assert!(ui.picked().len() <= 1);
}

#[test]
fn picked_tree_rows_move_to_the_trash() {
    // Not a repository: only the file tree matters here.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for name in ["one.txt", "two.txt", "three.txt"] {
        std::fs::write(root.join(name), "x\n").unwrap();
    }
    let mut ui = open(&root);
    ui.press("id:tab-files");
    ui.press("id:tree-one.txt");
    let two = root.join("two.txt");
    ui.ws(move |ws| ws.click_tree(two, false, adding()));
    let picked = ui.ws(|ws| ws.tree_picked.get_untracked());
    assert_eq!(picked, [root.join("one.txt"), root.join("two.txt")]);
    // The platform has a Trash, which takes them without touching them.
    ui.app.on_pick_paths(Vec::new()).unwrap();
    ui.app
        .on_dialog(|_| DialogAnswer::Press("Move to Trash".into()));
    ui.press("text:Move to Trash");
    let trashed = |ui: &Ui| -> Vec<PathBuf> {
        ui.app
            .screen()
            .file_requests()
            .iter()
            .filter_map(|request| match request {
                FileRequest::MoveToTrash(path) => Some(path.clone()),
                _ => None,
            })
            .collect()
    };
    let deadline = Instant::now() + PATIENCE;
    while trashed(&ui).len() < 2 {
        assert!(Instant::now() < deadline, "the files were not trashed");
        ui.app.idle(Duration::from_millis(20)).ok();
    }
    assert_eq!(trashed(&ui), [root.join("one.txt"), root.join("two.txt")]);
}

#[test]
fn a_file_the_trash_refused_stays_open_with_its_edits() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    let mut ui = open(&root);
    let a = root.join("a.txt");
    open_file(&mut ui, &a);
    ui.ws(|ws| ws.editor_changed(&"edited\n".into()));
    ui.app.answer_dialogs_myself();
    // The headless platform has no Trash: it refuses the file.
    let paths = vec![a.clone()];
    ui.ws(move |ws| ws.move_to_trash(paths));
    ui.answer_dialog("Move to Trash");
    ui.until("the failure shows", |ws| ws.error.with(Option::is_some));
    assert!(a.exists());
    let still = ui.ws(|ws| {
        ws.editing
            .with_untracked(|e| e.as_ref().map(|e| (e.path.clone(), e.dirty)))
    });
    assert_eq!(still, Some((a, true)));
}

#[test]
fn adding_a_remote_through_its_dialog() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    let mut ui = open(&root);
    assert!(ui.ws(|ws| ws.repos.with_untracked(|r| r[0].remotes.is_empty())));
    ui.ws(|ws| ws.dialog.set(Some(Dialog::Remote(RemoteFormKind::Add))));
    ui.type_into("id:remote-url", "https://example.com/me/app.git");
    ui.press("role:button[Add Remote]");
    ui.until("the remote is added", |ws| {
        ws.repos.with(|r| r[0].remotes.len() == 1)
    });
    let (name, url) = ui.ws(|ws| {
        ws.repos
            .with_untracked(|r| (r[0].remotes[0].name.clone(), r[0].remotes[0].url.clone()))
    });
    assert_eq!(name, "origin");
    assert_eq!(url, "https://example.com/me/app.git");
    assert!(ui.ws(|ws| ws.dialog.get_untracked().is_none()));
}

#[test]
fn closing_a_dialog_while_its_work_runs() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    let mut ui = open(&root);
    test_hook::HELD.lock().unwrap().insert(root.clone());
    ui.ws(|ws| ws.dialog.set(Some(Dialog::Remote(RemoteFormKind::Add))));
    ui.type_into("id:remote-url", "https://example.com/me/app.git");
    ui.press("role:button[Add Remote]");
    // Closed while git works: its fields go with it.
    ui.ws(|ws| ws.dialog.set(None));
    test_hook::HELD.lock().unwrap().remove(&root);
    // Git still added the remote, and the window shows it.
    ui.until("the remote shows", |ws| {
        ws.repos.with(|r| r[0].remotes.len() == 1)
    });
    assert!(ui.ws(|ws| ws.dialog.get_untracked().is_none()));
}

#[test]
fn changed_images_show_before_and_after() {
    use image::ImageEncoder as _;
    let png = |size: u32| {
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                &vec![255; (size * size * 4) as usize],
                size,
                size,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        bytes
    };
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("logo.png"), png(4)).unwrap();
    commit_all(&root, "init");
    std::fs::write(root.join("logo.png"), png(8)).unwrap();
    let mut ui = open(&root);
    ui.press("id:change-u-logo.png");
    ui.until("the picture shows", |ws| ws.preview.with(Option::is_some));
    let (compare, before, after) = ui.ws(|ws| {
        let preview = ws.preview.get_untracked().unwrap();
        (
            preview.compare,
            preview.before.map(|side| side.info()),
            preview.after.map(|side| side.info()),
        )
    });
    assert!(compare);
    assert!(before.unwrap().starts_with("4 × 4"));
    assert!(after.unwrap().starts_with("8 × 8"));
    ui.app.wait_for("text:Before").unwrap();
    ui.app.wait_for("text:After").unwrap();

    // The same file from the tree is one picture.
    let logo = root.join("logo.png");
    ui.ws(move |ws| ws.open(Shown::File(logo)));
    ui.until("one picture shows", |ws| {
        ws.preview
            .with(|p| p.as_ref().is_some_and(|p| !p.compare && p.before.is_none()))
    });
    assert!(ui.ws(|ws| ws.editing.get_untracked().is_none()));
}

#[test]
fn terminal_toggles_and_opens_in_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut ui = open(&root);
    ui.press("label:Terminal");
    ui.app.wait_for("id:terminal").unwrap();
    ui.app.wait_for("id:terminal-tab-local").unwrap();
    assert_eq!(
        ui.ws(|ws| ws.terminal_cwd.get_untracked()),
        Some(root.clone())
    );
    assert!(ui.ws(|ws| ws.terminal_open.get_untracked()));
    assert!(Store::load(&ui.store).terminal_open);

    // What is typed goes to the shell, and what it prints shows.
    ui.type_into("label:Terminal input", "echo rev$((40+2))delta");
    ui.key("enter");
    let deadline = Instant::now() + PATIENCE;
    loop {
        let shown =
            ui.ws(|ws| super::terminal_view::text_of(ws, &super::terminal_view::SessionKey::LOCAL));
        if shown.contains("rev42delta") {
            break;
        }
        assert!(Instant::now() < deadline, "the shell's output: {shown}");
        std::thread::sleep(Duration::from_millis(50));
    }

    ui.press("id:terminal-hide");
    assert!(!ui.ws(|ws| ws.terminal_open.get_untracked()));
    // Hidden, the shell keeps running for next time.
    assert_eq!(
        ui.ws(|ws| ws.terminal_cwd.get_untracked()),
        Some(root.clone())
    );
    assert!(!Store::load(&ui.store).terminal_open);
    // Laid out at no size while hidden, its lines keep their width.
    ui.app.idle(Duration::from_millis(300)).ok();
    let shown =
        ui.ws(|ws| super::terminal_view::text_of(ws, &super::terminal_view::SessionKey::LOCAL));
    assert!(shown.contains("rev42delta"), "{shown}");
}

#[test]
fn appearance_is_chosen_and_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut ui = open(&root);
    for appearance in [Appearance::Dark, Appearance::Light, Appearance::System] {
        ui.shell(move |shell| shell.set_appearance(appearance));
        assert_eq!(
            ui.shell(|shell| shell.appearance.get_untracked()),
            appearance
        );
        assert_eq!(Store::load(&ui.store).appearance, appearance);
    }
}

#[test]
fn pdf_files_open_as_pages() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("doc.pdf"), crate::pdf::tests::tiny_pdf()).unwrap();
    let mut ui = open(&root);
    let pdf = root.join("doc.pdf");
    ui.ws(move |ws| ws.open(Shown::File(pdf)));
    // The PDF is parsed on another thread.
    ui.app
        .wait_for_within("text:Page 1 of 1", PATIENCE)
        .unwrap();
    ui.app.wait_for("id:pdf-pages").unwrap();
}

#[test]
fn clicking_a_changed_file_shows_its_diff() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "two\n");
    write(&root, "new.txt", "fresh\n");
    let mut ui = open(&root);
    assert_eq!(ui.entries().len(), 2);
    assert_eq!(ui.shown(), None);
    for (path, additions, deletions) in [("a.txt", 1, 1), ("new.txt", 1, 0)] {
        ui.press(&format!("id:change-u-{path}"));
        let path_ = path.to_string();
        ui.until("the diff loads", move |ws| {
            ws.diff.with(|diff| diff.is_some())
                && matches!(ws.shown.get(), Some(Shown::Change(s)) if s.path == path_)
        });
        assert_eq!(ui.ws(|ws| ws.diff_error.get_untracked()), None);
        // The last file's diff stays until this one's is read.
        let deadline = Instant::now() + PATIENCE;
        let files = loop {
            let files = ui.diff_files();
            if files.first().is_some_and(|file| file.0 == path) {
                break files;
            }
            assert!(Instant::now() < deadline, "{path}'s diff never showed");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, path);
        assert_eq!((files[0].1, files[0].2), (additions, deletions));
        // The bar names the file.
        ui.app.wait_for(&format!("text:{path}")).unwrap();
    }
    // The code selects as a page's text does.
    ui.app.wait_for("text:fresh").unwrap();
    assert!(ui.app.screen().in_selectable_view("text:fresh").unwrap());
}

#[test]
fn a_staged_rename_shows_as_a_rename() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let text: String = (1..=20).map(|n| format!("line {n}\n")).collect();
    write(&root, "old.txt", &text);
    commit_all(&root, "init");
    git::run(&root, &["mv", "old.txt", "new.txt"]).unwrap();
    write(&root, "new.txt", &text.replace("line 7\n", "line seven\n"));
    git::run(&root, &["add", "new.txt"]).unwrap();
    let mut ui = open(&root);
    ui.press("id:change-s-new.txt");
    ui.until("the diff loads", |ws| {
        ws.diff.with(Option::is_some)
            && matches!(ws.shown.get(), Some(Shown::Change(s)) if s.path == "new.txt")
    });
    let files = ui.diff_files();
    assert_eq!(files.len(), 1);
    // One line changed, not twenty added.
    assert_eq!((files[0].1, files[0].2), (1, 1));
}

#[test]
fn files_and_pages_open_through_the_platform_never_a_shell() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    // `cmd /c start` would have run `calc` for this name.
    let name = "clip&calc&.txt";
    write(&root, name, "x\n");
    commit_all(&root, "init");
    write(&root, name, "y\n");
    git::run(
        &root,
        &["remote", "add", "origin", "https://example.com/me/app.git"],
    )
    .unwrap();
    let mut ui = open(&root);
    ui.app.on_pick_paths(Vec::new()).unwrap();

    let row = format!("id:change-u-{name}");
    let file = root.join(name);
    for (choice, request) in [
        ("Open with Default App", FileRequest::OpenPath(file.clone())),
        (
            super::workspace::reveal_label(),
            FileRequest::RevealPath(file.clone()),
        ),
    ] {
        ui.app.wait_for(&row).unwrap();
        ui.app.right_click(&row).unwrap();
        ui.press(&format!("text:{choice}"));
        let deadline = Instant::now() + PATIENCE;
        while !ui.app.screen().file_requests().contains(&request) {
            assert!(
                Instant::now() < deadline,
                "{choice} never reached the platform"
            );
            ui.app.idle(Duration::from_millis(20)).ok();
        }
    }

    // The remote's button, then its submenu.
    ui.press("text:origin");
    ui.app.wait_for("text:origin >> nth=1").unwrap();
    ui.press("text:origin >> nth=1");
    ui.press("text:Open in Browser");
    let deadline = Instant::now() + PATIENCE;
    while ui.app.screen().opened_urls().is_empty() {
        assert!(Instant::now() < deadline, "the page was never opened");
        ui.app.idle(Duration::from_millis(20)).ok();
    }
    assert_eq!(
        ui.app.screen().opened_urls(),
        ["https://example.com/me/app"]
    );
}

#[test]
fn folder_of_repos_lists_each_and_remembers_project() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for name in ["proj-1", "nested/proj-2"] {
        let path = root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        git::run(&path, &["init", "-q", "-b", "main"]).unwrap();
    }
    let mut ui = open(&root);
    let names = ui.ws(|ws| {
        ws.repos
            .with_untracked(|r| r.iter().map(|r| r.name.clone()).collect::<Vec<_>>())
    });
    assert_eq!(names, ["nested/proj-2", "proj-1"]);
    ui.app.wait_for("text:/nested\\/proj-2/").unwrap();
    let store = Store::load(&ui.store);
    assert_eq!(store.last_project.as_deref(), Some(root.as_path()));
}

/// A repository at `root/name` with a committed `<name>.txt`, which
/// `changed` then edits.
fn sub_repo(root: &Path, name: &str, changed: bool) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.com"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git::run(&path, args).unwrap();
    }
    let file = format!("{name}.txt");
    write(&path, &file, "one\n");
    commit_all(&path, "init");
    if changed {
        write(&path, &file, "two\n");
    }
    path
}

fn active_path(ui: &mut Ui) -> Option<PathBuf> {
    ui.ws(|ws| untracked(|| ws.active()).map(|repo| repo.path))
}

#[test]
fn several_repos_list_each_and_show_one_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    sub_repo(&root, "alpha", false);
    let beta = sub_repo(&root, "beta", true);
    let gamma = sub_repo(&root, "gamma", true);
    write(&gamma, "gamma2.txt", "new\n");
    let mut ui = open(&root);
    // The first with changes shows, alone.
    assert_eq!(active_path(&mut ui), Some(beta.clone()));
    ui.app.wait_for("id:change-u-beta.txt").unwrap();
    assert!(!ui.app.shows("id:change-u-gamma.txt"));
    // The bar's menu lists every repository, the clean one too.
    ui.press("id:repo-button");
    for name in ["alpha", "beta", "gamma"] {
        ui.app.wait_for(&format!("id:repo-item-{name}")).unwrap();
    }
    // Picking another shows its files instead and commits to it.
    ui.press("id:repo-item-gamma");
    ui.app.wait_for("id:change-u-gamma.txt").unwrap();
    ui.app
        .wait_for_gone("id:change-u-beta.txt", PATIENCE)
        .unwrap();
    assert_eq!(active_path(&mut ui), Some(gamma.clone()));
    ui.app.wait_for("text:gamma · main").unwrap();
    // Stepping through files stays in the shown repository, wrapping.
    ui.key("mod+alt+down");
    assert_eq!(ui.shown_path().as_deref(), Some("gamma.txt"));
    ui.key("mod+alt+down");
    assert_eq!(ui.shown_path().as_deref(), Some("gamma2.txt"));
    ui.app.wait_for("text:2 of 2").unwrap();
    ui.key("mod+alt+down");
    assert_eq!(ui.shown_path().as_deref(), Some("gamma.txt"));
    assert_eq!(active_path(&mut ui), Some(gamma));
    assert!(!ui.app.shows("id:change-u-beta.txt"));
    // A clean one says so, and the others' changes stay a press away.
    pick_repo(&mut ui, "alpha");
    ui.app.wait_for("text:No changes in alpha").unwrap();
    assert!(!ui.app.shows("id:change-u-beta.txt"));
    assert!(!ui.app.shows("id:change-u-gamma.txt"));
    assert!(!ui.app.shows("text:Working tree clean"));
    ui.app.wait_for("id:also-beta").unwrap();
    ui.app.wait_for("id:also-gamma").unwrap();
}

/// Picks the repository `name` from the bar's menu.
fn pick_repo(ui: &mut Ui, name: &str) {
    ui.press("id:repo-button");
    ui.press(&format!("id:repo-item-{name}"));
    let name = name.to_string();
    ui.until("the repository is selected", move |ws| {
        ws.active().is_some_and(|repo| repo.name == name)
    });
}

#[test]
fn one_repo_lists_no_repositories() {
    let (_dir, root) = project();
    write(&root, "a.txt", "two\n");
    let mut ui = open(&root);
    ui.app.wait_for("id:change-u-a.txt").unwrap();
    // The bar shows the branch alone, as it names no repository.
    ui.app.wait_for("id:branch-button").unwrap();
    assert!(!ui.app.shows("id:repo-button"));
    assert!(!ui.app.shows("id:also-changed"));
    assert!(!ui.app.shows("id:scope-this"));
}

#[test]
fn stage_then_commit_from_the_sidebar() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "two\n");
    let mut ui = open(&root);
    ui.press("id:change-u-a.txt >> label:Stage");
    ui.until("the file is staged", |ws| {
        ws.repos.with(|r| r[0].status.entries[0].staged.is_some())
    });
    assert_eq!(
        ui.entries(),
        [("a.txt".to_string(), Some(ChangeKind::Modified), None)]
    );
    // The button must not also select the row under it.
    assert_eq!(ui.shown(), None);

    // An empty message is refused before git is asked.
    ui.press("text:Commit 1 File");
    ui.until("the refusal shows", |ws| ws.error.with(Option::is_some));

    ui.type_into("id:commit-message", "second");
    ui.press("text:Commit 1 File");
    ui.until("the commit is made", |ws| {
        ws.repos.with(|r| r[0].status.entries.is_empty())
    });
    assert_eq!(ui.error(), None);
    assert_eq!(ui.ws(|ws| ws.commit_message.get_untracked()), "");
    assert_eq!(git::commit::last_message(&root).unwrap(), "second");
}

#[test]
fn file_browser_opens_any_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "docs/guide.md", "# Guide\n");
    std::fs::write(root.join("blob.bin"), [0xff, 0x00]).unwrap();
    let mut ui = open(&root);
    ui.press("id:tab-files");
    ui.press("id:tree-docs");
    ui.press("id:tree-docs/guide.md");
    let guide = root.join("docs/guide.md");
    ui.until("the file opens", move |ws| {
        ws.shown.get() == Some(Shown::File(guide.clone())) && ws.editing.with(Option::is_some)
    });
    assert_eq!(ui.ws(|ws| ws.editor_value()), "# Guide\n");
    assert!(!ui.ws(|ws| ws.is_dirty()));

    ui.press("id:tree-blob.bin");
    ui.until("binary files are refused", |ws| {
        ws.diff_error
            .with(|e| e.as_ref().is_some_and(|e| e.contains("Binary")))
    });
}

#[test]
fn code_files_open_in_their_language() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    // Languages beyond the common few, found by extension and by name.
    for (name, commented) in [
        ("main.dart", "// void main() {}\n"),
        ("query.sql", "-- void main() {}\n"),
        ("Dockerfile", "# void main() {}\n"),
        ("notes.txt", "void main() {}\n"),
    ] {
        write(&root, name, "void main() {}\n");
        let mut ui = open(&root);
        open_file(&mut ui, &root.join(name));
        ui.until("the code editor opens", |ws| {
            ws.editor.api::<EditorApi>().is_some()
        });
        // Commenting the line out takes the language's comment marker;
        // plain text has none.
        ui.ws(|ws| {
            ws.editor
                .api::<EditorApi>()
                .unwrap()
                .run(nsh_base::EditorCommand::ToggleComment)
        });
        ui.app.idle(Duration::from_millis(50)).ok();
        assert_eq!(ui.ws(|ws| ws.editor_value()), commented, "{name}");
    }
}

#[test]
fn folders_show_a_dot_for_each_kind_of_change_below_them() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "src/deep/a.txt", "one\n");
    write(&root, "docs/gone.md", "# Gone\n");
    write(&root, "lib/same.txt", "same\n");
    commit_all(&root, "init");
    write(&root, "src/deep/a.txt", "two\n");
    write(&root, "src/new.txt", "new\n");
    std::fs::remove_file(root.join("docs/gone.md")).unwrap();
    let mut ui = open(&root);
    ui.press("id:tab-files");
    ui.app.wait_for("id:tree-src").unwrap();
    let dots = |ui: &mut Ui, row: &str| -> Vec<&'static str> {
        ["green", "yellow", "red"]
            .into_iter()
            .filter(|color| {
                ui.app
                    .screen()
                    .count(&format!("id:tree-{row} >> id:change-dot-{color}"))
                    .unwrap()
                    > 0
            })
            .collect()
    };
    // A closed folder tells what changed below it, however deep.
    assert_eq!(dots(&mut ui, "src"), ["green", "yellow"]);
    // A deleted file is no longer in the tree, but its folder says so.
    assert_eq!(dots(&mut ui, "docs"), ["red"]);
    assert!(dots(&mut ui, "lib").is_empty());

    // Committing the new file leaves only the modified one's dot.
    git::commit::stage(&root, &["src/new.txt"]).unwrap();
    git::commit::commit(&root, "add new", false).unwrap();
    ui.ws(|ws| ws.refresh());
    ui.until("the new file is committed", |ws| {
        ws.repos.with(|r| r[0].status.entries.len() == 2)
    });
    ui.app.idle(Duration::from_millis(50)).ok();
    assert_eq!(dots(&mut ui, "src"), ["yellow"]);
}

#[test]
fn editing_a_changed_file_and_saving_it() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "two\n");
    let mut ui = open(&root);
    ui.press("id:change-u-a.txt");
    ui.press("text:Edit File");
    let a = root.join("a.txt");
    ui.until("the editor opens", move |ws| {
        ws.shown.get() == Some(Shown::File(a.clone())) && ws.editing.with(Option::is_some)
    });
    assert_eq!(ui.ws(|ws| ws.editor_value()), "two\n");

    // Typing (the editor reports its text) marks the file unsaved; nothing
    // reaches disk before a save.
    ui.ws(|ws| ws.editor_changed(&"zero\ntwo\n".into()));
    assert!(ui.ws(|ws| ws.is_dirty()));
    ui.app.wait_for("text:Unsaved").unwrap();
    assert_eq!(read(&root, "a.txt"), "two\n");

    // A change on disk must not clobber unsaved edits.
    write(&root, "a.txt", "elsewhere\n");
    ui.ws(|ws| ws.refresh());
    ui.until("the file is marked stale", |ws| {
        ws.editing.with(|e| e.as_ref().is_some_and(|e| e.stale))
    });
    assert_eq!(ui.ws(|ws| ws.editor_value()), "zero\ntwo\n");

    ui.press("text:Save");
    ui.until("the file is saved", |ws| !ws.is_dirty());
    assert_eq!(read(&root, "a.txt"), "zero\ntwo\n");
    assert!(!ui.ws(|ws| ws.editing.with_untracked(|e| e.as_ref().unwrap().stale)));

    // Clean again, so the editor follows the file on disk.
    write(&root, "a.txt", "three\n");
    ui.ws(|ws| ws.refresh());
    ui.until("the editor follows the disk", |ws| {
        ws.editor_value() == "three\n"
    });
}

#[test]
fn commit_file_diff_reveals_its_whole_file() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let text = |last: &str| {
        let mut text: String = (1..=40).map(|n| format!("line {n}\n")).collect();
        text.push_str(last);
        text
    };
    write(&root, "a.txt", &text("old\n"));
    commit_all(&root, "init");
    write(&root, "a.txt", &text("new\n"));
    commit_all(&root, "second");
    let mut ui = open(&root);
    ui.press("id:tab-history");
    ui.press("id:commit-0");
    // The lines around the change only, then the whole file on request.
    ui.until("the file's diff shows", |ws| {
        ws.diff
            .with(|d| d.as_ref().is_some_and(|d| d.patch.contains("+new")))
    });
    let far = |ui: &mut Ui| {
        ui.ws(|ws| {
            ws.diff
                .with_untracked(|d| d.as_ref().is_some_and(|d| d.patch.contains(" line 1\n")))
        })
    };
    assert!(!far(&mut ui));
    ui.app.wait_for("text:1 of 1").unwrap();
    ui.press("label:Show Whole File (⌘⇧W)");
    assert!(ui.ws(|ws| ws.whole_file.get_untracked()));
    ui.until("the whole file shows", |ws| {
        ws.diff
            .with(|d| d.as_ref().is_some_and(|d| d.patch.contains(" line 1\n")))
    });
    assert_eq!(ui.ws(|ws| ws.diff_error.get_untracked()), None);
    assert_eq!(ui.diff_files().len(), 1);
    // The ruler marks the one change.
    ui.app.wait_for("id:diff-ruler >> id:diff-mark-0").unwrap();
    assert_eq!(ui.app.screen().count("id:diff-mark-1").unwrap(), 0);
}

#[test]
fn a_commit_lists_its_files_and_shows_one_at_a_time() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "two\n");
    write(&root, "docs/b.md", "# B\n");
    write(&root, "c.txt", "see\n");
    commit_all(&root, "three files");
    let mut ui = open(&root);
    ui.press("id:tab-history");
    ui.until("the history loads", |ws| ws.history.with(|h| h.len() == 2));
    assert!(!ui.app.screen().shows("a.txt"));

    // The newest commit opens with its files under it, the first shown.
    ui.press("id:commit-0");
    ui.app
        .wait_for("id:commit-files >> id:commit-file-docs/b.md")
        .unwrap();
    for path in ["a.txt", "c.txt"] {
        ui.app
            .wait_for(&format!("id:commit-files >> id:commit-file-{path}"))
            .unwrap();
    }
    // Above the main pane, the commit's totals: its files and lines.
    ui.app.wait_for("id:commit-totals >> text:3 files").unwrap();
    ui.app.wait_for("id:commit-totals >> text:+3").unwrap();
    ui.app.wait_for("id:commit-totals >> text:−1").unwrap();
    let shown_file = |ui: &mut Ui| {
        ui.ws(|ws| match ws.shown.get_untracked() {
            Some(Shown::Commit { file, .. }) => file,
            _ => None,
        })
    };
    ui.until("the first file shows", |ws| {
        matches!(ws.shown.get(), Some(Shown::Commit { file: Some(f), .. }) if f == "a.txt")
            && ws.diff.with(Option::is_some)
    });
    let files = ui.diff_files();
    assert_eq!(files.len(), 1);
    assert_eq!(
        (files[0].0.as_str(), files[0].1, files[0].2),
        ("a.txt", 1, 1)
    );

    // Another file's changes alone.
    ui.press("id:commit-file-c.txt");
    ui.until("c.txt shows", |ws| {
        ws.diff
            .with(|diff| diff.as_ref().is_some_and(|d| d.patch.contains("+see")))
    });
    assert_eq!(shown_file(&mut ui).as_deref(), Some("c.txt"));
    assert_eq!(ui.diff_files().len(), 1);
    ui.app.wait_for("text:2 of 3").unwrap();

    // The file keys step through the commit's files, wrapping.
    ui.key("mod+alt+down");
    ui.until("docs/b.md shows", |ws| {
        ws.diff
            .with(|diff| diff.as_ref().is_some_and(|d| d.patch.contains("+# B")))
    });
    assert_eq!(shown_file(&mut ui).as_deref(), Some("docs/b.md"));

    // The older commit closes the newer one's list and opens its own.
    ui.press("id:commit-1");
    ui.app.wait_for("id:commit-file-a.txt").unwrap();
    ui.until("the old commit's file shows", |ws| {
        matches!(ws.shown.get(), Some(Shown::Commit { subject, file: Some(f), .. })
            if subject == "init" && f == "a.txt")
    });
    assert!(!ui.app.screen().shows("c.txt"));
}

#[test]
fn going_back_to_a_commit_keeps_its_own_files() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "first.txt", "one\n");
    commit_all(&root, "first");
    write(&root, "second.txt", "two\n");
    commit_all(&root, "second");
    let mut ui = open(&root);
    ui.press("id:tab-history");
    ui.until("the history loads", |ws| ws.history.with(|h| h.len() == 2));
    let hashes = ui.ws(|ws| {
        ws.history
            .with_untracked(|h| h.iter().map(|c| c.hash.clone()).collect::<Vec<_>>())
    });
    let (newest, oldest) = (hashes[0].clone(), hashes[1].clone());
    let repo_path = root.clone();
    let open_newest = newest.clone();
    ui.ws(move |ws| ws.open_commit(repo_path, open_newest, "second".into()));
    let loaded = newest.clone();
    ui.until("its files load", move |ws| {
        ws.commit_files
            .with(|f| f.as_ref().is_some_and(|f| f.hash == loaded))
    });
    // The older commit, then straight back, before its files are read.
    let repo_path = root.clone();
    let back = newest.clone();
    ui.ws(move |ws| {
        ws.open_commit(repo_path.clone(), oldest, "first".into());
        ws.open_commit(repo_path, back, "second".into());
    });
    ui.app.idle(Duration::from_millis(500)).ok();
    let files = ui.ws(|ws| {
        ws.commit_files.with_untracked(|f| {
            f.as_ref().map(|f| {
                (
                    f.hash.clone(),
                    f.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
                )
            })
        })
    });
    assert_eq!(files, Some((newest, vec!["second.txt".to_string()])));
}

#[test]
fn history_shows_commits_and_goes_back_in_time() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    for n in 1..=3 {
        write(&root, "a.txt", &format!("{n}\n"));
        commit_all(&root, &format!("commit {n}"));
    }
    let mut ui = open(&root);
    ui.press("id:tab-history");
    ui.until("the history loads", |ws| ws.history.with(|h| h.len() == 3));
    assert_eq!(ui.history(), ["commit 3", "commit 2", "commit 1"]);
    assert!(!ui.ws(|ws| ws.history_more.get_untracked()));

    // Open the middle commit: its patch fills the diff pane.
    ui.press("id:commit-1");
    ui.until("the commit shows", |ws| {
        matches!(ws.shown.get(), Some(Shown::Commit { subject, .. }) if subject == "commit 2")
            && ws.diff.with(Option::is_some)
    });
    let files = ui.diff_files();
    assert_eq!(files.len(), 1);
    assert_eq!((files[0].1, files[0].2), (1, 1));

    // Soft reset: the branch moves back, commit 3's change stays staged.
    ui.press("text:Soft Reset");
    ui.until("the branch moves back", |ws| {
        ws.history.with(|h| h.len() == 2)
    });
    assert_eq!(ui.error(), None);
    assert_eq!(ui.branch().as_deref(), Some("main"));
    assert_eq!(ui.entries()[0].1, Some(ChangeKind::Modified));
    assert_eq!(read(&root, "a.txt"), "3\n");

    // A dirty tree makes git refuse the checkout; its message is shown.
    ui.press("id:commit-1");
    ui.press("text:Check Out");
    ui.until("git refuses", |ws| ws.error.with(Option::is_some));
    assert_eq!(ui.branch().as_deref(), Some("main"));

    // Commit the staged change, then the checkout goes through.
    git::commit::commit(&root, "commit 3 again", false).unwrap();
    ui.ws(|ws| ws.error.set(None));
    ui.press("text:Check Out");
    ui.until("the checkout goes through", |ws| {
        ws.repos.with(|r| r[0].status.branch.is_none())
    });
    assert_eq!(ui.error(), None);
    assert_eq!(read(&root, "a.txt"), "1\n");
}

#[test]
fn new_branch_from_a_commit() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    for n in 1..=2 {
        write(&root, "a.txt", &format!("{n}\n"));
        commit_all(&root, &format!("commit {n}"));
    }
    let mut ui = open(&root);
    ui.press("id:tab-history");
    ui.press("id:commit-1");
    ui.press("text:New Branch…");
    assert!(ui.ws(|ws| ws.branch_prompt.get_untracked().is_some()));
    ui.type_into("id:branch-name", "from-first");
    ui.press("text:Create Branch");
    ui.until("the branch is made", |ws| {
        ws.repos
            .with(|r| r[0].status.branch.as_deref() == Some("from-first"))
    });
    assert_eq!(ui.error(), None);
    assert!(ui.ws(|ws| ws.branch_prompt.get_untracked().is_none()));
    assert_eq!(
        ui.ws(|ws| ws.repos.with_untracked(|r| r[0].branches.len())),
        2
    );
    ui.until("the history follows", |ws| {
        ws.history.with(|h| h.len() == 1)
    });
    assert_eq!(read(&root, "a.txt"), "1\n");
}

/// A repository pushed to a bare one, which it returns with the checkout.
fn with_remote() -> (tempfile::TempDir, tempfile::TempDir) {
    let remote = tempfile::tempdir().unwrap();
    git::run(remote.path(), &["init", "-q", "--bare", "-b", "main"]).unwrap();
    let dir = repo();
    write(dir.path(), "a.txt", "1\n");
    commit_all(dir.path(), "first");
    let url = remote.path().to_str().unwrap();
    git::run(dir.path(), &["remote", "add", "origin", url]).unwrap();
    git::run(dir.path(), &["push", "-q", "-u", "origin", "main"]).unwrap();
    (dir, remote)
}

fn has_ref(repo: &Path, name: &str) -> bool {
    git::run(repo, &["rev-parse", "-q", "--verify", name]).is_ok()
}

#[test]
fn tagging_a_commit_from_the_history_keeps_it_here() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    for n in 1..=2 {
        write(&root, "a.txt", &format!("{n}\n"));
        commit_all(&root, &format!("commit {n}"));
    }
    let mut ui = open(&root);
    ui.press("id:tab-history");
    ui.press("id:commit-1");
    ui.press("text:New Tag…");
    ui.type_into("id:tag-name", "v0.1.0");
    ui.press("text:Create Tag");
    ui.until("the history shows the tag", |ws| {
        ws.history
            .with(|h| h[1].refs.contains(&"tag: v0.1.0".to_string()))
    });
    assert_eq!(ui.error(), None);
    assert!(ui.ws(|ws| ws.branch_prompt.get_untracked().is_none()));
}

/// Stages a change, turns the Tag option on, names the tag and commits.
fn commit_with_tag(ui: &mut Ui, root: &Path, tag: &str) {
    write(root, "a.txt", "2\n");
    ui.ws(|ws| ws.refresh());
    ui.until("the change shows", |ws| {
        ws.repos.with(|r| !r[0].status.entries.is_empty())
    });
    ui.press("text:Stage All");
    ui.until("the change is staged", |ws| {
        ws.repos.with(|r| r[0].status.entries[0].staged.is_some())
    });
    ui.ws(|ws| ws.commit_message.set("second".to_string()));
    ui.press("text:Tag");
    ui.type_into("id:commit-tag", tag);
    ui.press("text:Commit and Tag");
}

fn tagged_subject(repo: &Path, tag: &str) -> String {
    git::run(repo, &["log", "-1", "--format=%s", tag])
        .unwrap()
        .trim()
        .to_string()
}

#[test]
fn the_tag_option_tags_the_new_commit() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "1\n");
    commit_all(&root, "first");
    let mut ui = open(&root);
    commit_with_tag(&mut ui, &root, "v0.2.0");
    let tagged = root.clone();
    ui.until("the tag is made", move |_| {
        has_ref(&tagged, "refs/tags/v0.2.0")
    });
    // On the commit just made, not the one before it.
    assert_eq!(tagged_subject(&root, "v0.2.0"), "second");
    assert_eq!(ui.error(), None);
    // The option is for one commit.
    assert!(ui.ws(|ws| !ws.commit_tag_on.get_untracked()));
    assert_eq!(ui.ws(|ws| ws.commit_tag.get_untracked()), "");
}

#[test]
fn a_taken_tag_stops_the_commit() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "1\n");
    commit_all(&root, "first");
    git::tag::create(&root, "v0.1.0", None).unwrap();
    let mut ui = open(&root);
    commit_with_tag(&mut ui, &root, "v0.1.0");
    ui.until("the error shows", |ws| ws.error.with(Option::is_some));
    assert_eq!(tagged_subject(&root, "HEAD"), "first");
    // What was typed stays, to be changed.
    assert!(ui.ws(|ws| ws.commit_tag_on.get_untracked()));
    assert_eq!(ui.ws(|ws| ws.commit_message.get_untracked()), "second");
}

#[test]
fn committing_with_a_tag_pushes_both_after_asking() {
    let (dir, remote) = with_remote();
    let root = dir.path().canonicalize().unwrap();
    let mut ui = open(&root);
    ui.until("the remote is known", |ws| {
        ws.repos.with(|r| !r[0].remotes.is_empty())
    });
    ui.app.answer_dialogs_myself();
    commit_with_tag(&mut ui, &root, "v1.0.0");
    ui.answer_dialog("Push Both");
    let bare = remote.path().to_path_buf();
    ui.until("the tag is pushed", move |_| {
        has_ref(&bare, "refs/tags/v1.0.0")
    });
    assert_eq!(tagged_subject(remote.path(), "v1.0.0"), "second");
    assert_eq!(tagged_subject(remote.path(), "main"), "second");
}

#[test]
fn refusing_to_push_the_branch_keeps_the_tag_here() {
    let (dir, remote) = with_remote();
    let root = dir.path().canonicalize().unwrap();
    let main = git::run(remote.path(), &["rev-parse", "main"]).unwrap();
    let mut ui = open(&root);
    ui.until("the remote is known", |ws| {
        ws.repos.with(|r| !r[0].remotes.is_empty())
    });
    ui.app.answer_dialogs_myself();
    commit_with_tag(&mut ui, &root, "v1.0.0");
    ui.answer_dialog("Cancel");
    ui.app.wait_for("text:v1.0.0 was not pushed").unwrap();
    assert!(has_ref(&root, "refs/tags/v1.0.0"));
    assert!(!has_ref(remote.path(), "refs/tags/v1.0.0"));
    assert_eq!(
        git::run(remote.path(), &["rev-parse", "main"]).unwrap(),
        main
    );
}

#[test]
fn a_pushed_commit_tagged_later_needs_no_question() {
    let (dir, remote) = with_remote();
    let root = dir.path().canonicalize().unwrap();
    let mut ui = open(&root);
    ui.until("the remote is known", |ws| {
        ws.repos.with(|r| !r[0].remotes.is_empty())
    });
    ui.ws(|ws| ws.begin_branch_prompt(BranchPromptKind::Tag { start: None }));
    ui.type_into("id:tag-name", "v1.0.0");
    ui.press("text:Create Tag");
    let bare = remote.path().to_path_buf();
    ui.until("the tag is pushed", move |_| {
        has_ref(&bare, "refs/tags/v1.0.0")
    });
    assert_eq!(ui.error(), None);
}

#[test]
fn a_search_ends_though_files_keep_changing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "notes.md", "say hello\n");
    let mut ui = open(&root);
    ui.key("mod+f");
    ui.type_into("id:search-field", "hello");
    ui.until("the first results come", |ws| {
        ws.search.results.with(|r| r.files.len() == 1)
    });
    // A big project's search, and files changing faster than it ends.
    test_hook::SLOW
        .lock()
        .unwrap()
        .insert(root.clone(), Duration::from_millis(200));
    write(&root, "more.md", "hello again\n");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        ui.ws(|ws| ws.refresh_status());
        let done = ui.ws(|ws| ws.search.results.with_untracked(|r| r.files.len() == 2));
        if done {
            break;
        }
        assert!(Instant::now() < deadline, "the search never ended");
        std::thread::sleep(Duration::from_millis(50));
    }
    test_hook::SLOW.lock().unwrap().remove(&root);
}

#[test]
fn searching_names_and_text_and_stepping_through() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "notes.md", "say hello\n");
    write(&root, "src/greet.rs", "fn main() {}\n\npub fn hello() {}\n");
    write(&root, "src/hello_page.rs", "");
    let mut ui = open(&root);
    // ⌘F outside the editor searches the project.
    ui.key("mod+f");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Search);
    ui.type_into("id:search-field", "hello");
    ui.until("the results come", |ws| {
        ws.search.results.with(|r| r.files.len() == 2)
    });
    let (names, files) = ui.ws(|ws| {
        ws.search.results.with_untracked(|r| {
            (
                r.names.iter().map(|n| n.rel.clone()).collect::<Vec<_>>(),
                r.files.iter().map(|f| f.rel.clone()).collect::<Vec<_>>(),
            )
        })
    });
    assert_eq!(names, ["src/hello_page.rs"]);
    assert_eq!(files, ["notes.md", "src/greet.rs"]);

    // ↓ shows each result in turn: the file name first, then the lines.
    for expected in ["src/hello_page.rs", "notes.md", "src/greet.rs"] {
        ui.key("down");
        let path = root.join(expected);
        ui.until("the result shows", move |ws| {
            ws.shown.get() == Some(Shown::File(path.clone()))
        });
    }
    // ↵ goes on into the editor, on the match.
    ui.key("enter");
    ui.until("the editor opens", |ws| ws.editing.with(Option::is_some));

    // A query nothing parses says so; the results clear.
    ui.ws(|ws| {
        ws.search.options.update(|o| o.regex = true);
        ws.search.query.set("(".into());
        ws.schedule_search(false);
    });
    ui.until("the error shows", |ws| {
        ws.search.error.with(Option::is_some)
    });
    assert!(ui.ws(|ws| ws.search.results.with_untracked(|r| r.files.is_empty())));
}

#[test]
fn the_stats_tab_shows_its_page_in_place_of_the_diff() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "two\n");
    let mut ui = open(&root);
    ui.key("mod+alt+down");
    assert_eq!(ui.shown_path().as_deref(), Some("a.txt"));
    ui.key("mod+5");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Stats);
    ui.app.wait_for("id:stats-page").unwrap();
    // Back on Changes the diff shows again, as it was.
    ui.press("id:tab-changes");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Changes);
    ui.app.wait_for_gone("id:stats-page", PATIENCE).unwrap();
    assert_eq!(ui.shown_path().as_deref(), Some("a.txt"));
    // The rail's icon opens it as ⌘5 does.
    ui.press("id:tab-stats");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Stats);
    ui.app.wait_for("id:stats-page").unwrap();
}

#[test]
fn the_stats_tab_sums_up_the_history() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\ntwo\nthree\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "one\n2\nthree\n");
    write(
        &root,
        "src/b.rs",
        "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n",
    );
    git::run(&root, &["add", "-A"]).unwrap();
    git::run(
        &root,
        &[
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "commit",
            "-q",
            "-m",
            "second",
        ],
    )
    .unwrap();
    let mut ui = open(&root);
    ui.key("mod+5");
    ui.app.wait_for("id:stats-page").unwrap();
    ui.until("the numbers are summed up", |ws| {
        ws.stats
            .summary
            .with(|s| s.as_ref().is_some_and(|s| s.commits == 2))
    });
    // The tiles: two commits by two authors, +8 −1 over two files.
    ui.app.wait_for("id:stats-commits").unwrap();
    ui.app.wait_for("text:+8").unwrap();
    ui.app.wait_for("text:−1").unwrap();
    ui.app.wait_for("id:stats-calendar").unwrap();
    ui.app.wait_for("id:stats-hotspots").unwrap();
    assert!(ui.app.screen().shows("Ada"));
    let (authors, files) = ui.ws(|ws| {
        ws.stats.summary.with_untracked(|s| {
            let s = s.as_ref().unwrap();
            (s.authors, s.files)
        })
    });
    assert_eq!((authors, files), (2, 2));

    // One author's: Ada's commit alone.
    ui.ws(|ws| ws.stats.author.set(Some("Ada".into())));
    ui.until("Ada's numbers show", |ws| {
        ws.stats
            .summary
            .with(|s| s.as_ref().is_some_and(|s| s.commits == 1 && s.added == 5))
    });
    ui.app.wait_for("text:+5").unwrap();
    let screen = ui.app.screen();
    let subtitle = screen
        .texts()
        .into_iter()
        .find(|text| text.contains(" · ") && text.contains(" commit"));
    assert!(
        subtitle.is_some_and(|text| text.contains(" · Ada · 1 commit")),
        "{subtitle:?}"
    );

    // Another span, from its button; today's commits are in it.
    ui.press("id:stats-span-30d");
    assert_eq!(
        ui.ws(|ws| ws.stats.span.get_untracked()),
        git::stats::Span::Month
    );
    ui.until("the month is summed up", |ws| {
        ws.stats.summary.with(|s| {
            s.as_ref()
                .is_some_and(|s| s.commits == 1 && s.calendar.weeks <= 6)
        })
    });
}

#[test]
fn shortcuts_switch_tabs_and_step_through_files() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    write(&root, "b.txt", "one\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "two\n");
    write(&root, "b.txt", "two\n");
    let mut ui = open(&root);
    for (key, expected) in [
        ("mod+alt+down", "a.txt"),
        ("mod+alt+down", "b.txt"),
        ("mod+alt+down", "a.txt"),
        ("mod+alt+up", "b.txt"),
    ] {
        ui.key(key);
        assert_eq!(ui.shown_path().as_deref(), Some(expected), "after {key}");
    }
    ui.key("mod+3");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::History);
    ui.until("the history loads", |ws| ws.history.with(|h| h.len() == 1));
    ui.key("mod+1");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Changes);
    // ⌘A picks every row of the section; Escape lets them go.
    ui.key("mod+a");
    assert_eq!(ui.picked().len(), 2);
    ui.key("escape");
    assert!(ui.picked().len() <= 1);
}

#[test]
fn off_a_mac_control_digits_pick_tabs_and_alt_digits_the_sidebar() {
    let (_a_dir, a) = project();
    let (_b_dir, b) = project();
    let config = tempfile::tempdir().unwrap();
    let mut ui = start_on(Os::Windows, Some(&a), config, None);
    ui.until("the project loads", |ws| !ws.loading.get_untracked());
    ui.open_tab(&b);
    assert_eq!(ui.showing(), Some(b.clone()));
    // Ctrl+1 is the first tab, as in a browser, not the Changes tab.
    ui.key("ctrl+1");
    assert_eq!(ui.showing(), Some(a.clone()));
    ui.key("alt+3");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::History);
    ui.key("alt+1");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Changes);
    // The hints say so.
    let label = ui.ws(|_| super::shortcuts::Command::ShowHistory.key_label());
    assert_eq!(label.as_deref(), Some("Alt+3"));
}

#[test]
fn many_changed_files_stay_clickable() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    for n in 0..500 {
        write(&root, &format!("f{n:03}.txt"), "x\n");
    }
    let mut ui = open(&root);
    assert_eq!(ui.entries().len(), 500);
    ui.app.wait_for("id:change-u-f000.txt").unwrap();
    // Only the rows in view are built.
    assert!(!ui.app.shows("id:change-u-f499.txt"));
    ui.press("id:change-u-f003.txt");
    assert_eq!(ui.shown_path().as_deref(), Some("f003.txt"));
}

#[test]
fn right_click_menus_act_on_their_row() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    write(&root, "b.txt", "one\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "two\n");
    write(&root, "b.txt", "two\n");
    let mut ui = open(&root);
    ui.app.wait_for("id:change-u-b.txt").unwrap();
    ui.app.right_click("id:change-u-b.txt").unwrap();
    ui.app.wait_for("text:Copy Path").unwrap();
    ui.press("text:Stage");
    ui.until("the row is staged", |ws| {
        ws.repos.with(|r| {
            r[0].status
                .entries
                .iter()
                .any(|e| e.path == "b.txt" && e.staged.is_some())
        })
    });
    // Only the row clicked on.
    let staged: Vec<String> = ui
        .entries()
        .into_iter()
        .filter(|(_, staged, _)| staged.is_some())
        .map(|(path, _, _)| path)
        .collect();
    assert_eq!(staged, ["b.txt"]);
}

#[test]
fn the_ruler_marks_each_change_and_scrolls_the_diff() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let text = |first: &str, last: &str| {
        let mut text = format!("{first}\n");
        text.extend((1..=300).map(|n| format!("line {n}\n")));
        text.push_str(last);
        text
    };
    write(&root, "a.txt", &text("old", "old\n"));
    commit_all(&root, "init");
    write(&root, "a.txt", &text("new", "new\n"));
    let mut ui = open(&root);
    ui.press("id:change-u-a.txt");
    // The whole file is taller than the pane: the thumb shows its top.
    ui.press("label:Show Whole File (⌘⇧W)");
    ui.app.wait_for("id:diff-ruler >> id:diff-mark-1").unwrap();
    assert_eq!(ui.app.screen().count("id:diff-mark-2").unwrap(), 0);
    ui.app.wait_for("id:diff-ruler >> id:diff-thumb").unwrap();
    // Pressing the last change's mark goes to it.
    ui.app
        .press_at("id:diff-mark-1", point(px(2.0), px(1.0)))
        .unwrap();
    let current = ui.ws(|ws| {
        ws.diff_view
            .api::<nsh_base::DiffViewApi>()
            .and_then(|api| api.current_hunk())
    });
    assert_eq!(current, Some(1));
    // Dragging the thumb scrolls the rows at once.
    ui.app
        .drag(
            "id:diff-thumb",
            point(px(0.0), px(60.0)),
            DragOptions::default(),
        )
        .unwrap();
    let scrolled: Vec<f32> = ui
        .app
        .screen()
        .commands()
        .iter()
        .filter_map(|(_, command)| match command {
            nsh_core::Command::ScrollTo {
                y, animated: false, ..
            } => Some(y.0),
            _ => None,
        })
        .collect();
    assert!(scrolled.last().is_some_and(|y| *y > 0.0), "{scrolled:?}");
}

/// A repository with one commit in a folder of its own.
fn project() -> (tempfile::TempDir, PathBuf) {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    (dir, root)
}

#[test]
fn each_tab_keeps_its_project_while_another_shows() {
    let (_a, a) = project();
    let (_b, b) = project();
    write(&a, "a.txt", "changed\n");
    let mut ui = open(&a);
    ui.press("id:change-u-a.txt");
    ui.until("a's diff shows", |ws| ws.diff.get_untracked().is_some());
    ui.ws(|ws| ws.commit_message.set("half written".into()));

    ui.open_tab(&b);
    assert_eq!(ui.tabs(), [Some(a.clone()), Some(b.clone())]);
    assert_eq!(ui.showing().as_ref(), Some(&b));
    assert!(ui.ws(|ws| ws.shown.get_untracked()).is_none());
    assert_eq!(ui.ws(|ws| ws.commit_message.get_untracked()), "");

    // Asking for an open project shows its tab instead of a second one.
    ui.open_tab(&a);
    assert_eq!(ui.tabs().len(), 2);
    assert_eq!(ui.shown_path().as_deref(), Some("a.txt"));
    assert_eq!(
        ui.ws(|ws| ws.commit_message.get_untracked()),
        "half written"
    );

    let store = Store::load(&ui.store);
    assert_eq!(store.open_tabs, [a.clone(), b]);
    assert_eq!(store.last_project, Some(a));
}

#[test]
fn a_tab_counts_its_changes_while_another_shows() {
    let (_a, a) = project();
    let (_b, b) = project();
    let mut ui = open(&a);
    ui.open_tab(&b);
    let id = ui.shell(|shell| shell.pages.with_untracked(|pages| pages[0].id));
    write(&a, "a.txt", "changed\n");
    write(&a, "b.txt", "new\n");
    let repo_of_a = a.clone();
    ui.shell(move |shell| {
        let ws = shell.pages.with_untracked(|pages| {
            pages
                .iter()
                .find(|page| page.project.as_ref() == Some(&repo_of_a))
                .and_then(|page| page.ws)
        });
        ws.expect("a's tab").refresh();
    });
    ui.app
        .wait_for(&format!("id:project-tab-{id} >> text:2"))
        .unwrap();
}

#[test]
fn closing_the_last_tab_leaves_the_new_tab_page() {
    let (_a, a) = project();
    let mut ui = open(&a);
    ui.key("mod+w");
    ui.app.wait_for("id:new-tab-filter").unwrap();
    assert_eq!(ui.tabs(), [None]);
    // The project stays on the list, and there is nothing left to close.
    let store = Store::load(&ui.store);
    assert_eq!(store.projects, [a]);
    assert!(store.open_tabs.is_empty());
    ui.key("mod+w");
    assert_eq!(ui.tabs(), [None]);
}

#[test]
fn unsaved_edits_ask_before_their_tab_closes() {
    let (_a, a) = project();
    let (_b, b) = project();
    let mut ui = open(&a);
    ui.open_tab(&b);
    let file = b.join("a.txt");
    ui.ws(move |ws| ws.open(Shown::File(file)));
    ui.until("the file opens", |ws| ws.editing.get_untracked().is_some());
    ui.ws(|ws| ws.editor_changed(&"edited\n".into()));

    ui.app.on_dialog(|_| DialogAnswer::Press("Cancel".into()));
    ui.key("mod+w");
    ui.app.idle(Duration::from_millis(100)).ok();
    assert_eq!(ui.tabs().len(), 2);

    ui.app
        .on_dialog(|_| DialogAnswer::Press("Close Tab".into()));
    ui.key("mod+w");
    let deadline = Instant::now() + PATIENCE;
    while ui.tabs().len() != 1 {
        assert!(Instant::now() < deadline, "the tab never closed");
    }
    assert_eq!(ui.tabs(), [Some(a)]);
}

#[test]
fn an_empty_pane_too_short_for_its_words_keeps_them_inside() {
    let (_dir, root) = project();
    let mut ui = open(&root);
    let title = "text:Select a change to review it";
    ui.app.wait_for(title).unwrap();
    let top = |ui: &Ui, what: &str| ui.app.screen().layout(what).unwrap().unwrap().bounds;
    let roomy = top(&ui, title).origin.y.0;

    ui.ws(|ws| ws.toggle_terminal());
    ui.app.set_viewport(size(px(1000.0), px(480.0))).unwrap();
    ui.app.idle(Duration::from_millis(200)).ok();
    let bar = top(&ui, "id:tab-changes").origin.y.0;
    let short = top(&ui, title).origin.y.0;
    assert!(short < roomy, "the pane got no shorter: {short}");
    assert!(short > bar, "the words run over the top bar: {short}");
    // The panel beside it, with the least room a window leaves.
    ui.app.set_viewport(size(px(1000.0), px(300.0))).unwrap();
    ui.app.idle(Duration::from_millis(200)).ok();
    assert!(top(&ui, title).origin.y.0 > bar);
}

#[test]
fn a_tab_closed_just_after_an_edit_leaves_no_blame_to_read() {
    let (_a, a) = project();
    let (_b, b) = project();
    let mut ui = open(&a);
    ui.open_tab(&b);
    let file = b.join("a.txt");
    ui.ws(move |ws| ws.open(Shown::File(file)));
    ui.until("the file is blamed", |ws| {
        ws.blame.blamed.with_untracked(Option::is_some)
    });
    ui.ws(|ws| ws.editor_changed(&"edited\n".into()));

    ui.app
        .on_dialog(|_| DialogAnswer::Press("Close Tab".into()));
    ui.key("mod+w");
    let deadline = Instant::now() + PATIENCE;
    while ui.tabs().len() != 1 {
        assert!(Instant::now() < deadline, "the tab never closed");
    }
    // Longer than an edit rests before its blame is read again; a read
    // in the closed tab panics, which fails the test.
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(ui.tabs(), [Some(a)]);
}

#[test]
fn the_new_tab_page_opens_found_and_added_repositories() {
    let home = tempfile::tempdir().unwrap();
    let home = home.keep().canonicalize().unwrap();
    let (added, fresh) = (home.join("dev/added"), home.join("dev/fresh"));
    for path in [&added, &fresh] {
        std::fs::create_dir_all(path).unwrap();
        git::run(path, &["init", "-q", "-b", "main"]).unwrap();
    }
    let config = tempfile::tempdir().unwrap();
    let store = Store {
        projects: vec![added.clone()],
        ..Store::default()
    };
    store.save(&config.path().join("projects.json")).unwrap();
    let mut ui = start(None, config, Some(&home));

    // Nothing was open: the window starts on the page, and a repository
    // already added is not offered as found.
    ui.app.wait_for("id:found-fresh").unwrap();
    ui.app.wait_for("id:project-added").unwrap();
    assert_eq!(ui.app.screen().count("id:found-added").unwrap(), 0);

    ui.type_into("id:new-tab-filter", "fre");
    ui.app.wait_for("text:No projects").unwrap();
    ui.app.wait_for("id:found-fresh").unwrap();
    ui.type_into("id:new-tab-filter", "sh and more");
    ui.app.wait_for("text:No new repositories").unwrap();
    ui.app.clear("id:new-tab-filter").unwrap();

    ui.press("id:found-fresh");
    ui.until("the project loads", |ws| !ws.loading.get_untracked());
    // The page became the project's tab.
    assert_eq!(ui.tabs(), [Some(fresh.clone())]);
    assert!(Store::load(&ui.store).projects.contains(&fresh));

    ui.key("mod+t");
    ui.app.wait_for("id:project-fresh").unwrap();
    assert_eq!(ui.tabs(), [Some(fresh.clone()), None]);
    // ⌘T again goes to the page that is open.
    ui.key("mod+t");
    assert_eq!(ui.tabs().len(), 2);

    ui.press("id:project-fresh >> label:Remove from List");
    let deadline = Instant::now() + PATIENCE;
    while ui.tabs().len() != 1 {
        assert!(Instant::now() < deadline, "the tab never closed");
    }
    assert_eq!(ui.tabs(), [None]);
    assert!(!Store::load(&ui.store).projects.contains(&fresh));
}

#[test]
fn tabs_come_back_on_launch() {
    let (_a, a) = project();
    let (_b, b) = project();
    let config = tempfile::tempdir().unwrap();
    let store = Store {
        projects: vec![a.clone(), b.clone()],
        open_tabs: vec![a.clone(), PathBuf::from("/gone"), b.clone()],
        last_project: Some(b.clone()),
        ..Store::default()
    };
    store.save(&config.path().join("projects.json")).unwrap();
    let mut ui = start(None, config, None);
    ui.until("the project loads", |ws| !ws.loading.get_untracked());
    assert_eq!(ui.tabs(), [Some(a), Some(b.clone())]);
    assert_eq!(ui.showing(), Some(b));
}

#[test]
fn keys_step_through_tabs() {
    let (_a, a) = project();
    let (_b, b) = project();
    let (_c, c) = project();
    let mut ui = open(&a);
    ui.open_tab(&b);
    ui.open_tab(&c);
    ui.key("ctrl+1");
    assert_eq!(ui.showing().as_ref(), Some(&a));
    ui.key("ctrl+tab");
    assert_eq!(ui.showing().as_ref(), Some(&b));
    ui.key("shift+ctrl+tab");
    ui.key("shift+ctrl+tab");
    assert_eq!(ui.showing().as_ref(), Some(&c));
    ui.key("ctrl+1");
    ui.key("ctrl+9");
    assert_eq!(ui.showing().as_ref(), Some(&c));
}

#[test]
fn a_tab_dragged_over_the_next_swaps_with_it() {
    let (_a, a) = project();
    let (_b, b) = project();
    let mut ui = open(&a);
    ui.open_tab(&b);
    let id = ui.shell(|shell| shell.pages.with_untracked(|pages| pages[0].id));
    ui.app
        .drag(
            &format!("id:project-tab-{id}"),
            point(px(230.0), px(0.0)),
            DragOptions::default(),
        )
        .unwrap();
    assert_eq!(ui.tabs(), [Some(b.clone()), Some(a.clone())]);
    assert_eq!(Store::load(&ui.store).open_tabs, [b, a]);
}

#[test]
fn a_tab_menu_closes_the_others() {
    let (_a, a) = project();
    let (_b, b) = project();
    let mut ui = open(&a);
    ui.open_tab(&b);
    let id = ui.shell(|shell| shell.pages.with_untracked(|pages| pages[0].id));
    ui.app.right_click(&format!("id:project-tab-{id}")).unwrap();
    ui.press("text:Close Other Tabs");
    let deadline = Instant::now() + PATIENCE;
    while ui.tabs().len() != 1 {
        assert!(Instant::now() < deadline, "the tab never closed");
    }
    assert_eq!(ui.tabs(), [Some(a.clone())]);
    assert_eq!(ui.showing(), Some(a));
}

#[test]
fn a_tab_closes_from_its_button() {
    let (_a, a) = project();
    let (_b, b) = project();
    let mut ui = open(&a);
    ui.open_tab(&b);
    let id = ui.shell(|shell| shell.pages.with_untracked(|pages| pages[1].id));
    ui.press(&format!("id:project-tab-{id} >> label:Close Tab"));
    let deadline = Instant::now() + PATIENCE;
    while ui.tabs().len() != 1 {
        assert!(Instant::now() < deadline, "the tab never closed");
    }
    assert_eq!(ui.showing(), Some(a));
}

#[test]
fn a_middle_click_closes_a_tab() {
    let (_a, a) = project();
    let (_b, b) = project();
    let mut ui = open(&a);
    ui.open_tab(&b);
    let id = ui.shell(|shell| shell.pages.with_untracked(|pages| pages[1].id));
    ui.app
        .press_button(&format!("id:project-tab-{id}"), None, MouseButton::Middle)
        .unwrap();
    let deadline = Instant::now() + PATIENCE;
    while ui.tabs().len() != 1 {
        assert!(Instant::now() < deadline, "the tab never closed");
    }
    assert_eq!(ui.showing(), Some(a));
}

// --- Markdown in the rich editor ---------------------------------------------

/// Opens the file at `path` and waits for it in the editor.
fn open_file(ui: &mut Ui, path: &Path) {
    let file = path.to_path_buf();
    ui.ws(move |ws| ws.open(Shown::File(file)));
    let file = path.to_path_buf();
    ui.until("the file opens", move |ws| {
        ws.editing
            .with(|e| e.as_ref().is_some_and(|e| e.path == file))
    });
}

fn shows_rich(ui: &mut Ui) -> bool {
    ui.ws(|ws| {
        ws.editing
            .with_untracked(|e| e.as_ref().is_some_and(|e| e.look == Look::Rich))
    })
}

/// Inserts `text` at `pos` of the rich editor's document, as typing there
/// does; the editor reports the change as it does a typed one.
fn rich_insert(ui: &mut Ui, pos: usize, text: &'static str) {
    ui.ws(move |ws| {
        let session = ws.rich_session().expect("the rich editor shows");
        let mut tr = session.state().tr();
        tr.insert_text(text, Some(pos), None);
        session.dispatch(tr).unwrap();
    });
}

/// The rich editor's document as text, blocks separated by `|`.
fn rich_text(ui: &mut Ui) -> String {
    ui.ws(|ws| {
        let doc = ws
            .rich_session()
            .expect("the rich editor shows")
            .state()
            .doc()
            .clone();
        doc.text_between(0, doc.content().size(), Some("|"), None)
    })
}

#[test]
fn markdown_opens_in_the_rich_editor_and_other_files_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    // A setext heading and `*` bullets: the editor writes them otherwise.
    let source = "Title\n=====\n\n* one\n* two\n";
    write(&root, "README.md", source);
    write(&root, "notes.txt", "plain\n");
    let mut ui = open(&root);
    ui.press("id:tab-files");
    ui.press("id:tree-README.md");
    ui.until("the rich editor opens", |ws| {
        ws.editing
            .with(|e| e.as_ref().is_some_and(|e| e.look == Look::Rich))
    });
    ui.app.wait_for("id:rich-editor").unwrap();
    ui.app.wait_for("id:raw-toggle").unwrap();
    assert!(ui.ws(|ws| ws.editor.api::<EditorApi>().is_none()));
    assert_eq!(rich_text(&mut ui), "Title|one|two");

    // Reading it is no edit: the text is the file's, unsaved nothing, and
    // moving the caret changes neither.
    assert_eq!(ui.ws(|ws| ws.editor_value()), source);
    ui.ws(|ws| {
        let session = ws.rich_session().unwrap();
        let state = session.state();
        let mut tr = state.tr();
        tr.set_selection(TextSelection::create(state.doc(), 3, None));
        session.dispatch(tr).unwrap();
    });
    ui.app.idle(Duration::from_millis(100)).ok();
    assert!(!ui.ws(|ws| ws.is_dirty()));
    assert_eq!(ui.app.screen().count("text:Unsaved").unwrap(), 0);
    // ⌘S leaves it as it was.
    ui.key("mod+s");
    ui.app.idle(Duration::from_millis(100)).ok();
    assert_eq!(read(&root, "README.md"), source);

    // A clean file follows the disk, still in the rich editor.
    write(&root, "README.md", "# Changed\n");
    ui.ws(|ws| ws.refresh());
    ui.until("the editor follows the disk", |ws| {
        ws.editor_value() == "# Changed\n"
    });
    assert!(shows_rich(&mut ui));
    assert_eq!(rich_text(&mut ui), "Changed");
    assert!(!ui.ws(|ws| ws.is_dirty()));

    // Other files keep the code editor, with no toggle.
    ui.press("id:tree-notes.txt");
    ui.until("the code editor opens", |ws| {
        ws.editing.with(|e| {
            e.as_ref()
                .is_some_and(|e| e.path.ends_with("notes.txt") && e.look == Look::Text)
        }) && ws.editor.api::<EditorApi>().is_some()
    });
    assert_eq!(ui.app.screen().count("id:raw-toggle").unwrap(), 0);
    assert_eq!(ui.app.screen().count("id:rich-editor").unwrap(), 0);
}

#[test]
fn typing_in_the_rich_editor_and_saving_writes_its_markdown() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let source = "Title\n=====\n\nSome *text*.\n";
    write(&root, "README.md", source);
    let mut ui = open(&root);
    open_file(&mut ui, &root.join("README.md"));
    ui.until("the rich editor opens", |ws| ws.rich_session().is_some());

    // Typed as the user would: a press in the editor, then keys.
    ui.type_into("id:rich-editor", "zz");
    ui.until("the edit marks the file", |ws| ws.is_dirty());
    ui.app.wait_for("text:Unsaved").unwrap();
    assert!(rich_text(&mut ui).contains("zz"));
    assert_eq!(read(&root, "README.md"), source);

    ui.press("text:Save");
    ui.until("the file is saved", |ws| !ws.is_dirty());
    // The press put the caret where the platform put it; the heading is
    // written as Markdown writes it now.
    let saved = read(&root, "README.md");
    assert!(saved.starts_with("# "), "{saved:?}");
    assert!(saved.ends_with("\n\nSome *text*.\n"), "{saved:?}");
    assert!(saved.contains("zz"), "{saved:?}");
    assert_eq!(ui.ws(|ws| ws.editor_value()), saved.as_str());
}

#[test]
fn the_raw_toggle_switches_editors_and_keeps_unsaved_edits() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "README.md", "# Notes\n\n* a\n");
    let mut ui = open(&root);
    open_file(&mut ui, &root.join("README.md"));
    ui.until("the rich editor opens", |ws| ws.rich_session().is_some());

    // An edit in the rich editor goes to the code editor as its Markdown.
    rich_insert(&mut ui, 1, "My ");
    ui.until("the edit marks the file", |ws| ws.is_dirty());
    let edited = "# My Notes\n\n- a\n";
    assert_eq!(ui.ws(|ws| ws.editor_value()), edited);
    ui.press("id:raw-toggle");
    ui.until("the code editor opens", |ws| {
        ws.editor.api::<EditorApi>().is_some()
    });
    assert!(!shows_rich(&mut ui));
    assert_eq!(ui.app.screen().count("id:rich-editor").unwrap(), 0);
    assert_eq!(
        ui.ws(|ws| ws.editor.api::<EditorApi>().unwrap().value()),
        edited
    );
    assert!(ui.ws(|ws| ws.is_dirty()));

    // And back: the text's edit is read into the document.
    ui.ws(|ws| ws.editor_changed(&"# My Notes\n\n* a\n* b\n".into()));
    ui.press("id:raw-toggle");
    ui.until("the rich editor opens", |ws| ws.rich_session().is_some());
    assert!(shows_rich(&mut ui));
    assert_eq!(rich_text(&mut ui), "My Notes|a|b");
    assert!(ui.ws(|ws| ws.is_dirty()));
    // Not edited in the rich editor, the text stays as typed.
    assert_eq!(ui.ws(|ws| ws.editor_value()), "# My Notes\n\n* a\n* b\n");
    assert_eq!(read(&root, "README.md"), "# Notes\n\n* a\n");

    ui.press("text:Save");
    ui.until("the file is saved", |ws| !ws.is_dirty());
    assert_eq!(read(&root, "README.md"), "# My Notes\n\n* a\n* b\n");
}

fn look(ui: &mut Ui) -> Option<Look> {
    ui.ws(|ws| ws.editing.with_untracked(|e| e.as_ref().map(|e| e.look)))
}

#[test]
fn markdown_the_rich_editor_cannot_keep_shows_as_a_preview() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let source = "---\ntitle: Notes\n---\n\n# Heading\n\nText<br>more.\n";
    write(&root, "README.md", source);
    let mut ui = open(&root);
    open_file(&mut ui, &root.join("README.md"));
    ui.until("the preview shows", |ws| {
        ws.editing
            .with(|e| e.as_ref().is_some_and(|e| e.look == Look::Preview))
    });
    ui.app.wait_for("id:markdown-preview").unwrap();
    ui.app.wait_for("text:Heading").unwrap();
    ui.app.wait_for("text:title: Notes").unwrap();
    ui.app
        .wait_for("text:A preview: the rich editor can't keep this file's front matter and HTML. Edit it as text instead.")
        .unwrap();
    assert!(ui.ws(|ws| ws.rich_session().is_none()));
    assert!(ui.ws(|ws| ws.editor.api::<EditorApi>().is_none()));
    assert_eq!(ui.app.screen().count("id:rich-editor").unwrap(), 0);
    // Read-only: nothing to save.
    ui.key("mod+s");
    ui.app.idle(Duration::from_millis(100)).ok();
    assert!(!ui.ws(|ws| ws.is_dirty()));
    assert_eq!(read(&root, "README.md"), source);

    // Its text is the code editor's, edited there and saved as typed.
    ui.press("text:Edit as Text");
    ui.until("the code editor opens", |ws| {
        ws.editor.api::<EditorApi>().is_some()
    });
    assert_eq!(look(&mut ui), Some(Look::Text));
    assert_eq!(ui.app.screen().count("id:markdown-preview").unwrap(), 0);
    let edited = "---\ntitle: Notes\n---\n\n# Edited\n\nText<br>more.\n";
    ui.ws(move |ws| ws.editor_changed(&edited.into()));
    assert!(ui.ws(|ws| ws.is_dirty()));
    // Back to the preview, which shows the unsaved text.
    ui.press("id:raw-toggle");
    ui.until("the preview shows", |ws| {
        ws.editing
            .with(|e| e.as_ref().is_some_and(|e| e.look == Look::Preview))
    });
    ui.app.wait_for("text:Edited").unwrap();
    assert!(ui.ws(|ws| ws.is_dirty()));
    ui.key("mod+s");
    ui.until("the file is saved", |ws| !ws.is_dirty());
    assert_eq!(read(&root, "README.md"), edited);

    // A clean file follows the disk: without what the editor drops, into
    // the rich editor.
    write(&root, "README.md", "# Plain\n");
    ui.ws(|ws| ws.refresh());
    ui.until("the rich editor opens", |ws| ws.rich_session().is_some());
    assert_eq!(look(&mut ui), Some(Look::Rich));
    assert_eq!(rich_text(&mut ui), "Plain");
}

#[test]
fn saving_what_markdown_cannot_write_asks_first() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let source = "# Notes\n\nword\n";
    write(&root, "README.md", source);
    let mut ui = open(&root);
    open_file(&mut ui, &root.join("README.md"));
    ui.until("the rich editor opens", |ws| ws.rich_session().is_some());
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = asked.clone();
    ui.app.on_dialog(move |dialog| {
        log.lock().unwrap().push(format!(
            "{} {}",
            dialog.title.clone().unwrap_or_default(),
            dialog.message.clone().unwrap_or_default()
        ));
        DialogAnswer::Press("Switch to Raw".into())
    });
    // An underline, which Markdown has no way to write.
    ui.ws(|ws| {
        let session = ws.rich_session().unwrap();
        let state = session.state();
        let mut tr = state.tr();
        let end = state.doc().content().size();
        tr.add_mark(0, end, state.schema().mark("underline", None).unwrap())
            .unwrap();
        session.dispatch(tr).unwrap();
    });
    ui.until("the edit marks the file", |ws| ws.is_dirty());
    ui.key("mod+s");
    ui.until("the code editor opens", |ws| {
        ws.editor.api::<EditorApi>().is_some()
    });
    let question = asked.lock().unwrap()[0].clone();
    assert!(
        question.contains("Save “README.md” from the rich editor?"),
        "{question}"
    );
    assert!(question.contains("without its underlines"), "{question}");
    assert_eq!(look(&mut ui), Some(Look::Text));
    assert_eq!(read(&root, "README.md"), source);
    assert!(ui.ws(|ws| ws.is_dirty()));
}

// --- The menu bar -------------------------------------------------------------

#[test]
fn the_menu_bar_runs_a_command_once_per_keystroke() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "notes.txt", "plain\n");
    let mut ui = open(&root);
    let menus =
        ui.shell(|shell| format!("{:?}", super::menu_bar::menus(shell, Appearance::System)));
    for label in [
        "\"File\"",
        "\"Edit\"",
        "\"View\"",
        "\"Repository\"",
        "\"Window\"",
        "\"Appearance\"",
        "\"Select All Rows\"",
    ] {
        assert!(menus.contains(label), "{label} in {menus}");
    }
    assert!(menus.contains(r#"label: "New Tab", role: None, shortcut: Some("mod+t")"#));
    // Typed in a field, Option letters and Escape stay off the menus.
    assert!(menus.contains(r#"label: "Toggle Line Wrap", role: None, shortcut: None"#));
    // ⌘W is Close Tab's, not the window's.
    assert!(menus.contains(r#"label: "Close", role: None, shortcut: None"#));
    // Copy and Paste are the system's, the terminal's too.
    assert!(menus.contains(r#"label: "", role: Some(Copy)"#));

    // The keymap and the menu share ⌘\: it toggles the split once.
    let split = ui.ws(|ws| ws.split.get_untracked());
    ui.key("mod+\\");
    ui.until("the diff mode toggles", move |ws| {
        ws.split.get_untracked() != split
    });
    ui.app.idle(Duration::from_millis(100)).ok();
    assert_eq!(ui.ws(|ws| ws.split.get_untracked()), !split);
}

#[test]
fn a_name_cut_short_shows_its_whole_path_on_hover() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let long = "scratch/issue-2/a-name-long-enough-to-be-cut-short-in-the-sidebar-of-the-window.md";
    write(&root, long, "one\n");
    write(&root, "b.txt", "one\n");
    commit_all(&root, "init");
    write(&root, long, "two\n");
    write(&root, "b.txt", "two\n");
    let mut ui = open(&root);

    // The hint says the whole path, the folder and the name together.
    ui.app.wait_for(&format!("id:change-u-{long}")).unwrap();
    assert_eq!(ui.app.screen().count(&format!("text:{long}")).unwrap(), 0);
    let name = long.rsplit_once('/').unwrap().1;
    ui.app.hover(&format!("text:{name}")).unwrap();
    ui.app.wait_for(&format!("text:{long}")).unwrap();

    // A name that fits has none.
    ui.app.hover("text:b.txt").unwrap();
    ui.app.idle(Duration::from_millis(900)).ok();
    assert!(!ui.app.screen().shows(&format!("text:{long}")));
    assert_eq!(ui.app.screen().count("text:b.txt").unwrap(), 1);
}

#[test]
fn pressing_the_open_commit_folds_its_files_away() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "two\n");
    write(&root, "b.txt", "bee\n");
    commit_all(&root, "two files");
    let mut ui = open(&root);
    ui.press("id:tab-history");
    ui.until("the history loads", |ws| ws.history.with(|h| h.len() == 2));
    ui.app.wait_for("id:commit-chevron-0-closed").unwrap();
    let shown_hash = |ui: &mut Ui| {
        ui.ws(|ws| match ws.shown.get_untracked() {
            Some(Shown::Commit { hash, .. }) => Some(hash),
            _ => None,
        })
    };

    // The first press opens the commit with its files under it.
    ui.press("id:commit-0");
    ui.app
        .wait_for("id:commit-files >> id:commit-file-b.txt")
        .unwrap();
    ui.app.wait_for("id:commit-chevron-0-open").unwrap();
    let hash = shown_hash(&mut ui);
    assert!(hash.is_some());

    // The next folds them away; the commit stays shown.
    ui.press("id:commit-0");
    ui.app.wait_for("id:commit-chevron-0-closed").unwrap();
    assert!(!ui.app.screen().shows("id:commit-files"));
    assert_eq!(shown_hash(&mut ui), hash);

    // And the next brings them back.
    ui.press("id:commit-0");
    ui.app
        .wait_for("id:commit-files >> id:commit-file-b.txt")
        .unwrap();
    ui.app.wait_for("id:commit-chevron-0-open").unwrap();

    // Folded, another commit still opens with its files out.
    ui.press("id:commit-0");
    ui.app.wait_for("id:commit-chevron-0-closed").unwrap();
    ui.press("id:commit-1");
    ui.app.wait_for("id:commit-chevron-1-open").unwrap();
    ui.app
        .wait_for("id:commit-files >> id:commit-file-a.txt")
        .unwrap();
    assert!(!ui.app.screen().shows("id:commit-file-b.txt"));
    ui.app.wait_for("id:commit-chevron-0-closed").unwrap();
}

#[test]
fn how_long_ago_shows_the_full_date_on_hover() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    let mut ui = open(&root);
    ui.press("id:tab-history");
    ui.until("the history loads", |ws| ws.history.with(|h| h.len() == 1));
    let when = ui.ws(|ws| ws.history.with_untracked(|h| h[0].timestamp));
    let full = crate::app::full_date(when);
    assert!(!ui.app.screen().shows(&format!("text:{full}")));
    ui.app.wait_for("text:just now").unwrap();
    ui.app.hover("text:just now").unwrap();
    ui.app.wait_for(&format!("text:{full}")).unwrap();
}

// --- The find bar ----------------------------------------------------------------

fn found(ui: &mut Ui) -> super::find_bar::Found {
    ui.ws(|ws| ws.find.found.get_untracked())
}

#[test]
fn find_in_a_file_counts_steps_and_closes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "fruit.txt", "apple\nbanana apple\ncherry Apple\n");
    let mut ui = open(&root);
    open_file(&mut ui, &root.join("fruit.txt"));
    ui.until("the editor mounts", |ws| {
        ws.editor.api::<EditorApi>().is_some()
    });

    // ⌘F with a file shown opens the bar over it, not the Search tab.
    ui.key("mod+f");
    ui.app.wait_for("id:find-bar").unwrap();
    assert_ne!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Search);
    ui.type_into("id:find-field", "apple");
    // Any case: three, the first selected.
    ui.until("the matches are counted", |ws| {
        ws.find.found.with(|f| f.count == 3 && f.current == Some(0))
    });
    ui.app.wait_for("text:1 of 3").unwrap();

    // ↵ goes to the next, ⇧↵ back, ⌘G on.
    ui.key("enter");
    ui.until("the next match", |ws| {
        ws.find.found.with(|f| f.current == Some(1))
    });
    ui.key("shift+enter");
    ui.until("the previous match", |ws| {
        ws.find.found.with(|f| f.current == Some(0))
    });
    ui.key("mod+g");
    ui.until("⌘G goes on", |ws| {
        ws.find.found.with(|f| f.current == Some(1))
    });
    let selected = ui.ws(|ws| ws.editor.api::<EditorApi>().unwrap().selected_text());
    assert_eq!(selected, "apple");

    // Match case leaves "Apple" out.
    ui.press("label:Match Case");
    ui.until("the count drops", |ws| ws.find.found.with(|f| f.count == 2));

    // A query that is no regular expression says so.
    ui.press("label:Regular Expression");
    ui.ws(|ws| ws.find.query.set("(".into()));
    ui.until("the error shows", |ws| {
        ws.find.found.with(|f| f.error.is_some())
    });
    ui.app.wait_for("text:Invalid").unwrap();

    // Esc closes it, the marks with it.
    ui.ws(|ws| ws.find.query.set("apple".into()));
    ui.ws(|ws| ws.find.field.focus());
    ui.key("escape");
    ui.app.wait_for_gone("id:find-bar", PATIENCE).unwrap();
    assert!(!ui.ws(|ws| ws.find.open.get_untracked()));
    assert_eq!(found(&mut ui), Default::default());
}

#[test]
fn replace_all_changes_the_file_as_one_edit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "let x = 1;\nlet y = x + x;\n");
    let mut ui = open(&root);
    open_file(&mut ui, &root.join("a.txt"));
    ui.until("the editor mounts", |ws| {
        ws.editor.api::<EditorApi>().is_some()
    });
    ui.key("alt+mod+f");
    ui.app.wait_for("id:replace-field").unwrap();
    ui.press("label:Whole Word");
    ui.type_into("id:find-field", "x");
    ui.until("the matches are counted", |ws| {
        ws.find.found.with(|f| f.count == 3)
    });
    ui.type_into("id:replace-field", "count");
    // One replaced, then the rest.
    ui.press("id:replace-one");
    ui.until("one is replaced", |ws| ws.find.found.with(|f| f.count == 2));
    assert!(ui.ws(|ws| ws.is_dirty()));
    ui.press("id:replace-all");
    ui.until("all are replaced", |ws| {
        ws.find.found.with(|f| f.count == 0)
    });
    let text = ui.ws(|ws| ws.editor.api::<EditorApi>().unwrap().value());
    assert_eq!(text, "let count = 1;\nlet y = count + count;\n");
    assert_eq!(ui.ws(|ws| ws.editor_value()), text.as_str());
    ui.app.wait_for("text:No results").unwrap();
    // Undo takes the edit back, as typing's.
    ui.ws(|ws| {
        ws.editor
            .api::<EditorApi>()
            .unwrap()
            .run(nsh_base::EditorCommand::Undo)
    });
    ui.until("undo brings two back", |ws| {
        ws.find.found.with(|f| f.count == 2)
    });
}

#[test]
fn find_without_a_file_searches_the_project_and_shift_find_always_does() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    let mut ui = open(&root);
    // Nothing shows: ⌘F is the project search.
    ui.key("mod+f");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Search);
    assert!(!ui.ws(|ws| ws.find.open.get_untracked()));
    ui.app.wait_for("id:search-field").unwrap();

    // With a file open, ⇧⌘F goes to the project search all the same.
    ui.press("id:tab-files");
    open_file(&mut ui, &root.join("a.txt"));
    ui.key("shift+mod+f");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Search);
    ui.app.wait_for("id:search-field").unwrap();
    assert!(!ui.ws(|ws| ws.find.open.get_untracked()));
}

#[test]
fn find_in_a_diff_counts_and_marks_the_line() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one apple\ntwo\nthree\nfour\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "one apple\ntwo apples\nthree\nfour apple\n");
    let mut ui = open(&root);
    ui.key("mod+alt+down");
    assert_eq!(ui.shown_path().as_deref(), Some("a.txt"));
    ui.until("the diff shows", |ws| {
        ws.diff_view.api::<DiffViewApi>().is_some()
    });
    ui.key("mod+f");
    ui.app.wait_for("id:find-bar").unwrap();
    // A diff is read-only: no replace.
    assert_eq!(ui.app.screen().count("id:find-toggle-replace").unwrap(), 0);
    ui.type_into("id:find-field", "apple");
    // "one apple" unchanged, "two apples" and "four apple" added.
    ui.until("the matches are counted", |ws| {
        ws.find.found.with(|f| f.count == 3 && f.current == Some(0))
    });
    ui.app.wait_for("text:1 of 3").unwrap();
    let marked = |ui: &mut Ui| {
        ui.ws(|ws| {
            ws.diff_view
                .api::<DiffViewApi>()
                .unwrap()
                .selected_lines()
                .map(|r| (r.side, r.start))
        })
    };
    assert_eq!(marked(&mut ui), Some((nsh_base::DiffSide::New, 0)));
    ui.key("enter");
    ui.until("the next match", |ws| {
        ws.find.found.with(|f| f.current == Some(1))
    });
    assert_eq!(marked(&mut ui), Some((nsh_base::DiffSide::New, 1)));
    ui.key("shift+mod+g");
    ui.key("shift+mod+g");
    ui.until("back round to the last", |ws| {
        ws.find.found.with(|f| f.current == Some(2))
    });
    ui.press("id:find-close");
    ui.app.wait_for_gone("id:find-bar", PATIENCE).unwrap();
    assert_eq!(marked(&mut ui), None);
}

#[test]
fn find_in_the_rich_editor_marks_selects_and_replaces() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "README.md", "# Cats\n\nCats and **cats**.\n");
    let mut ui = open(&root);
    open_file(&mut ui, &root.join("README.md"));
    ui.until("the rich editor opens", |ws| ws.rich_session().is_some());
    ui.key("mod+f");
    ui.app.wait_for("id:find-bar").unwrap();
    ui.type_into("id:find-field", "cats");
    ui.until("the matches are counted", |ws| {
        ws.find.found.with(|f| f.count == 3 && f.current == Some(0))
    });
    let selected = |ui: &mut Ui| {
        ui.ws(|ws| {
            let state = ws.rich_session().unwrap().state();
            let (from, to) = (state.selection().from(), state.selection().to());
            state.doc().text_between(from, to, None, None)
        })
    };
    assert_eq!(selected(&mut ui), "Cats");
    ui.key("enter");
    ui.key("enter");
    ui.until("the bold one", |ws| {
        ws.find.found.with(|f| f.current == Some(2))
    });
    assert_eq!(selected(&mut ui), "cats");

    ui.ws(|ws| ws.find.replacing.set(true));
    ui.type_into("id:replace-field", "Dogs");
    ui.press("id:replace-all");
    ui.until("all are replaced", |ws| {
        ws.find.found.with(|f| f.count == 0)
    });
    assert_eq!(rich_text(&mut ui), "Dogs|Dogs and Dogs.");
    assert!(ui.ws(|ws| ws.is_dirty()));
    assert_eq!(
        ui.ws(|ws| ws.editor_value()),
        "# Dogs\n\nDogs and **Dogs**.\n"
    );
}

// --- Several repositories: one selection, kept per project ---------------

fn last_subject(repo: &Path) -> String {
    git::run(repo, &["log", "-1", "--format=%s"])
        .unwrap()
        .trim()
        .to_string()
}

/// Commits `message` to `repo`, in a file of its own.
fn commit_message_to(repo: &Path, message: &str) {
    write(repo, "extra.txt", message);
    commit_all(repo, message);
}

/// `root/name` as [`sub_repo`] makes it, pushed to a bare repository of
/// its own under `remotes`.
fn sub_repo_with_remote(root: &Path, remotes: &Path, name: &str) -> PathBuf {
    let path = sub_repo(root, name, false);
    let bare = remotes.join(format!("{name}.git"));
    std::fs::create_dir_all(&bare).unwrap();
    git::run(&bare, &["init", "-q", "--bare", "-b", "main"]).unwrap();
    git::run(&path, &["remote", "add", "origin", bare.to_str().unwrap()]).unwrap();
    git::run(&path, &["push", "-q", "-u", "origin", "main"]).unwrap();
    path
}

#[test]
fn a_tag_waits_for_the_sync_running() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let remotes = tempfile::tempdir().unwrap();
    let alpha = sub_repo_with_remote(&root, remotes.path(), "alpha");
    git::run(&alpha, &["tag", "v1"]).unwrap();
    let mut ui = open(&root);
    let a = alpha.clone();
    ui.ws(move |ws| {
        ws.syncing
            .update(|s| _ = s.insert((None, a), super::state::SyncKind::Fetch))
    });
    let a = alpha.clone();
    ui.ws(move |ws| ws.push_tag(a, "v1".into()));
    ui.until("the push is refused", |ws| ws.error.with(Option::is_some));
    // The fetch still runs, as far as the app knows.
    let a = alpha.clone();
    assert_eq!(
        ui.ws(move |ws| untracked(|| ws.sync_state(&a))),
        Some(super::state::SyncKind::Fetch)
    );
    // Once it ends, the tag goes.
    ui.ws(|ws| ws.syncing.update(|s| s.clear()));
    let a = alpha.clone();
    ui.ws(move |ws| ws.push_tag(a, "v1".into()));
    ui.until("the tag is pushed", |ws| {
        ws.toasts.messages().iter().any(|m| m.contains("Pushed v1"))
    });
    let bare = remotes.path().join("alpha.git");
    assert!(git::run(&bare, &["rev-parse", "-q", "--verify", "refs/tags/v1"]).is_ok());
}

/// A commit pushed to `name`'s remote from a clone of it elsewhere, which
/// the repository of that name then falls behind once it fetches.
fn commit_upstream(remotes: &Path, name: &str) {
    let scratch = tempfile::tempdir().unwrap();
    let bare = remotes.join(format!("{name}.git"));
    git::run(
        scratch.path(),
        &["clone", "-q", bare.to_str().unwrap(), "clone"],
    )
    .unwrap();
    let clone = scratch.path().join("clone");
    for args in [
        &["config", "user.name", "Other"][..],
        &["config", "user.email", "other@example.com"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git::run(&clone, args).unwrap();
    }
    commit_message_to(&clone, "from elsewhere");
    git::run(&clone, &["push", "-q"]).unwrap();
}

fn behind(ui: &mut Ui, repo: &Path) -> u32 {
    let repo = repo.to_path_buf();
    ui.ws(move |ws| {
        ws.repos.with_untracked(|repos| {
            repos
                .iter()
                .find(|r| r.path == repo)
                .map_or(0, |r| r.status.behind)
        })
    })
}

fn has_toast(ui: &mut Ui, message: &str) -> bool {
    let message = message.to_string();
    ui.ws(move |ws| ws.toasts.messages().iter().any(|m| *m == message.as_str()))
}

#[test]
fn amend_turns_off_when_another_repository_is_selected() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let alpha = sub_repo(&root, "alpha", false);
    let beta = sub_repo(&root, "beta", false);
    commit_message_to(&alpha, "alpha message");
    commit_message_to(&beta, "beta message");
    let mut ui = open(&root);
    assert_eq!(active_path(&mut ui), Some(alpha.clone()));
    ui.ws(|ws| ws.toggle_amend());
    ui.until("amend fills in the last message", |ws| {
        ws.commit_message.get_untracked() == "alpha message"
    });
    let b = beta.clone();
    ui.ws(move |ws| ws.set_active_repo(b));
    assert_eq!(active_path(&mut ui), Some(beta.clone()));
    // Amending was for alpha's last commit: beta's box starts empty.
    let (amend, message) =
        ui.ws(|ws| (ws.amend.get_untracked(), ws.commit_message.get_untracked()));
    assert!(!amend);
    assert_eq!(message, "");
    ui.ws(|ws| ws.commit());
    ui.until("the empty message is refused", |ws| {
        ws.error.with(Option::is_some)
    });
    assert_eq!(last_subject(&beta), "beta message");
    // Nor does alpha's old message come back as a draft.
    let a = alpha.clone();
    ui.ws(move |ws| ws.set_active_repo(a));
    assert_eq!(ui.ws(|ws| ws.commit_message.get_untracked()), "");
    assert_eq!(last_subject(&alpha), "alpha message");

    // A message written before amend was turned on is a draft all the same.
    ui.ws(|ws| ws.commit_message.set("written".into()));
    ui.ws(|ws| ws.toggle_amend());
    assert!(ui.ws(|ws| ws.amend.get_untracked()));
    let b = beta.clone();
    ui.ws(move |ws| ws.set_active_repo(b));
    let a = alpha.clone();
    ui.ws(move |ws| ws.set_active_repo(a));
    assert_eq!(ui.ws(|ws| ws.commit_message.get_untracked()), "written");
}

#[test]
fn opening_a_file_of_another_repository_keeps_the_selection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let alpha = sub_repo(&root, "alpha", false);
    let beta = sub_repo(&root, "beta", false);
    commit_message_to(&alpha, "alpha only");
    let mut ui = open(&root);
    ui.ws(|ws| ws.set_tab(Tab::History));
    ui.until("alpha's history shows", |ws| {
        ws.history
            .with_untracked(|h| h.first().is_some_and(|c| c.subject == "alpha only"))
    });
    ui.ws(|ws| ws.set_tab(Tab::Files));
    let file = beta.join("beta.txt");
    ui.ws(move |ws| ws.open(Shown::File(file)));
    ui.until("the file shows", |ws| {
        matches!(ws.shown.get_untracked(), Some(Shown::File(_)))
    });
    // Files belong to the project: the selection, and the history with
    // it, stay alpha's.
    assert_eq!(active_path(&mut ui), Some(alpha));
    assert_eq!(ui.history().first().map(String::as_str), Some("alpha only"));
}

#[test]
fn the_selection_stays_when_another_repository_gains_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let alpha = sub_repo(&root, "alpha", false);
    let beta = sub_repo(&root, "beta", false);
    let mut ui = open(&root);
    // The first, clean, is selected and stays so.
    assert_eq!(active_path(&mut ui), Some(alpha.clone()));
    assert_eq!(
        ui.ws(|ws| ws.active_repo.get_untracked()),
        Some(alpha.clone())
    );
    write(&beta, "beta.txt", "edited elsewhere\n");
    ui.ws(|ws| ws.refresh());
    ui.until("beta has changes", |ws| {
        ws.repos
            .with_untracked(|r| r.iter().any(|r| !r.status.entries.is_empty()))
    });
    assert_eq!(active_path(&mut ui), Some(alpha));
}

#[test]
fn refreshes_still_land_under_steady_churn() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for i in 0..25 {
        sub_repo(&root, &format!("r{i:02}"), false);
    }
    let mut ui = open(&root);
    write(&root.join("r05"), "r05.txt", "changed\n");
    // Refreshes asked for at the watcher's pace, as a busy tree asks:
    // each finished one is shown, however many more are on the way.
    let started = Instant::now();
    let mut seen = false;
    while started.elapsed() < PATIENCE {
        ui.ws(|ws| ws.refresh());
        std::thread::sleep(Duration::from_millis(300));
        if ui.ws(|ws| {
            ws.repos
                .with_untracked(|r| r.iter().any(|r| !r.status.entries.is_empty()))
        }) {
            seen = true;
            break;
        }
    }
    assert!(seen, "no refresh was applied while more kept coming");
    // Changes the watcher reports re-read the repository they are in.
    write(&root.join("r07"), "r07.txt", "changed too\n");
    let changes = crate::watcher::Changes {
        paths: [root.join("r07/r07.txt")].into_iter().collect(),
        rescan: false,
    };
    ui.ws(move |ws| ws.files_changed(&changes));
    let r07 = root.join("r07");
    ui.until("r07's change shows", move |ws| {
        ws.repos.with_untracked(|r| {
            r.iter()
                .any(|r| r.path == r07 && !r.status.entries.is_empty())
        })
    });
}

#[test]
fn next_file_stays_in_the_selected_repository() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let alpha = sub_repo(&root, "alpha", true);
    write(&alpha, "alpha2.txt", "n\n");
    let beta = sub_repo(&root, "beta", true);
    let mut ui = open(&root);
    ui.key("mod+alt+down");
    assert_eq!(ui.shown_path().as_deref(), Some("alpha.txt"));
    pick_repo(&mut ui, "beta");
    assert_eq!(active_path(&mut ui), Some(beta.clone()));
    // alpha's change no longer shows; the next file is beta's.
    assert_eq!(ui.shown(), None);
    ui.key("mod+alt+down");
    assert_eq!(ui.shown_path().as_deref(), Some("beta.txt"));
    assert_eq!(active_path(&mut ui), Some(beta));
}

#[test]
fn each_repository_keeps_its_draft_message() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let alpha = sub_repo(&root, "alpha", true);
    let beta = sub_repo(&root, "beta", true);
    let mut ui = open(&root);
    assert_eq!(active_path(&mut ui), Some(alpha.clone()));
    ui.type_into("id:commit-message", "alpha draft");
    let select = |ui: &mut Ui, repo: &Path| {
        let repo = repo.to_path_buf();
        ui.ws(move |ws| ws.set_active_repo(repo));
    };
    select(&mut ui, &beta);
    assert_eq!(ui.ws(|ws| ws.commit_message.get_untracked()), "");
    ui.ws(|ws| ws.commit_message.set("beta draft".into()));
    let a = alpha.clone();
    assert_eq!(ui.ws(move |ws| ws.draft_message(&a)), "alpha draft");
    select(&mut ui, &alpha);
    assert_eq!(ui.ws(|ws| ws.commit_message.get_untracked()), "alpha draft");
    select(&mut ui, &beta);
    assert_eq!(ui.ws(|ws| ws.commit_message.get_untracked()), "beta draft");
    // Committing empties the draft of the repository committed to only.
    let row = change(&beta, "beta.txt", false);
    ui.ws(move |ws| ws.set_staged(vec![row], true));
    ui.until("beta's change is staged", |ws| {
        ws.repos.with(|r| {
            r[1].status
                .entries
                .first()
                .is_some_and(|e| e.staged.is_some())
        })
    });
    ui.ws(|ws| ws.commit());
    ui.until("beta commits", |ws| {
        ws.repos.with(|r| r[1].status.entries.is_empty())
    });
    assert_eq!(last_subject(&beta), "beta draft");
    assert_eq!(ui.ws(|ws| ws.commit_message.get_untracked()), "");
    let a = alpha.clone();
    assert_eq!(ui.ws(move |ws| ws.draft_message(&a)), "alpha draft");
}

#[test]
fn switching_repository_drops_what_belonged_to_the_other() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let alpha = sub_repo(&root, "alpha", true);
    let beta = sub_repo(&root, "beta", false);
    commit_message_to(&beta, "beta's own");
    let mut ui = open(&root);
    assert_eq!(active_path(&mut ui), Some(alpha.clone()));
    // A change shows, a tag is on and a branch is being named, all alpha's.
    ui.press("id:change-u-alpha.txt");
    ui.ws(|ws| {
        ws.commit_tag_on.set(true);
        ws.commit_tag.set("v1".into());
        ws.begin_branch_prompt(BranchPromptKind::Create { start: None });
    });
    assert!(ui.ws(|ws| ws.branch_prompt.get_untracked().is_some()));
    assert_eq!(ui.picked(), ["alpha.txt"]);
    ui.ws(|ws| ws.set_tab(Tab::History));
    ui.until("alpha's history shows", |ws| {
        ws.history.with(|h| !h.is_empty())
    });
    let b = beta.clone();
    ui.ws(move |ws| ws.set_active_repo(b));
    assert_eq!(ui.shown(), None);
    assert!(ui.picked().is_empty());
    assert!(ui.ws(|ws| ws.branch_prompt.get_untracked().is_none()));
    assert!(ui.ws(|ws| !ws.commit_tag_on.get_untracked()));
    assert_eq!(ui.ws(|ws| ws.commit_tag.get_untracked()), "");
    ui.until("beta's history shows", |ws| {
        ws.history
            .with(|h| h.first().is_some_and(|c| c.subject == "beta's own"))
    });
}

#[test]
fn the_selected_repository_is_remembered_per_project() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    sub_repo(&root, "alpha", false);
    let beta = sub_repo(&root, "beta", true);
    let gamma = sub_repo(&root, "gamma", false);
    let mut ui = open(&root);
    assert_eq!(active_path(&mut ui), Some(beta));
    pick_repo(&mut ui, "gamma");
    assert_eq!(active_path(&mut ui), Some(gamma.clone()));
    let store = Store::load(&ui.store);
    assert_eq!(store.selected_repo.get(&root), Some(&gamma));
    drop(ui);

    // Opened again, gamma is selected though beta has the changes.
    let config = tempfile::tempdir().unwrap();
    store.save(&config.path().join("projects.json")).unwrap();
    let mut ui = start(Some(&root), config, None);
    ui.until("the project loads", |ws| !ws.loading.get_untracked());
    assert_eq!(active_path(&mut ui), Some(gamma.clone()));
    drop(ui);

    // A remembered repository that went falls back to the first with changes.
    std::fs::remove_dir_all(&gamma).unwrap();
    let config = tempfile::tempdir().unwrap();
    store.save(&config.path().join("projects.json")).unwrap();
    let mut ui = start(Some(&root), config, None);
    ui.until("the project loads", |ws| !ws.loading.get_untracked());
    assert_eq!(active_path(&mut ui), Some(root.join("beta")));
}

#[test]
fn syncing_is_per_repository_and_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let remotes = tempfile::tempdir().unwrap();
    let alpha = sub_repo_with_remote(&root, remotes.path(), "alpha");
    let beta = sub_repo_with_remote(&root, remotes.path(), "beta");
    commit_upstream(remotes.path(), "beta");
    let mut ui = open(&root);
    assert_eq!(active_path(&mut ui), Some(alpha.clone()));
    // alpha is busy: beta can still fetch.
    let a = alpha.clone();
    ui.ws(move |ws| {
        ws.syncing
            .update(|s| _ = s.insert((None, a), super::state::SyncKind::Fetch))
    });
    let b = beta.clone();
    ui.ws(move |ws| ws.set_active_repo(b));
    ui.ws(|ws| ws.sync(super::state::SyncKind::Fetch));
    ui.until("beta fetched", |ws| ws.syncing.with(|s| s.len() == 1));
    let b = beta.clone();
    ui.until("beta falls behind", move |ws| {
        ws.repos
            .with(|r| r.iter().any(|r| r.path == b && r.status.behind == 1))
    });
    assert!(has_toast(&mut ui, "beta: Fetched from origin"));
    let (a, b) = (alpha.clone(), beta.clone());
    let (alpha_busy, beta_fetched) = ui.ws(move |ws| {
        (
            untracked(|| ws.sync_state(&a)),
            untracked(|| ws.last_fetched(&b)).is_some(),
        )
    });
    assert_eq!(alpha_busy, Some(super::state::SyncKind::Fetch));
    assert!(beta_fetched);
    // Pull's count follows beta, which shows.
    ui.app.wait_for("text:Pull 1").unwrap();
    ui.ws(|ws| ws.sync(super::state::SyncKind::Pull));
    let b = beta.clone();
    ui.until("beta pulls", move |ws| {
        ws.repos
            .with(|r| r.iter().any(|r| r.path == b && r.status.behind == 0))
    });
    assert!(has_toast(&mut ui, "beta: Pulled main"));
    assert_eq!(last_subject(&beta), "from elsewhere");
}

#[test]
fn fetch_all_fetches_every_repository_a_few_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let remotes = tempfile::tempdir().unwrap();
    let names = ["r1", "r2", "r3", "r4", "r5"];
    let repos: Vec<PathBuf> = names
        .iter()
        .map(|name| sub_repo_with_remote(&root, remotes.path(), name))
        .collect();
    // One without a remote is left out.
    sub_repo(&root, "local", false);
    commit_upstream(remotes.path(), "r2");
    commit_upstream(remotes.path(), "r5");
    let mut ui = open(&root);
    // Started, in the same turn: fetches from folders here may all be done
    // by the next.
    assert!(ui.ws(|ws| {
        ws.fetch_all();
        ws.fetching_all.get_untracked()
    }));
    ui.until("every fetch is done", |ws| !ws.fetching_all.get_untracked());
    assert!(has_toast(&mut ui, "Fetched 5 repositories"));
    assert_eq!(ui.error(), None);
    ui.until("the counts follow", |ws| !ws.is_refreshing());
    assert_eq!(behind(&mut ui, &repos[1]), 1);
    assert_eq!(behind(&mut ui, &repos[4]), 1);
    assert_eq!(behind(&mut ui, &repos[0]), 0);
    let fetched = ui.ws(|ws| ws.last_fetch.with_untracked(|last| last.len()));
    assert!(fetched >= 5, "{fetched}");
    assert!(ui.ws(|ws| ws.syncing.with_untracked(|s| s.is_empty())));

    // A remote that cannot be reached is named; the rest still fetch.
    git::run(
        &repos[2],
        &["remote", "set-url", "origin", "/nowhere/at/all.git"],
    )
    .unwrap();
    ui.ws(|ws| ws.fetch_all());
    ui.until("every fetch is done", |ws| !ws.fetching_all.get_untracked());
    assert!(has_toast(&mut ui, "Fetched 4 repositories of 5"));
    let error = ui.error().unwrap_or_default();
    assert!(
        error.starts_with("Could not fetch 1 repository:\nr3: "),
        "{error}"
    );

    // One busy pushing is left out of the count, as it is of the fetching.
    let busy = repos[0].clone();
    ui.ws(move |ws| {
        ws.syncing
            .update(|s| _ = s.insert((None, busy), super::state::SyncKind::Push))
    });
    test_hook::HELD.lock().unwrap().insert(repos[1].clone());
    ui.ws(|ws| ws.fetch_all());
    ui.until("the others are fetched", |ws| {
        ws.fetch_all_count.get_untracked() == (3, 4)
    });
    ui.ws(|ws| ws.show_overview(true));
    ui.app.wait_for("text:Fetching 3 of 4").unwrap();
    test_hook::HELD.lock().unwrap().remove(&repos[1]);
    ui.until("every fetch is done", |ws| !ws.fetching_all.get_untracked());
    assert!(has_toast(&mut ui, "Fetched 3 repositories of 4"));
}

#[test]
fn a_push_says_how_far_it_has_got() {
    let (dir, remote) = with_remote();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "b.txt", "b\n");
    commit_all(&root, "two");
    let mut ui = open(&root);
    ui.app.wait_for("text:Push 1").unwrap();
    assert!(!ui.app.screen().shows("id:sync-status"));

    // While git reaches the remote it has nothing to say yet.
    let repo = root.clone();
    ui.ws(move |ws| {
        ws.syncing.update(|all| {
            all.insert((None, repo), super::state::SyncKind::Push);
        })
    });
    ui.app.wait_for("id:sync-status >> text:Pushing…").unwrap();
    ui.app
        .wait_for("id:sync-status >> text:Connecting")
        .unwrap();

    // Then the step it is on, how far, and how much it has sent how fast.
    let repo = root.clone();
    ui.ws(move |ws| {
        ws.sync_progress.update(|all| {
            all.insert(
                (None, repo),
                git::Progress {
                    phase: "Writing objects".into(),
                    percent: Some(45),
                    detail: Some("1.20 MiB | 600.00 KiB/s".into()),
                },
            );
        })
    });
    ui.app
        .wait_for("id:sync-status >> text:Writing objects 45%")
        .unwrap();
    ui.app
        .wait_for("id:sync-status >> text:1.20 MiB | 600.00 KiB/s")
        .unwrap();
    ui.ws(|ws| {
        batch(|| {
            ws.syncing.set(Default::default());
            ws.sync_progress.set(Default::default());
        })
    });
    ui.app.wait_for_gone("id:sync-status", PATIENCE).unwrap();

    // A real push leaves nothing behind once it is done.
    ui.ws(|ws| ws.sync(super::state::SyncKind::Push));
    ui.until("the push is done", |ws| {
        ws.syncing.with(|all| all.is_empty()) && ws.repos.with(|r| r[0].status.ahead == 0)
    });
    assert!(has_toast(&mut ui, "Pushed main to origin"));
    assert!(ui.ws(|ws| ws.sync_progress.with_untracked(|all| all.is_empty())));
    assert!(has_ref(remote.path(), "refs/heads/main"));
    ui.app.wait_for_gone("id:sync-status", PATIENCE).unwrap();
}

#[test]
fn a_branch_without_upstream_offers_to_publish() {
    let (dir, remote) = with_remote();
    let root = dir.path().canonicalize().unwrap();
    git::run(&root, &["switch", "-q", "-c", "topic"]).unwrap();
    commit_message_to(&root, "one");
    write(&root, "b.txt", "b\n");
    commit_all(&root, "two");
    let mut ui = open(&root);
    ui.app.wait_for("text:Publish 2").unwrap();
    assert_eq!(
        ui.ws(|ws| ws.repos.with_untracked(|r| r[0].status.unpublished)),
        2
    );
    // Pulling has nothing to pull from.
    ui.ws(|ws| ws.sync(super::state::SyncKind::Pull));
    assert!(ui.error().unwrap_or_default().contains("no upstream"));
    ui.ws(|ws| ws.sync(super::state::SyncKind::Push));
    ui.until("the branch is published", |ws| {
        ws.repos
            .with(|r| r[0].status.upstream.as_deref() == Some("origin/topic"))
    });
    assert!(has_toast(&mut ui, "Published topic to origin"));
    assert!(has_ref(remote.path(), "refs/heads/topic"));
    ui.app.wait_for_gone("text:Publish 2", PATIENCE).unwrap();

    // Deleted on the remote: the upstream is gone, not 0/0.
    git::run(&root, &["push", "-q", "origin", "--delete", "topic"]).unwrap();
    ui.ws(|ws| ws.refresh());
    ui.until("the upstream is gone", |ws| {
        ws.repos.with(|r| r[0].status.upstream_gone)
    });
    ui.ws(|ws| ws.sync(super::state::SyncKind::Pull));
    assert!(ui.error().unwrap_or_default().contains("is gone"));

    // Detached: neither pulls nor pushes.
    git::run(&root, &["switch", "-q", "--detach", "HEAD"]).unwrap();
    ui.ws(|ws| ws.refresh());
    ui.until("HEAD is detached", |ws| {
        ws.repos.with(|r| r[0].status.detached)
    });
    ui.ws(|ws| ws.error.set(None));
    ui.ws(|ws| ws.sync(super::state::SyncKind::Push));
    assert!(ui.error().unwrap_or_default().contains("detached"));
}

// --- The bar's repository and branch menus ----------------------------------

fn history_subjects(ui: &mut Ui) -> Vec<String> {
    ui.ws(|ws| {
        ws.history
            .with_untracked(|h| h.iter().map(|c| c.subject.clone()).collect())
    })
}

#[test]
fn picking_a_repository_in_the_bar_reloads_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let alpha = sub_repo(&root, "alpha", false);
    let beta = sub_repo(&root, "beta", false);
    commit_message_to(&alpha, "alpha message");
    commit_message_to(&beta, "beta message");
    let mut ui = open(&root);
    // Picked from the bar, wherever the sidebar is: here on History.
    ui.key("mod+3");
    ui.until("alpha's history loads", |ws| {
        ws.history
            .with(|h| h.first().is_some_and(|c| c.subject == "alpha message"))
    });
    ui.app.wait_for("text:alpha message").unwrap();
    // The History tab has no picker of its own any more.
    assert!(!ui.app.shows("text:Repositories"));
    pick_repo(&mut ui, "beta");
    ui.until("beta's history loads", |ws| {
        ws.history
            .with(|h| h.first().is_some_and(|c| c.subject == "beta message"))
    });
    ui.app.wait_for("text:beta message").unwrap();
    assert!(!history_subjects(&mut ui).contains(&"alpha message".to_string()));
    // The branch button names the branch alone.
    ui.app.wait_for("label:main").unwrap();
    assert!(!ui.app.shows("text:beta · main"));
}

#[test]
fn the_repository_menu_filters_past_a_few() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let names = [
        "app-one",
        "app-two",
        "app-three",
        "app-four",
        "app-five",
        "app-six",
        "app-seven",
        "lib",
    ];
    for name in names {
        sub_repo(&root, name, false);
    }
    let mut ui = open(&root);
    // ⇧⌘R opens it; typing filters the list.
    ui.key("shift+mod+r");
    ui.app.wait_for("id:repo-filter").unwrap();
    ui.app.wait_for("id:repo-item-lib").unwrap();
    ui.type_into("id:repo-filter", "lib");
    ui.app
        .wait_for_gone("id:repo-item-app-one", PATIENCE)
        .unwrap();
    ui.app.wait_for("id:repo-item-lib").unwrap();
    ui.key("enter");
    ui.until("lib is selected", |ws| {
        ws.active().is_some_and(|repo| repo.name == "lib")
    });
    ui.app.wait_for_gone("id:repo-filter", PATIENCE).unwrap();
    // ↓ moves past the first left; ↩ picks it.
    ui.press("id:repo-button");
    ui.type_into("id:repo-filter", "app-t");
    ui.app.wait_for_gone("id:repo-item-lib", PATIENCE).unwrap();
    ui.key("down");
    ui.key("enter");
    ui.until("the second app-t is selected", |ws| {
        ws.active().is_some_and(|repo| repo.name == "app-two")
    });
    // Nothing found says so.
    ui.press("id:repo-button");
    ui.type_into("id:repo-filter", "zzz");
    ui.app.wait_for("text:No matches").unwrap();
    ui.key("escape");
    ui.app.wait_for_gone("id:repo-filter", PATIENCE).unwrap();
}

#[test]
fn the_branch_menu_filters_too() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    for n in 1..=8 {
        git::run(&root, &["branch", &format!("feature-{n}")]).unwrap();
    }
    let mut ui = open(&root);
    ui.key("shift+mod+b");
    ui.app.wait_for("id:branch-filter").unwrap();
    ui.app.wait_for("id:branch-item-feature-1").unwrap();
    ui.type_into("id:branch-filter", "feature-7");
    ui.app
        .wait_for_gone("id:branch-item-feature-1", PATIENCE)
        .unwrap();
    ui.app.wait_for("id:branch-item-feature-7").unwrap();
    // The actions stay under the filtered branches.
    ui.app.wait_for("text:New Branch…").unwrap();
    ui.key("enter");
    ui.until("feature-7 is checked out", |ws| {
        ws.repos
            .with(|r| r[0].status.branch.as_deref() == Some("feature-7"))
    });
}

#[test]
fn the_pointer_moves_a_filtered_menus_light_and_a_click_picks() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_all(&root, "init");
    for n in 1..=8 {
        git::run(&root, &["branch", &format!("feature-{n}")]).unwrap();
    }
    let mut ui = open(&root);
    // The keys go on from the row the pointer moved over, the field
    // keeping the focus.
    ui.key("shift+mod+b");
    ui.app.wait_for("id:branch-item-feature-5").unwrap();
    ui.app.hover("id:branch-item-feature-5").unwrap();
    ui.key("down");
    ui.key("enter");
    ui.until("feature-6 is checked out", |ws| {
        ws.repos
            .with(|r| r[0].status.branch.as_deref() == Some("feature-6"))
    });
    ui.app.wait_for_gone("id:branch-filter", PATIENCE).unwrap();
    // A click picks the row and closes the menu.
    ui.key("shift+mod+b");
    ui.press("id:branch-item-feature-3");
    ui.until("feature-3 is checked out", |ws| {
        ws.repos
            .with(|r| r[0].status.branch.as_deref() == Some("feature-3"))
    });
    ui.app.wait_for_gone("id:branch-filter", PATIENCE).unwrap();
}

#[test]
fn keys_step_through_the_repositories() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let alpha = sub_repo(&root, "alpha", false);
    let beta = sub_repo(&root, "beta", false);
    let gamma = sub_repo(&root, "gamma", false);
    let mut ui = open(&root);
    assert_eq!(active_path(&mut ui), Some(alpha.clone()));
    let next = super::shortcuts::Command::NextRepository
        .keystroke()
        .unwrap();
    let previous = super::shortcuts::Command::PreviousRepository
        .keystroke()
        .unwrap();
    for expected in [&beta, &gamma, &alpha] {
        ui.key(next);
        assert_eq!(active_path(&mut ui).as_ref(), Some(expected));
    }
    ui.key(previous);
    assert_eq!(active_path(&mut ui), Some(gamma));
}

#[test]
fn the_overview_lists_every_repository_and_selects_one() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let remotes = tempfile::tempdir().unwrap();
    sub_repo_with_remote(&root, remotes.path(), "alpha");
    let beta = sub_repo(&root, "beta", true);
    let gamma = sub_repo_with_remote(&root, remotes.path(), "gamma");
    commit_message_to(&gamma, "ahead");
    let mut ui = open(&root);
    ui.press("id:repo-button");
    ui.press("id:all-repositories");
    ui.app.wait_for("id:repos-overview").unwrap();
    for name in ["alpha", "beta", "gamma"] {
        ui.app.wait_for(&format!("id:overview-{name}")).unwrap();
    }
    ui.app.wait_for("text:↑1").unwrap();
    ui.app.wait_for("text:no remote").unwrap();
    // Esc closes it.
    ui.key("escape");
    ui.app.wait_for_gone("id:repos-overview", PATIENCE).unwrap();
    // A press on a row selects its repository and closes it.
    ui.ws(|ws| ws.show_overview(true));
    ui.press("id:overview-gamma");
    assert_eq!(active_path(&mut ui), Some(gamma));
    ui.app.wait_for_gone("id:repos-overview", PATIENCE).unwrap();
    // So does opening a change.
    ui.ws(|ws| ws.show_overview(true));
    ui.app.wait_for("id:repos-overview").unwrap();
    ui.press("id:also-beta");
    assert_eq!(active_path(&mut ui), Some(beta));
    ui.app.wait_for_gone("id:repos-overview", PATIENCE).unwrap();
    ui.ws(|ws| ws.show_overview(true));
    ui.press("id:change-u-beta.txt");
    ui.app.wait_for_gone("id:repos-overview", PATIENCE).unwrap();
}

#[test]
fn other_repositories_changes_are_a_press_away() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    sub_repo(&root, "alpha", false);
    let beta = sub_repo(&root, "beta", true);
    let gamma = sub_repo(&root, "gamma", true);
    write(&gamma, "gamma2.txt", "new\n");
    let mut ui = open(&root);
    assert_eq!(active_path(&mut ui), Some(beta.clone()));
    // Only beta's files, and a line naming the others with changes.
    ui.app.wait_for("id:change-u-beta.txt").unwrap();
    ui.app.wait_for("id:also-gamma").unwrap();
    assert!(!ui.app.shows("id:also-beta"));
    assert!(!ui.app.shows("id:also-alpha"));
    ui.app.wait_for("text:Also changed:").unwrap();
    // The rail counts beta's changes, with a dot for the others.
    ui.app.wait_for("id:changes-elsewhere").unwrap();
    ui.press("id:also-gamma");
    assert_eq!(active_path(&mut ui), Some(gamma));
    ui.app.wait_for("id:change-u-gamma2.txt").unwrap();
    ui.app.wait_for("id:also-beta").unwrap();
    // The terminal starts in the selected repository.
    ui.ws(|ws| ws.toggle_terminal());
    assert_eq!(
        ui.ws(|ws| ws.terminal_cwd.get_untracked()),
        Some(root.join("gamma"))
    );
    ui.ws(|ws| ws.toggle_terminal());
}

#[test]
fn search_looks_through_this_repository_or_all() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let alpha = sub_repo(&root, "alpha", false);
    let beta = sub_repo(&root, "beta", false);
    write(&alpha, "notes.txt", "a needle here\n");
    write(&beta, "notes.txt", "another needle\n");
    let mut ui = open(&root);
    ui.key("mod+4");
    ui.type_into("id:search-field", "needle");
    ui.until("both repositories' lines come", |ws| {
        ws.search.results.with(|r| r.files.len() == 2)
    });
    ui.press("id:scope-this");
    ui.until("only alpha's come", |ws| {
        ws.search
            .results
            .with(|r| r.files.len() == 1 && r.files[0].rel == "alpha/notes.txt")
    });
    // The scope follows the selection.
    pick_repo(&mut ui, "beta");
    ui.until("only beta's come", |ws| {
        ws.search
            .results
            .with(|r| r.files.len() == 1 && r.files[0].rel == "beta/notes.txt")
    });
    ui.press("id:scope-all");
    ui.until("both come again", |ws| {
        ws.search.results.with(|r| r.files.len() == 2)
    });
}

// --- Uncommitted numbers, custom ranges, blame and file history ----------

/// Commits all as `name`.
fn commit_as(root: &Path, name: &str, message: &str) {
    git::run(root, &["add", "-A"]).unwrap();
    let user = format!("user.name={name}");
    git::run(
        root,
        &[
            "-c",
            &user,
            "-c",
            "user.email=someone@example.com",
            "commit",
            "-q",
            "-m",
            message,
        ],
    )
    .unwrap();
}

#[test]
fn the_stats_page_counts_what_is_not_committed_and_takes_any_range() {
    use crate::git::stats::Span;
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\ntwo\n");
    commit_all(&root, "init");
    write(&root, "a.txt", "one\ntwo\nthree\n");
    git::run(&root, &["add", "a.txt"]).unwrap();
    write(&root, "a.txt", "one\ntwo\nthree\nfour\n");
    write(&root, "new.txt", "x\ny\n");
    let mut ui = open(&root);
    ui.key("mod+5");
    ui.app.wait_for("id:stats-working-tree").unwrap();
    ui.until("the working tree is counted", |ws| {
        ws.stats.uncommitted.with(|u| {
            u.as_ref().is_some_and(|u| {
                u.as_ref().is_ok_and(|u| {
                    (
                        u.staged.files,
                        u.unstaged.files,
                        u.untracked.files,
                        u.total.files,
                    ) == (1, 1, 1, 2)
                        && u.total.added == 4
                })
            })
        })
    });
    assert!(ui.app.screen().shows("Uncommitted changes"));
    ui.app.wait_for("id:stats-total").unwrap();

    // Committed, it reads clean once the status is read again.
    commit_all(&root, "more");
    ui.ws(|ws| ws.refresh());
    ui.app.wait_for("id:stats-clean").unwrap();

    // A range from the picker's presets.
    ui.press("id:stats-range");
    ui.press("text:Last 7 days");
    let today = chrono::Local::now().date_naive();
    ui.until("the range is picked", move |ws| {
        ws.stats.span.get()
            == Span::Custom {
                from: today - chrono::Days::new(6),
                to: today,
            }
    });
    ui.until("the week is summed up", |ws| {
        ws.stats
            .summary
            .with(|s| s.as_ref().is_some_and(|s| s.commits == 2))
    });
    // A range with no commits offers the whole history again.
    ui.ws(|ws| {
        ws.stats.span.set(Span::Custom {
            from: chrono::NaiveDate::from_ymd_opt(2001, 1, 1).unwrap(),
            to: chrono::NaiveDate::from_ymd_opt(2001, 1, 31).unwrap(),
        })
    });
    ui.press("id:stats-show-all");
    assert_eq!(ui.ws(|ws| ws.stats.span.get_untracked()), Span::All);
    // A preset leaves the custom range.
    ui.ws(move |ws| {
        ws.stats.span.set(Span::Custom {
            from: today,
            to: today,
        })
    });
    ui.press("id:stats-span-90d");
    assert_eq!(ui.ws(|ws| ws.stats.span.get_untracked()), Span::Quarter);
}

#[test]
fn a_commit_the_history_has_not_listed_names_its_author() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    commit_as(&root, "Grace", "first");
    let hash = git::run(&root, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    let mut ui = open(&root);
    let listed = hash.clone();
    assert!(!ui.ws(move |ws| {
        ws.history
            .with_untracked(|h| h.iter().any(|c| c.hash == listed))
    }));
    let repo = root.clone();
    ui.ws(move |ws| {
        ws.open(Shown::Commit {
            repo,
            hash,
            subject: "first".into(),
            file: None,
        })
    });
    ui.app.wait_for("text:Grace").unwrap();
}

#[test]
fn a_late_line_history_gives_way_to_the_file_asked_for_since() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\ntwo\n");
    write(&root, "b.txt", "one\n");
    commit_all(&root, "init");
    let mut ui = open(&root);
    let (a, b) = (root.join("a.txt"), root.join("b.txt"));
    test_hook::HELD.lock().unwrap().insert(root.clone());
    ui.ws(move |ws| ws.show_line_history(a, (1, 2)));
    // While git still reads a.txt's lines, b.txt's whole history is asked for.
    ui.ws(move |ws| ws.show_file_history(b));
    test_hook::HELD.lock().unwrap().remove(&root);
    ui.until("b.txt's history lists", |ws| {
        ws.history.with(|h| !h.is_empty())
    });
    // Give the late answer its chance to land.
    ui.app.idle(Duration::from_millis(300)).ok();
    let scope = ui.ws(|ws| {
        (
            ws.history_file.get_untracked(),
            ws.history_lines.with_untracked(Option::is_some),
        )
    });
    assert_eq!(scope, (Some((root.clone(), "b.txt".to_string())), false));
}

#[test]
fn the_file_change_link_comes_back_to_where_the_caret_is_now() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\ntwo\nthree\n");
    commit_as(&root, "Ada", "first");
    let mut ui = open(&root);
    let a = root.join("a.txt");
    open_file(&mut ui, &a);
    ui.app.wait_for("id:blame-file").unwrap();
    // The caret moves after the bar is drawn.
    ui.ws(|ws| ws.blame.caret.set(2));
    ui.app.wait_for("text:Ln 3").unwrap();
    ui.press("id:blame-file");
    ui.until("the commit shows", |ws| {
        matches!(ws.shown.get(), Some(Shown::Commit { .. }))
    });
    assert_eq!(ui.ws(|ws| ws.return_to.get_untracked()), Some((a, Some(2))));
}

#[test]
fn the_blame_bar_names_who_changed_the_caret_line() {
    use super::blame_bar::Lines;
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\ntwo\n");
    commit_as(&root, "Bob", "first");
    write(&root, "a.txt", "one\ntwo\nthree\n");
    commit_as(&root, "Ada", "add three");
    let mut ui = open(&root);
    let a = root.join("a.txt");
    open_file(&mut ui, &a);
    ui.app.wait_for("id:blame-bar").unwrap();
    ui.until("the lines are blamed", |ws| {
        ws.blame.blamed.with(|b| {
            b.as_ref()
                .is_some_and(|b| matches!(b.lines, Lines::Read(_)))
        })
    });
    // The first line is Bob's; the file last changed in Ada's commit.
    ui.app.wait_for("id:blame-line").unwrap();
    ui.app.wait_for("text:Bob").unwrap();
    ui.app.wait_for("id:blame-file").unwrap();
    assert!(ui.app.screen().shows("Ada"));
    // The caret on the third line: Ada's.
    ui.ws(|ws| ws.blame.caret.set(2));
    ui.app.wait_for("text:Ln 3").unwrap();
    ui.until("the line names its commit", |ws| {
        ws.blame.blamed.with(|b| {
            b.as_ref().is_some_and(|b| match &b.lines {
                Lines::Read(blame) => blame.at(2).is_some_and(|c| c.author == "Ada"),
                _ => false,
            })
        })
    });

    // Pressing it shows what that commit did to the file, and comes back.
    ui.press("id:blame-line");
    ui.until("the commit shows", |ws| {
        matches!(ws.shown.get(), Some(Shown::Commit { subject, file: Some(file), .. })
            if subject == "add three" && file == "a.txt")
    });
    ui.press("id:back-to-file");
    let back = a.clone();
    ui.until("the file shows again", move |ws| {
        ws.shown.get() == Some(Shown::File(back.clone()))
    });

    // An unsaved edit: the new line has no commit yet.
    ui.until("the lines are blamed", |ws| {
        ws.blame.blamed.with(|b| {
            b.as_ref()
                .is_some_and(|b| matches!(b.lines, Lines::Read(_)))
        })
    });
    ui.ws(|ws| ws.editor_changed(&"zero\none\ntwo\nthree\n".into()));
    ui.until("the edit is blamed", |ws| {
        ws.blame.blamed.with(|b| {
            b.as_ref().is_some_and(|b| match &b.lines {
                Lines::Read(blame) => {
                    blame.lines.len() == 4
                        && blame.at(0).is_some_and(|c| c.uncommitted())
                        && blame.at(1).is_some_and(|c| c.author == "Bob")
                }
                _ => false,
            })
        })
    });
}

#[test]
fn a_files_history_lists_only_its_commits() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\n");
    write(&root, "b.txt", "one\n");
    commit_all(&root, "both");
    write(&root, "b.txt", "two\n");
    commit_all(&root, "b only");
    write(&root, "a.txt", "one\ntwo\n");
    commit_all(&root, "a again");
    write(&root, "new.txt", "x\n");
    let mut ui = open(&root);

    // A new file has none yet.
    open_file(&mut ui, &root.join("new.txt"));
    ui.app.wait_for("id:file-history").unwrap();
    assert!(
        ui.app.press("id:file-history").is_err(),
        "a new file has no history"
    );
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Changes);

    open_file(&mut ui, &root.join("a.txt"));
    ui.press("id:file-history");
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::History);
    ui.until("the file's commits show", |ws| {
        ws.history.with(|h| h.len() == 2)
    });
    assert_eq!(ui.history(), ["a again", "both"]);
    ui.app.wait_for("id:file-history-banner").unwrap();
    ui.app.wait_for("text:+1").unwrap();

    // A commit opens at the file, with the way back to it.
    ui.press("id:commit-1");
    ui.until("its change to the file shows", |ws| {
        matches!(ws.shown.get(), Some(Shown::Commit { subject, file: Some(file), .. })
            if subject == "both" && file == "a.txt")
    });
    ui.app.wait_for("id:back-to-file").unwrap();

    // Every commit again.
    ui.press("label:Show Every Commit");
    ui.until("every commit shows", |ws| ws.history.with(|h| h.len() == 3));
    assert_eq!(ui.app.screen().count("id:file-history-banner").unwrap(), 0);
}

#[test]
fn the_selected_lines_have_a_history_and_an_age() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "one\ntwo\nthree\nfour\n");
    commit_all(&root, "add");
    write(&root, "a.txt", "one\nTWO\nthree\nfour\n");
    commit_all(&root, "second line");
    write(&root, "a.txt", "one\nTWO\nthree\nFOUR\n");
    commit_all(&root, "fourth line");
    let mut ui = open(&root);
    let a = root.join("a.txt");
    open_file(&mut ui, &a);
    ui.until("the lines are blamed", |ws| {
        ws.blame.blamed.with(|b| {
            b.as_ref()
                .is_some_and(|b| matches!(b.lines, super::blame_bar::Lines::Read(_)))
        })
    });

    // Each line's age in the gutter, once asked for.
    assert!(ui.ws(|ws| super::blame_bar::age_marks(ws).is_empty()));
    ui.press("id:line-age");
    assert!(ui.shell(|shell| shell.line_age.get_untracked()));
    assert_eq!(ui.ws(|ws| super::blame_bar::age_marks(ws).len()), 4);

    // Lines 2 to 3 selected, to the start of line 4: line 4 is not in it.
    ui.ws(|ws| {
        ws.editor
            .api::<EditorApi>()
            .unwrap()
            .set_selections(vec![nsh_base::EditorSelection::new(
                nsh_base::EditorPosition::new(1, 0),
                nsh_base::EditorPosition::new(3, 0),
            )])
    });
    ui.app.wait_for("text:Ln 2–3").unwrap();
    ui.press("id:line-history");
    ui.until("the History tab opens", |ws| ws.tab.get() == Tab::History);
    ui.until("the lines' commits show", |ws| {
        ws.history.with(|h| h.len() == 2)
    });
    assert_eq!(ui.history(), ["second line", "add"]);
    ui.app.wait_for("text:· L2–3").unwrap();

    // A commit opens at the file; Back to File returns to the lines.
    ui.press("id:commit-0");
    ui.until("its change shows", |ws| {
        matches!(ws.shown.get(), Some(Shown::Commit { subject, .. }) if subject == "second line")
    });
    ui.press("id:back-to-file");
    let back = a.clone();
    ui.until("the file shows again", move |ws| {
        ws.shown.get() == Some(Shown::File(back.clone()))
    });

    // Unsaved edits: git reads the file on disk, so save first.
    ui.ws(|ws| ws.editor_changed(&"zero\none\nTWO\nthree\nFOUR\n".into()));
    ui.app.wait_for("id:line-history").unwrap();
    assert!(
        ui.app.press("id:line-history").is_err(),
        "unsaved lines have no history"
    );
}

/// `feature` and `main` both change `a.txt`; `feature` also adds `c.txt`.
fn conflicting_branches(root: &Path) {
    write(root, "a.txt", "one\ntwo\n");
    commit_all(root, "init");
    git::run(root, &["switch", "-q", "-c", "feature"]).unwrap();
    write(root, "a.txt", "ONE\ntwo\n");
    write(root, "c.txt", "c\n");
    commit_all(root, "feature's");
    git::run(root, &["switch", "-q", "main"]).unwrap();
    write(root, "a.txt", "uno\ntwo\n");
    commit_all(root, "main's");
}

#[test]
fn a_rebase_names_its_sides_the_way_round_they_are() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    conflicting_branches(&root);
    git::run(&root, &["switch", "-q", "feature"]).unwrap();
    assert!(git::run(&root, &["rebase", "main"]).is_err());
    let mut ui = open(&root);
    ui.until("the rebase shows", |ws| {
        ws.repos
            .with(|r| r[0].operation == Some(git::merge::Operation::Rebase))
    });
    let repo = root.clone();
    let labels = ui.ws(move |ws| {
        super::changes_panel::resolve_items(ws, repo, "a.txt".into())
            .into_iter()
            .filter_map(|entry| match entry {
                super::kit::Entry::Item { label, .. } => Some(label.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(
        labels,
        ["Use Ours (the new base)", "Use Theirs (feature's commit)"]
    );
}

fn operation(ui: &mut Ui) -> Option<git::merge::Operation> {
    ui.ws(|ws| ws.repos.with_untracked(|r| r[0].operation))
}

#[test]
fn a_branch_merges_from_the_branch_menu_and_its_conflicts_resolve_in_place() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    conflicting_branches(&root);
    let mut ui = open(&root);
    ui.key("shift+mod+b");
    ui.press("text:Merge into main");
    ui.press("id:merge-item-feature");
    ui.until("the merge stops on its conflict", |ws| {
        ws.repos
            .with(|r| r[0].operation.is_some() && r[0].conflicts() == 1)
    });
    // A conflict is a state, not an error: Changes shows it.
    assert_eq!(ui.error(), None);
    ui.until("Changes shows", |ws| ws.tab.get() == Tab::Changes);
    ui.app.wait_for("id:operation-card").unwrap();
    ui.app.wait_for("text:Merging feature").unwrap();
    ui.app.wait_for("text:1 conflict").unwrap();
    ui.app.wait_for("text:Merging · 1 conflict").unwrap();
    ui.app.wait_for("id:conflicts-section").unwrap();
    ui.until("the prepared message fills the box", |ws| {
        ws.commit_message
            .get()
            .starts_with("Merge branch 'feature'")
    });
    // The merge's other file is staged; the conflicted one only in
    // Conflicts, and the commit waits for it.
    assert!(ui.app.press("text:Commit Merge").is_err());
    ui.app.wait_for("id:change-s-c.txt").unwrap();
    assert_eq!(ui.app.screen().count("id:change-u-a.txt").unwrap(), 0);

    // It opens as a file, markers and all; marking it resolved as it is
    // asks first.
    ui.press("id:change-c-a.txt");
    let a = root.join("a.txt");
    ui.until("the file opens", move |ws| {
        ws.shown.get() == Some(Shown::File(a.clone())) && ws.editing.with(Option::is_some)
    });
    assert!(ui.ws(|ws| ws.editor_value()).contains("<<<<<<<"));
    ui.app.wait_for("text:Conflict").unwrap();
    ui.app.answer_dialogs_myself();
    ui.press("id:mark-resolved");
    ui.answer_dialog("Cancel");
    assert_eq!(ui.ws(|ws| ws.repos.with_untracked(|r| r[0].conflicts())), 1);

    // Theirs wins; the editor follows the file.
    ui.press("id:resolve-menu");
    ui.press("text:Use Theirs (feature)");
    ui.until("the conflict is resolved", |ws| {
        ws.repos.with(|r| r[0].conflicts() == 0)
    });
    ui.until("the editor follows", |ws| {
        ws.editor_value().replace("\r\n", "\n") == "ONE\ntwo\n"
    });
    ui.app.wait_for("text:Ready to commit").unwrap();
    ui.press("text:Commit Merge");
    ui.until("the merge is committed", |ws| {
        ws.repos.with(|r| r[0].operation.is_none())
    });
    assert_eq!(ui.error(), None);
    let parents = git::run(&root, &["rev-list", "--parents", "-n1", "HEAD"]).unwrap();
    assert_eq!(parents.split_whitespace().count(), 3, "a merge commit");
    assert_eq!(ui.app.screen().count("id:operation-pill").unwrap(), 0);

    // Merged already: nothing to do, and said so.
    ui.ws(|ws| ws.merge_into_current(ws.active().unwrap().path, "feature".into()));
    ui.until("it says so", |ws| {
        ws.toasts
            .messages()
            .iter()
            .any(|m| m == "main is already up to date with feature")
    });
}

#[test]
fn a_merge_in_progress_aborts_after_asking() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    conflicting_branches(&root);
    let mut ui = open(&root);
    ui.ws(|ws| ws.merge_into_current(ws.active().unwrap().path, "feature".into()));
    ui.until("the merge stops", |ws| {
        ws.repos.with(|r| r[0].operation.is_some())
    });
    assert_eq!(operation(&mut ui), Some(git::merge::Operation::Merge));
    ui.app.answer_dialogs_myself();
    ui.press("id:abort-operation");
    ui.answer_dialog("Abort Merge");
    ui.until("the merge is gone", |ws| {
        ws.repos.with(|r| r[0].operation.is_none())
    });
    assert_eq!(read(&root, "a.txt").replace("\r\n", "\n"), "uno\ntwo\n");
    assert_eq!(ui.ws(|ws| ws.commit_message.get_untracked()), "");
    assert!(ui.entries().is_empty());
}

/// How many rows of the Changes list show each of `names`, unstaged.
fn unstaged_rows(ui: &mut Ui, names: &[&str]) -> Vec<usize> {
    ui.app.idle(Duration::from_millis(100)).ok();
    names
        .iter()
        .map(|name| {
            ui.app
                .screen()
                .count(&format!("id:change-u-{name}"))
                .unwrap()
        })
        .collect()
}

#[test]
fn change_rows_follow_files_coming_and_going() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        write(&root, name, "one\n");
    }
    commit_all(&root, "init");
    for name in ["b.txt", "c.txt", "d.txt"] {
        write(&root, name, "two\n");
    }
    let mut ui = open(&root);
    ui.app.wait_for("id:change-u-d.txt").unwrap();
    let names = ["a.txt", "b.txt", "c.txt", "d.txt"];

    // A file ahead of the others changes: each row moves down one.
    write(&root, "a.txt", "two\n");
    ui.ws(|ws| ws.refresh());
    ui.until("a.txt is in the status", |ws| {
        ws.repos.with(|repos| repos[0].status.entries.len() == 4)
    });
    assert_eq!(unstaged_rows(&mut ui, &names), [1, 1, 1, 1]);

    // One goes away: those after it move up.
    git::run(&root, &["checkout", "--", "b.txt"]).unwrap();
    ui.ws(|ws| ws.refresh());
    ui.until("b.txt is gone from the status", |ws| {
        ws.repos.with(|repos| repos[0].status.entries.len() == 3)
    });
    assert_eq!(unstaged_rows(&mut ui, &names), [1, 0, 1, 1]);

    // A file changing how it changed, in place, shows its new badge.
    std::fs::remove_file(root.join("c.txt")).unwrap();
    ui.ws(|ws| ws.refresh());
    ui.until("c.txt is deleted in the status", |ws| {
        ws.repos.with(|repos| {
            repos[0]
                .status
                .entries
                .iter()
                .any(|entry| entry.path == "c.txt" && entry.unstaged == Some(ChangeKind::Deleted))
        })
    });
    ui.app.idle(Duration::from_millis(100)).ok();
    assert!(
        ui.app
            .screen()
            .matches("id:change-u-c.txt >> text:D")
            .unwrap()
    );
}

#[test]
fn the_search_fold_button_follows_the_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.txt", "hello\n");
    write(&root, "b.txt", "hello\n");
    let mut ui = open(&root);
    ui.key("mod+f");
    ui.type_into("id:search-field", "hello");
    ui.until("the results come", |ws| {
        ws.search.results.with(|r| r.files.len() == 2)
    });
    // The header's button turns into its opposite once pressed.
    ui.press("label:Collapse All");
    ui.press("label:Expand All");
    // The files folded one at a time: the header offers to expand them all.
    ui.press("id:search-file-0");
    ui.press("id:search-file-1");
    ui.until("both files fold", |ws| {
        ws.search.collapsed.with(|c| c.len() == 2)
    });
    ui.app.wait_for("label:Expand All").unwrap();
}

// --- Worktrees -------------------------------------------------------------------

/// A repository in `app` under a temporary folder, with one commit: its
/// worktrees go beside it, `app.worktrees/…`, inside the same folder.
fn nested_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("app");
    std::fs::create_dir(&root).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.com"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git::run(&root, args).unwrap();
    }
    write(&root, "a.txt", "one\n");
    commit_all(&root, "first");
    (dir, root)
}

/// Makes the worktree `name` of `root` on a new branch of that name, with a
/// commit main lacks.
fn worktree_with_commit(root: &Path, name: &str) -> PathBuf {
    let folder = git::worktree::default_folder(root, name);
    let branch = git::worktree::NewBranch::Create {
        name: name.into(),
        start: None,
    };
    git::worktree::add(root, &folder, &branch).unwrap();
    write(&folder, "b.txt", "two\n");
    commit_all(&folder, "second");
    folder
}

fn branch_exists(root: &Path, name: &str) -> bool {
    !git::run(root, &["branch", "--list", name])
        .unwrap()
        .trim()
        .is_empty()
}

#[test]
fn a_new_worktree_opens_in_a_tab_of_its_own_and_the_bar_names_it() {
    let (_dir, root) = nested_repo();
    let mut ui = open(&root);
    // No worktrees but its own: the bar has no worktree button.
    assert_eq!(ui.app.screen().count("id:worktree-button").unwrap(), 0);
    ui.press("id:tab-worktrees");
    ui.app.wait_for("id:worktree-row-app").unwrap();
    ui.press("id:worktrees-new");
    ui.type_into("id:worktree-branch", "feature");
    // The folder follows the branch's name, beside the repository.
    ui.app.wait_for("text:Create Worktree").unwrap();
    ui.press("text:Create Worktree");
    let folder = root.parent().unwrap().join("app.worktrees/feature");
    let opened = folder.clone();
    let deadline = Instant::now() + PATIENCE;
    while ui.showing().as_deref() != Some(opened.as_path()) {
        assert!(Instant::now() < deadline, "the worktree never opened");
        std::thread::sleep(Duration::from_millis(20));
    }
    ui.until("the worktree loads", |ws| {
        !ws.loading.get() && ws.active().is_some_and(|repo| repo.worktrees.len() == 2)
    });
    assert_eq!(
        git::run(&folder, &["branch", "--show-current"])
            .unwrap()
            .trim(),
        "feature"
    );
    // Both tabs: the repository's and the worktree's.
    assert_eq!(ui.tabs(), [Some(root.clone()), Some(folder.clone())]);
    ui.app.wait_for("id:worktree-button").unwrap();

    // main is the other worktree's: picking it in the branch menu goes there.
    ui.key("shift+mod+b");
    ui.press("id:branch-item-main");
    let deadline = Instant::now() + PATIENCE;
    while ui.showing().as_deref() != Some(root.as_path()) {
        assert!(Instant::now() < deadline, "the main worktree never showed");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(ui.error(), None);
    assert_eq!(ui.tabs().len(), 2, "its tab was there already");
}

#[test]
fn the_worktrees_tab_measures_them_and_removes_one_with_its_branch() {
    let (_dir, root) = nested_repo();
    write(&root, ".gitignore", "target/\n");
    commit_all(&root, "ignore");
    let folder = worktree_with_commit(&root, "topic");
    write(&folder, "target/out.bin", &"x".repeat(300_000));
    let mut ui = open(&root);
    ui.press("id:tab-worktrees");
    ui.app.wait_for("id:worktree-row-topic").unwrap();
    let measured = folder.clone();
    ui.until("both are measured", move |ws| {
        ws.worktrees.info.with(|info| {
            info.get(&measured)
                .and_then(|info| info.usage.clone())
                .is_some_and(|usage| usage.ignored >= 300_000)
        }) && !ws.worktrees.measuring.get()
    });
    let counted = folder.clone();
    ui.until("topic is one commit ahead", move |ws| {
        ws.worktrees
            .info
            .with(|info| info.get(&counted).and_then(|info| info.ahead_behind) == Some((1, 0)))
    });
    ui.app.wait_for("id:worktrees-total").unwrap();

    ui.press("id:worktree-row-topic");
    ui.app.wait_for("text:Merge into main…").unwrap();
    ui.app.wait_for("text:1 COMMIT NOT IN MAIN").unwrap();
    ui.app.answer_dialogs_myself();
    ui.press("id:worktree-remove");
    ui.answer_dialog("Remove and Delete Branch");
    let gone = folder.clone();
    let deadline = Instant::now() + PATIENCE;
    while gone.exists() {
        assert!(Instant::now() < deadline, "the worktree was never removed");
        std::thread::sleep(Duration::from_millis(20));
    }
    ui.until("only the main worktree is left", |ws| {
        ws.active().is_some_and(|repo| repo.worktrees.is_empty())
    });
    // Its commit was not in main: the branch went all the same, as asked.
    assert!(!branch_exists(&root, "topic"));
    assert_eq!(ui.error(), None);
}

#[test]
fn a_worktree_merges_into_main_and_goes_away() {
    let (_dir, root) = nested_repo();
    let folder = worktree_with_commit(&root, "topic");
    let mut ui = open(&folder);
    ui.app.wait_for("id:worktree-button").unwrap();
    ui.press("id:tab-worktrees");
    ui.app.answer_dialogs_myself();
    ui.press("id:worktree-merge");
    ui.answer_dialog("Merge and Remove Worktree");
    ui.answer_dialog("Remove and Delete Branch");
    let deadline = Instant::now() + PATIENCE;
    while folder.exists() || ui.showing().as_deref() != Some(root.as_path()) {
        assert!(Instant::now() < deadline, "the worktree never went");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(read(&root, "b.txt"), "two\n", "main has its commit");
    assert!(!branch_exists(&root, "topic"));
    assert_eq!(ui.tabs(), [Some(root.clone())]);
}

// --- Machines --------------------------------------------------------------

/// A project `app` with one commit, and a copy of it cloned into
/// `<dir>/elsewhere/app`, as another machine would have it: the machine
/// the ssh shim reaches (this one) finds it there.
#[cfg(unix)]
fn machine_and_copy() -> (tempfile::TempDir, PathBuf, PathBuf, crate::machine::Machine) {
    let (dir, root) = nested_repo();
    let elsewhere = dir.path().canonicalize().unwrap().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let copy = elsewhere.join("app");
    let cloned = std::process::Command::new("git")
        .args(["clone", "-q"])
        .arg(&root)
        .arg(&copy)
        .status()
        .unwrap();
    assert!(cloned.success());
    for args in [
        &["config", "user.name", "Other"][..],
        &["config", "user.email", "other@example.com"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git::run(&copy, args).unwrap();
    }
    let machine = crate::machine::testing::machine(&[elsewhere.as_path()]);
    (dir, root, copy, machine)
}

/// Opens `project` with `machines` added already.
#[cfg(unix)]
fn open_with_machines(project: &Path, machines: Vec<crate::machine::Machine>) -> Ui {
    let config = tempfile::tempdir().unwrap();
    let store = Store {
        machines,
        ..Store::default()
    };
    store.save(&config.path().join("projects.json")).unwrap();
    let mut ui = start(Some(project), config, None);
    ui.until("the project loads", |ws| !ws.loading.get_untracked());
    ui
}

/// What the window knows of machine `id`'s copy of the selected repository.
#[cfg(unix)]
fn known_of(ui: &mut Ui, id: &str) -> super::machines::Known {
    let id = id.to_string();
    ui.ws(move |ws| {
        let repo = ws.active().unwrap().path;
        untracked(|| super::machines::known(ws, &repo, &id))
    })
}

#[cfg(unix)]
fn head(repo: &Path) -> String {
    git::run(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string()
}

#[cfg(unix)]
#[test]
fn the_machines_tab_shows_a_copys_commits_and_changes_and_pulls_them() {
    let (_dir, root, copy, machine) = machine_and_copy();
    write(&copy, "b.txt", "two\n");
    commit_all(&copy, "second");
    write(&copy, "c.txt", "three\n");
    commit_all(&copy, "third");
    write(&copy, "a.txt", "one\nchanged there\n");
    write(&copy, "new.txt", "untracked\n");
    let id = machine.id.clone();
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    ui.app.wait_for(&format!("id:machine-row-{id}")).unwrap();
    let counted = id.clone();
    ui.until("its two commits are counted", move |ws| {
        let repo = ws.active().unwrap().path;
        super::machines::known(ws, &repo, &counted).incoming() == 2
    });
    ui.app
        .wait_for(&format!("id:machine-incoming-{id}"))
        .unwrap();
    // The bar sums it up too.
    ui.app.wait_for("id:machines-incoming").unwrap();
    let known = known_of(&mut ui, &id);
    assert_eq!(known.branch().as_deref(), Some("main"));
    assert_eq!(known.changes().len(), 2);
    assert_eq!(
        known
            .theirs
            .iter()
            .map(|c| c.subject.as_str())
            .collect::<Vec<_>>(),
        ["third", "second"]
    );

    // An uncommitted file's diff, read from the machine, over the page.
    ui.press("id:machine-change-a.txt");
    ui.until("its diff is read", |ws| {
        matches!(ws.machines.inspect_diff.get(), Some(Ok(patch)) if patch.contains("+changed there"))
    });
    ui.app.wait_for("id:machine-inspector").unwrap();
    ui.press("id:machine-back");
    ui.app
        .wait_for_gone("id:machine-inspector", PATIENCE)
        .unwrap();
    ui.press("id:machine-change-new.txt");
    ui.until("the untracked file shows as added", |ws| {
        matches!(ws.machines.inspect_diff.get(), Some(Ok(patch)) if patch.contains("+untracked"))
    });
    ui.press("id:machine-back");

    // A commit of theirs, with its file, and Esc back to the page.
    let third = known.theirs[0].short_hash.clone();
    ui.press(&format!("id:machine-commit-{third}"));
    ui.until(
        "the commit's diff is read",
        |ws| matches!(ws.machines.inspect_diff.get(), Some(Ok(patch)) if patch.contains("+three")),
    );
    ui.key("escape");
    ui.until("Esc goes back", |ws| ws.machines.inspect.get().is_none());
    ui.app.wait_for("id:machine-pull").unwrap();

    // Pulling fast-forwards this branch to theirs.
    // A read still running would draw the button again under the press.
    ui.until("no machine is being read", |ws| {
        ws.machines.probing.with(|probing| probing.is_empty())
    });
    ui.press("id:machine-pull");
    let (here, there) = (root.clone(), copy.clone());
    let deadline = Instant::now() + PATIENCE;
    while head(&here) != head(&there) {
        assert!(Instant::now() < deadline, "the pull never landed");
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = id.clone();
    ui.until("nothing is left to pull", move |ws| {
        let repo = ws.active().unwrap().path;
        let known = super::machines::known(ws, &repo, &after);
        known.apart.is_some_and(|apart| apart.theirs == 0) && ws.sync_state(&repo).is_none()
    });
    assert_eq!(ui.error(), None);
    // Their uncommitted change stayed theirs.
    assert_eq!(read(&root, "a.txt"), "one\n");
}

#[cfg(unix)]
#[test]
fn a_pull_from_a_machine_that_moved_on_too_asks_before_merging() {
    let (_dir, root, copy, machine) = machine_and_copy();
    write(&copy, "b.txt", "theirs\n");
    commit_all(&copy, "on the machine");
    write(&root, "c.txt", "ours\n");
    commit_all(&root, "here");
    let id = machine.id.clone();
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    let counted = id.clone();
    ui.until("both sides are counted", move |ws| {
        let repo = ws.active().unwrap().path;
        super::machines::known(ws, &repo, &counted).apart
            == Some(super::machines::Apart {
                theirs: 1,
                ours: 1,
                stale: false,
            })
    });
    ui.app.answer_dialogs_myself();
    // A read still running would draw the button again under the press.
    ui.until("no machine is being read", |ws| {
        ws.machines.probing.with(|probing| probing.is_empty())
    });
    ui.press("id:machine-pull");
    ui.answer_dialog("Merge into main");
    let deadline = Instant::now() + PATIENCE;
    while git::run(&root, &["log", "-1", "--format=%s"])
        .unwrap()
        .trim()
        != "Merge branch 'main' of Shim"
    {
        assert!(Instant::now() < deadline, "the merge never happened");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(read(&root, "b.txt"), "theirs\n");
    assert_eq!(read(&root, "c.txt"), "ours\n");
}

#[cfg(unix)]
#[test]
fn an_offline_machine_is_shown_calmly() {
    let (_dir, root) = nested_repo();
    crate::machine::testing::install_shim();
    let machine = crate::machine::Machine::new("Laptop", "offline-laptop", &[]);
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    ui.until("it is offline", |ws| {
        matches!(
            ws.machines.reach.get().get("laptop"),
            Some(super::machines::Reach::Offline)
        )
    });
    ui.app.wait_for("text:Laptop is offline").unwrap();
    ui.app.wait_for("id:machine-retry").unwrap();
    // Not an error, and nothing to pull from it.
    assert_eq!(ui.error(), None);
    assert!(!ui.app.screen().enabled("id:machine-pull").unwrap());
}

#[cfg(unix)]
#[test]
fn the_bar_shows_machines_only_once_one_is_added() {
    let (_dir, root, _copy, machine) = machine_and_copy();
    let mut ui = open(&root);
    ui.app.wait_for("id:branch-button").unwrap();
    assert!(!ui.app.shows("id:machines-button"));
    // No machine yet: the tab is where one is added.
    ui.press("id:tab-machines");
    ui.app.wait_for("id:machines-setup").unwrap();
    ui.shell(move |shell| shell.update_store(|store| store.machines.push(machine)));
    ui.app.wait_for("id:machines-button").unwrap();
    ui.app.wait_for_gone("id:machines-setup", PATIENCE).unwrap();
    ui.app.wait_for("id:machine-row-shim").unwrap();
    ui.press("id:machines-button");
    ui.app.wait_for("id:machine-menu-shim").unwrap();
}

/// Waits until session `key`'s terminal shows `wanted`.
#[cfg(unix)]
fn until_terminal_shows(ui: &mut Ui, key: super::terminal_view::SessionKey, wanted: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let of = key.clone();
        let shown = ui.ws(move |ws| super::terminal_view::text_of(ws, &of));
        if shown.contains(wanted) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{wanted} never showed in {key:?}: {shown}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn a_terminal_on_a_machine_opens_beside_the_one_here() {
    use super::terminal_view::SessionKey;
    let (_dir, root, copy, machine) = machine_and_copy();
    let mut ui = open_with_machines(&root, vec![machine]);
    // The shell here first, once it runs: what is typed before is lost.
    ui.press("label:Terminal");
    ui.until("the shell here runs", |ws| {
        ws.terminal.running(&SessionKey::LOCAL)
    });
    ui.type_into("label:Terminal input", "echo here$((1+1))");
    ui.key("enter");
    until_terminal_shows(&mut ui, SessionKey::LOCAL, "here2");

    // Once the machine's copy is found, its terminal opens in it.
    ui.press("id:tab-machines");
    ui.until("the copy is found", |ws| {
        let repo = ws.active().unwrap().path;
        super::machines::known(ws, &repo, "shim").copy.is_some()
    });
    ui.press("id:machine-terminal");
    ui.app.wait_for("id:terminal-tab-shim").unwrap();
    assert_eq!(
        ui.ws(|ws| ws.terminal.shown.get_untracked()),
        SessionKey::on("shim")
    );
    let remote = SessionKey::on("shim");
    let running = remote.clone();
    ui.until("its session runs", move |ws| ws.terminal.running(&running));
    // In the copy's folder: said in a few letters, where a long path could
    // wrap.
    ui.type_into(
        "label:Terminal input on Shim",
        &format!(
            "test \"$(pwd -P)\" = '{}' && echo in-$((2+3))-copy",
            copy.display()
        ),
    );
    ui.key("enter");
    until_terminal_shows(&mut ui, remote.clone(), "in-5-copy");
    ui.type_into("label:Terminal input on Shim", "echo there$((2+3))");
    ui.key("enter");
    until_terminal_shows(&mut ui, remote.clone(), "there5");
    // The shell here kept running, with what it showed.
    assert!(ui.ws(|ws| ws.terminal.running(&SessionKey::LOCAL)));
    until_terminal_shows(&mut ui, SessionKey::LOCAL, "here2");

    // Opened again, the machine's session is the same one.
    ui.press("id:terminal-tab-local");
    assert_eq!(
        ui.ws(|ws| ws.terminal.shown.get_untracked()),
        SessionKey::LOCAL
    );
    ui.press("id:machine-terminal");
    assert_eq!(ui.ws(|ws| ws.terminal.on_machine(Some("shim")).len()), 1);
    assert_eq!(
        ui.ws(|ws| ws.terminal.shown.get_untracked()),
        remote.clone()
    );
    until_terminal_shows(&mut ui, remote.clone(), "there5");

    // Its ssh exiting says so, with a way to start it again.
    ui.type_into("label:Terminal input on Shim", "exit");
    ui.key("enter");
    ui.app.wait_for("id:terminal-ended").unwrap();
    let ended = remote.clone();
    assert!(!ui.ws(move |ws| ws.terminal.running(&ended)));
    ui.press("id:terminal-restart-shim");
    let restarted = remote.clone();
    ui.until("the session runs again", move |ws| {
        ws.terminal.running(&restarted)
    });

    // Closing it hangs it up, and the shell here shows again.
    ui.press("id:terminal-close-shim");
    ui.app
        .wait_for_gone("id:terminal-tab-shim", PATIENCE)
        .unwrap();
    assert_eq!(
        ui.ws(|ws| ws.terminal.shown.get_untracked()),
        SessionKey::LOCAL
    );
    assert!(ui.ws(|ws| ws.terminal.on_machine(Some("shim")).is_empty()));
    assert!(ui.ws(|ws| ws.terminal.running(&SessionKey::LOCAL)));
    // The shell here ending offers to start it again, as before.
    ui.type_into("label:Terminal input", "exit");
    ui.key("enter");
    ui.press("id:terminal-restart");
    ui.until("the shell here runs again", |ws| {
        ws.terminal.running(&SessionKey::LOCAL)
    });

    // Switching to the machine in the top bar and opening its terminal works too.
    ui.press("id:machines-button");
    ui.press("id:machine-menu-shim");
    ui.until("switched to shim", |ws| {
        ws.active_machine.get_untracked().as_deref() == Some("shim")
    });
    ui.press("id:machines-button");
    ui.press("id:machine-menu-terminal-shim");
    ui.app.wait_for("id:terminal-tab-shim").unwrap();
}

#[cfg(unix)]
#[test]
fn more_terminals_open_here_beside_the_first() {
    use super::terminal_view::SessionKey;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut ui = open(&root);
    ui.press("label:Terminal");
    ui.until("the shell here runs", |ws| {
        ws.terminal.running(&SessionKey::LOCAL)
    });
    ui.type_into("label:Terminal input", "echo one$((0+1))");
    ui.key("enter");
    until_terminal_shows(&mut ui, SessionKey::LOCAL, "one1");
    // The first has no ×: it is always there.
    assert!(!ui.app.shows("id:terminal-close-local"));

    // No machine added: + opens another shell here at once.
    ui.press("id:terminal-new");
    ui.app.wait_for("id:terminal-tab-local-2").unwrap();
    let second = SessionKey::LOCAL.nth(2);
    assert_eq!(ui.ws(|ws| ws.terminal.shown.get_untracked()), second);
    let running = second.clone();
    ui.until("the second shell runs", move |ws| {
        ws.terminal.running(&running)
    });
    ui.type_into("label:Terminal input 2", "echo two$((1+1))");
    ui.key("enter");
    until_terminal_shows(&mut ui, second.clone(), "two2");
    // Each its own: what the second ran isn't in the first.
    let first = ui.ws(|ws| super::terminal_view::text_of(ws, &SessionKey::LOCAL));
    assert!(!first.contains("two2"), "{first}");
    assert!(ui.ws(|ws| ws.terminal.running(&SessionKey::LOCAL)));

    // The keys open a third.
    ui.shell(|shell| super::shortcuts::Command::NewTerminal.run(shell));
    ui.app.wait_for("id:terminal-tab-local-3").unwrap();
    assert_eq!(
        ui.ws(|ws| ws.terminal.shown.get_untracked()),
        SessionKey::LOCAL.nth(3)
    );

    // Closing the one shown shows the tab before it.
    ui.press("id:terminal-close-local-3");
    ui.app
        .wait_for_gone("id:terminal-tab-local-3", PATIENCE)
        .unwrap();
    assert_eq!(ui.ws(|ws| ws.terminal.shown.get_untracked()), second);
    ui.press("id:terminal-close-local-2");
    ui.app
        .wait_for_gone("id:terminal-tab-local-2", PATIENCE)
        .unwrap();
    assert_eq!(
        ui.ws(|ws| ws.terminal.shown.get_untracked()),
        SessionKey::LOCAL
    );
    until_terminal_shows(&mut ui, SessionKey::LOCAL, "one1");
    // A new one takes the lowest number free.
    ui.press("id:terminal-new");
    ui.app.wait_for("id:terminal-tab-local-2").unwrap();
}

#[cfg(unix)]
#[test]
fn more_terminals_open_on_a_machine_from_the_plus_menu() {
    use super::terminal_view::SessionKey;
    let (_dir, root, copy, machine) = machine_and_copy();
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("label:Terminal");
    ui.until("the shell here runs", |ws| {
        ws.terminal.running(&SessionKey::LOCAL)
    });
    ui.press("id:tab-machines");
    ui.until("the copy is found", |ws| {
        let repo = ws.active().unwrap().path;
        super::machines::known(ws, &repo, "shim").copy.is_some()
    });

    // With a machine added, + asks where.
    ui.press("id:terminal-new");
    ui.app.wait_for("id:terminal-new-local").unwrap();
    ui.press("id:terminal-new-shim");
    ui.app.wait_for("id:terminal-tab-shim").unwrap();
    ui.press("id:terminal-new");
    ui.press("id:terminal-new-shim");
    ui.app.wait_for("id:terminal-tab-shim-2").unwrap();
    let second = SessionKey::on("shim").nth(2);
    assert_eq!(ui.ws(|ws| ws.terminal.shown.get_untracked()), second);
    let running = second.clone();
    ui.until("the second ssh runs", move |ws| {
        ws.terminal.running(&running)
    });
    // In the copy too.
    ui.type_into(
        "label:Terminal input on Shim 2",
        &format!(
            "test \"$(pwd -P)\" = '{}' && echo in-$((2+3))-copy",
            copy.display()
        ),
    );
    ui.key("enter");
    until_terminal_shows(&mut ui, second.clone(), "in-5-copy");
    assert!(ui.ws(|ws| ws.terminal.running(&SessionKey::on("shim"))));

    // Opening the machine's terminal from the Machines tab shows the one
    // shown, not a third.
    ui.press("id:machine-terminal");
    assert_eq!(ui.ws(|ws| ws.terminal.on_machine(Some("shim")).len()), 2);
    assert_eq!(ui.ws(|ws| ws.terminal.shown.get_untracked()), second);

    // And + adds one more here as well.
    ui.press("id:terminal-new");
    ui.press("id:terminal-new-local");
    ui.app.wait_for("id:terminal-tab-local-2").unwrap();

    // Closing the machine's sessions, as removing it does, closes them all.
    ui.ws(|ws| super::terminal_view::close_on_machine(ws, "shim"));
    ui.app
        .wait_for_gone("id:terminal-tab-shim-2", PATIENCE)
        .unwrap();
    assert!(ui.ws(|ws| ws.terminal.on_machine(Some("shim")).is_empty()));
    assert!(ui.ws(|ws| ws.terminal.running(&SessionKey::LOCAL.nth(2))));
}

#[cfg(unix)]
#[test]
fn a_machine_that_refuses_the_key_offers_ssh_in_a_terminal() {
    let (_dir, root) = nested_repo();
    crate::machine::testing::install_shim();
    let mut machine = crate::machine::Machine::new("Box", "denied-box", &[]);
    // Connected before, so the refusal comes from reading the copy.
    machine.git = Some("/usr/bin/git".into());
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    ui.app.wait_for("id:machine-open-ssh").unwrap();
    // Not offline: a terminal is how the user fixes it.
    assert!(ui.app.screen().enabled("id:machine-terminal").unwrap());
    ui.press("id:machine-open-ssh");
    ui.app.wait_for("id:terminal-tab-box").unwrap();
    // The shim refuses again, as ssh would without the password.
    ui.app.wait_for("id:terminal-ended").unwrap();
    until_terminal_shows(
        &mut ui,
        super::terminal_view::SessionKey::on("box"),
        "Permission denied",
    );
}

#[cfg(unix)]
#[test]
fn a_machine_that_refuses_the_key_sets_up_access_in_a_dialog() {
    let (_dir, root) = nested_repo();
    crate::machine::testing::install_shim();
    let mut machine = crate::machine::Machine::new("Box", "denied-box", &[]);
    machine.git = Some("/usr/bin/git".into());
    // A Unix machine that gets in, to go through; a Windows one can't be.
    let mut linux = crate::machine::Machine::new("Linux", "linux-box", &[machine.clone()]);
    linux.os = Some(crate::machine::RemoteOs::Unix);
    let mut windows = crate::machine::Machine::new("Windows", "win-box", &[machine.clone()]);
    windows.os = Some(crate::machine::RemoteOs::Windows);
    let mut ui = open_with_machines(&root, vec![machine, linux, windows]);
    ui.press("id:tab-machines");
    ui.press("id:machine-set-up-access");
    ui.app.wait_for("text:Set Up Access to Box").unwrap();
    ui.app.wait_for("id:machine-password").unwrap();
    assert!(
        ui.app
            .screen()
            .matches("role:button[Through Linux]")
            .unwrap()
    );
    assert!(
        !ui.app
            .screen()
            .matches("role:button[Through Windows]")
            .unwrap()
    );
    assert!(!ui.app.screen().matches("role:button[Through Box]").unwrap());
    // Nothing to sign in with yet.
    ui.press("id:machine-set-up-key");
    ui.app.wait_for("text:Type its password first.").unwrap();
}

#[cfg(unix)]
#[test]
fn a_new_host_key_is_shown_to_trust_and_a_changed_one_is_not() {
    let (_dir, root) = nested_repo();
    crate::machine::testing::install_shim();
    let mut ui = open(&root);
    ui.ws(|ws| super::machines::add_machine(ws, String::new(), "unknown-box".into()));
    ui.press("role:button[Connect and Add]");
    ui.app
        .wait_for("text:First connection to unknown-box")
        .unwrap();
    ui.app
        .wait_for("text:SHA256:ClR3/ysziNdI4YCLfySKgvbXNVyN3px94QVm8KScc4g")
        .unwrap();
    assert!(ui.app.screen().matches("id:machine-trust-host").unwrap());
    // A key that changed is warned of, never offered.
    ui.ws(|ws| super::machines::add_machine(ws, String::new(), "changed-box".into()));
    ui.press("role:button[Connect and Add]");
    ui.app
        .wait_for("text:changed-box's host key changed")
        .unwrap();
    assert!(!ui.app.screen().matches("id:machine-trust-host").unwrap());
}

#[cfg(unix)]
#[test]
fn an_offline_machine_has_no_terminal() {
    let (_dir, root) = nested_repo();
    crate::machine::testing::install_shim();
    let machine = crate::machine::Machine::new("Laptop", "offline-laptop", &[]);
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    ui.app.wait_for("text:Laptop is offline").unwrap();
    ui.app.wait_for("id:machine-terminal").unwrap();
    assert!(!ui.app.screen().enabled("id:machine-terminal").unwrap());
}

#[cfg(unix)]
#[test]
fn a_new_tab_badge_shows_what_a_machine_has_waiting_and_opens_it() {
    let (_dir, root, copy, machine) = machine_and_copy();
    write(&copy, "b.txt", "two\n");
    commit_all(&copy, "second");
    write(&copy, "c.txt", "three\n");
    commit_all(&copy, "third");
    write(&copy, "a.txt", "changed there\n");
    let mut ui = open_with_machines(&root, vec![machine.clone()]);
    ui.press("id:tab-machines");
    ui.until("its commits are counted", |ws| {
        let repo = ws.active().unwrap().path;
        super::machines::known(ws, &repo, "shim").incoming() == 2
    });
    // What was read is kept for the New Tab page.
    let waiting = Store::load(&ui.store).machine_waiting["shim"][&root];
    assert_eq!((waiting.incoming, waiting.changed), (2, 1));
    ui.shell(|shell| shell.new_tab());
    ui.app.wait_for("id:project-waiting-app").unwrap();
    ui.app.wait_for("text:Shim ↓2 · 1 changed").unwrap();

    // After a restart, with no tab open: it shows from the store alone,
    // and pressing it opens the project on its Machines tab.
    let config = tempfile::tempdir().unwrap();
    let mut store = Store::load(&ui.store);
    store.open_tabs.clear();
    store.last_project = None;
    store.save(&config.path().join("projects.json")).unwrap();
    drop(ui);
    let mut ui = start(None, config, None);
    assert_eq!(ui.tabs(), [None]);
    ui.press("id:project-waiting-app");
    ui.until("the project loads", |ws| !ws.loading.get_untracked());
    assert_eq!(ui.tabs(), [Some(root.clone())]);
    assert_eq!(ui.ws(|ws| ws.tab.get_untracked()), Tab::Machines);
    assert_eq!(
        ui.ws(|ws| ws.machines.picked.get_untracked()),
        Some("shim".to_string())
    );
    ui.app.wait_for("id:machine-row-shim").unwrap();
    // The repository selected before it was read is read once it is, not
    // at the next tick of the slow timer.
    ui.until("the machine is read", |ws| {
        let repo = ws.active().unwrap().path;
        super::machines::known(ws, &repo, "shim").read_at.is_some()
    });
}

#[cfg(unix)]
#[test]
fn counts_follow_commits_here_without_asking_the_machine() {
    let (_dir, root, copy, machine) = machine_and_copy();
    write(&copy, "b.txt", "two\n");
    commit_all(&copy, "second");
    let id = machine.id.clone();
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    let counted = id.clone();
    ui.until("its commit is counted", move |ws| {
        let repo = ws.active().unwrap().path;
        super::machines::known(ws, &repo, &counted).incoming() == 1
    });
    ui.until("no machine is being read", |ws| {
        ws.machines.probing.with(|probing| probing.is_empty())
    });
    // The machine goes offline; its commit is taken up here all the same
    // (fetched already), as a pull from elsewhere would.
    let gone = id.clone();
    ui.shell(move |shell| {
        shell.update_store(|store| {
            store.machine_mut(&gone).unwrap().target = "offline-shim".into();
        })
    });
    git::run(&root, &["merge", "--ff-only", "-q", &head(&copy)]).unwrap();
    ui.ws(|ws| ws.refresh());
    let after = id.clone();
    ui.until("nothing is counted as waiting any more", move |ws| {
        let repo = ws.active().unwrap().path;
        let known = super::machines::known(ws, &repo, &after);
        known.incoming() == 0 && known.theirs.is_empty()
    });
    let store = Store::load(&ui.store);
    assert!(!store.machine_waiting.contains_key(&id), "{store:?}");
}

#[cfg(unix)]
#[test]
fn a_copy_gone_has_nothing_to_pull() {
    let (dir, root, copy, machine) = machine_and_copy();
    write(&copy, "b.txt", "two\n");
    commit_all(&copy, "second");
    let id = machine.id.clone();
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    let counted = id.clone();
    ui.until("its commit is counted", move |ws| {
        let repo = ws.active().unwrap().path;
        super::machines::known(ws, &repo, &counted).incoming() == 1
    });
    ui.until("no machine is being read", |ws| {
        ws.machines.probing.with(|probing| probing.is_empty())
    });
    std::fs::rename(&copy, dir.path().join("moved-away")).unwrap();
    let asked = id.clone();
    ui.ws(move |ws| super::machines::probe_machine(ws, &asked, super::machines::How::FORCED));
    let after = id.clone();
    ui.until("the copy is gone", move |ws| {
        let repo = ws.active().unwrap().path;
        super::machines::known(ws, &repo, &after).copy_gone()
    });
    let known = known_of(&mut ui, &id);
    assert_eq!(known.incoming(), 0);
    assert!(known.status.is_none() && known.theirs.is_empty());
    ui.app.wait_for("id:machine-pull").unwrap();
    assert!(!ui.app.screen().enabled("id:machine-pull").unwrap());
}

#[cfg(unix)]
#[test]
fn a_machine_removed_while_it_is_read_leaves_nothing_behind() {
    let (_dir, root, copy, machine) = machine_and_copy();
    write(&copy, "b.txt", "two\n");
    commit_all(&copy, "second");
    // Each call takes a second: the read is still running when it goes.
    let machine = crate::machine::Machine {
        target: "slow-shim".into(),
        ..machine
    };
    let id = machine.id.clone();
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    ui.until("it is being read", |ws| {
        ws.machines.probing.with(|probing| !probing.is_empty())
    });
    let gone = id.clone();
    ui.shell(move |shell| shell.update_store(|store| store.remove_machine(&gone)));
    ui.until("the read is over", |ws| {
        ws.machines.probing.with(|probing| probing.is_empty())
    });
    let store = Store::load(&ui.store);
    assert!(!store.machine_repos.contains_key(&id), "{store:?}");
    assert!(!store.machine_seen.contains_key(&id), "{store:?}");
    let left = ui.ws(|ws| ws.machines.known.with_untracked(|known| known.len()));
    assert_eq!(left, 0);
    let refs = git::run(
        &root,
        &["for-each-ref", "--format=%(refname)", "refs/machines/"],
    )
    .unwrap();
    assert_eq!(refs.trim(), "");
}

#[cfg(unix)]
#[test]
fn a_machine_is_added_with_its_user_apart_from_its_host() {
    let (_dir, root, copy, _machine) = machine_and_copy();
    let mut ui = open(&root);
    // A suggestion's destination fills both fields.
    ui.ws(|ws| super::machines::add_machine(ws, String::new(), "refused@box".into()));
    ui.app.wait_for("id:machine-user").unwrap();
    ui.type_into(
        "id:machine-roots",
        &copy.parent().unwrap().display().to_string(),
    );
    ui.press("role:button[Connect and Add]");
    // Turned away for its user: said so, not that the machine is offline,
    // and a password offered to put the key there.
    ui.app
        .wait_for("text:/^box didn't accept your ssh key for “refused”/")
        .unwrap();
    ui.app.wait_for("id:machine-password").unwrap();
    assert!(ui.shell(|shell| shell.machines.with_untracked(Vec::is_empty)));
    // The password takes the keyboard as it shows; then, with the right
    // user, the machine is added.
    std::thread::sleep(Duration::from_millis(150));
    ui.type_into("id:machine-user", "");
    ui.key("cmd+a");
    ui.type_into("id:machine-user", "me");
    ui.press("role:button[Connect and Add]");
    ui.until("the machine is added", |ws| {
        ws.shell.machines.with(|all| all.len() == 1)
    });
    let target = ui.shell(|shell| shell.machines.with_untracked(|all| all[0].target.clone()));
    assert_eq!(target, "me@box");
}

#[cfg(unix)]
#[test]
fn switching_machine_in_the_top_bar_browses_and_commits_on_remote() {
    let (_dir, root, copy, machine) = machine_and_copy();
    write(&root, "local-only.txt", "local change\n");
    git::run(&copy, &["switch", "-q", "-c", "remote-branch"]).unwrap();
    write(&copy, "remote-only.txt", "remote change\n");
    write(&copy, "a.txt", "before edit\n");
    commit_all(&copy, "remote setup");
    write(&copy, "remote-dirty.txt", "dirty on remote\n");

    let mut ui = open_with_machines(&root, vec![machine]);
    // Local changes show before switching.
    ui.app.wait_for("id:change-u-local-only.txt").unwrap();

    // Switch to Shim from the top bar.
    ui.press("id:machines-button");
    ui.press("id:machine-menu-shim");
    ui.until("remote repo loaded", |ws| {
        ws.active()
            .is_some_and(|repo| repo.status.branch.as_deref() == Some("remote-branch"))
    });
    // Changes pane shows only Shim's working tree.
    ui.app.wait_for("id:change-u-remote-dirty.txt").unwrap();
    assert!(!ui.app.screen().shows("id:change-u-local-only.txt"));

    // Stage and commit on Shim directly.
    ui.press("text:Stage All");
    ui.until("remote file staged", |ws| {
        ws.active().is_some_and(|repo| {
            repo.status
                .entries
                .iter()
                .any(|e| e.path == "remote-dirty.txt" && e.staged.is_some())
        })
    });
    ui.type_into("id:commit-message", "Committed from remote view");
    ui.ws(|ws| ws.commit());
    ui.until("remote commit finished", |ws| {
        ws.active()
            .is_some_and(|repo| repo.status.entries.is_empty())
    });
    // Commit landed on Shim's copy, not on local root.
    assert_eq!(last_subject(&copy), "Committed from remote view");
    assert_ne!(last_subject(&root), "Committed from remote view");

    // History shows Shim's commits.
    ui.press("id:tab-history");
    ui.until("remote history loaded", |ws| {
        ws.history.with(|h| {
            h.first()
                .is_some_and(|c| c.subject == "Committed from remote view")
        })
    });

    // Files pane lists and edits Shim's files remotely.
    ui.press("id:tab-files");
    ui.app.wait_for("id:tree-a.txt").unwrap();
    ui.press("id:tree-a.txt");
    ui.until("remote file opened in editor", |ws| {
        ws.editing
            .with(|e| e.as_ref().is_some_and(|e| e.saved == "before edit\n"))
    });
    ui.ws(|ws| ws.editor_changed(&SharedString::from("edited remotely\n")));
    ui.ws(|ws| ws.save());
    ui.until("remote file saved", |ws| {
        ws.editing.with(|e| {
            e.as_ref()
                .is_some_and(|e| !e.dirty && e.saved == "edited remotely\n")
        })
    });
    assert_eq!(
        std::fs::read_to_string(copy.join("a.txt")).unwrap(),
        "edited remotely\n"
    );
    assert_ne!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "edited remotely\n"
    );

    // Return to This Machine via the top-bar machine switcher.
    ui.press("id:machines-button");
    ui.press("id:machine-menu-local");
    ui.until("returned to This Machine", |ws| {
        ws.active_machine.get_untracked().is_none()
    });
    ui.press("id:tab-changes");
    ui.app.wait_for("id:change-u-local-only.txt").unwrap();
}

#[cfg(unix)]
#[test]
fn remote_search_and_worktree_switch_stay_on_the_remote_machine() {
    let (_dir, root, copy, machine) = machine_and_copy();
    write(&copy, "findme.txt", "unique_remote_token\n");
    commit_all(&copy, "add remote token");
    let wt = copy.parent().unwrap().join("app-wt");
    git::run(
        &copy,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-remote",
            wt.to_str().unwrap(),
        ],
    )
    .unwrap();
    write(&wt, "wt-only.txt", "inside worktree\n");

    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:machines-button");
    ui.press("id:machine-menu-shim");
    ui.until("remote repo with worktree loaded", |ws| {
        ws.active().is_some_and(|repo| repo.worktrees.len() == 2)
    });

    // Search finds content on Shim (not local).
    ui.press("id:tab-search");
    ui.type_into("id:search-field", "unique_remote_token");
    ui.until("remote search found token", |ws| {
        ws.search
            .results
            .with(|r| r.files.iter().any(|g| g.rel == "findme.txt"))
    });

    // Switch remote worktree in-place from the top bar worktree dropdown.
    ui.press("id:worktree-button");
    ui.press("id:worktree-item-app-wt");
    ui.until("switched to remote worktree", |ws| {
        ws.active()
            .is_some_and(|repo| repo.status.branch.as_deref() == Some("wt-remote"))
    });
    assert_eq!(
        ui.ws(|ws| ws.active_machine.get_untracked()).as_deref(),
        Some("shim")
    );
    ui.press("id:tab-changes");
    ui.app.wait_for("id:change-u-wt-only.txt").unwrap();
}

#[cfg(unix)]
#[test]
fn offline_machine_shows_recovery_banner_to_return_local() {
    let (_dir, root) = nested_repo();
    crate::machine::testing::install_shim();
    let machine = crate::machine::Machine::new("Down", "offline-box", &[]);
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:machines-button");
    ui.press("id:machine-menu-down");
    ui.app.wait_for("id:remote-banner").unwrap();
    ui.until("offline issue reported", |ws| {
        ws.remote_issue.with(Option::is_some)
    });
    ui.press("id:remote-banner-local");
    ui.app.wait_for_gone("id:remote-banner", PATIENCE).unwrap();
    assert_eq!(ui.ws(|ws| ws.active_machine.get_untracked()), None);
}

/// Clears field `selector` and types `text` in it.
#[cfg(unix)]
fn retype(ui: &mut Ui, selector: &str, text: &str) {
    // A field that takes the keyboard as its dialog opens does so first.
    std::thread::sleep(Duration::from_millis(150));
    ui.type_into(selector, "");
    ui.key("cmd+a");
    ui.type_into(selector, text);
}

/// A machine (this one, through the shim) that looks for repositories only
/// in an empty folder, so the copy of the project is not found there.
#[cfg(unix)]
fn machine_that_misses_the_copy() -> (tempfile::TempDir, PathBuf, PathBuf, crate::machine::Machine)
{
    let (dir, root, copy, mut machine) = machine_and_copy();
    let empty = dir.path().canonicalize().unwrap().join("empty");
    std::fs::create_dir(&empty).unwrap();
    machine.roots = vec![empty.display().to_string()];
    (dir, root, copy, machine)
}

#[cfg(unix)]
#[test]
fn a_copy_the_search_misses_is_chosen_by_its_folder_and_remembered() {
    let (dir, root, copy, machine) = machine_that_misses_the_copy();
    let elsewhere = copy.parent().unwrap().to_path_buf();
    let copy_text = copy.display().to_string();
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    // Where it looked is said, and what to do.
    let empty = dir.path().canonicalize().unwrap().join("empty");
    ui.app
        .wait_for(&format!(
            "text:/No copy of .* was found in {}/",
            empty.display()
        ))
        .unwrap();

    // The folder holding it: the copy inside is offered.
    ui.press("id:machine-choose-folder");
    ui.app.wait_for("id:copy-folders").unwrap();
    retype(&mut ui, "id:copy-path", &elsewhere.display().to_string());
    ui.key("enter");
    ui.app.wait_for("id:copy-folder-app").unwrap();
    ui.press("id:copy-use");
    ui.app.wait_for("id:copy-use-found").unwrap();
    ui.press("id:copy-use-found");
    ui.app.wait_for_gone("id:copy-folders", PATIENCE).unwrap();
    let expected = copy_text.clone();
    ui.until("the chosen copy shows", move |ws| {
        let repo = ws.active().unwrap().path;
        let known = untracked(|| super::machines::known(ws, &repo, "shim"));
        known.copy.as_deref() == Some(expected.as_str()) && known.status.is_some()
    });
    ui.app.wait_for("id:machine-chosen").unwrap();
    // Kept for the project, whatever a search finds next.
    let chosen = Store::load(&ui.store).machine_chosen;
    assert_eq!(
        chosen["shim"].values().next().map(String::as_str),
        Some(copy_text.as_str())
    );
    ui.ws(|ws| super::machines::look_again(ws, "shim"));
    let expected = copy_text.clone();
    ui.until("searched again", move |ws| {
        let repo = ws.active().unwrap().path;
        let known = untracked(|| super::machines::known(ws, &repo, "shim"));
        known.searched.is_some() && known.copy.as_deref() == Some(expected.as_str())
    });

    // Going into a folder and using it works too: the copy itself.
    ui.press("id:machine-change-folder");
    ui.app.wait_for("id:copy-folder-app").unwrap();
    ui.press("id:copy-folder-app");
    ui.app
        .wait_for_gone("id:copy-folder-app", PATIENCE)
        .unwrap();
    ui.press("id:copy-use");
    ui.app.wait_for_gone("id:copy-folders", PATIENCE).unwrap();
    // Read again (the menu is made anew as a read ends).
    ui.until("read", |ws| {
        let repo = ws.active().unwrap().path;
        !ws.machines
            .probing
            .with(|probing| probing.contains(&(repo.clone(), "shim".into())))
            && untracked(|| super::machines::known(ws, &repo, "shim"))
                .status
                .is_some()
    });

    // Forgotten, the search decides again: not there.
    ui.press("id:machine-more");
    ui.press("id:machine-menu-forget-folder");
    ui.app.wait_for("id:machine-choose-folder").unwrap();
    assert!(Store::load(&ui.store).machine_chosen.is_empty());
}

#[cfg(unix)]
#[test]
fn a_folder_that_is_no_copy_is_not_used_unasked() {
    let (dir, root, _copy, machine) = machine_that_misses_the_copy();
    let base = dir.path().canonicalize().unwrap();
    // Another project's repository.
    let other = base.join("other");
    std::fs::create_dir(&other).unwrap();
    git::run(&other, &["init", "-q"]).unwrap();
    let nothing = base.join("nothing");
    std::fs::create_dir(&nothing).unwrap();
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    ui.press("id:machine-choose-folder");
    ui.app.wait_for("id:copy-folders").unwrap();

    retype(&mut ui, "id:copy-path", &nothing.display().to_string());
    ui.press("id:copy-use");
    ui.app
        .wait_for("text:There's no git repository in this folder.")
        .unwrap();
    retype(
        &mut ui,
        "id:copy-path",
        &base.join("gone").display().to_string(),
    );
    ui.press("id:copy-use");
    ui.app.wait_for("text:/There is no folder at/").unwrap();

    retype(&mut ui, "id:copy-path", &other.display().to_string());
    ui.press("id:copy-use");
    ui.app.wait_for("id:copy-use-anyway").unwrap();
    assert!(Store::load(&ui.store).machine_chosen.is_empty());
    ui.press("id:copy-use-anyway");
    ui.app.wait_for_gone("id:copy-folders", PATIENCE).unwrap();
    let other_text = other.display().to_string();
    ui.until("the folder is used", move |ws| {
        let repo = ws.active().unwrap().path;
        untracked(|| super::machines::known(ws, &repo, "shim"))
            .copy
            .as_deref()
            == Some(other_text.as_str())
    });
}

#[cfg(unix)]
#[test]
fn an_added_machine_is_edited_in_place_and_looks_in_its_new_folders() {
    let (_dir, root, copy, machine) = machine_that_misses_the_copy();
    let elsewhere = copy.parent().unwrap().display().to_string();
    let mut ui = open_with_machines(&root, vec![machine]);
    ui.press("id:tab-machines");
    ui.app.wait_for("id:machine-search-folders").unwrap();
    // Fetched commits stay as a machine is edited: nothing is removed.
    ui.press("id:machine-search-folders");
    ui.app.wait_for("text:Edit Shim").unwrap();
    retype(
        &mut ui,
        "id:machine-roots",
        &format!("~/nowhere, {elsewhere}"),
    );
    ui.press("role:button[Save]");
    ui.app.wait_for_gone("text:Edit Shim", PATIENCE).unwrap();
    let copy_text = copy.display().to_string();
    ui.until("the copy is found in the new folders", move |ws| {
        let repo = ws.active().unwrap().path;
        untracked(|| super::machines::known(ws, &repo, "shim"))
            .copy
            .as_deref()
            == Some(copy_text.as_str())
    });
    let saved = Store::load(&ui.store).machines;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, "shim");
    assert_eq!(saved[0].roots, ["~/nowhere".to_string(), elsewhere.clone()]);

    // Renamed, it is the same machine.
    ui.press("id:machine-more");
    ui.press("id:machine-edit");
    ui.app.wait_for("text:Edit Shim").unwrap();
    retype(&mut ui, "id:machine-name", "Box");
    ui.press("role:button[Save]");
    ui.app.wait_for_gone("text:Edit Shim", PATIENCE).unwrap();
    let saved = Store::load(&ui.store).machines;
    assert_eq!(
        (saved[0].id.as_str(), saved[0].name.as_str()),
        ("shim", "Box")
    );
    // The page says so at once.
    ui.app.wait_for("text:Terminal on Box").unwrap();

    // A host that doesn't answer is not kept.
    ui.press("id:machine-more");
    ui.press("id:machine-edit");
    ui.app.wait_for("text:Edit Box").unwrap();
    retype(&mut ui, "id:machine-host", "offline-host");
    ui.press("role:button[Save]");
    ui.app.wait_for("text:/offline/").unwrap();
    assert_eq!(Store::load(&ui.store).machines[0].target, "shim-host");
}

// --- Projects only on another machine ----------------------------------------

/// Opens a window with no project, on `store`: the New Tab page shows, and
/// nothing is found here.
#[cfg(unix)]
fn start_with(store: Store) -> Ui {
    let config = tempfile::tempdir().unwrap();
    store.save(&config.path().join("projects.json")).unwrap();
    let home = config.path().join("home");
    std::fs::create_dir(&home).unwrap();
    start(None, config, Some(&home))
}

#[cfg(unix)]
fn with_machines(machines: Vec<crate::machine::Machine>) -> Store {
    Store {
        machines,
        ..Store::default()
    }
}

/// The address of the project at `path` on machine `id`.
#[cfg(unix)]
fn address(id: &str, path: &Path) -> PathBuf {
    crate::project::RemoteProject::new(id, path.to_str().unwrap()).address()
}

/// A store with the repository at `copy` added from `machine`, its tab
/// open, as an earlier run left it.
#[cfg(unix)]
fn added_from(machine: crate::machine::Machine, copy: &Path) -> Store {
    let project = address(&machine.id, copy);
    Store {
        projects: vec![project.clone()],
        open_tabs: vec![project.clone()],
        last_project: Some(project),
        ..with_machines(vec![machine])
    }
}

#[cfg(unix)]
fn until_shown_there(ui: &mut Ui) {
    ui.until("the machine's copy shows", |ws| ws.active().is_some());
}

#[cfg(unix)]
#[test]
fn a_project_only_on_a_machine_is_added_and_worked_on_like_any_other() {
    use super::terminal_view::SessionKey;
    let (_dir, _root, copy, machine) = machine_and_copy();
    write(&copy, "a.txt", "an unlikely word\n");
    commit_all(&copy, "made there");
    write(&copy, "dirty.txt", "dirty\n");
    // Its worktrees are listed with it, not as projects.
    let linked = copy.parent().unwrap().join("app-linked");
    git::run(
        &copy,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            linked.to_str().unwrap(),
        ],
    )
    .unwrap();
    let mut ui = start_with(with_machines(vec![machine]));

    // Nothing is asked of the machine until it is picked.
    ui.app.wait_for("text:No new repositories").unwrap();
    assert!(ui.shell(|shell| shell.listings.with_untracked(|all| all.is_empty())));
    ui.press("id:source-shim");
    ui.app.wait_for("text:Found on Shim").unwrap();
    ui.app.wait_for("id:found-app").unwrap();
    assert_eq!(ui.app.screen().count("id:found-app-linked").unwrap(), 0);
    ui.type_into("id:new-tab-filter", "nothing like it");
    ui.app.wait_for("text:No repositories").unwrap();
    ui.app.clear("id:new-tab-filter").unwrap();

    ui.press("id:found-app");
    let project = address("shim", &copy);
    until_shown_there(&mut ui);
    assert_eq!(ui.tabs(), [Some(project.clone())]);
    let store = Store::load(&ui.store);
    assert_eq!(store.projects, std::slice::from_ref(&project));
    assert!(!store.remote_identity[&project].roots.is_empty());

    // Its changes, committed there.
    ui.press("text:Stage All");
    ui.until("staged there", |ws| {
        ws.active()
            .is_some_and(|repo| repo.status.entries.iter().all(|e| e.staged.is_some()))
    });
    ui.type_into("id:commit-message", "Committed from here");
    ui.ws(|ws| ws.commit());
    ui.until("committed", |ws| {
        ws.active()
            .is_some_and(|repo| repo.status.entries.is_empty())
    });
    assert_eq!(last_subject(&copy), "Committed from here");

    ui.press("id:tab-history");
    ui.until("its history shows", |ws| {
        ws.history
            .with(|h| h.iter().any(|commit| commit.subject == "made there"))
    });
    ui.press("id:tab-files");
    ui.press("id:tree-a.txt");
    ui.until("its file opens", |ws| {
        ws.editing.with(|editing| {
            editing
                .as_ref()
                .is_some_and(|editing| editing.saved == "an unlikely word\n")
        })
    });
    ui.press("id:tab-search");
    ui.type_into("id:search-field", "unlikely word");
    ui.until("its text is found", |ws| {
        ws.search
            .results
            .with(|results| results.files.iter().any(|file| file.rel == "a.txt"))
    });
    ui.press("id:tab-worktrees");
    ui.until("its worktrees are listed", |ws| {
        ws.active().is_some_and(|repo| repo.worktrees.len() == 2)
    });

    // This machine has no copy to switch to, nor to pull into.
    ui.ws(|ws| ws.set_active_machine(None, None));
    ui.press("id:tab-machines");
    ui.app.wait_for("id:machine-tree").unwrap();
    assert_eq!(ui.app.screen().count("id:machine-pull").unwrap(), 0);
    assert_eq!(ui.app.screen().count("id:machine-versus").unwrap(), 0);
    assert_eq!(
        ui.ws(|ws| ws.active_machine.get_untracked()).as_deref(),
        Some("shim")
    );

    // Its terminal is there too, and there is no other to go back to.
    ui.press("label:Terminal");
    ui.until("the terminal runs there", |ws| {
        ws.terminal.running(&SessionKey::on("shim"))
    });
    assert_eq!(ui.app.screen().count("id:terminal-close-shim").unwrap(), 0);
    assert_eq!(ui.app.screen().count("id:terminal-tab-local").unwrap(), 0);
    ui.type_into("label:Terminal input on Shim", "pwd; echo in$((1+1))");
    ui.key("enter");
    until_terminal_shows(&mut ui, SessionKey::on("shim"), "in2");
    let shown = ui.ws(|ws| super::terminal_view::text_of(ws, &SessionKey::on("shim")));
    let flat: String = shown.split_whitespace().collect();
    assert!(flat.contains(copy.to_str().unwrap()), "{shown}");
}

#[cfg(unix)]
#[test]
fn a_project_on_a_machine_comes_back_on_launch_and_waits_for_the_machine() {
    let (_dir, _root, copy, machine) = machine_and_copy();
    let (_here, here) = project();
    let mut store = added_from(machine, &copy);
    store.projects.push(here.clone());
    store.open_tabs.push(here.clone());
    store.last_project = Some(here.clone());
    let mut ui = start_with(store);
    ui.until("the project here loads", |ws| !ws.loading.get_untracked());
    let there = address("shim", &copy);
    assert_eq!(ui.tabs(), [Some(there.clone()), Some(here)]);
    // Its tab does not show: the machine's copy was not read.
    assert!(ui.shell(|shell| {
        shell.workspaces()[0]
            .remote_repos
            .with_untracked(|repos| repos.is_empty())
    }));
    ui.key("ctrl+1");
    until_shown_there(&mut ui);
    // What tells its copies is learned again when the store lost it.
    let deadline = Instant::now() + PATIENCE;
    while Store::load(&ui.store)
        .remote_identity
        .get(&there)
        .is_none_or(|identity| identity.roots.is_empty() || identity.urls.is_empty())
    {
        assert!(Instant::now() < deadline, "its identity was not learned");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Offline: the tab is there all the same, and says so.
    crate::machine::testing::install_shim();
    let down = crate::machine::Machine::new("Down", "offline-box", &[]);
    let mut ui = start_with(added_from(down, Path::new("/srv/app")));
    ui.app.wait_for("text:Down is offline").unwrap();
    assert_eq!(ui.app.screen().count("id:remote-banner-local").unwrap(), 0);
    assert_eq!(ui.tabs(), [Some(address("down", Path::new("/srv/app")))]);
}

#[cfg(unix)]
#[test]
fn a_machines_copy_of_a_project_here_opens_as_that_project() {
    let (_dir, root, copy, machine) = machine_and_copy();
    let mut store = with_machines(vec![machine]);
    store.projects = vec![root.clone()];
    let mut ui = start_with(store);
    ui.press("id:source-shim");
    ui.app.wait_for("text:/^Copy of /").unwrap();
    ui.press("id:found-app");
    until_shown_there(&mut ui);
    assert_eq!(ui.tabs(), [Some(root.clone())]);
    let expected = copy.clone();
    ui.until("it shows the machine's copy", move |ws| {
        ws.active().is_some_and(|repo| repo.path == expected)
    });
    assert_eq!(Store::load(&ui.store).projects, std::slice::from_ref(&root));
}

#[cfg(unix)]
#[test]
fn a_repository_the_search_misses_is_added_by_its_folder() {
    let (dir, _root, copy, machine) = machine_that_misses_the_copy();
    let nothing = dir.path().canonicalize().unwrap().join("empty");
    let mut ui = start_with(with_machines(vec![machine]));
    ui.press("id:source-shim");
    ui.app.wait_for("text:No repositories found").unwrap();
    ui.app.wait_for("id:source-folders").unwrap();
    // ⌘O and Browse go to the machine that is picked.
    ui.press("id:new-tab-browse");
    ui.app.wait_for("text:Add a Project from Shim").unwrap();
    retype(&mut ui, "id:copy-path", &nothing.display().to_string());
    ui.press("id:copy-use");
    ui.app
        .wait_for("text:There's no git repository in this folder.")
        .unwrap();
    // A folder of repositories offers those in it.
    let above = copy.parent().unwrap().display().to_string();
    retype(&mut ui, "id:copy-path", &above);
    ui.press("id:copy-use");
    ui.press("id:copy-use-found");
    let deadline = Instant::now() + PATIENCE;
    while ui.tabs() != [Some(address("shim", &copy))] {
        assert!(Instant::now() < deadline, "it was not added");
    }
    until_shown_there(&mut ui);
}

#[cfg(unix)]
#[test]
fn a_project_whose_folder_moved_on_its_machine_is_found_again_or_chosen() {
    let (_dir, _root, copy, machine) = machine_and_copy();
    let gone = copy.with_file_name("was-here");
    let mut store = added_from(machine, &gone);
    let project = address("shim", &gone);
    store.remote_identity.insert(
        project.clone(),
        crate::machine::remote::identity(&copy).unwrap(),
    );
    let mut ui = start_with(store);
    ui.app.wait_for("id:remote-banner-choose").unwrap();
    ui.press("text:Look Again");
    until_shown_there(&mut ui);
    let store = Store::load(&ui.store);
    // The same project, at its new place from now on.
    assert_eq!(store.projects, std::slice::from_ref(&project));
    assert_eq!(store.chosen_copy("shim", &project), copy.to_str());

    // Moved where no search looks: chosen by hand.
    let away = copy.parent().unwrap().with_file_name("away");
    std::fs::rename(&copy, &away).unwrap();
    ui.ws(|ws| ws.refresh());
    ui.press("id:remote-banner-choose");
    retype(&mut ui, "id:copy-path", &away.display().to_string());
    ui.press("id:copy-use");
    let expected = away.clone();
    ui.until("the folder chosen shows", move |ws| {
        ws.remote_issue.with(Option::is_none)
            && ws.active().is_some_and(|repo| repo.path == expected)
    });
}

#[cfg(unix)]
#[test]
fn a_project_on_one_machine_shows_its_copy_on_another() {
    let (dir, _root, copy, mac) = machine_and_copy();
    let base = dir.path().canonicalize().unwrap();
    let second = base.join("second");
    std::fs::create_dir(&second).unwrap();
    let theirs = second.join("app");
    git::run(
        &base,
        &[
            "clone",
            "-q",
            base.join("elsewhere/app").to_str().unwrap(),
            theirs.to_str().unwrap(),
        ],
    )
    .unwrap();
    write(&theirs, "theirs.txt", "x\n");
    let mut pc = mac.clone();
    pc.id = "pc".into();
    pc.name = "PC".into();
    pc.target = "pc-host".into();
    pc.roots = vec![second.display().to_string()];
    let mut store = added_from(mac, &copy);
    store.machines.push(pc);
    store.remote_identity.insert(
        address("shim", &copy),
        crate::machine::remote::identity(&copy).unwrap(),
    );
    let mut ui = start_with(store);
    until_shown_there(&mut ui);
    ui.press("id:machines-button");
    ui.press("id:machine-menu-pc");
    let expected = theirs.clone();
    ui.until("the other machine's copy shows", move |ws| {
        ws.active().is_some_and(|repo| repo.path == expected)
    });
    ui.press("id:tab-changes");
    ui.app.wait_for("id:change-u-theirs.txt").unwrap();

    // Its machine is where it goes back to once the other is removed.
    ui.shell(|shell| super::machines::remove(shell, "pc".into()));
    ui.answer_dialog("Remove Machine");
    let expected = copy.clone();
    ui.until("back where it is", move |ws| {
        ws.active().is_some_and(|repo| repo.path == expected)
    });
}

#[cfg(unix)]
#[test]
fn removing_a_machine_says_which_projects_go_with_it() {
    let (_dir, _root, copy, machine) = machine_and_copy();
    let mut ui = start_with(added_from(machine, &copy));
    until_shown_there(&mut ui);
    ui.shell(|shell| {
        shell.new_tab();
        shell.source.set(Some("shim".into()));
    });
    // Once the page has settled: its field takes the keyboard as it shows,
    // which closes a menu.
    ui.app.wait_for("text:No new repositories").unwrap();
    ui.app.wait_for("id:source-refresh").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    ui.app.answer_dialogs_myself();
    ui.press("id:source-more");
    ui.press("id:source-remove");
    let deadline = Instant::now() + PATIENCE;
    while ui.app.pending_dialog().is_none() {
        assert!(Instant::now() < deadline, "nothing was asked");
        ui.app.next_change(Duration::from_millis(50)).unwrap();
    }
    let asked = format!("{:?}", ui.app.pending_dialog());
    assert!(
        asked.contains("only there") && asked.contains("app"),
        "{asked}"
    );
    ui.answer_dialog("Remove Machine");
    ui.app.wait_for_gone("id:source-shim", PATIENCE).unwrap();
    assert_eq!(ui.tabs(), [None]);
    let store = Store::load(&ui.store);
    assert!(store.projects.is_empty() && store.machines.is_empty());
    assert!(copy.join(".git").is_dir());
}

#[cfg(unix)]
#[test]
fn a_machine_that_cannot_be_looked_through_says_what_to_do() {
    crate::machine::testing::install_shim();
    let machines = vec![
        crate::machine::Machine::new("Down", "offline-box", &[]),
        crate::machine::Machine::new("Shut", "denied-box", &[]),
    ];
    let mut ui = start_with(with_machines(machines));
    ui.press("id:source-down");
    ui.app.wait_for("text:Down is offline").unwrap();
    ui.press("id:source-retry");
    ui.app.wait_for("text:Down is offline").unwrap();
    ui.press("id:source-shut");
    ui.press("id:source-access");
    ui.app.wait_for("text:Set Up Access to Shut").unwrap();
    ui.app.wait_for("id:machine-password").unwrap();
    ui.press("text:Cancel");
    // And back here, at once.
    ui.press("id:source-here");
    ui.app.wait_for("text:Found in Your Home Folder").unwrap();
}

#[cfg(unix)]
#[test]
fn a_machine_added_on_the_new_tab_page_shows_its_repositories() {
    let (_dir, _root, copy, _machine) = machine_and_copy();
    let mut ui = start_with(Store::default());
    ui.press("id:source-add");
    ui.type_into("id:machine-host", "new-box");
    ui.type_into(
        "id:machine-roots",
        &copy.parent().unwrap().display().to_string(),
    );
    ui.press("role:button[Connect and Add]");
    ui.app.wait_for("text:Found on new-box").unwrap();
    ui.app.wait_for("id:found-app").unwrap();
    // Edited, it is looked through again.
    ui.press("id:source-more");
    ui.press("id:source-edit");
    ui.app.wait_for("text:Edit new-box").unwrap();
    retype(&mut ui, "id:machine-roots", "~/nowhere-at-all");
    ui.press("role:button[Save]");
    ui.app.wait_for("text:No repositories found").unwrap();
}
