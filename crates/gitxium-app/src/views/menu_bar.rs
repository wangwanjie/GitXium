//! The menu bar inside the window, for systems without a global one. It can be used with the keyboard alone:
//! Alt or F10 opens it, the arrow keys move, Escape returns to where the focus was. In a narrow window it is a single
//! button until it is opened, because the titles would leave no room for the tabs.

use gitxium_i18n::t;
use gpui_kit::{
    App, Context, DismissEvent, Entity, FocusHandle, Focusable as _, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, WeakEntity, Window, anchored,
    base::actions::{SelectLeft, SelectRight},
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _, h_flex,
        menu::{PopupMenu, PopupMenuItem},
    },
    deferred, div,
    prelude::FluentBuilder as _,
    px, rems,
};

use crate::{
    actions::{
        menus::{Entry, resolve},
        perform,
        registry::{self, Risk},
        target::{Object, Target},
    },
    motion::{self, Run},
    shell::Shell,
    views::wash::Wash,
    windows,
};

/// The narrowest window, in rems, that shows all titles while no menu is open.
const ROOM_FOR_TITLES: f32 = 75.;

struct Open {
    ix: usize,
    popup: Entity<PopupMenu>,
    /// Fades the menu in, unless it takes the place of another one.
    entrance: Run,
    _dismiss: Subscription,
}

pub struct MenuBar {
    shell: WeakEntity<Shell>,
    open: Option<Open>,
    /// Where the focus was before the first menu opened. Text commands act there.
    before: Option<FocusHandle>,
}

impl MenuBar {
    pub fn new(shell: WeakEntity<Shell>) -> Self {
        Self {
            shell,
            open: None,
            before: None,
        }
    }

    fn titles(&self, window: &Window, cx: &App) -> Vec<(String, Vec<Entry>)> {
        let Some(shell) = self.shell.upgrade() else {
            return Vec::new();
        };
        let shell = shell.read(cx);
        resolve(&shell.scene(cx), false, &|kind| shell.selection(kind, window, cx))
    }

    /// Must not be called while the shell is being updated.
    pub fn open(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            self.before = window.focused(cx);
        }
        let mut menus = self.titles(window, cx);
        if ix >= menus.len() {
            return;
        }
        let (title, entries) = menus.swap_remove(ix);
        let before = self.before.clone();
        // One that has to scroll in a low window would take all the width it may have
        let widest = rems(24.).to_pixels(window.rem_size());
        let popup = PopupMenu::build(window, cx, |menu, window, cx| {
            let menu = menu.accessibility_label(title).max_w(widest);
            let menu = match &before {
                Some(focus) => menu.action_context(focus.clone()),
                None => menu,
            };
            fill(menu, entries, before.as_ref(), window, cx)
        });
        let dismiss = cx.subscribe_in(&popup, window, |this, popup, _: &DismissEvent, _, cx| {
            // Moving to the next menu dismisses the previous one after the new one is open
            if this.open.as_ref().is_some_and(|open| open.popup == *popup) {
                this.open = None;
                cx.notify();
            }
        });
        popup.focus_handle(cx).focus(window, cx);
        let entrance = if self.open.is_some() {
            Run::finished()
        } else {
            Run::default()
        };
        self.open = Some(Open {
            ix,
            popup,
            entrance,
            _dismiss: dismiss,
        });
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = None;
        if let Some(before) = self.before.take() {
            before.focus(window, cx);
        }
        cx.notify();
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            return;
        };
        let count = self.titles(window, cx).len().max(1);
        let next = if forward { open.ix + 1 } else { open.ix + count - 1 };
        self.open(next % count, window, cx);
    }
}

