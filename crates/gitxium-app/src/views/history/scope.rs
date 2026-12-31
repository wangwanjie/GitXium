//! Choosing which branches and tags the history lists, and in which order.

use std::{collections::BTreeSet, rc::Rc, sync::Arc};

use gitxium_core::{history::HistoryOrder, model::RefKind};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, TestSupportExt as _,
    UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{super::common, HistoryView, bar::Room};
use crate::{
    actions::registry::is_selectable,
    icons::IconName,
    state::{RefIndex, RepoState, ScopeRefs},
};

/// Between all branches and the current one, whatever was chosen before.
pub fn toggle_current(repo: &Entity<RepoState>, cx: &mut App) {
    repo.update(cx, |repo, cx| {
        let refs = match repo.scope().refs {
            ScopeRefs::Current => ScopeRefs::All,
            _ => ScopeRefs::Current,
        };
        repo.set_scope(repo.scope().with_refs(refs), cx);
    });
}

impl HistoryView {
    pub(super) fn render_scope(&self, room: Room, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let scope = self.repo.read(cx).scope().clone();
        let current = scope.refs == ScopeRefs::Current;
        let (menu_repo, repo) = (self.repo.clone(), self.repo.clone());
        let label: SharedString = scope.label().into();
        h_flex()
            .flex_none()
            .gap_1()
            .child(
                Button::new("history-scope")
                    .small()
                    .max_w(if room.has_extras() {
                        common::name_limit(rems(room.scope()), 0.2, window)
                    } else {
                        rems(room.scope()).to_pixels(window.rem_size())
                    })
                    .label(label.clone())
                    .accessibility_label(label)
                    .tooltip(t!("app.scope.hint"))
                    .selected(scope.refs != ScopeRefs::All)
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        let refs = |label: String, refs: ScopeRefs| {
                            let repo = menu_repo.clone();
                            PopupMenuItem::new(label)
                                .checked(scope.refs == refs)
                                .on_click(move |_, _, cx| {
                                    repo.update(cx, |repo, cx| {
                                        repo.set_scope(repo.scope().with_refs(refs.clone()), cx);
                                    });
                                })
                        };
                        let order = |label: String, order: HistoryOrder| {
                            let repo = menu_repo.clone();
                            PopupMenuItem::new(label).checked(scope.order == order).on_click(
                                move |_, _, cx| {
                                    repo.update(cx, |repo, cx| {
                                        let mut scope = repo.scope().clone();
                                        scope.order = order;
                                        repo.set_scope(scope, cx);
                                    });
                                },
                            )
                        };
                        let repo = menu_repo.clone();
                        menu.item(refs(t!("app.scope.all"), ScopeRefs::All))
                            .item(refs(t!("app.scope.current"), ScopeRefs::Current))
                            .item(
                                PopupMenuItem::new(t!("app.scope.choose"))
                                    .checked(matches!(scope.refs, ScopeRefs::Chosen(_)))
                                    .on_click(move |_, window, cx| choose(&repo, window, cx)),
                            )
                            .separator()
                            .item(order(t!("app.scope.by_line"), HistoryOrder::Topology))
                            .item(order(t!("app.scope.by_date"), HistoryOrder::Date))
                    }),
            )
            .when(room.has_extras(), |this| {
                this.child(
                    common::icon_button("scope-current", IconName::GitBranch, t!("app.scope.only_current"))
                        .selected(current)
                        .on_click(move |_, _, cx| toggle_current(&repo, cx)),
                )
            })
            .into_any_element()
    }
}

/// Lets the user tick any number of branches and tags.
struct Picker {
    repo: Entity<RepoState>,
    refs: Arc<RefIndex>,
    /// Positions in `refs` that match the filter.
    rows: Rc<Vec<usize>>,
    generation: u64,
    chosen: BTreeSet<String>,
    filter: Entity<InputState>,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

fn choose(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let picker = cx.new(|cx| Picker::new(repo.clone(), window, cx));
    let input = picker.read(cx).filter.clone();
    input.focus_handle(cx).focus(window, cx);
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(30.).to_pixels(window.rem_size()))
            .title(t!("app.scope.title"))
            .child(picker.clone())
    });
}

