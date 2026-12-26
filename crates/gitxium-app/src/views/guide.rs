//! A tour of the application: the first choices, then what people do every day, each with a button that leads there.
//! Shown by itself once, to whoever has never used GitXium before, and from the "Help" menu ever after.

use gitxium_i18n::t;
use gitxium_i18n::translate;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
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

use super::settings_dialog;
use crate::{
    actions::{
        keymap, perform,
        registry::{self, Command},
        scene::Scene,
    },
    icons::IconName,
    settings::{AppSettings, settings},
    windows,
};

/// Something worth knowing, with the command it is about if that has a key.
struct Point {
    icon: IconName,
    /// `guide.<step>.<id>` is its title, and the same with `_text` explains it.
    id: &'static str,
    command: Option<&'static Command>,
}

struct Step {
    id: &'static str,
    icon: IconName,
    points: &'static [Point],
    /// What can be tried right away.
    actions: &'static [&'static Command],
}

const fn point(icon: IconName, id: &'static str, command: Option<&'static Command>) -> Point {
    Point { icon, id, command }
}

static STEPS: [Step; 7] = [
    // The choices are made in here
    Step {
        id: "start",
        icon: IconName::Settings,
        points: &[],
        actions: &[],
    },
    Step {
        id: "open",
        icon: IconName::FolderOpen,
        points: &[
            point(IconName::FolderOpen, "folder", Some(&registry::OPEN)),
            point(IconName::CloudDownload, "clone", Some(&registry::CLONE)),
            point(IconName::Star, "home", Some(&registry::SHOW_PROJECTS)),
        ],
        actions: &[&registry::OPEN, &registry::CLONE],
    },
    Step {
        id: "save",
        icon: IconName::GitCommitHorizontal,
        points: &[
            point(IconName::FileDiff, "look", Some(&registry::SHOW_CHANGES)),
            point(IconName::Check, "choose", None),
            point(IconName::Sparkles, "message", Some(&registry::COMMIT)),
        ],
        actions: &[&registry::SHOW_CHANGES],
    },
    Step {
        id: "sync",
        icon: IconName::ArrowDownUp,
        points: &[
            point(IconName::ArrowDownUp, "button", Some(&registry::SYNC)),
            point(IconName::GitBranch, "branch", Some(&registry::CREATE_BRANCH)),
            point(IconName::GitMerge, "conflict", None),
        ],
        actions: &[&registry::SYNC, &registry::CREATE_BRANCH],
    },
    Step {
        id: "undo",
        icon: IconName::Undo2,
        points: &[
            point(IconName::Undo2, "step", Some(&registry::UNDO)),
            point(IconName::Clock, "journal", Some(&registry::SHOW_JOURNAL)),
            point(IconName::ShieldAlert, "ask", None),
        ],
        actions: &[&registry::SHOW_JOURNAL],
    },
    Step {
        id: "terminal",
        icon: IconName::SquareTerminal,
        points: &[
            point(
                IconName::SquareTerminal,
                "button",
                Some(&registry::TOGGLE_TERMINAL),
            ),
            point(IconName::Maximize2, "fill", Some(&registry::FILL_TERMINAL)),
            point(IconName::Columns2, "split", Some(&registry::SPLIT_TERMINAL_RIGHT)),
        ],
        actions: &[&registry::TOGGLE_TERMINAL],
    },
    Step {
        id: "find",
        icon: IconName::Search,
        points: &[
            point(IconName::Search, "palette", Some(&registry::PALETTE)),
            point(IconName::Keyboard, "keys", Some(&registry::SHORTCUTS)),
            point(IconName::Bot, "assistant", Some(&registry::SETTINGS)),
        ],
        actions: &[&registry::PALETTE, &registry::SHORTCUTS, &registry::SETTINGS],
    },
];

fn text(step: &Step, id: &str) -> String {
    translate(&format!("guide.{}.{id}", step.id), &[])
}

struct Guide {
    step: usize,
    /// The furthest step seen, up to which the list shows check marks.
    seen: usize,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        cx.observe_global::<AppSettings>(|_, cx| cx.notify()).detach();
        Guide {
            step: 0,
            seen: 0,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
        }
    });
    let focus = view.read(cx).focus.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .w(rems(54.).to_pixels(window.rem_size()))
            .margin_top(window.viewport_size().height * 0.08)
            // The list of steps reaches to the edges
            .p_0()
            .child(view.clone())
    });
    window.defer(cx, move |window, cx| focus.focus(window, cx));
}

