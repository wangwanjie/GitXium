//! Operation journal: what happened, who did it, and going back.

use std::sync::Arc;

use gitxium_core::{
    journal::next_undo,
    model::{Actor, JournalEntry},
};
use gitxium_i18n::t;
use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, ScrollStrategy, SharedString, Styled as _, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{ContextMenuExt as _, ShowContextMenu},
        scroll::Scrollbar,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{
    common,
    find::{self, FindBar, FindEvent, Finder},
    list::RowAnchor,
};
use crate::{
    actions::{
        LIST_CONTEXT, SelectNext, SelectPrevious, ShowRescue, items, perform, registry,
        target::{Object, Target},
    },
    format,
    icons::IconName,
    state::RepoState,
};

pub struct JournalView {
    repo: Entity<RepoState>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// The entry a notice led to.
    marked: Option<String>,
    /// It still has to be scrolled to, because the list may not contain it yet.
    seek: bool,
    anchor: RowAnchor,
    find: Finder,
}

impl JournalView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&repo, |_, _, cx| cx.notify()).detach();
        Self {
            repo,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            marked: None,
            seek: false,
            anchor: RowAnchor::default(),
            find: None,
        }
    }

    /// Marks an entry and brings it into view.
    pub fn reveal(&mut self, id: &str, cx: &mut Context<Self>) {
        self.marked = Some(id.to_owned());
        self.seek = true;
        cx.notify();
    }

    fn current(&self, cx: &App) -> Option<usize> {
        let marked = self.marked.as_ref()?;
        let entries = self.repo.read(cx).journal.value.as_ref()?;
        entries.iter().position(|entry| entry.id == *marked)
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let entries = self.repo.read(cx).journal.value.as_ref();
        if let Some(entry) = entries.and_then(|entries| entries.get(ix)) {
            self.marked = Some(entry.id.clone());
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let ix = match (self.current(cx), forward) {
            (Some(ix), true) => ix + 1,
            (Some(ix), false) => ix.saturating_sub(1),
            (None, _) => 0,
        };
        self.select(ix, cx);
    }

    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        find::show(|this: &mut Self| &mut this.find, self, Self::on_find, window, cx);
    }

    fn on_find(
        &mut self,
        bar: Entity<FindBar>,
        event: &FindEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FindEvent::Query(query) => {
                let Some(entries) = self.repo.read(cx).journal.value.clone() else {
                    return;
                };
                let (query, from) = (query.clone(), self.current(cx).unwrap_or(0));
                let simple = crate::settings::settings(cx).simple;
                let work = move || {
                    let text = |entry: &JournalEntry| crate::impact::entry_name_in(entry, simple);
                    let hits = entries.iter().enumerate();
                    hits.filter(|(_, entry)| find::contains(&text(entry), &query))
                        .map(|(ix, _)| ix)
                        .collect()
                };
                bar.update(cx, |bar, cx| bar.search(from, work, cx));
            }
            FindEvent::Go(ix) => self.select(*ix, cx),
            FindEvent::Close => self.focus.focus(window, cx),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn render_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let journal = &self.repo.read(cx).journal;
        let Some(entries) = journal.value.clone() else {
            if let Some(error) = journal.error.clone() {
                let repo = self.repo.clone();
                return common::error(
                    "journal-error",
                    &error,
                    move |_, cx| repo.update(cx, |repo, cx| repo.refresh_all(cx)),
                    window,
                    cx,
                );
            }
            return if journal.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        };
        if entries.is_empty() {
            return common::empty(
                IconName::Clock,
                t!("app.journal.empty_title"),
                t!("app.journal.empty_hint"),
                cx,
            );
        }
        if self.seek
            && let Some(ix) = entries
                .iter()
                .position(|entry| Some(&entry.id) == self.marked.as_ref())
        {
            self.seek = false;
            self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
        let marked = self.marked.clone();
        let next_undo = next_undo(entries.iter())
            .filter(|entry| entry.undoable)
            .map(|entry| entry.id.clone());
        let repo = self.repo.clone();
        let (view, anchor) = (cx.entity().downgrade(), self.anchor.clone());
        uniform_list("journal", entries.len(), move |range, _, cx| {
            range
                .map(|ix| {
                    let id = entries[ix].id.clone();
                    let (view, target) = (view.clone(), Target::new(&repo, Object::Entry(id.clone())));
                    let title = entry_title(&entries[ix], cx);
                    let is_marked = marked.as_ref() == Some(&id);
                    render_entry(&entries, ix, next_undo.as_deref(), marked.as_deref(), &repo, cx)
                        .when(is_marked, |this| this.child(anchor.mark()))
                        .capture_any_mouse_down(move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.marked = Some(id.clone());
                                cx.notify();
                            });
                        })
                        .context_menu(move |menu, _, cx| {
                            let menu = items(
                                menu.label(title.clone()),
                                &[&registry::UNDO_ENTRY, &registry::RESTORE_ENTRY],
                                &target,
                                cx,
                            );
                            items(menu.separator(), &[&registry::COPY_ENTRY], &target, cx)
                        })
                        .into_any_element()
                })
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(&self.scroll)
        .into_any_element()
    }
}

pub fn actor_name(actor: Actor) -> String {
    match actor {
        Actor::User => t!("app.actor.user"),
        Actor::Cli => t!("app.actor.cli"),
        Actor::Agent => t!("app.actor.agent"),
    }
}