fn fill(
    menu: PopupMenu,
    entries: Vec<Entry>,
    focus: Option<&FocusHandle>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    entries.into_iter().fold(menu, |menu, entry| match entry {
        Entry::Command {
            command,
            label,
            enabled,
            checked,
        } => {
            let item = PopupMenuItem::new(label)
                .action(command.action())
                .disabled(!enabled)
                .checked(checked)
                .on_click(move |_, window, cx| perform(command, None, window, cx));
            menu.item(if command.risk == Risk::Danger {
                item.danger()
            } else {
                item
            })
        }
        Entry::Text(edit) => {
            let action = edit.action();
            let usable = focus.is_some_and(|focus| window.is_action_available_in(&*action, focus, cx));
            menu.item(PopupMenuItem::new(edit.label()).action(action).disabled(!usable))
        }
        Entry::Project(path, name) => {
            let target = Target::outside(Object::Project(path));
            menu.item(PopupMenuItem::new(name).on_click(move |_, window, cx| {
                perform(&registry::OPEN_PROJECT, Some(target.clone()), window, cx);
            }))
        }
        Entry::Custom(id, name) => menu.item(PopupMenuItem::new(name).on_click(move |_, window, cx| {
            crate::actions::perform_custom(id.clone(), window, cx);
        })),
        Entry::Window { id, title, current } => menu.item(
            PopupMenuItem::new(title)
                .checked(current)
                .on_click(move |_, _, cx| windows::bring_forward(id, None, cx)),
        ),
        Entry::Separator => menu.separator(),
        Entry::Services => menu,
        Entry::Group(title, entries) => {
            let focus = focus.cloned();
            menu.submenu(title, window, cx, move |menu, window, cx| {
                fill(menu, entries.clone(), focus.as_ref(), window, cx)
            })
        }
    })
}

impl Render for MenuBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let titles: Vec<String> = self
            .titles(window, cx)
            .into_iter()
            .map(|(title, _)| title)
            .collect();
        let opened = self.open.as_ref().map(|open| open.ix);
        let popup = self.open.as_ref().map(|open| open.popup.clone());
        let entered = self
            .open
            .as_ref()
            .map_or(1., |open| open.entrance.sample(motion::FADE, window, cx));
        let is_compact =
            opened.is_none() && window.viewport_size().width < window.rem_size() * ROOM_FOR_TITLES;
        let shown = if is_compact { 1 } else { titles.len() };
        let theme = cx.theme();
        let (hover, radius) = (theme.list_hover, theme.radius);
        h_flex()
            .id("menu-bar")
            .test_support()
            .role(gpui_kit::Role::MenuBar)
            .aria_label(t!("app.command.menu_bar"))
            .flex_none()
            .text_sm()
            .on_action(cx.listener(|this, _: &SelectLeft, window, cx| this.step(false, window, cx)))
            .on_action(cx.listener(|this, _: &SelectRight, window, cx| this.step(true, window, cx)))
            // Pressing a menu must not start moving the window
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(titles.into_iter().take(shown).enumerate().map(|(ix, title)| {
                let open = opened == Some(ix);
                let label = if is_compact {
                    t!("app.command.menu_bar").to_string()
                } else {
                    title.clone()
                };
                div()
                    .relative()
                    .child(
                        div()
                            .id(("menu-title", ix))
                            .test_support()
                            .role(gpui_kit::Role::MenuItem)
                            .aria_label(label)
                            .aria_expanded(open)
                            .relative()
                            .px_2()
                            .py_0p5()
                            .rounded(radius)
                            .when(open, |this| this.bg(hover))
                            .when(!open, |this| this.child(Wash::new(hover, radius)))
                            .map(|this| {
                                if is_compact {
                                    // As high as a title, so that nothing moves when they appear
                                    this.child(
                                        h_flex()
                                            .h(window.line_height())
                                            .child(Icon::new(IconName::Menu).small()),
                                    )
                                } else {
                                    this.child(title)
                                }
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    if this.open.as_ref().is_some_and(|open| open.ix == ix) {
                                        this.close(window, cx);
                                    } else {
                                        this.open(ix, window, cx);
                                    }
                                }),
                            )
                            .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                                if *hovered && this.open.as_ref().is_some_and(|open| open.ix != ix) {
                                    this.open(ix, window, cx);
                                }
                            })),
                    )
                    .when_some(popup.clone().filter(|_| open), |this, popup| {
                        this.child(deferred(
                            anchored().snap_to_window_with_margin(px(8.)).child(
                                div()
                                    .occlude()
                                    .pt_1()
                                    .opacity(entered)
                                    .top(px(-4. * (1. - entered)))
                                    .child(popup),
                            ),
                        ))
                    })
            }))
    }
}