impl Guide {
    fn go(&mut self, step: usize, cx: &mut Context<Self>) {
        self.step = step.min(STEPS.len() - 1);
        self.seen = self.seen.max(self.step);
        self.scroll.set_offset(gpui_kit::Point::default());
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "right" => self.go(self.step + 1, cx),
            "left" => self.go(self.step.saturating_sub(1), cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let steps = STEPS.iter().enumerate().map(|(ix, step)| {
            let (active, done) = (ix == self.step, ix < self.seen && ix != self.step);
            let title = text(step, "name");
            h_flex()
                .id(("guide-step", ix))
                .test_support()
                .role(gpui_kit::Role::Tab)
                .aria_label(title.clone())
                .aria_selected(active)
                .px_2()
                .py_1p5()
                .gap_2()
                .rounded(theme.radius)
                .text_sm()
                .cursor_pointer()
                .map(|this| {
                    if active {
                        this.bg(theme.sidebar_accent)
                            .text_color(theme.sidebar_accent_foreground)
                            .font_medium()
                    } else {
                        this.hover(|this| this.bg(theme.list_hover))
                    }
                })
                .child(
                    Icon::new(if done { IconName::Check } else { step.icon })
                        .small()
                        .text_color(if done {
                            theme.success
                        } else if active {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        }),
                )
                .child(div().flex_1().min_w_0().truncate().child(title))
                .on_click(cx.listener(move |this, _, _, cx| this.go(ix, cx)))
        });
        let steps: Vec<_> = steps.collect();
        v_flex()
            .w(rems(13.))
            .flex_none()
            .p_3()
            .gap_1()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .rounded_l(theme.radius_lg)
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .pb_2()
                    .font_semibold()
                    .child(t!("guide.title")),
            )
            .children(steps)
            .into_any_element()
    }

    fn render_point(step: &Step, point: &Point, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let keys = point.command.and_then(|command| {
            let keys = keymap::keys(command, settings(cx));
            keymap::parse(keys.first()?)
        });
        h_flex()
            .items_start()
            .gap_3()
            .child(
                h_flex()
                    .size_8()
                    .flex_none()
                    .justify_center()
                    .rounded(theme.radius)
                    .bg(theme.primary.opacity(0.12))
                    .child(Icon::new(point.icon).small().text_color(theme.primary)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .child(div().font_medium().child(text(step, point.id)))
                            .children(keys.map(Kbd::new)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(text(step, &format!("{}_text", point.id))),
                    ),
            )
            .into_any_element()
    }

    /// Buttons that leave the tour for the real thing.
    fn render_actions(step: &'static Step, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if step.actions.is_empty() {
            return None;
        }
        let shell = windows::shell_of(window.window_handle().window_id(), cx);
        let repo = shell
            .and_then(|shell| shell.read(cx).workspace())
            .map(|workspace| workspace.read(cx).state.clone());
        let scene = Scene::of(repo.as_ref().map(|repo| repo.read(cx)), cx);
        let checks: Vec<_> = step
            .actions
            .iter()
            .map(|command| (*command, command.check(&scene, None)))
            .collect();
        let reason = checks.iter().find_map(|(_, check)| check.clone().err());
        let buttons = checks.into_iter().enumerate().map(|(ix, (command, check))| {
            Button::new(("guide-try", ix))
                .small()
                .outline()
                .icon(Icon::new(command.icon))
                .label(command.label())
                .disabled(check.is_err())
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    perform(command, None, window, cx);
                })
        });
        Some(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("guide.try")),
                )
                .children(buttons)
                .children(reason.map(|reason| {
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(reason)
                }))
                .into_any_element(),
        )
    }

    fn render_foot(&self, cx: &mut Context<Self>) -> AnyElement {
        let last = self.step + 1 == STEPS.len();
        let progress: SharedString = t!("guide.progress", step = self.step + 1, count = STEPS.len()).into();
        h_flex()
            .flex_none()
            .px_6()
            .py_3()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id("guide-progress")
                    .test_support()
                    .aria_label(progress.clone())
                    .flex_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(progress),
            )
            .when(!last, |this| {
                this.child(
                    Button::new("guide-skip")
                        .small()
                        .ghost()
                        .label(t!("guide.skip"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
            })
            .when(self.step > 0, |this| {
                this.child(
                    Button::new("guide-back")
                        .small()
                        .label(t!("guide.back"))
                        .on_click(cx.listener(|this, _, _, cx| this.go(this.step.saturating_sub(1), cx))),
                )
            })
            .child(
                Button::new("guide-next")
                    .small()
                    .primary()
                    .label(if last { t!("guide.done") } else { t!("guide.next") })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if last {
                            window.close_dialog(cx);
                        } else {
                            this.go(this.step + 1, cx);
                        }
                    })),
            )
            .into_any_element()
    }
}

impl Render for Guide {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let step = &STEPS[self.step];
        // In a low window the page scrolls, so that the buttons below it stay in view
        let height = (window.viewport_size().height * 0.8).min(rems(36.).to_pixels(window.rem_size()));
        let points = step
            .points
            .iter()
            .map(|point| Self::render_point(step, point, cx));
        let points: Vec<_> = points.collect();
        let actions = Self::render_actions(step, window, cx);
        let first = (self.step == 0).then(|| settings_dialog::first_choices(cx));
        h_flex()
            .id("guide")
            .test_support()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .items_stretch()
            .h(height)
            .child(self.render_list(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id("guide-page")
                            .flex_1()
                            .min_h_0()
                            .track_scroll(&self.scroll)
                            .overflow_y_scrollbar()
                            .child(
                                v_flex()
                                    .p_6()
                                    .gap_5()
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            // Leaves room for the button that closes the dialog
                                            .pr_8()
                                            .child(div().text_xl().font_semibold().child(text(step, "title")))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(text(step, "intro")),
                                            ),
                                    )
                                    .children(first)
                                    .children(points)
                                    .children(actions),
                            ),
                    )
                    .child(self.render_foot(cx)),
            )
    }
}
