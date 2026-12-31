//! A tour of the application: the first choices, a map of the window, what people do every day and where to find it,
//! and the keys used most.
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
    px, relative, rems,
};

use super::{settings_dialog, shortcuts};
use crate::{
    actions::{
        keymap, perform,
        registry::{self, Command},
        scene::Scene,
        schemes::Scheme,
    },
    icons::IconName,
    settings::{AppSettings, Settings, settings},
    windows,
};

/// Something worth knowing, with the command it is about if that has a key.
struct Point {
    icon: IconName,
    /// `guide.<step>.<id>` is its title, `_text` explains it and `_where` says where to find it.
    id: &'static str,
    command: Option<&'static Command>,
    has_place: bool,
    simple: InSimple,
}

/// What simple mode makes of a point.
#[derive(Clone, Copy, PartialEq)]
enum InSimple {
    Same,
    /// It looks different there, so all of its texts have a version that ends in `_simple`.
    Differs,
    /// Simple mode does not have it.
    Missing,
}

impl Point {
    const fn differs(mut self) -> Self {
        self.simple = InSimple::Differs;
        self
    }

    const fn professional(mut self) -> Self {
        self.simple = InSimple::Missing;
        self
    }

    /// For what is not in one place, or where the text already says it.
    const fn without_place(mut self) -> Self {
        self.has_place = false;
        self
    }

    /// The translation keys of the title, the explanation and the place.
    fn keys(&self, step: &Step, simple: bool) -> (String, String, Option<String>) {
        let ending = if simple && self.simple == InSimple::Differs {
            "_simple"
        } else {
            ""
        };
        let key = |part: &str| format!("guide.{}.{}{part}{ending}", step.id, self.id);
        (key(""), key("_text"), self.has_place.then(|| key("_where")))
    }
}

/// What a page shows apart from its points.
#[derive(Clone, Copy, PartialEq)]
enum Extra {
    None,
    /// The first settings.
    Choices,
    /// A drawing of the window, whose numbers are those of the points.
    Map,
    /// The keys used most, as they are set now.
    Keys,
}

struct Step {
    id: &'static str,
    icon: IconName,
    extra: Extra,
    points: &'static [Point],
    /// What can be tried right away.
    actions: &'static [&'static Command],
}

const fn point(icon: IconName, id: &'static str, command: Option<&'static Command>) -> Point {
    Point {
        icon,
        id,
        command,
        has_place: true,
        simple: InSimple::Same,
    }
}

