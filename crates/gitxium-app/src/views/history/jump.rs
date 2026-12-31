//! Going to a commit by its ID, a branch, a tag or words, with the whole list around it. Unlike the search this hides
//! nothing.

use std::sync::Arc;

use gitxium_core::query::SearchQuery;
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, h_flex,
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{super::common, HistoryEvent, HistoryView};
use crate::{
    icons::IconName,
    state::{CommitList, RefIndex, ScopeRefs},
};

/// Shorter ones are more likely words.
const LEAST_DIGITS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Problem {
    Nowhere,
    /// Only commits that the search hides.
    Hidden,
    /// It exists, but no branch or tag leads to it.
    Unlisted,
}

pub(super) struct Jump {
    pub input: Entity<InputState>,
    /// What was looked for. Another text starts over.
    text: String,
    list: CommitList,
    /// Places in the list, in its order.
    rows: Arc<Vec<usize>>,
    at: usize,
    /// The commit at that place, which finds it again in another list.
    current: Option<String>,
    /// A step to take once the rows are known for the list on screen.
    step: Option<bool>,
    problem: Option<Problem>,
    /// It may still come, as the history is being read.
    waiting: bool,
    generation: u64,
}

/// What was found, and where to begin.
#[derive(Debug, Default, PartialEq, Eq)]
struct Found {
    rows: Vec<usize>,
    best: usize,
    /// A commit that is meant for certain but not in the list.
    outside: Option<String>,
    /// Words were only found in commits that the search hides.
    only_hidden: bool,
}

/// `shown` are the rows that the search has left, in order.
fn find(list: &CommitList, refs: &RefIndex, shown: Option<&[usize]>, text: &str) -> Found {
    let lower = text.to_lowercase();
    let (mut sure, mut likely) = (Vec::new(), Vec::new());
    let mut outside = None;
    for info in &refs.refs {
        let is_exact = info.name == text || info.full_name == text;
        if !is_exact && !info.name.to_lowercase().contains(&lower) {
            continue;
        }
        match list.position(&info.target) {
            Some(row) if is_exact => sure.push(row),
            Some(row) => likely.push(row),
            None if is_exact => outside = Some(info.target.clone()),
            None => {}
        }
    }
    let is_id = text.len() >= LEAST_DIGITS && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    if is_id {
        let rows = list.iter().enumerate();
        let ids = rows.filter(|(_, row)| row.id_starts_with(&lower));
        sure.extend(ids.map(|(ix, _)| ix));
    }
    let query = SearchQuery::parse(text).map_or_else(
        |_| SearchQuery {
            words: vec![text.to_owned()],
            ..SearchQuery::default()
        },
        |query| query.split().0,
    );
    let mut hits = if query.is_empty() {
        Vec::new()
    } else {
        list.search(&query)
    };
    let best = sure.first().or(likely.first()).copied();
    let named: Vec<usize> = sure.into_iter().chain(likely).collect();
    let is_shown = |row: &usize| shown.is_none_or(|shown| shown.binary_search(row).is_ok());
    let had_hits = !hits.is_empty();
    hits.retain(is_shown);
    let only_hidden = named.is_empty() && hits.is_empty() && had_hits;
    let mut rows: Vec<usize> = named.into_iter().chain(hits).collect();
    rows.sort_unstable();
    rows.dedup();
    let has_best = best.is_some();
    let best = best.and_then(|row| rows.binary_search(&row).ok()).unwrap_or(0);
    Found {
        // A branch of that name is meant, and not a commit whose message mentions it
        outside: outside.filter(|_| !has_best),
        rows,
        best,
        only_hidden,
    }
}

impl Jump {
    pub fn new(window: &mut Window, cx: &mut Context<HistoryView>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("history_bar.jump.hint"))
                .clean_on_escape()
        });
        cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift, .. } => this.go(!shift, window, cx),
                InputEvent::Change => {
                    let jump = &mut this.jump;
                    if jump.input.read(cx).value().trim() != jump.text {
                        jump.forget();
                        cx.notify();
                    }
                }
                _ => {}
            },
        )
        .detach();
        Self {
            input,
            text: String::new(),
            list: CommitList::default(),
            rows: Arc::default(),
            at: 0,
            current: None,
            step: None,
            problem: None,
            waiting: false,
            generation: 0,
        }
    }

    fn forget(&mut self) {
        self.generation += 1;
        self.text.clear();
        self.rows = Arc::default();
        self.current = None;
        self.step = None;
        self.problem = None;
        self.waiting = false;
    }
}