pub fn actor_icon(actor: Actor) -> IconName {
    match actor {
        Actor::User => IconName::User,
        Actor::Cli => IconName::SquareTerminal,
        Actor::Agent => IconName::Bot,
    }
}

fn render_entry(
    entries: &Arc<Vec<JournalEntry>>,
    ix: usize,
    next_undo: Option<&str>,
    marked: Option<&str>,
    repo: &Entity<RepoState>,
    cx: &App,
) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    let entry = &entries[ix];
    let theme = cx.theme();
    let checkpoint = entry.action == "checkpoint";
    let undone = entry.undone_by.is_some();
    let undone_step = Target::new(repo, Object::Entry(entry.id.clone()));
    let restored = undone_step.clone();
    let exact_time: SharedString = format::date_time(entry.time).into();
    let note = if undone {
        Some(t!("app.journal.undone"))
    } else if !entry.success {
        Some(t!("app.journal.failed"))
    } else {
        None
    };
    h_flex()
        .id(SharedString::from(format!("journal:{}", entry.id)))
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(entry_title(entry, cx))
        .h(rems(3.4))
        .w_full()
        .px_4()
        .gap_3()
        .border_b_1()
        .border_color(theme.border.opacity(0.6))
        .aria_selected(marked == Some(entry.id.as_str()))
        .when(marked == Some(entry.id.as_str()), |this| {
            this.bg(common::selection(cx))
        })
        .hover(|this| this.bg(theme.list_hover))
        .child(
            h_flex()
                .size_8()
                .flex_none()
                .justify_center()
                .rounded_full()
                .bg(theme.muted)
                .text_color(if checkpoint {
                    theme.primary
                } else {
                    theme.muted_foreground
                })
                .child(Icon::new(if checkpoint {
                    IconName::Save
                } else {
                    actor_icon(entry.actor)
                })),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(
                            div()
                                .flex_none()
                                .font_medium()
                                .when(undone, |this| {
                                    this.line_through().text_color(theme.muted_foreground)
                                })
                                .child(format::action(&entry.action, cx)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(theme.muted_foreground)
                                .child(target(entry, cx)),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(actor_name(entry.actor))
                        .child("·")
                        .child(
                            div().id("time").child(format::relative(entry.time)).tooltip(
                                move |window, cx| Tooltip::new(exact_time.clone()).build(window, cx),
                            ),
                        )
                        .when_some(note, |this, note| {
                            this.child("·").child(
                                div()
                                    .when(!entry.success, |this| this.text_color(theme.danger))
                                    .child(note),
                            )
                        }),
                ),
        )
        .when(next_undo == Some(entry.id.as_str()), |this| {
            this.child(
                Button::new("journal-undo")
                    .small()
                    .icon(IconName::Undo2)
                    .label(t!("app.journal.undo_step"))
                    .on_click(move |_, window, cx| {
                        perform(&registry::UNDO_ENTRY, Some(undone_step.clone()), window, cx);
                    }),
            )
        })
        .when(entry.undoable || checkpoint, |this| {
            this.child(
                Button::new("journal-restore")
                    .small()
                    .ghost()
                    .label(if checkpoint {
                        t!("app.journal.restore_checkpoint")
                    } else {
                        t!("app.journal.restore_before")
                    })
                    .on_click(move |_, window, cx| {
                        perform(&registry::RESTORE_ENTRY, Some(restored.clone()), window, cx);
                    }),
            )
        })
}

fn entry_title(entry: &JournalEntry, cx: &App) -> String {
    format!("{} {}", format::action(&entry.action, cx), target(entry, cx))
}

/// Undo and redo name the action they reversed; everything else names a branch, file or message.
fn target(entry: &JournalEntry, cx: &App) -> String {
    if matches!(entry.action.as_str(), "undo" | "redo") {
        format::action(&entry.target, cx)
    } else {
        entry.target.clone()
    }
}

impl Render for JournalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.anchor.clear();
        v_flex()
            .id("journal-view")
            .test_support()
            .size_full()
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .flex_none()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("app.journal.intro")),
                    )
                    .child(
                        Button::new("open-rescue")
                            .small()
                            .ghost()
                            .icon(IconName::ArchiveRestore)
                            .label(t!("app.command.rescue"))
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowRescue), cx)),
                    )
                    .child(
                        Button::new("checkpoint")
                            .small()
                            .icon(IconName::Save)
                            .label(t!("app.command.checkpoint"))
                            .on_click(|_, window, cx| {
                                perform(&registry::CHECKPOINT, None, window, cx);
                            }),
                    ),
            )
            .children(self.find.as_ref().map(|(bar, _)| bar.clone()))
            .child(
                div()
                    .id("journal-list")
                    .test_support()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .key_context(LIST_CONTEXT)
                    .track_focus(&self.focus)
                    .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                        // Away from a button in some row, which would keep Space and Enter
                        this.focus.focus(window, cx);
                        this.step(true, cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                        // Away from a button in some row, which would keep Space and Enter
                        this.focus.focus(window, cx);
                        this.step(false, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                        if let Some(ix) = this.current(cx) {
                            this.focus.focus(window, cx);
                            this.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
                            this.anchor.open_menu(window, cx);
                        }
                    }))
                    .child(self.render_list(window, cx))
                    .child(Scrollbar::vertical(&self.scroll)),
            )
    }
}
