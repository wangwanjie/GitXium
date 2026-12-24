//! Who versions are saved as. The default is this repository only; anything wider is said to be out of undo's reach.

use std::rc::Rc;

use gitxium_core::identity::{IdentityInfo, SettingScope, Sourced};

use gpui_kit::AppContext as _;

use super::*;
use crate::settings::{KnownIdentity, update_settings};

type Then = Rc<dyn Fn(&mut Window, &mut App)>;

/// Asks for name and email, starting from what applies now. `then` runs once they are stored.
pub fn ask_identity(
    repo: &Entity<RepoState>,
    then: impl Fn(&mut Window, &mut App) + 'static,
    _: &mut Window,
    cx: &mut App,
) {
    let core = repo.read(cx).repo.clone();
    let repo = repo.clone();
    let then: Then = Rc::new(then);
    let info = cx.background_spawn(async move { core.identity_info() });
    cx.spawn(async move |cx| {
        // The form is also the way out of broken settings, so it opens without them
        let info = info.await.unwrap_or_default();
        cx.update(|cx| {
            let shown = repo.clone();
            windows::present(&shown, cx, move |window, cx| {
                open_form(&repo, &info, then, window, cx)
            });
        });
    })
    .detach();
}

fn open_form(repo: &Entity<RepoState>, info: &IdentityInfo, then: Then, window: &mut Window, cx: &mut App) {
    let text = |value: &Option<Sourced>| {
        value
            .as_ref()
            .map_or_else(String::new, |value| value.value.clone())
    };
    let repo = repo.clone();
    let mut note = vec![t!("app.identity.note")];
    note.extend(sources(info));
    prompt(
        Prompt {
            title: t!("app.identity.title"),
            note: Some(note.join("\n")),
            fields: vec![
                Field::new(t!("app.identity.name")).value(text(&info.name)),
                Field::new(t!("app.identity.email"))
                    .value(text(&info.email))
                    .placeholder("name@example.com"),
            ],
            toggles: vec![(t!("app.identity.global"), false)],
            submit: t!("app.common.save"),
        },
        window,
        cx,
        move |answers, window, cx| {
            let person = KnownIdentity {
                name: answers.text(0).to_owned(),
                email: answers.text(1).to_owned(),
            };
            set_identity(&repo, person, answers.toggle(0), then.clone(), window, cx);
        },
    );
}

/// Stores the author for this repository, or for all of them.
pub fn set_identity(
    repo: &Entity<RepoState>,
    person: KnownIdentity,
    everywhere: bool,
    then: Then,
    _: &mut Window,
    cx: &mut App,
) {
    let known = person.clone();
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("identity.set"), cx, move |repo, _, _| {
            repo.set_identity(&person.name, &person.email, everywhere)?;
            // The repository's own author would win over the one just chosen for everything
            if everywhere && repo.identity_info()?.is_own() {
                repo.clear_identity()?;
            }
            Ok(())
        })
    });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        if work.await.is_some() {
            cx.update(|cx| {
                update_settings(cx, |settings| settings.remember_identity(known));
                windows::in_window_of(&repo, cx, move |window, cx| then(window, cx));
            });
        }
    })
    .detach();
}

/// Goes back to the author all repositories share.
pub fn clear_identity(repo: &Entity<RepoState>, cx: &mut App) {
    run(repo, Op::new("identity.clear"), cx, Repository::clear_identity);
}

/// Where the author comes from, how commits are signed and what remembers passwords. Never a key or a password.
pub fn sources(info: &IdentityInfo) -> Vec<String> {
    let mut lines = vec![];
    if let Some(email) = info.email.as_ref().or(info.name.as_ref()) {
        let source = match email.scope {
            SettingScope::System => t!("app.identity.from_system"),
            SettingScope::Global => t!("app.identity.from_global"),
            SettingScope::Local | SettingScope::Worktree => t!("app.identity.from_local"),
            SettingScope::Environment => t!("app.identity.from_environment"),
        };
        lines.push(t!("app.identity.source", source = source));
    }
    lines.push(match &info.signing {
        None => t!("app.identity.unsigned"),
        Some(signing) if signing.has_key => t!("app.identity.signed", format = signing.format),
        Some(signing) => t!("app.identity.signed_by_email", format = signing.format),
    });
    lines.push(if info.credential_helpers.is_empty() {
        t!("app.identity.no_helper")
    } else {
        t!("app.identity.helper", names = info.credential_helpers.join(", "))
    });
    lines
}