impl HistoryView {
    /// Goes to what the field names, or on to the next match when it has been there already.
    fn go(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.jump.input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if self.jump.text == text && !self.jump.rows.is_empty() {
            self.step_jump(forward, window, cx);
            return;
        }
        // Back leads to where the user was before, not to every match on the way
        cx.emit(HistoryEvent::Moved(Box::new(self.place(cx))));
        self.jump.forget();
        self.jump.text = text;
        self.look_for_jump(window, cx);
    }

    /// Looks again once more of the history has been read.
    pub(super) fn go_on_jumping(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.jump.waiting) {
            self.look_for_jump(window, cx);
        }
    }

    fn look_for_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = self.rows(cx).cloned() else {
            self.jump.waiting = true;
            return;
        };
        self.jump.generation += 1;
        let generation = self.jump.generation;
        let state = self.repo.read(cx);
        let (repo, refs) = (state.repo.clone(), state.refs.value.clone().unwrap_or_default());
        let shown = self.matches.as_ref().map(|matches| matches.rows.clone());
        let (text, searched) = (self.jump.text.clone(), list.clone());
        let work = cx.background_spawn(async move {
            let shown = shown.as_ref().map(|rows| rows.as_slice());
            let mut found = find(&searched, &refs, shown, &text);
            if found.rows.is_empty() && found.outside.is_none() && !found.only_hidden {
                // Anything else Git understands, such as an ID that is not listed or `HEAD~3`
                let is_revision = !text.contains(char::is_whitespace);
                let id = is_revision.then(|| repo.resolve(&text).ok()).flatten();
                match id.as_ref().and_then(|id| searched.position(id)) {
                    Some(row) => found.rows = vec![row],
                    None => found.outside = id,
                }
            }
            found
        });
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.jump.generation == generation {
                    this.take_jump(found, list, window, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn take_jump(&mut self, found: Found, list: CommitList, window: &mut Window, cx: &mut Context<Self>) {
        let is_loading = self.list(cx).is_loading();
        let is_missing = found.rows.is_empty() || found.outside.is_some();
        let is_outdated = self.rows(cx).is_some_and(|now| {
            let has_grown = now.len() != list.len();
            !list.is_empty() && !now.is_same_load(&list) || is_missing && !is_loading && has_grown
        });
        if is_outdated {
            // The rows are those of a list that has been replaced meanwhile, or that went on
            self.look_for_jump(window, cx);
            return;
        }
        self.jump.list = list;
        self.jump.rows = Arc::new(found.rows);
        self.jump.at = found.best;
        self.jump.problem = None;
        if let Some(id) = found.outside {
            self.jump.rows = Arc::default();
            if is_loading {
                // It may only not have been read yet
                self.jump.waiting = true;
            } else if self.path.is_none() && self.repo.read(cx).scope().refs != ScopeRefs::All {
                // Other branches were chosen, and this one belongs to none of them
                self.reveal(&id, window, cx);
            } else {
                self.jump.problem = Some(Problem::Unlisted);
            }
        } else if self.jump.rows.is_empty() {
            if is_loading {
                self.jump.waiting = true;
            } else {
                let problem = if found.only_hidden {
                    Problem::Hidden
                } else {
                    Problem::Nowhere
                };
                self.jump.problem = Some(problem);
            }
        } else if let Some(forward) = self.jump.step.take() {
            let current = self.jump.current.as_ref();
            let row = current.and_then(|id| self.jump.list.position(id));
            match row.and_then(|row| self.jump.rows.binary_search(&row).ok()) {
                Some(at) => {
                    self.jump.at = at;
                    self.step_jump(forward, window, cx);
                }
                None => self.show_jump(window, cx),
            }
        } else {
            self.show_jump(window, cx);
        }
        cx.notify();
    }

    fn step_jump(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.jump.rows.len();
        if count == 0 {
            return;
        }
        if !self
            .rows(cx)
            .is_some_and(|list| self.jump.list.is_same_load(list))
        {
            // Commits came or went, and the rows are those of others now
            self.jump.step = Some(forward);
            self.look_for_jump(window, cx);
            return;
        }
        self.jump.at = if forward {
            (self.jump.at + 1) % count
        } else {
            (self.jump.at + count - 1) % count
        };
        self.show_jump(window, cx);
    }

    fn show_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.jump.rows.get(self.jump.at).copied() else {
            return;
        };
        self.jump.current = self.jump.list.id(ix);
        self.close_diff(cx);
        self.marks.clear();
        if self.row_of_commit(ix).is_none() {
            // Named for certain, so it has to be seen
            self.clear_search(window, cx);
        }
        if let Some(row) = self.row_of_commit(ix) {
            self.select_row(row, cx);
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
        cx.notify();
    }

    pub(super) fn render_jump(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let jump = &self.jump;
        let count = jump.rows.len();
        let theme = cx.theme();
        let place = (count > 0).then(|| {
            let step = |id: &'static str, icon: IconName, label: String, forward: bool| {
                common::icon_button(id, icon, label)
                    .xsmall()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.step_jump(forward, window, cx);
                    }))
            };
            let text: SharedString = format!("{}/{count}", jump.at + 1).into();
            h_flex()
                .flex_none()
                .child(
                    div()
                        .id("jump-place")
                        .test_support()
                        .aria_label(text.clone())
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(text),
                )
                .when(count > 1, |this| {
                    this.child(step(
                        "jump-previous",
                        IconName::ChevronUp,
                        t!("history_bar.jump.previous"),
                        false,
                    ))
                    .child(step(
                        "jump-next",
                        IconName::ChevronDown,
                        t!("history_bar.jump.next"),
                        true,
                    ))
                })
        });
        let input = Input::new(&jump.input)
            .id("history-jump")
            .small()
            .aria_label(t!("history_bar.jump.label"))
            .prefix(
                Icon::new(IconName::LocateFixed)
                    .small()
                    .text_color(theme.muted_foreground),
            );
        div()
            .flex_none()
            .w(rems(width))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                let forward = match key.key.as_str() {
                    "down" => true,
                    "up" => false,
                    _ => return,
                };
                if !key.modifiers.modified() && !this.jump.rows.is_empty() {
                    cx.stop_propagation();
                    this.step_jump(forward, window, cx);
                }
            }))
            .child(match place {
                Some(place) => input.suffix(place),
                None => input,
            })
            .into_any_element()
    }

    /// Why it went nowhere.
    pub(super) fn jump_status(&self) -> Option<SharedString> {
        let text = &self.jump.text;
        let status = match self.jump.problem {
            None if self.jump.waiting => t!("history_bar.jump.waiting", text = text),
            None => return None,
            Some(Problem::Nowhere) => t!("history_bar.jump.nowhere", text = text),
            Some(Problem::Hidden) => t!("history_bar.jump.hidden", text = text),
            Some(Problem::Unlisted) => t!("history_bar.jump.unlisted", text = text),
        };
        Some(status.into())
    }
}

