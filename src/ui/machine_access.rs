//! What the user answers, in the app, when a machine will not let RevDelta
//! in yet: whether to trust a host key seen for the first time, and the
//! password to sign in with once so that their ssh key is put on it (or
//! another machine to put it there through). Shown in the Add Machine
//! dialog when connecting fails, and for a machine added already in a
//! dialog of its own ([`Dialog::MachineAccess`]).

use std::rc::Rc;

use nsh_core::prelude::*;

use super::dialogs::Host;
use super::icons::Icon;
use super::kit::{Size, Tone, btn, c, field, icon, mono, tok};
use super::machines::name_from_target;
use crate::machine::access::{self, NewHostKey};
use crate::machine::{ErrorKind, Machine, MachineError, RemoteOs};

/// Whether [`panel`] has something to offer for `err`.
pub fn offers(err: &MachineError) -> bool {
    matches!(err.kind, ErrorKind::Auth | ErrorKind::HostKey)
}

/// What to offer for `err` from `target`: trusting its new host key, or
/// putting the user's key on it. `skip` is the machine itself, when it is
/// added already, which cannot be gone through to reach itself. `done`
/// runs once the machine should let RevDelta in: it connects again.
pub fn panel(
    over: Host,
    target: String,
    err: MachineError,
    skip: Option<String>,
    done: Rc<dyn Fn()>,
) -> Option<AnyElement> {
    let host = name_from_target(&target);
    match err.kind {
        ErrorKind::HostKey if access::host_key_changed(&err) => Some(changed_key(&host, &target)),
        ErrorKind::HostKey => Some(new_key(over, host, target, done)),
        ErrorKind::Auth => Some(set_up_key(over, host, target, skip, done)),
        _ => None,
    }
}

/// The box the panel is drawn in.
fn boxed(which: Icon, color: &'static str, title: String, body: View) -> AnyElement {
    view()
        .flex_row()
        .items_start()
        .gap_2p5()
        .px_3p5()
        .py_3()
        .rounded(px(10.0))
        .bg(move || tok(color).opacity(0.08))
        .border_1()
        .border_color(move || tok(color).opacity(0.3))
        .test_id("machine-access")
        .child(view().pt(px(1.0)).child(icon(which, 16.0, c(color))))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_2()
                .child(
                    text(title)
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c("foreground")),
                )
                .child(body),
        )
        .into_element()
}

fn words(said: impl Into<SharedString>) -> Text {
    text(said.into())
        .text_sm()
        .text_color(c("muted-foreground"))
}

fn error_text(error: Signal<Option<SharedString>>) -> AnyElement {
    dynamic(move || {
        error.get().map(|error| {
            text(error)
                .text_sm()
                .selectable(true)
                .text_color(c("danger"))
        })
    })
}

/// A key that changed is ssh's warning of a machine in between: never
/// offered to trust.
fn changed_key(host: &str, target: &str) -> AnyElement {
    boxed(
        Icon::ShieldAlert,
        "danger",
        format!("{host}'s host key changed"),
        view().gap_1p5().child(words(format!(
            "It isn't the key {host} showed before. That happens when a machine is reinstalled, \
             but it can also mean something is between you and {host}, so RevDelta won't trust \
             it for you. If you know why it changed, remove the old key with \
             “ssh-keygen -R {}” and connect again.",
            super::machines::split_target(target).1
        ))),
    )
}

/// What reading a new host key came to.
#[derive(Clone, PartialEq, Eq)]
enum Reading {
    Busy,
    Read(NewHostKey),
    Failed(String),
}

/// A host key seen for the first time: its fingerprint, and a button to
/// trust it.
fn new_key(over: Host, host: String, target: String, done: Rc<dyn Fn()>) -> AnyElement {
    let reading = signal(Reading::Busy);
    let busy = signal(false);
    let error = signal(None::<SharedString>);
    let asked = target.clone();
    over.task(async move {
        let read = blocking(move || access::read_host_key(&asked))
            .await
            .expect("background work panicked");
        reading.try_set(match read {
            Ok(key) => Reading::Read(key),
            Err(err) => Reading::Failed(err.message),
        });
    });
    let trust = Rc::new(move || {
        let Reading::Read(key) = reading.get_untracked() else {
            return;
        };
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        let done = done.clone();
        over.task(async move {
            let trusted = blocking(move || access::trust(&key))
                .await
                .expect("background work panicked");
            busy.try_set(false);
            match trusted {
                Ok(()) => done(),
                Err(err) => {
                    error.try_set(Some(err.message.into()));
                }
            }
        });
    });
    let shown = host.clone();
    let body = view().gap_2().child(dynamic(move || {
        Some(match reading.get() {
            Reading::Busy => words(format!("Reading {shown}'s host key…")).into_element(),
            Reading::Failed(why) => text(format!("Couldn't read its host key: {why}"))
                .text_sm()
                .selectable(true)
                .text_color(c("danger"))
                .into_element(),
            Reading::Read(key) => {
                let prints = key.prints.clone();
                let trust = trust.clone();
                view()
                    .gap_2()
                    .child(words(format!(
                        "This computer hasn't connected to {shown} before. Trust it if the \
                         fingerprint is {shown}'s: on it, “ssh-keygen -lf <key>” for a key in \
                         /etc/ssh (on Windows, C:\\ProgramData\\ssh) shows it."
                    )))
                    .children(prints.into_iter().map(|(kind, print)| {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .p_2()
                            .rounded(px(6.0))
                            .bg(c("muted"))
                            .child(
                                text(kind)
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c("muted-foreground")),
                            )
                            .child(
                                text(print)
                                    .selectable(true)
                                    .font_family(mono())
                                    .text_size(px(11.5))
                                    .text_color(c("foreground"))
                                    .test_id("machine-host-fingerprint"),
                            )
                    }))
                    .child(
                        view().flex_row().child(
                            btn(
                                Tone::Primary,
                                Size::Small,
                                Some(Icon::Check),
                                None,
                                move || trust(),
                            )
                            .disabled(move || busy.get())
                            .px(px(12.0))
                            .w(auto())
                            .label("Trust and Connect")
                            .test_id("machine-trust-host")
                            .child(
                                text(move || {
                                    if busy.get() {
                                        "Trusting…"
                                    } else {
                                        "Trust and Connect"
                                    }
                                })
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c("primary-foreground")),
                            ),
                        ),
                    )
                    .into_element()
            }
        })
    }));
    boxed(
        Icon::ShieldAlert,
        "yellow",
        format!("First connection to {host}"),
        body.child(error_text(error)),
    )
}

