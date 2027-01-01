//! "Something went wrong?": ways out by what happened, for those who do not know what Git calls it. On top is what
//! this repository shows signs of right now. Everything here only leads to commands that exist elsewhere, too.

use gitxium_core::{
    fixes::IdentityNotice,
    local_files::LocalState,
    lock::{LockFile, LockState},
    model::Ongoing,
};
use gitxium_i18n::{t, translate};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
        button::Button,
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{
    actions::{
        perform,
        registry::{self, Command},
        scene::Scene,
    },
    icons::IconName,
    settings::settings,
    state::{RepoEvent, RepoState},
};

/// What may have happened, by the key of its texts, and the command that helps.
type Situation = (&'static str, &'static Command);

/// In the order of how often they happen, below the keys of their headings.
const GROUPS: [(&str, &[Situation]); 4] = [
    (
        "commits",
        &[
            ("wrong_branch", &registry::FIX_BRANCH),
            ("secret", &registry::FIX_FILE),
            ("wrong_author", &registry::FIX_AUTHOR),
            ("undo", &registry::UNDO),
        ],
    ),
    (
        "files",
        &[
            ("local", &registry::LOCAL_FILES),
            ("untrack", &registry::UNTRACK),
            ("phantoms", &registry::PHANTOMS),
        ],
    ),
    (
        "branches",
        &[
            ("abort", &registry::ABORT),
            ("same_conflict", &registry::REMEMBER_CONFLICTS),
            ("code_missing", &registry::TAKEN_BACK),
            ("not_merged", &registry::MISSING_COMMITS),
            ("rewritten", &registry::TAKE_NEW),
            ("too_many", &registry::TIDY_BRANCHES),
        ],
    ),
    (
        "lost",
        &[
            ("lost_commit", &registry::RESCUE),
            ("earlier", &registry::SHOW_JOURNAL),
            ("broken", &registry::BISECT),
            ("locked", &registry::CHECK_LOCK),
            ("gitxium", &registry::DIAGNOSTICS),
        ],
    ),
];

/// A sign of trouble in this repository.
struct Sign {
    /// Names its text and the row.
    key: &'static str,
    text: String,
    command: &'static Command,
}

/// What only Git or the disk can tell.
#[derive(Default)]
struct Probe {
    lock: Option<LockFile>,
    identity: Option<IdentityNotice>,
}

struct Trouble {
    repo: Entity<RepoState>,
    filter: Entity<InputState>,
    probe: Probe,
    /// Answers to earlier questions are dropped.
    generation: u64,
}

pub fn open(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| Trouble::new(repo.clone(), window, cx));
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(42.).to_pixels(window.rem_size()))
            .title(t!("trouble.title"))
            .child(view.clone())
    });
}

/// The signs, most pressing first.
fn signs(state: &RepoState, probe: &Probe, scene: &Scene) -> Vec<Sign> {
    let mut found = vec![];
    let mut add = |key, text, command: &'static Command| {
        if command.check_offer(scene, None).is_ok() {
            found.push(Sign { key, text, command });
        }
    };
    if let Some(lock) = &probe.lock
        && matches!(lock.state, LockState::LeftOver | LockState::Unclear)
    {
        add("locked", t!("trouble.sign.locked"), &registry::CHECK_LOCK);
    }
    if let Some(status) = state.status() {
        let conflicts = status.conflicts.len();
        if conflicts > 0 {
            add(
                "conflicts",
                t!("trouble.sign.conflicts", count = conflicts),
                &registry::SHOW_CHANGES,
            );
            add("abort", t!("trouble.sign.abort"), &registry::ABORT);
        } else if status.ongoing.is_some_and(|ongoing| ongoing != Ongoing::Bisect) {
            add("unfinished", t!("trouble.sign.unfinished"), &registry::CONTINUE);
        }
        if status.branch.is_none() && status.head.is_some() && status.ongoing.is_none() {
            add("detached", t!("trouble.sign.detached"), &registry::CREATE_BRANCH);
        }
    }
    add("rewritten", t!("trouble.sign.rewritten"), &registry::TAKE_NEW);
    add("waiting", t!("trouble.sign.waiting"), &registry::PUT_BACK);
    let stuck = state
        .local_files()
        .iter()
        .filter(|file| file.state.is_waiting() || file.state == LocalState::Overlaps)
        .count();
    if stuck > 0 {
        add(
            "local",
            t!("trouble.sign.local", count = stuck),
            &registry::LOCAL_FILES,
        );
    }
    if let Some(notice) = &probe.identity {
        add(
            "identity",
            t!(
                "trouble.sign.identity",
                now = notice.now.email,
                usual = notice.usual.email
            ),
            &registry::IDENTITY,
        );
    }
    let phantoms = state.phantoms.value.as_ref().map_or(0, |all| all.files.len());
    if phantoms > 0 {
        add(
            "phantoms",
            t!("trouble.sign.phantoms", count = phantoms),
            &registry::PHANTOMS,
        );
    }
    found
}

fn title_of(key: &str) -> String {
    translate(&format!("trouble.{key}.title"), &[])
}

fn text_of(key: &str) -> String {
    translate(&format!("trouble.{key}.text"), &[])
}