#[cfg(test)]
mod tests {
    use gitxium_core::{
        graph::GraphBuilder,
        history::Commit,
        model::{RefInfo, RefKind},
    };

    use super::*;
    use crate::state::history::layout;

    fn list(subjects: &[&str]) -> CommitList {
        let commits = subjects.iter().enumerate().map(|(ix, subject)| Commit {
            id: format!("{:040x}", 0xabc0_0000_u32 + ix as u32),
            parents: vec![],
            author: "Ada".into(),
            email: "ada@x.org".into(),
            time: 0,
            subject: (*subject).into(),
        });
        let mut list = CommitList::default();
        list.push(layout(&mut GraphBuilder::new(), None, commits.collect()));
        list
    }

    fn tag(name: &str, target: String) -> RefInfo {
        RefInfo {
            name: name.into(),
            full_name: format!("refs/tags/{name}"),
            kind: RefKind::Tag,
            target,
            is_head: false,
            upstream: None,
            ahead: 0,
            behind: 0,
            upstream_gone: false,
            worktree: None,
            time: 0,
            tagged: None,
        }
    }

    #[test]
    fn names_come_before_words() {
        let list = list(&["Mention v1.0", "Other", "Release", "v1.0 again"]);
        let refs = RefIndex::new(vec![
            tag("v1.0", list.id(2).unwrap()),
            tag("v1.0-rc1", list.id(1).unwrap()),
            tag("lost", "f".repeat(40)),
        ]);
        let look = |text: &str| find(&list, &refs, None, text);
        let found = look("v1.0");
        assert_eq!((found.rows, found.best), (vec![0, 1, 2, 3], 2));
        let found = look("RC1");
        assert_eq!((found.rows, found.best), (vec![1], 0));
        assert_eq!(look("lost").outside, Some("f".repeat(40)));
        assert_eq!(look("nothing"), Found::default());
        let id = list.id(3).unwrap();
        assert_eq!(look(&id).rows, [3]);
        assert_eq!(look(&id[..39]).rows, [0, 1, 2, 3]);
        // Too short to be meant as an ID
        assert!(look("fff").rows.is_empty());
    }

    #[test]
    fn words_stay_within_the_search_and_names_do_not() {
        let list = list(&["Fix one", "Fix two", "Other"]);
        let refs = RefIndex::new(vec![tag("v1", list.id(2).unwrap())]);
        let look = |text: &str| find(&list, &refs, Some(&[1]), text);
        assert_eq!(look("fix").rows, [1]);
        assert_eq!(look("v1").rows, [2]);
        assert!(look("other").only_hidden && look("other").rows.is_empty());
        assert!(!look("nothing").only_hidden);
    }
}