/// The machine refused the user's key: sign in once with its password to
/// put the key there, or go through another machine that gets in.
fn set_up_key(
    over: Host,
    host: String,
    target: String,
    skip: Option<String>,
    done: Rc<dyn Fn()>,
) -> AnyElement {
    let password = signal(String::new());
    let busy = signal(None::<String>);
    let error = signal(None::<SharedString>);
    // Through another machine: a Unix one, which runs ssh to it.
    let helpers: Vec<Machine> = over.shell.machines.with_untracked(|all| {
        all.iter()
            .filter(|machine| machine.os != Some(RemoteOs::Windows))
            .filter(|machine| Some(&machine.id) != skip.as_ref())
            .cloned()
            .collect()
    });
    let run = Rc::new({
        let target = target.clone();
        move |how: How| {
            if busy.get_untracked().is_some() {
                return;
            }
            let secret = match &how {
                How::Password => {
                    let typed = password.get_untracked();
                    if typed.is_empty() {
                        error.set(Some("Type its password first.".into()));
                        return;
                    }
                    Some(typed)
                }
                How::Through(_) => None,
            };
            busy.set(Some(match &how {
                How::Password => "Signing in…".to_string(),
                How::Through(helper) => format!("Adding through {}…", helper.name),
            }));
            error.set(None);
            let (target, done) = (target.clone(), done.clone());
            over.task(async move {
                let installed = blocking(move || match how {
                    How::Password => {
                        access::install_with_password(&target, &secret.unwrap_or_default())
                    }
                    How::Through(helper) => access::install_through(&helper, &target),
                })
                .await
                .expect("background work panicked");
                // The password is not kept a moment longer than needed.
                password.try_set(String::new());
                busy.try_set(None);
                match installed {
                    Ok(installed) => {
                        if installed.key.made {
                            over.toasts.push(format!(
                                "Made a new ssh key at {}",
                                installed.key.path.display()
                            ));
                        }
                        done();
                    }
                    Err(err) => {
                        let said = match err.kind {
                            ErrorKind::Auth => format!(
                                "The password was refused. On Windows, use the account's \
                                 password (a Microsoft account's own), not a PIN; an account \
                                 with no password can't sign in over ssh.\n{}",
                                err.message
                            ),
                            _ => err.message,
                        };
                        error.try_set(Some(said.into()));
                    }
                }
            });
        }
    });
    let on_submit = run.clone();
    let on_press = run.clone();
    // The password is what is asked: it has the keyboard.
    let typed_ref = element_ref();
    set_timeout(std::time::Duration::from_millis(50), move || {
        typed_ref.focus()
    });
    let password_field = field(password, "Password")
        .masked(true)
        .element_ref(&typed_ref)
        .test_id("machine-password")
        .label("Password")
        .on_submit(move |_: &str| on_submit(How::Password))
        .flex_1()
        .min_w(px(0.0));
    let shown = host.clone();
    let user = match super::machines::split_target(&target).0 {
        user if user.is_empty() => super::machines::this_user(),
        user => user,
    };
    let mut body = view()
        .gap_2()
        .child(words(format!(
            "{shown} didn't accept your ssh key for “{user}” (if that isn't your user there, \
             change it first). Sign in once with the password of “{user}” on {shown}: RevDelta \
             puts your public key there (making one if you have none) and forgets the password. \
             After that it gets in with the key alone."
        )))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(password_field)
                .child(
                    btn(
                        Tone::Primary,
                        Size::Medium,
                        Some(Icon::KeyRound),
                        None,
                        move || on_press(How::Password),
                    )
                    .disabled(move || busy.get().is_some())
                    .px(px(12.0))
                    .w(auto())
                    .label("Set Up Key Login")
                    .test_id("machine-set-up-key")
                    .child(
                        text("Set Up Key Login")
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c("primary-foreground")),
                    ),
                ),
        );
    if !helpers.is_empty() {
        let mut through = view().flex_row().flex_wrap().items_center().gap_1p5();
        for helper in helpers {
            let run = run.clone();
            let label = format!("Through {}", helper.name);
            through = through.child(
                btn(
                    Tone::Outline,
                    Size::Small,
                    Some(Icon::Monitor),
                    Some(label.clone().into()),
                    move || run(How::Through(helper.clone())),
                )
                .disabled(move || busy.get().is_some())
                .test_id("machine-key-through"),
            );
        }
        body = body
            .child(words(format!(
                "No password to type? A machine that already gets in to {shown} can put the key \
                 there:"
            )))
            .child(through);
    }
    body = body
        .child(dynamic(move || {
            busy.get().map(|doing| words(doing).into_element())
        }))
        .child(error_text(error));
    boxed(
        Icon::KeyRound,
        "yellow",
        format!("Set up key login on {host}"),
        body,
    )
}

/// How the key is put on the machine.
#[derive(Clone, PartialEq, Eq)]
enum How {
    Password,
    Through(Machine),
}
