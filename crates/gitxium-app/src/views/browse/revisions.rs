//! Chooses another version to look around in: a branch, a tag, a commit that is listed, or whatever is typed.

use std::rc::Rc;

use gitxium_core::{
    model::{Oid, RefKind},
    query::SearchQuery,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex,
        input::{Input, InputEvent, InputState},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use crate::{
    actions::{LIST_CONTEXT, SelectNext, SelectPrevious},
    format,
    icons::IconName,
    state::RepoState,
    views::{common, glide::Glide},
};

/// More would only be scrolled past; typing narrows it down.
const MOST: usize = 300;
const RECENT: usize = 100;

#[derive(Debug, Clone)]
struct Entry {
    icon: IconName,
    name: String,
    about: String,
    id: Oid,
}

type Choose = Rc<dyn Fn(Oid, String, &mut Window, &mut App)>;

pub struct Revisions {
    repo: Entity<RepoState>,
    filter: Entity<InputState>,
    entries: Rc<Vec<Entry>>,
    selected: usize,
    generation: u64,
    /// The entries do not answer what was typed last.
    finding: bool,
    /// Enter was pressed meanwhile, and is about the answer.
    enter_due: bool,
    choose: Choose,
    scroll: UniformListScrollHandle,
    glide: Glide,
    _subscription: Subscription,
}

/// `choose` gets the commit and what it was picked as.
pub fn ask(
    repo: &Entity<RepoState>,
    window: &mut Window,
    cx: &mut App,
    choose: impl Fn(Oid, String, &mut Window, &mut App) + 'static,
) {
    let picker = cx.new(|cx| Revisions::new(repo.clone(), Rc::new(choose), window, cx));
    let filter = picker.read(cx).filter.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(38.).to_pixels(window.rem_size()))
            .title(t!("browse.revision.title"))
            // Enter reaches the dialog as well. It has to stay until the answer to what was typed is there
            .on_ok(|_, _, _| false)
            .child(picker.clone())
    });
    // Not before: the dialog gives the focus back to whatever had it when it was opened
    filter.update(cx, |input, cx| input.focus(window, cx));
}