impl Picker {
    fn new(repo: Entity<RepoState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("app.scope.filter")));
        let subscription = cx.subscribe(&filter, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.find(cx);
            }
        });
        let state = repo.read(cx);
        let chosen = match &state.scope().refs {
            ScopeRefs::Chosen(names) => names.iter().cloned().collect(),
            _ => BTreeSet::new(),
        };
        let mut this = Self {
            refs: state.refs.value.clone().unwrap_or_default(),
            repo,
            rows: Rc::default(),
            generation: 0,
            chosen,
            filter,
            scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
        };
        this.find(cx);
        this
    }

    /// In the background: a repository can have a hundred thousand branches.
    fn find(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let words = self.filter.read(cx).value().to_lowercase();
        let (refs, chosen) = (self.refs.clone(), self.chosen.clone());
        cx.spawn(async move |this, cx| {
            let rows = cx
                .background_spawn(async move {
                    let words: Vec<&str> = words.split_whitespace().collect();
                    let mut rows: Vec<usize> = refs
                        .refs
                        .iter()
                        .enumerate()
                        .filter(|(_, info)| {
                            let name = info.name.to_lowercase();
                            is_selectable(info) && words.iter().all(|word| name.contains(word))
                        })
                        .map(|(ix, _)| ix)
                        .collect();
                    // What is ticked already comes first, so that it can be found to be unticked
                    rows.sort_by_key(|ix| {
                        let info = &refs.refs[*ix];
                        let kind = match info.kind {
                            RefKind::LocalBranch => 0,
                            RefKind::RemoteBranch => 1,
                            RefKind::Tag => 2,
                        };
                        (!chosen.contains(&info.full_name), !info.is_head, kind)
                    });
                    rows
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.rows = Rc::new(rows);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen: Vec<String> = self.chosen.iter().cloned().collect();
        self.repo.update(cx, |repo, cx| {
            repo.set_scope(repo.scope().with_refs(ScopeRefs::Chosen(chosen)), cx);
        });
        window.close_dialog(cx);
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (refs, rows, chosen) = (self.refs.clone(), self.rows.clone(), self.chosen.clone());
        let owner = cx.entity().downgrade();
        v_flex()
            .gap_3()
            .child(
                Input::new(&self.filter)
                    .id("scope-filter")
                    .small()
                    .aria_label(t!("app.scope.filter")),
            )
            .child(
                div()
                    .relative()
                    .h(rems(18.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(cx.theme().radius)
                    .child(if rows.is_empty() {
                        common::empty(IconName::GitBranch, t!("app.history.no_match_title"), "", cx)
                    } else {
                        uniform_list("scope-refs", rows.len(), move |range, _, cx| {
                            range
                                .filter_map(|row| refs.refs.get(*rows.get(row)?))
                                .map(|info| {
                                    let (owner, name) = (owner.clone(), info.full_name.clone());
                                    h_flex()
                                        .id(SharedString::from(format!("scope:{}", info.full_name)))
                                        .test_support()
                                        .h(rems(1.87))
                                        .w_full()
                                        .px_3()
                                        .gap_2()
                                        .child(
                                            Icon::new(common::marked_icon(info))
                                                .small()
                                                .text_color(cx.theme().muted_foreground),
                                        )
                                        .child(
                                            Checkbox::new("tick")
                                                .label(info.name.clone())
                                                .checked(chosen.contains(&info.full_name))
                                                .on_click(move |checked: &bool, _, cx| {
                                                    let _ = owner.update(cx, |this, cx| {
                                                        if *checked {
                                                            this.chosen.insert(name.clone());
                                                        } else {
                                                            this.chosen.remove(&name);
                                                        }
                                                        cx.notify();
                                                    });
                                                }),
                                        )
                                        .when(info.is_head, |this| this.child(common::current_mark(cx)))
                                })
                                .collect::<Vec<_>>()
                        })
                        .size_full()
                        .track_scroll(&self.scroll)
                        .into_any_element()
                    })
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("app.scope.count", count = self.chosen.len())),
                    )
                    .child(
                        Button::new("scope-clear")
                            .ghost()
                            .label(t!("app.scope.clear"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.chosen.clear();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("scope-apply")
                            .primary()
                            .label(t!("app.filter.apply"))
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    ),
            )
    }
}
