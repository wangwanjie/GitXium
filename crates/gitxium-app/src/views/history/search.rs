//! Searching the history: words in memory, every other condition through Git.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use futures::{StreamExt as _, channel::mpsc};
use gitxium_core::{ErrorCode, GitError, runner::Cancel, search::HistoryFilter};
use gpui_kit::{AppContext as _, Context, ScrollStrategy, Window};

use super::HistoryView;
use crate::state::{CommitList, filter::FilterForm};

/// Rows that match the search on screen.
#[derive(Clone, Default)]
pub(super) struct Matches {
    pub rows: Arc<Vec<usize>>,
    /// Commits Git found that the list does not contain; only counted without words.
    pub outside: usize,
}

#[derive(Clone)]
pub(super) enum Progress {
    Running,
    Done,
    Cancelled,
    Failed(GitError),
}

type Ids = Arc<Mutex<HashSet<String>>>;

fn lock(ids: &Ids) -> MutexGuard<'_, HashSet<String>> {
    ids.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Git's answer to the conditions, which grows while Git is still searching.
#[derive(Clone)]
struct GitSearch {
    conditions: HistoryFilter,
    found: Ids,
    /// What the same conditions found before the refs changed; shown until the new answer is complete.
    before: Option<Ids>,
    progress: Progress,
    cancel: Cancel,
}

#[derive(Default)]
pub(super) struct Search {
    pub form: FilterForm,
    /// The search field is about changed content instead of the message.
    pub in_content: bool,
    words: String,
    list: CommitList,
    git: Option<GitSearch>,
    /// Changes with everything that makes older matches wrong.
    generation: u64,
    matching: bool,
    match_again: bool,
}

impl Drop for Search {
    fn drop(&mut self) {
        if let Some(git) = &self.git {
            git.cancel.cancel();
        }
    }
}

/// Everything needed to show a finished search again without running it.
#[derive(Clone)]
pub(super) struct Found {
    matches: Matches,
    git: Option<GitSearch>,
    words: String,
    list: CommitList,
}

impl HistoryView {
    /// The form with the search field applied to it, as the user understands the search.
    pub(super) fn form(&self, cx: &Context<Self>) -> FilterForm {
        let mut form = self.search.form.clone();
        let text = self.input.read(cx).value().trim().to_owned();
        if self.search.in_content && !text.is_empty() {
            form.content = text;
        }
        form
    }

    pub(super) fn progress(&self) -> &Progress {
        self.search
            .git
            .as_ref()
            .map_or(&Progress::Done, |git| &git.progress)
    }

    /// Brings the matches up to date with the search field, the filter and the list.
    /// `again` repeats a search that was stopped or has failed.
    pub(super) fn run_search(&mut self, again: bool, cx: &mut Context<Self>) {
        let Some(list) = self.rows(cx).cloned() else {
            return;
        };
        let words = match self.search.in_content {
            true => String::new(),
            false => self.input.read(cx).value().trim().to_owned(),
        };
        // The form only lets valid conditions through
        let conditions = self.form(cx).conditions().unwrap_or_default();
        if words.is_empty() && conditions.is_empty() {
            self.stop_git();
            self.search.git = None;
            self.search.generation += 1;
            if self.matches.take().is_some()
                && let Some(ix) = self.selected_ix
            {
                self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
            }
            cx.notify();
            return;
        }
        let same_list = self.search.list.is_same_load(&list);
        let same_conditions = self
            .search
            .git
            .as_ref()
            .map_or(conditions.is_empty(), |git| git.conditions == conditions);
        let ended_early = matches!(self.progress(), Progress::Cancelled | Progress::Failed(_));
        // A search the user stopped stays stopped when commits arrive
        let keep = same_conditions && (same_list || ended_early) && !(again && ended_early);
        if !same_list || !same_conditions || self.search.words != words {
            self.search.generation += 1;
        }
        self.search.words = words;
        self.search.list = list;
        if !keep {
            self.stop_git();
            let before = self.search.git.take().filter(|_| same_conditions);
            if !conditions.is_empty() {
                self.start_git(conditions, before.map(|git| git.found), cx);
            }
        }
        self.matches.get_or_insert_default();
        self.find_matches(cx);
        cx.notify();
    }

    fn stop_git(&self) {
        if let Some(git) = &self.search.git {
            git.cancel.cancel();
        }
    }

    pub(super) fn stop_search(&mut self, cx: &mut Context<Self>) {
        self.stop_git();
        cx.notify();
    }