static STEPS: [Step; 10] = [
    Step {
        id: "start",
        icon: IconName::Settings,
        extra: Extra::Choices,
        points: &[],
        actions: &[],
    },
    Step {
        id: "open",
        icon: IconName::FolderOpen,
        extra: Extra::None,
        points: &[
            point(IconName::FolderOpen, "folder", Some(&registry::OPEN)),
            point(IconName::CloudDownload, "clone", Some(&registry::CLONE)),
            point(IconName::House, "home", Some(&registry::SHOW_PROJECTS)),
            point(IconName::AppWindow, "tabs", Some(&registry::NEXT_TAB)),
        ],
        actions: &[&registry::OPEN, &registry::CLONE],
    },
    Step {
        id: "window",
        icon: IconName::LayoutDashboard,
        extra: Extra::Map,
        // In the order of the numbers in the drawing
        points: &[
            point(IconName::House, "tabs", Some(&registry::SHOW_PROJECTS)).without_place(),
            point(IconName::Search, "tools", Some(&registry::PALETTE)).without_place(),
            point(IconName::GitBranch, "branch", None).without_place(),
            point(IconName::FolderTree, "pages", None)
                .without_place()
                .differs(),
            point(IconName::Undo2, "actions", Some(&registry::UNDO))
                .without_place()
                .differs(),
            point(IconName::FileDiff, "content", None)
                .without_place()
                .differs(),
            point(IconName::Clock, "status", None).without_place(),
        ],
        actions: &[],
    },
    Step {
        id: "save",
        icon: IconName::GitCommitHorizontal,
        extra: Extra::None,
        points: &[
            point(IconName::FileDiff, "look", Some(&registry::SHOW_CHANGES)).differs(),
            point(IconName::Eye, "preview", Some(&registry::PREVIEW)),
            point(IconName::Check, "choose", Some(&registry::LIST_STAGE)).differs(),
            point(IconName::Pencil, "message", Some(&registry::COMMIT)).differs(),
            point(IconName::Trash, "discard", Some(&registry::DISCARD_FILES)).differs(),
        ],
        actions: &[&registry::SHOW_CHANGES],
    },
    Step {
        id: "history",
        icon: IconName::Clock,
        extra: Extra::None,
        points: &[
            point(
                IconName::GitCommitHorizontal,
                "page",
                Some(&registry::SHOW_HISTORY),
            )
            .differs(),
            point(IconName::Search, "search", Some(&registry::SEARCH)).differs(),
            point(IconName::Menu, "menu", None).differs(),
            point(IconName::User, "file", Some(&registry::FILE_HISTORY)).professional(),
            point(IconName::ArchiveRestore, "restore", None).differs(),
        ],
        actions: &[&registry::SHOW_HISTORY],
    },
    Step {
        id: "sync",
        icon: IconName::ArrowDownUp,
        extra: Extra::None,
        points: &[
            point(IconName::ArrowDownUp, "button", None).differs(),
            point(IconName::GitBranch, "branch", Some(&registry::CREATE_BRANCH)),
            point(IconName::GitMerge, "merge", Some(&registry::INTEGRATE)).differs(),
            point(IconName::ShieldAlert, "conflict", None),
            point(IconName::Globe, "requests", None).differs(),
        ],
        actions: &[&registry::SYNC, &registry::CREATE_BRANCH],
    },
    Step {
        id: "undo",
        icon: IconName::Undo2,
        extra: Extra::None,
        points: &[
            point(IconName::Undo2, "step", Some(&registry::UNDO)),
            point(IconName::Clock, "journal", Some(&registry::SHOW_JOURNAL)).differs(),
            point(IconName::ArchiveRestore, "rescue", Some(&registry::RESCUE)),
            point(IconName::ShieldAlert, "ask", None).without_place(),
        ],
        actions: &[&registry::SHOW_JOURNAL],
    },
    Step {
        id: "terminal",
        icon: IconName::SquareTerminal,
        extra: Extra::None,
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
        extra: Extra::None,
        points: &[
            point(IconName::Search, "palette", Some(&registry::PALETTE)),
            point(IconName::Settings, "settings", Some(&registry::SETTINGS)),
            point(IconName::LayoutDashboard, "mode", Some(&registry::TOGGLE_MODE)),
            point(IconName::Bot, "assistant", None),
            point(IconName::BookOpen, "again", None),
        ],
        actions: &[&registry::PALETTE, &registry::SETTINGS],
    },
    Step {
        id: "keys",
        icon: IconName::Keyboard,
        extra: Extra::Keys,
        points: &[],
        actions: &[&registry::SHORTCUTS],
    },
];

/// Commands worth knowing the keys of. `guide.keys.<id>` is the title of a group.
struct KeyGroup {
    id: &'static str,
    commands: &'static [&'static Command],
}

/// Side by side, about equally long.
static KEYS: [&[KeyGroup]; 2] = [
    &[
        KeyGroup {
            id: "git",
            commands: &[
                &registry::COMMIT,
                &registry::COMMIT_PUSH,
                &registry::PULL,
                &registry::PUSH,
                &registry::FETCH,
                &registry::CREATE_BRANCH,
                &registry::STASH,
                &registry::UNDO,
                &registry::REDO,
            ],
        },
        KeyGroup {
            id: "lists",
            commands: &[
                &registry::LIST_PREVIOUS,
                &registry::LIST_NEXT,
                &registry::LIST_FIRST,
                &registry::LIST_LAST,
                &registry::LIST_OPEN,
                &registry::PREVIEW,
                &registry::LIST_STAGE,
                &registry::LIST_UNSTAGE,
                &registry::NEXT_CHANGE,
                &registry::PREVIOUS_CHANGE,
            ],
        },
    ],
    &[
        KeyGroup {
            id: "pages",
            commands: &[
                &registry::SHOW_CHANGES,
                &registry::SHOW_HISTORY,
                &registry::SHOW_JOURNAL,
                &registry::SEARCH,
                &registry::REFRESH,
                &registry::TOGGLE_TERMINAL,
                &registry::FILL_TERMINAL,
            ],
        },
        KeyGroup {
            id: "general",
            commands: &[
                &registry::PALETTE,
                &registry::SETTINGS,
                &registry::SHORTCUTS,
                &registry::SHOW_PROJECTS,
                &registry::OPEN,
                &registry::CLONE,
            ],
        },
        KeyGroup {
            id: "tabs",
            commands: &[
                &registry::NEXT_TAB,
                &registry::PREVIOUS_TAB,
                &registry::CLOSE_TAB,
                &registry::REOPEN_TAB,
                &registry::NEW_WINDOW,
            ],
        },
    ],
];

