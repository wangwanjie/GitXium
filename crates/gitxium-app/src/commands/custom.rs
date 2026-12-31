//! Custom actions: offering them where they belong, asking before a repository's own ones run, and running them.

use std::sync::Arc;

use gitxium_core::custom::{ACTION, Action, Place, Report, Shared, Subject};
use gpui_kit::{
    AnyElement, InteractiveElement as _, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    component::{
        ActiveTheme as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{PopupMenu, PopupMenuItem},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::*;
use crate::{
    actions::target::{Kind, Object, Target},
    settings::{Settings, settings, update_settings},
};

/// Names an action for keys, menus and the palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomId {
    Own(String),
    /// From the file in the repository.
    Shared(String),
}

fn place_of(object: &Object) -> Option<Place> {
    match object {
        Object::Commit(_) => Some(Place::Commit),
        Object::Files(_) => Some(Place::File),
        Object::Ref { info, .. } if info.kind != RefKind::Tag => Some(Place::Branch),
        Object::Project(_) => Some(Place::Repository),
        _ => None,
    }
}

/// The kind of object an action needs besides the repository.
pub fn wanted(place: Place) -> Option<Kind> {
    match place {
        Place::Commit => Some(Kind::Commit),
        Place::File => Some(Kind::Files),
        Place::Branch => Some(Kind::Ref),
        Place::Repository => None,
    }
}

fn subject_of(object: Option<&Object>) -> Subject {
    match object {
        Some(Object::Commit(id)) => Subject {
            commit: Some(id.clone()),
            ..Subject::default()
        },
        Some(Object::Files(files)) => Subject {
            files: files.files.iter().map(|file| file.path.clone()).collect(),
            ..Subject::default()
        },
        Some(Object::Ref { info, .. }) => Subject {
            branch: Some(info.name.clone()),
            commit: Some(info.target.clone()),
            ..Subject::default()
        },
        _ => Subject::default(),
    }
}

/// All actions known in a repository, the user's own first.
pub fn custom_actions(repo: Option<&RepoState>, cx: &App) -> Vec<(CustomId, Action)> {
    custom_actions_in(repo, settings(cx))
}

pub fn custom_actions_in(repo: Option<&RepoState>, settings: &Settings) -> Vec<(CustomId, Action)> {
    let own = settings
        .desktop
        .actions
        .iter()
        .map(|own| (CustomId::Own(own.action.id.clone()), own.action.clone()));
    let shared = repo
        .and_then(|repo| repo.shared_actions.value.as_ref()?.as_ref())
        .into_iter()
        .flat_map(|shared| &shared.actions)
        .map(|action| (CustomId::Shared(action.id.clone()), action.clone()));
    own.chain(shared).collect()
}

/// Adds the actions for an object to its menu.
pub fn custom_items(menu: PopupMenu, target: &Target, cx: &App) -> PopupMenu {
    let Some(repo) = target.repo.as_ref().and_then(gpui_kit::WeakEntity::upgrade) else {
        return menu;
    };
    let Some(place) = place_of(&target.object) else {
        return menu;
    };
    let actions = custom_actions(Some(repo.read(cx)), cx);
    let mut fitting = actions
        .into_iter()
        .filter(|(_, action)| action.place == place)
        .peekable();
    if fitting.peek().is_none() {
        return menu;
    }
    let menu = menu.separator().label(t!("desktop.custom.title"));
    fitting.fold(menu, |menu, (id, action)| {
        let (repo, object) = (repo.clone(), target.object.clone());
        menu.item(
            PopupMenuItem::new(custom_name(&id, &action)).on_click(move |_, window, cx| {
                run_custom(&repo, &id, Some(object.clone()), window, cx);
            }),
        )
    })
}

/// Shared ones say so, because somebody else wrote them.
pub fn custom_name(id: &CustomId, action: &Action) -> String {
    match id {
        CustomId::Own(_) => action.name.clone(),
        CustomId::Shared(_) => t!("desktop.custom.shared_name", name = action.name),
    }
}

/// Runs an action on what it was chosen for. Shared ones ask first unless the user agreed to exactly this state.
pub fn run_custom(
    repo: &Entity<RepoState>,
    id: &CustomId,
    object: Option<Object>,
    window: &mut Window,
    cx: &mut App,
) {
    let found = custom_actions(Some(repo.read(cx)), cx)
        .into_iter()
        .find(|(known, _)| known == id);
    let Some((_, action)) = found else {
        windows::refuse(t!("desktop.custom.gone"), window, cx);
        return;
    };
    if action.place != Place::Repository && object.as_ref().and_then(place_of) != Some(action.place) {
        let reason = match action.place {
            Place::Commit => t!("desktop.custom.needs_commit"),
            Place::File => t!("desktop.custom.needs_file"),
            Place::Branch | Place::Repository => t!("desktop.custom.needs_branch"),
        };
        windows::refuse(reason, window, cx);
        return;
    }
    let subject = subject_of(object.as_ref());
    match id {
        CustomId::Own(_) => start(repo, action, None, subject, cx),
        CustomId::Shared(_) => {
            let shared = repo.read(cx).shared_actions.value.clone().flatten();
            let Some(shared) = shared else {
                return;
            };
            if trusted(repo, cx) == Some(&shared.fingerprint) {
                start(repo, action, Some(shared.fingerprint.clone()), subject, cx);
            } else {
                ask_trust(repo, shared, action, subject, window, cx);
            }
        }
    }
}

/// Worktrees of a repository share their history and therefore the answer.
fn trust_key(repo: &Entity<RepoState>, cx: &App) -> String {
    repo.read(cx).repo.common_dir().display().to_string()
}

fn trusted<'a>(repo: &Entity<RepoState>, cx: &'a App) -> Option<&'a String> {
    settings(cx).desktop.trusted.get(&trust_key(repo, cx))
}

