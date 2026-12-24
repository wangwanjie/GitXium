//! Getting back lost work. Everything here only reads until a button says otherwise.

mod commits;

use gitxium_core::{Repository, Result};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    div,
};

use self::commits::CommitsView;
use super::common;
use crate::{
    actions::ShowJournal,
    icons::IconName,
    settings::settings,
    state::{Load, RepoEvent, RepoState},
};

pub struct RescueView {
    focus: FocusHandle,
    /// Reading all this is not free, so it is only kept current while it is on screen.
    active: bool,
    commits: Entity<CommitsView>,
}

impl RescueView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
            if this.active && matches!(event, RepoEvent::Refs | RepoEvent::Journal) {
                this.reload(cx);
            }
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            active: false,
            commits: cx.new(|cx| CommitsView::new(repo, cx)),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        if active {
            self.reload(cx);
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.commits.update(cx, |view, cx| view.reload(cx));
    }
}

/// Reads one section's data in the background. Requests made meanwhile are answered by one more read afterwards.
fn load<V: 'static, T: Send + 'static>(
    view: &mut V,
    slot: fn(&mut V) -> &mut Load<T>,
    repo: Repository,
    read: fn(&Repository) -> Result<T>,
    done: fn(&mut V, &mut Context<V>),
    cx: &mut Context<V>,
) {
    let Some(generation) = slot(view).begin_or_queue() else {
        return;
    };
    cx.spawn(async move |this, cx| {
        let work = repo.clone();
        let result = cx.background_spawn(async move { read(&work) }).await;
        let _ = this.update(cx, |this, cx| {
            if !slot(this).finish(generation, result) {
                return;
            }
            done(this, cx);
            cx.notify();
            if slot(this).take_again() {
                load(this, slot, repo, read, done, cx);
            }
        });
    })
    .detach();
    cx.spawn(async move |this, cx| {
        cx.background_executor()
            .timer(crate::state::repo::SLOW_AFTER)
            .await;
        let _ = this.update(cx, |this, cx| {
            if slot(this).mark_slow(generation) {
                cx.notify();
            }
        });
    })
    .detach();
}

/// What to show while there is no data: nothing at first, then a placeholder, or the error.
fn pending<T>(
    id: &'static str,
    load: &Load<T>,
    retry: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    match &load.error {
        Some(error) => common::error(id, error, retry, window, cx),
        None if load.is_slow() => common::loading_rows(cx),
        None => div().into_any_element(),
    }
}

impl Render for RescueView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if settings(cx).simple {
            t!("app.rescue.title_simple")
        } else {
            t!("app.rescue.title")
        };
        v_flex()
            .id("rescue-view")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .h_10()
                    .flex_none()
                    .px_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("rescue-back")
                            .small()
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .label(t!("app.nav.journal"))
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowJournal), cx)),
                    )
                    .child(div().text_sm().font_medium().child(title)),
            )
            .child(div().flex_1().min_h_0().child(self.commits.clone()))
    }
}