/// Some commands have more keys than anybody needs to be told.
const MAX_KEYS: usize = 2;

/// How far an arrow key scrolls the page, in rems.
const SCROLL_STEP: f32 = 4.;

fn text(step: &Step, id: &str) -> String {
    translate(&format!("guide.{}.{id}", step.id), &[])
}

/// The first keys of a command as they are set now. None where they do nothing in simple mode, which has no index to
/// take files out of.
fn shown_keys(command: &Command, count: usize, settings: &Settings) -> Vec<Kbd> {
    if settings.simple && (command.advanced || *command == registry::LIST_UNSTAGE) {
        return Vec::new();
    }
    let keys = keymap::keys(command, settings);
    let keys = keys.iter().filter_map(|keys| keymap::parse(keys));
    keys.take(count).map(Kbd::new).collect()
}

/// The number that connects a part of the drawing with its explanation.
fn badge(number: usize, cx: &App) -> AnyElement {
    let theme = cx.theme();
    h_flex()
        .size(rems(1.125))
        .flex_none()
        .justify_center()
        .rounded_full()
        .bg(theme.primary)
        .text_color(theme.primary_foreground)
        .text_xs()
        .font_semibold()
        .child(number.to_string())
        .into_any_element()
}

/// The window in small, with the names that the real one shows in the current mode.
fn render_map(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let simple = settings(cx).simple;
    let part = |number: usize| h_flex().flex_none().gap_1p5().child(badge(number, cx));
    let icon = |name: IconName| Icon::new(name).xsmall().text_color(theme.muted_foreground);
    let bar = || {
        h_flex()
            .flex_none()
            .h(rems(2.25))
            .px_2()
            .gap_4()
            .border_b_1()
            .border_color(theme.border)
    };
    let pages = if simple {
        [t!("app.simple.changes"), t!("app.simple.timeline")]
    } else {
        [t!("app.nav.changes"), t!("app.nav.history")]
    };
    let pages = pages.into_iter().chain([t!("app.nav.journal")]);
    let title = bar()
        .bg(theme.title_bar)
        .child(
            part(1)
                .child(icon(IconName::House))
                .child(t!("app.nav.home_page")),
        )
        .child(div().flex_1())
        .child(
            part(2)
                .child(icon(IconName::Search))
                .child(icon(IconName::LayoutDashboard))
                .child(icon(IconName::Settings)),
        );
    let tools = bar()
        .child(
            part(3)
                .child(icon(IconName::GitBranch))
                .child("main")
                .child(icon(IconName::ArrowDownUp))
                .child(t!("app.command.sync")),
        )
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .justify_center()
                .when(simple, |this| this.child(part(4).gap_2().children(pages.clone()))),
        )
        .child(
            part(5)
                .child(icon(IconName::SquareTerminal))
                .child(t!("desktop.terminal.toggle"))
                .when(!simple, |this| this.child(icon(IconName::Archive)))
                .child(icon(IconName::Undo2))
                .child(icon(IconName::Redo2)),
        );
    let side = v_flex()
        .w(rems(9.))
        .flex_none()
        .p_2()
        .gap_1()
        .bg(theme.sidebar)
        .border_r_1()
        .border_color(theme.border)
        .child(badge(4, cx))
        .children(pages)
        .child(
            div()
                .text_color(theme.muted_foreground)
                .child(t!("app.sidebar.branches")),
        );
    // Stands for the rows of a list and the lines of a diff
    let lines = |widths: [f32; 4]| {
        v_flex().flex_1().gap_2().children(widths.map(|width| {
            div()
                .h(rems(0.375))
                .w(relative(width))
                .rounded_full()
                .bg(theme.muted)
        }))
    };
    let content = v_flex()
        .flex_1()
        .min_w_0()
        .p_2()
        .gap_3()
        .child(badge(6, cx))
        .child(
            h_flex()
                .items_start()
                .gap_4()
                .child(lines([0.8, 0.6, 0.9, 0.5]))
                .child(lines([0.95, 0.7, 0.85, 0.4])),
        );
    v_flex()
        .id("guide-map")
        .test_support()
        .role(gpui_kit::Role::Image)
        .aria_label(translate("guide.window.title", &[]))
        .text_xs()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .overflow_hidden()
        .child(title)
        .child(tools)
        .child(
            h_flex()
                .items_stretch()
                .h(rems(7.5))
                .when(!simple, |this| this.child(side))
                .child(content),
        )
        .child(
            h_flex()
                .px_2()
                .py_1()
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.sidebar)
                .child(badge(7, cx)),
        )
        .into_any_element()
}