impl Trouble {
    fn new(repo: Entity<RepoState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("trouble.filter")));
        cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&repo, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
            if matches!(event, RepoEvent::Finished(_)) {
                this.look(cx);
            }
        })
        .detach();
        let input = filter.clone();
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| input.focus(window, cx));
        });
        let mut this = Self {
            repo,
            filter,
            probe: Probe::default(),
            generation: 0,
        };
        this.look(cx);
        this
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let repo = self.repo.read(cx).repo.clone();
        let read = cx.background_spawn(async move {
            // A sign that cannot be read is no sign; the command itself reports what is wrong
            Probe {
                lock: repo.lock_file(None).unwrap_or_default(),
                identity: repo.identity_notice().unwrap_or_default(),
            }
        });
        cx.spawn(async move |this, cx| {
            let probe = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.probe = probe;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

/// Closing first gives the focus back to where the command looks for its object.
fn button(id: String, command: &'static Command) -> Button {
    Button::new(SharedString::from(id))
        .small()
        .label(command.label())
        .on_click(move |_, window, cx| {
            window.close_dialog(cx);
            perform(command, None, window, cx);
        })
}

fn heading(text: String, cx: &App) -> impl IntoElement + use<> {
    div()
        .py_1()
        .text_xs()
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

fn sign_row(sign: &Sign, cx: &App) -> AnyElement {
    let theme = cx.theme();
    h_flex()
        .id(SharedString::from(format!("sign:{}", sign.key)))
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(sign.text.clone())
        .px_3()
        .py_2()
        .gap_3()
        .rounded(theme.radius)
        .bg(theme.warning.opacity(0.12))
        .text_sm()
        .child(
            Icon::new(IconName::TriangleAlert)
                .small()
                .text_color(theme.warning),
        )
        .child(div().flex_1().min_w_0().child(sign.text.clone()))
        .child(
            button(format!("sign-go:{}", sign.key), sign.command)
                .flex_none()
                // The name of a page does not tell what to do there
                .when(sign.key == "conflicts", |this| this.label(t!("trouble.resolve"))),
        )
        .into_any_element()
}

fn situation_row((key, command): Situation, scene: &Scene, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let check = command.check_offer(scene, None);
    let title = title_of(key);
    h_flex()
        .id(SharedString::from(format!("trouble:{key}")))
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(title.clone())
        .py_2()
        .gap_4()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(div().text_sm().child(title))
                .child(div().text_xs().text_color(muted).child(text_of(key)))
                .when_some(check.as_ref().err().cloned(), |this, reason| {
                    this.child(
                        div()
                            .id(SharedString::from(format!("trouble-reason:{key}")))
                            .test_support()
                            .aria_label(reason.clone())
                            .text_xs()
                            .text_color(muted)
                            .child(t!("trouble.not_now", reason = reason)),
                    )
                }),
        )
        .child(
            button(format!("trouble-go:{key}"), command)
                .flex_none()
                .disabled(check.is_err()),
        )
        .into_any_element()
}

impl Render for Trouble {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.filter.read(cx).value().to_lowercase();
        let current = settings(cx);
        let state = self.repo.read(cx);
        let scene = Scene::of(Some(state), cx);
        // Someone who searches knows what is wrong
        let signs = if query.trim().is_empty() {
            signs(state, &self.probe, &scene)
        } else {
            vec![]
        };
        let matches = |(key, command): &Situation| {
            let text = format!("{} {} {}", title_of(key), text_of(key), command.search_text()).to_lowercase();
            query.split_whitespace().all(|word| text.contains(word))
        };
        let unusable = |(_, command): &Situation| command.check_offer(&scene, None).is_err();
        let mut groups: Vec<(&str, Vec<Situation>)> = GROUPS
            .into_iter()
            .map(|(group, situations)| {
                let mut situations: Vec<Situation> = situations
                    .iter()
                    .copied()
                    .filter(|(_, command)| !command.is_hidden(current))
                    .filter(|situation| matches(situation))
                    .collect();
                situations.sort_by_key(unusable);
                (group, situations)
            })
            .filter(|(_, situations)| !situations.is_empty())
            .collect();
        // During a merge most of the rest has to wait; whoever is stuck should not have to look past it
        groups.sort_by_key(|(_, situations)| situations.iter().all(unusable));
        let groups: Vec<AnyElement> = groups
            .into_iter()
            .map(|(group, situations)| {
                let rows: Vec<AnyElement> = situations
                    .into_iter()
                    .map(|situation| situation_row(situation, &scene, cx))
                    .collect();
                v_flex()
                    .pb_3()
                    .child(heading(translate(&format!("trouble.group.{group}"), &[]), cx))
                    .children(rows)
                    .into_any_element()
            })
            .collect();
        let nothing = groups.is_empty();
        v_flex()
            .id("trouble")
            .test_support()
            .gap_3()
            .child(Input::new(&self.filter).id("trouble-filter").small())
            .child(
                v_flex()
                    .max_h(rems(30.))
                    // The bar lies on top of the content and would cover the buttons
                    .pr_4()
                    .overflow_y_scrollbar()
                    .when(!signs.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .id("trouble-signs")
                                .test_support()
                                .pb_3()
                                .gap_1()
                                .child(heading(t!("trouble.here"), cx))
                                .children(signs.iter().map(|sign| sign_row(sign, cx))),
                        )
                    })
                    .children(groups)
                    .when(nothing, |this| {
                        this.child(
                            v_flex()
                                .id("trouble-nothing")
                                .test_support()
                                .py_6()
                                .gap_3()
                                .items_center()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("trouble.nothing"))
                                .child(button("trouble-palette".into(), &registry::PALETTE)),
                        )
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("trouble.note")),
            )
    }
}

#[cfg(test)]
mod tests {
    use gitxium_i18n::{Language, translate_in};

    use super::*;

    #[test]
    fn every_situation_is_described_in_every_language() {
        let keys = GROUPS.iter().flat_map(|(group, situations)| {
            let texts = situations
                .iter()
                .flat_map(|(key, _)| [format!("trouble.{key}.title"), format!("trouble.{key}.text")]);
            std::iter::once(format!("trouble.group.{group}")).chain(texts)
        });
        for key in keys {
            for language in Language::ALL {
                assert_ne!(translate_in(language, &key, &[]), key, "{language:?}");
            }
        }
    }
}