fn start(repo: &Entity<RepoState>, action: Action, agreed: Option<String>, subject: Subject, cx: &mut App) {
    let op = Op {
        undoable: action.changes,
        long: true,
        ..Op::new(ACTION)
    };
    let (name, show_output) = (action.name.clone(), action.show_output);
    let work = repo.update(cx, |state, cx| {
        state.run(op, cx, move |repo, cancel, _| match agreed {
            // Read again right before running, as the files may have changed since the question
            Some(agreed) => repo.run_shared(&action.id, &agreed, &subject, cancel),
            None => action.run(repo, &subject, cancel),
        })
    });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        // A failure has been reported with its output already
        let Some(report) = work.await else {
            return;
        };
        if show_output {
            cx.update(|cx| {
                let shown = repo.clone();
                windows::present(&shown, cx, move |window, cx| {
                    show_report(name, report, window, cx)
                });
            });
        }
    })
    .detach();
}

fn show_report(name: String, report: Report, window: &mut Window, cx: &mut App) {
    let title: SharedString = t!("desktop.custom.output_of", name = name).into();
    let text: SharedString = if report.output.is_empty() {
        t!("desktop.custom.no_output").into()
    } else {
        report.output.into()
    };
    window.open_dialog(cx, move |dialog, window, cx| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(42.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(
                div()
                    .id("action-output")
                    .test_support()
                    .aria_label(text.clone())
                    .child(crate::dialogs::git_output(text.clone(), cx)),
            )
    });
}

/// How an action would be typed, for reading only.
pub fn command_line(action: &Action) -> String {
    let quoted = |arg: &String| {
        if arg.is_empty() || arg.contains(char::is_whitespace) {
            format!("\"{arg}\"")
        } else {
            arg.clone()
        }
    };
    std::iter::once(&action.program)
        .chain(&action.args)
        .map(quoted)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Shows everything the repository could run, not only the chosen action: the answer covers all of them.
fn ask_trust(
    repo: &Entity<RepoState>,
    shared: Arc<Shared>,
    action: Action,
    subject: Subject,
    window: &mut Window,
    cx: &mut App,
) {
    let changed = trusted(repo, cx).is_some();
    let repo = repo.clone();
    let title: SharedString = windows::question_title(t!("desktop.custom.trust_title"), window, cx).into();
    window.open_dialog(cx, move |dialog, window, cx| {
        let lines: Vec<AnyElement> = shared
            .actions
            .iter()
            .map(|action| {
                v_flex()
                    .child(div().font_medium().child(action.name.clone()))
                    .child(
                        div()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(command_line(action)),
                    )
                    .into_any_element()
            })
            .collect();
        let (repo, action, subject) = (repo.clone(), action.clone(), subject.clone());
        let agreed = shared.fingerprint.clone();
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(36.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(
                v_flex()
                    .id("trust-actions")
                    .test_support()
                    .gap_3()
                    .text_sm()
                    .child(if changed {
                        t!("desktop.custom.trust_changed")
                    } else {
                        t!("desktop.custom.trust_new")
                    })
                    .child(
                        v_flex()
                            .max_h(rems(16.))
                            .gap_2()
                            .overflow_y_scrollbar()
                            .children(lines),
                    )
                    .when(!shared.files.is_empty(), |this| {
                        this.child(t!("desktop.custom.trust_files", files = shared.files.join(", ")))
                    })
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("desktop.custom.trust_note")),
                    )
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("trust-cancel")
                                    .label(t!("app.common.cancel"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("trust-run")
                                    .danger()
                                    .label(t!("desktop.custom.trust_run", name = action.name))
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let key = trust_key(&repo, cx);
                                        update_settings(cx, |settings| {
                                            settings.desktop.trusted.insert(key, agreed.clone());
                                        });
                                        let agreed = Some(agreed.clone());
                                        start(&repo, action.clone(), agreed, subject.clone(), cx);
                                    }),
                            ),
                    ),
            )
    });
}