fn render_key(command: &'static Command, keys: Vec<Kbd>) -> AnyElement {
    h_flex()
        .id(SharedString::from(format!("guide-key:{}", command.id)))
        .test_support()
        .min_h(rems(1.75))
        .gap_2()
        .text_sm()
        .child(div().flex_1().min_w_0().child(shortcuts::name(command)))
        .child(h_flex().flex_none().gap_1().children(keys))
        .into_any_element()
}

/// The keys used most in two columns. A command without a key in the chosen scheme is left out.
fn render_keys(cx: &App) -> AnyElement {
    let theme = cx.theme();
    let current = settings(cx);
    let columns = KEYS.iter().map(|groups| {
        let groups = groups.iter().filter_map(|group| {
            let rows: Vec<_> = group
                .commands
                .iter()
                .filter_map(|command| {
                    let keys = shown_keys(command, MAX_KEYS, current);
                    (!keys.is_empty()).then(|| render_key(command, keys))
                })
                .collect();
            let title = translate(&format!("guide.keys.{}", group.id), &[]);
            (!rows.is_empty()).then(|| {
                v_flex()
                    .child(
                        div()
                            .pb_1()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child(title),
                    )
                    .children(rows)
            })
        });
        v_flex().flex_1().min_w_0().gap_4().children(groups)
    });
    v_flex()
        .gap_4()
        .child(h_flex().items_start().gap_8().children(columns))
        .child(
            div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(t!("guide.keys.fixed")),
        )
        .into_any_element()
}