    fn start_git(&mut self, conditions: HistoryFilter, before: Option<Ids>, cx: &mut Context<Self>) {
        let (found, cancel) = (Ids::default(), Cancel::new());
        self.search.git = Some(GitSearch {
            conditions: conditions.clone(),
            found: found.clone(),
            before,
            progress: Progress::Running,
            cancel: cancel.clone(),
        });
        let repo = self.repo.read(cx).repo.clone();
        let (sender, receiver) = mpsc::unbounded::<()>();
        let ids = found.clone();
        let search = cx.background_spawn(async move {
            repo.search_history(&conditions, &cancel, &mut |id| {
                lock(&ids).insert(id);
                sender.unbounded_send(()).is_ok()
            })
        });
        // Whether the answer is still wanted
        let current = move |this: &Self| {
            let git = this.search.git.as_ref();
            git.is_some_and(|git| Arc::ptr_eq(&git.found, &found))
        };
        cx.spawn(async move |this, cx| {
            let mut batches = receiver.ready_chunks(256);
            while batches.next().await.is_some() {
                let wanted = this.update(cx, |this, cx| {
                    let wanted = current(this);
                    if wanted {
                        this.find_matches(cx);
                    }
                    wanted
                });
                if !matches!(wanted, Ok(true)) {
                    return;
                }
            }
            let result = search.await;
            let _ = this.update(cx, |this, cx| {
                if !current(this) {
                    return;
                }
                if let Some(git) = &mut this.search.git {
                    git.before = None;
                    git.progress = match result {
                        Ok(()) => Progress::Done,
                        Err(error) if error.code == ErrorCode::Cancelled => Progress::Cancelled,
                        Err(error) => Progress::Failed(error),
                    };
                }
                this.find_matches(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Looks up the rows of what was found. Runs once at a time however fast hits arrive.
    fn find_matches(&mut self, cx: &mut Context<Self>) {
        if self.search.matching {
            self.search.match_again = true;
            return;
        }
        self.search.matching = true;
        self.search.match_again = false;
        let generation = self.search.generation;
        let (list, words) = (self.search.list.clone(), self.search.words.clone());
        let git = self
            .search
            .git
            .as_ref()
            .map(|git| (git.found.clone(), git.before.clone()));
        cx.spawn(async move |this, cx| {
            let matches = cx.background_spawn(async move { find(&list, &words, git) }).await;
            let _ = this.update(cx, |this, cx| {
                this.search.matching = false;
                if this.search.generation == generation && this.matches.is_some() {
                    this.marks.retain(|ix| matches.rows.binary_search(&ix).is_ok());
                    this.matches = Some(matches);
                    if !this.is_searching()
                        && let Some(offset) = this.restore_offset.take()
                    {
                        this.scroll_to_offset(offset);
                    }
                } else {
                    this.search.match_again = true;
                }
                if std::mem::take(&mut this.search.match_again) && this.matches.is_some() {
                    this.find_matches(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the matches can still change by themselves.
    pub(super) fn is_searching(&self) -> bool {
        self.matches.is_some() && (self.search.matching || matches!(self.progress(), Progress::Running))
    }

    /// The finished search on screen. A running one has to start again.
    pub(super) fn found(&self) -> Option<Found> {
        let matches = self.matches.clone().filter(|_| !self.is_searching())?;
        Some(Found {
            matches,
            git: self.search.git.clone(),
            words: self.search.words.clone(),
            list: self.search.list.clone(),
        })
    }

    /// Shows a search again. Only a changed history makes Git search once more.
    pub(super) fn show_found(&mut self, found: Option<Found>, cx: &mut Context<Self>) {
        self.stop_git();
        self.search.git = None;
        self.search.words.clear();
        self.search.generation += 1;
        self.matches = None;
        if let Some(found) = found
            && self.rows(cx).is_some_and(|list| found.list.is_same_load(list))
        {
            self.matches = Some(found.matches);
            self.search.git = found.git;
            self.search.words = found.words;
            self.search.list = found.list;
        }
        self.run_search(false, cx);
    }

    /// Shows the whole history again.
    pub(super) fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        self.search.form = FilterForm::default();
        self.run_search(false, cx);
    }
}

fn find(list: &CommitList, words: &str, git: Option<(Ids, Option<Ids>)>) -> Matches {
    let by_words = (!words.is_empty()).then(|| list.search(words));
    let Some((found, before)) = git else {
        return Matches {
            rows: Arc::new(by_words.unwrap_or_default()),
            outside: 0,
        };
    };
    let found = lock(&found);
    let before = before.as_ref().map(lock);
    let is_hit =
        |id: &String| found.contains(id) || before.as_ref().is_some_and(|before| before.contains(id));
    if let Some(mut rows) = by_words {
        rows.retain(|ix| list.get(*ix).is_some_and(|row| is_hit(&row.commit.id)));
        return Matches {
            rows: Arc::new(rows),
            outside: 0,
        };
    }
    let rows: Vec<usize> = list
        .iter()
        .enumerate()
        .filter(|(_, row)| is_hit(&row.commit.id))
        .map(|(ix, _)| ix)
        .collect();
    Matches {
        outside: found.len().saturating_sub(rows.len()),
        rows: Arc::new(rows),
    }
}
