//! The two rows above the history. The first names the page and has the search and the operations, the second filters by
//! author and path and goes to a commit. In a narrow window the less important parts fold up.

use std::{cell::Cell, rc::Rc};

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, canvas,
    component::{
        ActiveTheme as _, Disableable as _, StyledExt as _, h_flex, menu::DropdownMenu as _, tooltip::Tooltip,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{
    super::{common, wash::soft},
    HistoryView,
};
use crate::{
    actions::{
        asking_item, perform, plain_item,
        registry::{self, Command},
        scene::Scene,
    },
    icons::IconName,
};

const OPERATIONS: [&Command; 6] = [
    &registry::CREATE_BRANCH,
    &registry::INTEGRATE,
    &registry::REBASE_ONTO,
    &registry::STASH,
    &registry::CREATE_TAG,
    &registry::DISCARD_ALL,
];

/// How wide the rows were in the last frame.
#[derive(Clone, Default)]
pub(super) struct Measured(Rc<Cell<f32>>);

impl Measured {
    /// A child for what is measured, which must be positioned. Draws once more when the width has changed.
    pub fn mark(&self) -> impl IntoElement + use<> {
        let known = self.0.clone();
        canvas(
            move |area, window, _| {
                let width = f32::from(area.size.width);
                if (known.replace(width) - width).abs() >= 1. {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

/// What there is room for, by the width in rems, so that large text folds up as well.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Room {
    width: f32,
}

impl Room {
    pub fn has_operations(self) -> bool {
        self.width >= 68.
    }

    pub fn has_title(self) -> bool {
        self.width >= 50.
    }

    pub fn has_count(self) -> bool {
        self.width >= 45.
    }

    /// What is also in a menu.
    pub fn has_extras(self) -> bool {
        self.width >= 40.
    }

    /// For the button with the chosen branches, in rems.
    pub fn scope(self) -> f32 {
        if self.width >= 45. { 14. } else { 6.5 }
    }

    fn has_names(self) -> bool {
        self.width >= 62.
    }

    fn path(self) -> f32 {
        match self.width {
            75.0.. => 14.,
            50.0.. => 11.,
            _ => 8.,
        }
    }

    fn jump(self) -> f32 {
        match self.width {
            75.0.. => 16.,
            50.0.. => 13.,
            _ => 10.,
        }
    }

    /// What is left for the authors: without the fields, the gaps between the three and the space at both ends.
    fn people(self) -> f32 {
        let label = if self.has_names() { 3. } else { 0. };
        self.width - self.path() - self.jump() - label - 2.6
    }
}

/// Why the command cannot run now. The same rules as for menus.
fn offer(command: &Command, scene: &Scene) -> Result<(), String> {
    command.check_offer(scene, None)
}

impl HistoryView {
    pub(super) fn room(&self, window: &Window) -> Room {
        let known = self.measured.0.get();
        // Not laid out yet
        let width = if known > 0. {
            known
        } else {
            f32::from(window.viewport_size().width)
        };
        Room {
            width: width / f32::from(window.rem_size()),
        }
    }

    /// The name of the page and how many commits are listed. Counts nothing that is not in memory.
    pub(super) fn render_title(&self, room: Room, cx: &App) -> AnyElement {
        let list = self.list(cx);
        let count = self.rows(cx).map_or(0, |rows| rows.len());
        let is_loading = list.is_loading();
        let (text, label) = if is_loading {
            (
                format!("{count}…"),
                t!("history_bar.count.loading", count = count),
            )
        } else {
            (count.to_string(), t!("history_bar.count.all", count = count))
        };
        let theme = cx.theme();
        let label: SharedString = label.into();
        h_flex()
            .flex_none()
            .gap_1p5()
            .when(room.has_title(), |this| {
                this.child(
                    div()
                        .id("history-title")
                        .test_support()
                        .font_semibold()
                        .child(t!("app.nav.history")),
                )
            })
            .when(room.has_count(), |this| {
                this.child(
                    div()
                        .id("history-count")
                        .test_support()
                        .aria_label(label.clone())
                        .px_1p5()
                        .rounded_full()
                        .bg(theme.muted_foreground.opacity(0.12))
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(text)
                        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx)),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_operations(&self, room: Room, cx: &mut Context<Self>) -> AnyElement {
        if !room.has_operations() {
            let repo = self.repo.clone();
            return common::icon_button("history-more", IconName::Ellipsis, t!("app.common.more"))
                .dropdown_menu(move |menu, _, cx| {
                    OPERATIONS.into_iter().fold(menu, |menu, command| {
                        menu.item(if command.can_ask() {
                            asking_item(command, &repo, cx)
                        } else {
                            plain_item(command, &repo, cx)
                        })
                    })
                })
                .into_any_element();
        }
        let scene = Scene::of(Some(self.repo.read(cx)), cx);
        let buttons = OPERATIONS.map(|command| {
            let offered = offer(command, &scene);
            let is_offered = offered.is_ok();
            let id = SharedString::from(format!("operation:{}", command.id));
            let name = command.label();
            let button = common::icon_button(id, command.icon, name.clone()).disabled(!is_offered);
            let button = match offered {
                Ok(()) => button.tooltip_with_action(name, &*command.action(), None),
                Err(reason) => button.tooltip(t!("app.menu.unavailable", name = name, reason = reason)),
            };
            soft(
                button.on_click(move |_, window, cx| perform(command, None, window, cx)),
                is_offered,
            )
        });
        h_flex()
            .id("history-operations")
            .flex_none()
            .px_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .children(buttons)
            .into_any_element()
    }

    /// Authors, path and going to a commit.
    pub(super) fn render_second_row(
        &self,
        room: Room,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let people = self.render_people(!room.has_names(), room.people(), window, cx);
        h_flex()
            .id("history-bar")
            .test_support()
            .h(rems(2.2))
            .flex_none()
            .px_3()
            .pb_1()
            .gap_2()
            .when(room.has_names(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("app.filter.author")),
                )
            })
            .child(people)
            .child(self.render_path(room.path(), cx))
            .child(self.render_jump(room.jump(), cx))
            .into_any_element()
    }

    /// Texts copied into the fields follow a language change.
    pub(super) fn relabel_bar(&self, window: &mut Window, cx: &mut App) {
        for (input, text) in [
            (&self.paths.input, t!("history_bar.path.hint")),
            (&self.jump.input, t!("history_bar.jump.hint")),
        ] {
            input.update(cx, |input, cx| input.set_placeholder(text, window, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_has_room_or_is_folded() {
        for width in 30..200 {
            let room = Room { width: width as f32 };
            assert!(room.people() > 8., "{width}");
            // What was there does not go when the window grows
            let wider = Room {
                width: room.width + 1.,
            };
            let parts = |room: Room| {
                [
                    room.has_operations(),
                    room.has_title(),
                    room.has_count(),
                    room.has_extras(),
                    room.has_names(),
                ]
            };
            assert!(
                parts(room)
                    .into_iter()
                    .zip(parts(wider))
                    .all(|(one, two)| one <= two)
            );
        }
    }
}