struct Guide {
    step: usize,
    /// The furthest step seen, up to which the list shows check marks.
    seen: usize,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// Scrolls the list of steps, where it does not fit with large text in a low window.
    list: ScrollHandle,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        cx.observe_global::<AppSettings>(|_, cx| cx.notify()).detach();
        Guide {
            step: 0,
            seen: 0,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            list: ScrollHandle::new(),
        }
    });
    let focus = view.read(cx).focus.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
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
        self.list.scroll_to_item(self.step);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "right" => self.go(self.step + 1, cx),
            "left" => self.go(self.step.saturating_sub(1), cx),
            // A control on the page keeps them, such as the choice of a language
            "down" if self.focus.is_focused(window) => self.scroll_by(SCROLL_STEP, window, cx),
            "up" if self.focus.is_focused(window) => self.scroll_by(-SCROLL_STEP, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn scroll_by(&mut self, distance: f32, window: &Window, cx: &mut Context<Self>) {
        let mut offset = self.scroll.offset();
        let distance = rems(distance).to_pixels(window.rem_size());
        offset.y = (offset.y - distance).clamp(-self.scroll.max_offset().y, px(0.));
        self.scroll.set_offset(offset);
        cx.notify();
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
                .flex_none()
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
            .child(
                v_flex()
                    .id("guide-steps")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.list)
                    .children(steps),
            )
            .into_any_element()
    }

    fn render_point(step: &Step, number: usize, point: &Point, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let current = settings(cx);
        let (title, explanation, place) = point.keys(step, current.simple);
        let keys = point
            .command
            .map_or_else(Vec::new, |command| shown_keys(command, 1, current));
        let mark = if step.extra == Extra::Map {
            badge(number, cx)
        } else {
            Icon::new(point.icon)
                .small()
                .text_color(theme.primary)
                .into_any_element()
        };
        h_flex()
            .items_start()
            .gap_3()
            .child(
                h_flex()
                    .size_8()
                    .flex_none()
                    .justify_center()
                    .rounded(theme.radius)
                    .when(step.extra != Extra::Map, |this| {
                        this.bg(theme.primary.opacity(0.12))
                    })
                    .child(mark),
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
                            .child(div().font_medium().child(translate(&title, &[])))
                            .children(keys),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(translate(&explanation, &[])),
                    )
                    .children(place.map(|place| {
                        let place = t!("guide.where", place = translate(&place, &[]));
                        div()
                            .id(SharedString::from(format!("guide-where:{}", point.id)))
                            .test_support()
                            .aria_label(place.clone())
                            .text_sm()
                            .child(place)
                    })),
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
        let height = (window.viewport_size().height * 0.8).min(rems(44.).to_pixels(window.rem_size()));
        let current = settings(cx);
        let simple = current.simple;
        let intro = translate(
            &format!("guide.{}.intro", step.id),
            &[("scheme", &Scheme::of(current).label())],
        );
        let points = step
            .points
            .iter()
            .filter(|point| !(simple && point.simple == InSimple::Missing))
            .enumerate()
            .map(|(ix, point)| Self::render_point(step, ix + 1, point, cx));
        let points: Vec<_> = points.collect();
        let actions = Self::render_actions(step, window, cx);
        let extra = match step.extra {
            Extra::None => None,
            Extra::Choices => Some(settings_dialog::first_choices(cx)),
            Extra::Map => Some(render_map(cx)),
            Extra::Keys => Some(render_keys(cx)),
        };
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
                        // The handle has to be the page's own: a new step starts at its top
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id("guide-page")
                                    .size_full()
                                    .track_scroll(&self.scroll)
                                    .overflow_y_scroll()
                                    .child(
                                        v_flex()
                                            .p_6()
                                            .gap_5()
                                            .child(
                                                v_flex()
                                                    .gap_1()
                                                    // Leaves room for the button that closes the dialog
                                                    .pr_8()
                                                    .child(
                                                        div()
                                                            .text_xl()
                                                            .font_semibold()
                                                            .child(text(step, "title")),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .text_color(cx.theme().muted_foreground)
                                                            .child(intro),
                                                    ),
                                            )
                                            .children(extra)
                                            .children(points),
                                    ),
                            )
                            .vertical_scrollbar(&self.scroll),
                    )
                    // Below the page instead of at its end, where a long page would hide it
                    .children(actions.map(|actions| {
                        div()
                            .flex_none()
                            .px_6()
                            .py_3()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .child(actions)
                    }))
                    .child(self.render_foot(cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use gitxium_i18n::{Language, translate_in};

    use super::*;

    /// The keys of the texts are put together here, so nothing else notices one that is missing.
    #[test]
    fn every_text_exists_in_every_language() {
        let mut keys = Vec::new();
        for step in &STEPS {
            keys.extend(["name", "title", "intro"].map(|id| format!("guide.{}.{id}", step.id)));
            for point in step.points {
                for simple in [false, true] {
                    let (title, text, place) = point.keys(step, simple);
                    keys.extend([title, text]);
                    keys.extend(place);
                }
            }
        }
        for group in KEYS.iter().copied().flatten() {
            keys.push(format!("guide.keys.{}", group.id));
        }
        for language in Language::ALL {
            for key in &keys {
                assert_ne!(translate_in(language, key, &[]), *key, "{}", language.code());
            }
        }
    }

    #[test]
    fn the_overview_of_keys_names_each_command_once() {
        let mut seen = HashSet::new();
        for command in KEYS.iter().copied().flatten().flat_map(|group| group.commands) {
            assert!(seen.insert(command.id), "{} is there twice", command.id);
        }
    }

    #[test]
    fn keys_follow_the_scheme_and_the_mode() {
        let mut settings = Settings {
            simple: false,
            key_scheme: Some("sourcetree".into()),
            ..Settings::default()
        };
        assert_eq!(shown_keys(&registry::PUSH, MAX_KEYS, &settings).len(), 1);
        assert_eq!(shown_keys(&registry::LIST_NEXT, MAX_KEYS, &settings).len(), 2);
        assert_eq!(shown_keys(&registry::LIST_NEXT, 1, &settings).len(), 1);
        assert!(!shown_keys(&registry::DISCARD_FILES, 1, &settings).is_empty());
        settings.simple = true;
        assert!(shown_keys(&registry::DISCARD_FILES, 1, &settings).is_empty());
        settings.key_scheme = Some("gitxium".into());
        assert!(shown_keys(&registry::PUSH, MAX_KEYS, &settings).is_empty());
        settings.keymap.insert(registry::PALETTE.id.into(), Vec::new());
        assert!(shown_keys(&registry::PALETTE, MAX_KEYS, &settings).is_empty());
    }
}