impl Revisions {
    fn new(repo: Entity<RepoState>, choose: Choose, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("browse.revision.filter")));
        let subscription = cx.subscribe_in(
            &filter,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.find(window, cx),
                InputEvent::PressEnter { .. } if this.finding => this.enter_due = true,
                InputEvent::PressEnter { .. } => this.confirm(this.selected, window, cx),
                _ => {}
            },
        );
        let mut this = Self {
            repo,
            filter,
            entries: Rc::default(),
            selected: 0,
            generation: 0,
            finding: false,
            enter_due: false,
            choose,
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
            _subscription: subscription,
        };
        this.find(window, cx);
        this
    }

    /// In the background: a repository can have a hundred thousand branches and more commits.
    fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        self.finding = true;
        self.enter_due = false;
        let generation = self.generation;
        let text = self.filter.read(cx).value().trim().to_owned();
        let state = self.repo.read(cx);
        let refs = state.refs.value.clone().unwrap_or_default();
        let (commits, repo) = (state.history.value.clone(), state.repo.clone());
        cx.spawn_in(window, async move |this, cx| {
            let entries = cx
                .background_spawn(async move {
                    let words = text.to_lowercase();
                    let words: Vec<&str> = words.split_whitespace().collect();
                    let mut entries = vec![];
                    // Exactly what was typed comes first, also when nothing lists it, such as `HEAD~3`
                    if !text.is_empty()
                        && let Ok(id) = repo.resolve(&text)
                    {
                        entries.push(Entry {
                            icon: IconName::LocateFixed,
                            about: format::short_id(&id).to_owned(),
                            name: text.clone(),
                            id,
                        });
                    }
                    let kinds = [
                        (RefKind::LocalBranch, IconName::GitBranch),
                        (RefKind::Tag, IconName::Tag),
                        (RefKind::RemoteBranch, IconName::Globe),
                    ];
                    for (kind, icon) in kinds {
                        let found = refs.of_kind(kind).filter(|info| {
                            let name = info.name.to_lowercase();
                            words.iter().all(|word| name.contains(word))
                        });
                        entries.extend(found.take(MOST).map(|info| Entry {
                            icon,
                            name: info.name.clone(),
                            about: format::short_id(&info.target).to_owned(),
                            id: info.target.clone(),
                        }));
                    }
                    if let Some(commits) = commits {
                        let rows: Vec<usize> = if words.is_empty() {
                            (0..commits.len().min(RECENT)).collect()
                        } else {
                            commits.search(&SearchQuery::parse(&text).unwrap_or_default())
                        };
                        let rows = rows.into_iter().take(MOST).filter_map(|ix| commits.get(ix));
                        entries.extend(rows.map(|row| Entry {
                            icon: IconName::GitCommitHorizontal,
                            name: row.commit.subject.to_string(),
                            about: format!(
                                "{} · {} · {}",
                                format::short_id(&row.commit.id),
                                row.commit.author,
                                format::relative(row.commit.time)
                            ),
                            id: row.commit.id.clone(),
                        }));
                    }
                    entries
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation == generation {
                    this.entries = Rc::new(entries);
                    this.selected = 0;
                    this.finding = false;
                    this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    if std::mem::take(&mut this.enter_due) {
                        this.confirm(0, window, cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let last = self.entries.len().saturating_sub(1);
        self.selected = if forward {
            (self.selected + 1).min(last)
        } else {
            self.selected.saturating_sub(1)
        };
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn confirm(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(ix).cloned() else {
            return;
        };
        let name = if matches!(entry.icon, IconName::GitCommitHorizontal) {
            format::short_id(&entry.id).to_owned()
        } else {
            entry.name
        };
        window.close_dialog(cx);
        let choose = self.choose.clone();
        window.defer(cx, move |window, cx| choose(entry.id, name, window, cx));
    }

    fn render_entries(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.entries.is_empty() {
            return common::empty(IconName::Search, t!("app.history.no_match_title"), "", cx);
        }
        let (entries, selected) = (self.entries.clone(), self.selected);
        let (owner, glide) = (cx.entity().downgrade(), self.glide.clone());
        let list = uniform_list("revisions", entries.len(), move |range, _, cx| {
            range
                .filter_map(|ix| Some((ix, entries.get(ix)?)))
                .map(|(ix, entry)| {
                    let owner = owner.clone();
                    let theme = cx.theme();
                    let active = ix == selected;
                    h_flex()
                        .id(SharedString::from(format!("revision:{}", entry.name)))
                        .test_support()
                        .role(gpui_kit::Role::ListItem)
                        .aria_label(entry.name.clone())
                        .aria_selected(active)
                        .relative()
                        .h(rems(1.87))
                        .w_full()
                        .px_3()
                        .gap_2()
                        .text_sm()
                        .rounded(theme.radius)
                        .when(active, |this| this.bg(common::selection(cx)))
                        .when(!active, |this| this.child(glide.row(ix.into())))
                        .child(Icon::new(entry.icon).small().text_color(theme.muted_foreground))
                        .child(div().flex_1().min_w_0().truncate().child(entry.name.clone()))
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(entry.about.clone()),
                        )
                        .on_click(move |_, window, cx| {
                            let _ = owner.update(cx, |this, cx| this.confirm(ix, window, cx));
                        })
                })
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(&self.scroll);
        self.glide.behind(list, px(4.), cx).into_any_element()
    }
}

impl Render for Revisions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_3()
            .key_context(LIST_CONTEXT)
            .capture_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .capture_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            // The text field keeps the arrow keys to itself otherwise
            .capture_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "down" => this.step(true, cx),
                    "up" => this.step(false, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                Input::new(&self.filter)
                    .id("revision-filter")
                    .small()
                    .aria_label(t!("browse.revision.filter")),
            )
            .child(
                div()
                    .relative()
                    .h(rems(24.))
                    .child(self.render_entries(cx))
                    .child(Scrollbar::vertical(&self.scroll)),
            )
    }
}
