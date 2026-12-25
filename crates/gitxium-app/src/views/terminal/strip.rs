//! The tabs above the screens, and what can be done with them.

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::ContextMenuExt as _,
        tooltip::Tooltip,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{super::common, TerminalPanel};
use crate::{
    actions::{own_item, perform, registry},
    dialogs::{Field, Prompt, prompt},
    icons::IconName,
    terminal::{Part, Terminals, request_close},
};

/// A tab under the pointer.
struct DraggedTerminal {
    id: u64,
    name: SharedString,
}

struct DragImage(SharedString);

impl Render for DragImage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(rems(14.))
            .px_2()
            .py_1()
            .truncate()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().drag_border)
            .bg(cx.theme().background)
            .text_xs()
            .child(self.0.clone())
    }
}

/// Asks for the name of a tab.
fn ask_name(state: &Entity<Terminals>, id: u64, window: &mut Window, cx: &mut App) {
    let tabs = state.read(cx).tabs();
    let Some(name) = tabs.iter().find(|tab| tab.id == id).map(|tab| tab.name()) else {
        return;
    };
    let spec = Prompt {
        title: t!("desktop.terminal.rename"),
        note: Some(t!("desktop.terminal.rename_note")),
        fields: vec![
            Field::new(t!("desktop.terminal.rename_field"))
                .value(name)
                .optional(),
        ],
        toggles: Vec::new(),
        submit: t!("app.common.save"),
    };
    let state = state.downgrade();
    prompt(spec, window, cx, move |answers, _, cx| {
        let _ = state.update(cx, |state, cx| state.rename(id, answers.text(0), cx));
    });
}

struct Shown {
    id: u64,
    ix: usize,
    name: SharedString,
    active: bool,
    rang: bool,
}

