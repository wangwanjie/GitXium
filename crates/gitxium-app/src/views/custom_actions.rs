//! The user's own actions, and what the open repository shares.

use gitxium_core::custom::{Action, Place, SHARED_FILE};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        kbd::Kbd,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::command_form::{self, Spec, Values};
use crate::{
    actions::keymap,
    commands::command_line,
    desktop::OwnAction,
    format,
    settings::{AppSettings, settings, update_settings},
    state::RepoState,
};

struct CustomActions {
    repo: Option<Entity<RepoState>>,
}

pub fn open(repo: Option<Entity<RepoState>>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx: &mut Context<CustomActions>| {
        cx.observe_global::<AppSettings>(|_, cx| cx.notify()).detach();
        CustomActions { repo }
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(40.).to_pixels(window.rem_size()))
            .title(t!("desktop.custom.title"))
            .child(view.clone())
    });
}

fn place_name(place: Place) -> String {
    match place {
        Place::Commit => t!("desktop.custom.place_commit"),
        Place::File => t!("desktop.custom.place_file"),
        Place::Branch => t!("desktop.custom.place_branch"),
        Place::Repository => t!("desktop.custom.place_repository"),
    }
}

/// An ID that no other action has had.
fn new_id() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    format!("own-{:x}", now.unwrap_or_default().as_nanos())
}

/// Edits an action, or a new one.
pub fn edit(own: Option<OwnAction>, window: &mut Window, cx: &mut App) {
    let title = if own.is_some() {
        t!("desktop.custom.edit_one")
    } else {
        t!("desktop.custom.new")
    };
    let own = own.unwrap_or_else(|| OwnAction {
        action: Action {
            id: new_id(),
            changes: true,
            ..Action::default()
        },
        key: None,
    });
    let id = own.action.id.clone();
    let action = own.action;
    let spec = Spec {
        title,
        values: Values {
            name: action.name,
            program: action.program,
            args: action.args,
            place: Place::ALL.iter().position(|place| *place == action.place),
            toggles: vec![action.changes, action.show_output],
            key: own.key,
        },
        places: Place::ALL
            .map(|place| (place_name(place), place.variables()))
            .to_vec(),
        toggles: vec![t!("desktop.custom.changes"), t!("desktop.custom.show_output")],
        key_of: Some(id.clone()),
    };
    command_form::open(spec, window, cx, move |values, _, cx| {
        let toggle = |ix: usize| values.toggles.get(ix).copied().unwrap_or(false);
        let place = values.place.and_then(|ix| Place::ALL.get(ix).copied());
        let action = Action {
            id: id.clone(),
            changes: toggle(0),
            show_output: toggle(1),
            name: values.name,
            place: place.unwrap_or_default(),
            program: values.program,
            args: values.args,
        };
        action.check()?;
        let own = OwnAction {
            action,
            key: values.key,
        };
        update_settings(cx, |settings| {
            let actions = &mut settings.desktop.actions;
            match actions.iter_mut().find(|known| known.action.id == own.action.id) {
                Some(known) => *known = own,
                None => actions.push(own),
            }
        });
        Ok(())
    });
}

impl CustomActions {
    fn render_action(&self, action: &Action, buttons: Vec<AnyElement>, cx: &App) -> AnyElement {
        let command: SharedString = command_line(action).into();
        h_flex()
            .id(SharedString::from(format!("action:{}", action.name)))
            .test_support()
            .aria_label(format!("{}, {command}", action.name))
            .py_1()
            .gap_2()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().min_w_0().truncate().child(action.name.clone()))
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(place_name(action.place)),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(command),
                    ),
            )
            .children(buttons)
            .into_any_element()
    }

    fn render_own(&self, own: &OwnAction, cx: &App) -> AnyElement {
        let mut buttons: Vec<AnyElement> = Vec::new();
        if let Some(key) = own.key.as_deref().and_then(keymap::parse) {
            buttons.push(Kbd::new(key).into_any_element());
        }
        let (edited, removed) = (own.clone(), own.action.id.clone());
        buttons.push(
            Button::new("edit-action")
                .xsmall()
                .ghost()
                .label(t!("desktop.custom.change"))
                .on_click(move |_, window, cx| edit(Some(edited.clone()), window, cx))
                .into_any_element(),
        );
        buttons.push(
            Button::new("remove-action")
                .xsmall()
                .ghost()
                .label(t!("app.common.remove"))
                .on_click(move |_, _, cx| {
                    update_settings(cx, |settings| {
                        settings.desktop.actions.retain(|own| own.action.id != removed);
                    });
                })
                .into_any_element(),
        );
        self.render_action(&own.action, buttons, cx)
    }

    /// Only looked at here. They run from the menus, after a question.
    fn render_shared(&self, cx: &App) -> Option<AnyElement> {
        let state = self.repo.as_ref()?.read(cx);
        let load = &state.shared_actions;
        let title = div()
            .pt_2()
            .font_semibold()
            .child(t!("desktop.custom.shared", file = SHARED_FILE));
        if let Some(error) = &load.error {
            let text = format::error_details(error);
            let problem = div().text_color(cx.theme().danger).child(text);
            return Some(v_flex().child(title).child(problem).into_any_element());
        }
        let shared = load.value.as_ref()?.as_ref()?;
        let key = state.repo.common_dir().display().to_string();
        let trusted = settings(cx).desktop.trusted.get(&key) == Some(&shared.fingerprint);
        let rows = shared
            .actions
            .iter()
            .map(|action| self.render_action(action, Vec::new(), cx));
        Some(
            v_flex()
                .child(title)
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(if trusted {
                            t!("desktop.custom.trusted")
                        } else {
                            t!("desktop.custom.untrusted")
                        }),
                )
                .children(rows)
                .when(trusted, |this| {
                    this.child(
                        Button::new("withdraw-trust")
                            .small()
                            .label(t!("desktop.custom.withdraw"))
                            .on_click(move |_, _, cx| {
                                update_settings(cx, |settings| {
                                    settings.desktop.trusted.remove(&key);
                                });
                            }),
                    )
                })
                .into_any_element(),
        )
    }
}

impl Render for CustomActions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let own: Vec<AnyElement> = settings(cx)
            .desktop
            .actions
            .iter()
            .map(|own| self.render_own(own, cx))
            .collect();
        let is_empty = own.is_empty();
        let shared = self.render_shared(cx);
        v_flex()
            .id("custom-actions")
            .test_support()
            .gap_2()
            .text_sm()
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("desktop.custom.note")),
            )
            .child(
                v_flex()
                    .max_h(rems(26.))
                    .overflow_y_scrollbar()
                    .when(is_empty, |this| {
                        this.child(div().py_2().child(t!("desktop.custom.none")))
                    })
                    .children(own)
                    .children(shared),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("new-action")
                        .primary()
                        .label(t!("desktop.custom.new"))
                        .on_click(|_, window, cx| edit(None, window, cx)),
                ),
            )
    }
}
