//! Where HEAD and the branches have been, entry by entry, including commits no branch leads to any more.

use std::sync::Arc;

use gitxium_core::reflog::{Reflog, ReflogEntry};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
        scroll::Scrollbar,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use super::common;
use crate::{
    actions::{
        Activate, LIST_CONTEXT, SelectNext, SelectPrevious, items, registry,
        target::{Object, Target},
    },
    commands, format,
    icons::IconName,
    state::{Load, RepoEvent, RepoState, repo::SLOW_AFTER, scope::short_ref},
};

/// More refs than this are reached through the palette, whose list can be searched.
const MAX_LISTED: usize = 100;

pub enum ReflogEvent {
    /// Show the commit in the history.
    Reveal(String),
}

struct Content {
    log: Reflog,
    names: Vec<String>,
}

pub struct ReflogView {
    repo: Entity<RepoState>,
    /// Full name, or `HEAD`.
    name: String,
    content: Load<Arc<Content>>,
    /// Refs moved while the page was not on screen.
    outdated: bool,
    /// By its position in the list.
    selected: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

impl EventEmitter<ReflogEvent> for ReflogView {}

impl ReflogView {
    pub fn new(repo: Entity<RepoState>, name: String, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&repo, |this: &mut Self, _, event: &RepoEvent, cx| {
            // Switching branches moves HEAD even where no branch moves
            if matches!(event, RepoEvent::Refs | RepoEvent::Status) {
                this.outdated = true;
                cx.notify();
            }
        });
        let mut this = Self {
            repo,
            name,
            content: Load::default(),
            outdated: false,
            selected: 0,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
        };
        this.load(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn title(&self) -> String {
        t!("app.reflog.title", name = short_ref(&self.name))
    }

    fn entry(&self) -> Option<&ReflogEntry> {
        self.content.value.as_ref()?.log.entries.get(self.selected)
    }

    pub fn selection(&self) -> Option<Object> {
        let entry = self.entry().filter(|entry| entry.exists)?;
        Some(Object::Commit(entry.id.clone()))
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn open(&mut self, name: String, cx: &mut Context<Self>) {
        self.name = name;
        self.content.clear();
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.load(cx);
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let generation = self.content.begin();
        let (repo, name) = (self.repo.read(cx).repo.clone(), self.name.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    Ok(Arc::new(Content {
                        log: repo.reflog(&name)?,
                        names: repo.reflog_names()?,
                    }))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let before = this
                    .content
                    .value
                    .as_ref()
                    .map_or(0, |content| content.log.entries.len());
                if this.content.finish(generation, result) {
                    // New entries appear at the top; the selected one stays selected
                    let after = this
                        .content
                        .value
                        .as_ref()
                        .map_or(0, |content| content.log.entries.len());
                    if before > 0 && this.selected > 0 {
                        this.selected += after.saturating_sub(before);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.content.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let count = self
            .content
            .value
            .as_ref()
            .map_or(0, |content| content.log.entries.len());
        if ix < count {
            self.selected = ix;
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn reveal(&self, cx: &mut Context<Self>) {
        if let Some(entry) = self.entry().filter(|entry| entry.exists) {
            cx.emit(ReflogEvent::Reveal(entry.id.clone()));
        }
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let content = self.content.value.clone();
        let (owner, current) = (cx.entity().downgrade(), self.name.clone());
        let truncated = content.as_ref().is_some_and(|content| content.log.truncated);
        let count = content.as_ref().map_or(0, |content| content.log.entries.len());
        h_flex()
            .flex_none()
            .h_10()
            .px_3()
            .gap_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("reflog-ref")
                    .small()
                    .max_w(rems(20.))
                    .label(short_ref(&self.name).to_owned())
                    .accessibility_label(t!("app.reflog.choose"))
                    .tooltip(t!("app.reflog.choose"))
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        let names = content.as_ref().map_or(&[][..], |content| &content.names);
                        let menu = names.iter().take(MAX_LISTED).fold(
                            menu.scrollable(true).max_h(px(420.)),
                            |menu, name| {
                                let (owner, name) = (owner.clone(), name.clone());
                                menu.item(
                                    PopupMenuItem::new(short_ref(&name).to_owned())
                                        .checked(name == current)
                                        .on_click(move |_, _, cx| {
                                            let name = name.clone();
                                            let _ = owner.update(cx, |this, cx| this.open(name, cx));
                                        }),
                                )
                            },
                        );
                        let more = names.len().saturating_sub(MAX_LISTED);
                        if more > 0 {
                            menu.separator().label(t!("app.reflog.more", count = more))
                        } else {
                            menu
                        }
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if truncated {
                        t!("app.reflog.truncated", count = count)
                    } else {
                        t!("app.reflog.note")
                    }),
            )
            .into_any_element()
    }

    fn render_rows(&self, content: Arc<Content>, cx: &mut Context<Self>) -> AnyElement {
        if content.log.entries.is_empty() {
            return common::empty(
                IconName::Clock,
                t!("app.reflog.empty_title"),
                t!("app.reflog.empty_hint"),
                cx,
            );
        }
        let (repo, owner, selected) = (self.repo.clone(), cx.entity().downgrade(), self.selected);
        let name = short_ref(&self.name).to_owned();
        uniform_list(
            "reflog-entries",
            content.log.entries.len(),
            move |range, _, cx| {
                range
                    .filter_map(|ix| Some((ix, content.log.entries.get(ix)?)))
                    .map(|(ix, entry)| render_entry(ix, entry, &name, ix == selected, &repo, &owner, cx))
                    .collect::<Vec<_>>()
            },
        )
        .size_full()
        .track_scroll(&self.scroll)
        .into_any_element()
    }
}

fn render_entry(
    ix: usize,
    entry: &ReflogEntry,
    name: &str,
    active: bool,
    repo: &Entity<RepoState>,
    owner: &gpui_kit::WeakEntity<ReflogView>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let quiet = theme.muted_foreground;
    let subject = if entry.exists {
        entry.subject.clone()
    } else {
        t!("app.rescue.gone")
    };
    let time: SharedString = format::date_time(entry.time).into();
    let target = Target::new(repo, Object::Commit(entry.id.clone()));
    let (click, press) = (owner.clone(), owner.clone());
    let (branch_repo, id, exists) = (repo.clone(), entry.id.clone(), entry.exists);
    h_flex()
        .id(SharedString::from(format!("reflog:{}", entry.index)))
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(format!(
            "{}@{{{}}} {} {subject}",
            name, entry.index, entry.message
        ))
        .aria_selected(active)
        .h(rems(1.87))
        .w_full()
        .px_3()
        .gap_3()
        .text_sm()
        .when(active, |this| this.bg(common::selection(cx)))
        .when(!active, |this| this.hover(|this| this.bg(theme.list_hover)))
        .child(
            div()
                .flex_none()
                .w(rems(3.4))
                .text_xs()
                .text_color(quiet)
                .font_family(theme.mono_font_family.clone())
                .child(format!("@{{{}}}", entry.index)),
        )
        .child(
            div()
                .flex_none()
                .w(rems(4.8))
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .child(format::short_id(&entry.id).to_owned()),
        )
        .child(div().flex_1().min_w_0().truncate().child(entry.message.clone()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(if entry.exists { quiet } else { theme.danger })
                .child(subject),
        )
        .child(
            div()
                .id("time")
                .flex_none()
                .w(rems(5.8))
                .text_right()
                .text_xs()
                .text_color(quiet)
                .child(format::relative(entry.time))
                .tooltip(move |window, cx| Tooltip::new(time.clone()).build(window, cx)),
        )
        .child(
            Button::new("reflog-branch")
                .xsmall()
                .ghost()
                .icon(IconName::GitBranch)
                .accessibility_label(t!("app.history.branch_here"))
                .tooltip(if exists {
                    t!("app.history.branch_here")
                } else {
                    t!("app.rescue.gone")
                })
                .disabled(!exists)
                .on_click(move |_, window, cx| {
                    commands::create_branch(&branch_repo, Some(id.clone()), window, cx);
                }),
        )
        .on_click(move |event, window, cx| {
            let open = event.click_count() == 2;
            let _ = click.update(cx, |this, cx| {
                this.focus.focus(window, cx);
                this.select(ix, cx);
                if open {
                    this.reveal(cx);
                }
            });
        })
        .context_menu(move |menu, _, cx| {
            let _ = press.update(cx, |this, cx| this.select(ix, cx));
            if exists {
                items(menu, MENU, &target, cx)
            } else {
                items(
                    menu.label(t!("app.rescue.gone")),
                    &[&registry::COPY_COMMIT],
                    &target,
                    cx,
                )
            }
        })
        .into_any_element()
}

const MENU: &[&registry::Command] = &[
    &registry::SHOW_COMMIT,
    &registry::PREVIEW_COMMIT,
    &registry::BROWSE_COMMIT,
    &registry::COMMIT_BRANCH,
    &registry::COMMIT_TAG,
    &registry::CHECKOUT_COMMIT,
    &registry::COPY_COMMIT,
];

impl Render for ReflogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.outdated) {
            self.load(cx);
        }
        let body = match (self.content.value.clone(), self.content.error.clone()) {
            (Some(content), _) => self.render_rows(content, cx),
            (None, Some(error)) => {
                let owner = cx.entity().downgrade();
                common::error(
                    "reflog-error",
                    &error,
                    move |_, cx| {
                        let _ = owner.update(cx, |this, cx| this.load(cx));
                    },
                    window,
                    cx,
                )
            }
            _ if self.content.is_slow() => common::loading_rows(cx),
            _ => div().into_any_element(),
        };
        v_flex()
            .id("reflog-view")
            .test_support()
            .size_full()
            .bg(cx.theme().background)
            .track_focus(&self.focus)
            .key_context(LIST_CONTEXT)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.select(this.selected + 1, cx)))
            .on_action(
                cx.listener(|this, _: &SelectPrevious, _, cx| {
                    this.select(this.selected.saturating_sub(1), cx)
                }),
            )
            .on_action(cx.listener(|this, _: &Activate, _, cx| this.reveal(cx)))
            .child(self.render_bar(cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(body)
                    .child(Scrollbar::vertical(&self.scroll)),
            )
    }
}