impl TerminalPanel {
    fn render_tab(&self, tab: Shown, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Shown {
            id,
            ix,
            name,
            active,
            rang,
        } = tab;
        let tooltip = name.clone();
        let mark = theme.drag_border;
        let state = self.state.clone();
        h_flex()
            .id(("terminal-tab", id))
            .test_support()
            .role(gpui_kit::Role::Tab)
            .aria_label(name.clone())
            .aria_selected(active)
            .h_6()
            .flex_none()
            .min_w(rems(6.))
            .max_w(rems(14.))
            .pl_2()
            .pr_1()
            .gap_1()
            .rounded(theme.radius)
            .text_xs()
            .map(|this| {
                if active {
                    this.bg(theme.tab_active).text_color(theme.tab_active_foreground)
                } else {
                    this.text_color(theme.muted_foreground)
                        .hover(|this| this.bg(theme.list_hover))
                }
            })
            .when(rang, |this| {
                this.child(div().size_1p5().flex_none().rounded_full().bg(theme.warning))
            })
            .child(div().flex_1().min_w_0().truncate().child(name.clone()))
            .child(
                common::icon_button("close-terminal", IconName::Close, t!("desktop.terminal.close"))
                    .xsmall()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        request_close(&this.state, Part::Tab(id), window, cx);
                    })),
            )
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                    this.state.update(cx, |state, cx| state.activate(id, cx));
                    this.focus(window, cx);
                    if event.click_count() == 2 {
                        ask_name(&this.state, id, window, cx);
                    }
                }),
            )
            .on_drag(DraggedTerminal { id, name }, |tab, _, _, cx| {
                let name = tab.name.clone();
                cx.new(|_| DragImage(name))
            })
            .drag_over::<DraggedTerminal>(move |style, _, _, _| style.border_l_2().border_color(mark))
            .on_drop(cx.listener(move |this, dragged: &DraggedTerminal, _, cx| {
                cx.stop_propagation();
                this.state
                    .update(cx, |state, cx| state.move_tab(dragged.id, ix, cx));
            }))
            .context_menu(move |menu, _, _| {
                let entry =
                    |label: String,
                     check: Result<(), String>,
                     run: fn(&Entity<Terminals>, u64, usize, &mut Window, &mut App)| {
                        let state = state.clone();
                        own_item(label, &check, move |window, cx| run(&state, id, ix, window, cx))
                    };
                let at_end = |ends: bool| {
                    if ends {
                        Err(t!("app.reason.tab_at_end"))
                    } else {
                        Ok(())
                    }
                };
                menu.item(entry(
                    t!("desktop.terminal.rename_menu"),
                    Ok(()),
                    |state, id, _, window, cx| {
                        ask_name(state, id, window, cx);
                    },
                ))
                .separator()
                .item(entry(
                    t!("app.command.move_tab_left"),
                    at_end(ix == 0),
                    |state, id, ix, _, cx| {
                        state.update(cx, |state, cx| state.move_tab(id, ix.saturating_sub(1), cx));
                    },
                ))
                .item(entry(
                    t!("app.command.move_tab_right"),
                    at_end(ix + 1 == count),
                    |state, id, ix, _, cx| {
                        state.update(cx, |state, cx| state.move_tab(id, ix + 2, cx));
                    },
                ))
                .separator()
                .item(entry(
                    t!("desktop.terminal.close"),
                    Ok(()),
                    |state, id, _, window, cx| {
                        request_close(state, Part::Tab(id), window, cx);
                    },
                ))
            })
            .into_any_element()
    }

    pub(super) fn render_strip(&self, full: bool, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let front = state.active().map(|tab| tab.id);
        let shown: Vec<Shown> = state
            .tabs()
            .iter()
            .enumerate()
            .map(|(ix, tab)| Shown {
                id: tab.id,
                ix,
                name: tab.name().into(),
                active: front == Some(tab.id),
                rang: tab.rang,
            })
            .collect();
        let count = shown.len();
        let tabs: Vec<AnyElement> = shown
            .into_iter()
            .map(|tab| self.render_tab(tab, count, cx))
            .collect();
        let button = |id: &'static str, icon: IconName, command: &'static registry::Command| {
            common::icon_button(id, icon, command.label())
                .xsmall()
                .on_click(move |_, window, cx| perform(command, None, window, cx))
        };
        h_flex()
            .id("terminal-tabs")
            .role(gpui_kit::Role::TabList)
            .h_8()
            .flex_none()
            .px_2()
            .gap_1()
            .bg(cx.theme().tab_bar)
            .when(full, |this| {
                this.child(
                    Button::new("terminal-leave")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(IconName::ArrowLeft))
                        .label(t!("desktop.terminal.repository"))
                        .on_click(|_, window, cx| perform(&registry::FILL_TERMINAL, None, window, cx)),
                )
            })
            .child(
                h_flex()
                    .id("terminal-tab-list")
                    .min_w_0()
                    .gap_1()
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(button("terminal-new", IconName::Plus, &registry::NEW_TERMINAL))
            .child(div().flex_1())
            .child(
                common::icon_button("terminal-find", IconName::Search, t!("desktop.terminal.find"))
                    .xsmall()
                    .on_click(cx.listener(|this, _, window, cx| this.search(window, cx))),
            )
            .child(button(
                "terminal-split-right",
                IconName::Columns2,
                &registry::SPLIT_TERMINAL_RIGHT,
            ))
            .child(button(
                "terminal-split-down",
                IconName::Rows2,
                &registry::SPLIT_TERMINAL_DOWN,
            ))
            .child(button(
                "terminal-outside",
                IconName::ExternalLink,
                &registry::OPEN_TERMINAL,
            ))
            .when(!full, |this| {
                this.child(button(
                    "terminal-fill",
                    IconName::Maximize2,
                    &registry::FILL_TERMINAL,
                ))
                .child(
                    common::icon_button(
                        "terminal-hide",
                        IconName::ChevronDown,
                        t!("desktop.terminal.hide"),
                    )
                    .xsmall()
                    .on_click(|_, window, cx| perform(&registry::TOGGLE_TERMINAL, None, window, cx)),
                )
            })
            .into_any_element()
    }
}
