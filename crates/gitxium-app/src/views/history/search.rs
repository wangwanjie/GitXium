//! Searching the history: words in memory, every other condition through Git.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use futures::{StreamExt as _, channel::mpsc};
use gitxium_core::{
    ErrorCode, GitError, Repository, query::SearchQuery, runner::Cancel, search::HistoryFilter,
};
use gitxium_i18n::t;
use gpui_kit::{AppContext as _, Context, ScrollStrategy, Window};

use super::HistoryView;
use crate::{
    format,
    state::{
        CommitList,
        filter::{FilterForm, combine, explain},
    },
};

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
    /// The text to look for in changes is a regular expression.
    pub regex: bool,
    /// Why what was typed cannot be searched for. The previous search stays.
    pub problem: Option<String>,
    /// Git has not been asked for the typed conditions yet; it is when the user presses Enter.
    pub waiting: bool,
    /// Words and conditions the list answers by itself.
    query: SearchQuery,
    /// Typed conditions for Git that the user has confirmed.
    typed: HistoryFilter,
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

impl Search {
    /// The authors named in the search field.
    pub fn typed_authors(&self) -> &[String] {
        &self.query.filter.authors
    }

    /// The paths named there, once they were confirmed.
    pub fn typed_paths(&self) -> &[String] {
        &self.typed.paths
    }
}

/// Everything needed to show a finished search again without running it.
#[derive(Clone)]
pub(super) struct Found {
    matches: Matches,
    git: Option<GitSearch>,
    query: SearchQuery,
    list: CommitList,
}

impl HistoryView {
    /// The form with the search field applied to it, as the user understands the search.
    pub(super) fn form(&self, cx: &Context<Self>) -> FilterForm {
        let mut form = self.search.form.clone();
        let text = self.input.read(cx).value().trim().to_owned();
        if self.search.in_content && !text.is_empty() {
            form.content = text;
            form.regex = self.search.regex;
        }
        form
    }

    /// The words and conditions in the search field.
    pub(super) fn typed(&self, cx: &Context<Self>) -> String {
        if self.search.in_content {
            String::new()
        } else {
            self.input.read(cx).value().trim().to_owned()
        }
    }

    /// Takes the text of the field as confirmed, because it comes from an earlier search.
    pub(super) fn confirm_typed(&mut self, cx: &Context<Self>) {
        if let Ok(query) = SearchQuery::parse(&self.typed(cx)) {
            self.search.typed = query.split().1;
        }
    }

    /// Everything the current search asks for, for saving it and for the terminal.
    pub(super) fn whole_query(&self, cx: &Context<Self>) -> Result<SearchQuery, String> {
        let (own, typed) = SearchQuery::parse(&self.typed(cx))
            .map_err(|error| explain(&error))?
            .split();
        let mut filter = combine(self.form(cx).conditions()?, &typed)?;
        for (form, typed, name) in [
            (
                !filter.authors.is_empty(),
                !own.filter.authors.is_empty(),
                "app.filter.author",
            ),
            (
                filter.since.is_some(),
                own.filter.since.is_some(),
                "app.filter.from",
            ),
            (
                filter.until.is_some(),
                own.filter.until.is_some(),
                "app.filter.to",
            ),
            (
                filter.merges.is_some(),
                own.filter.merges.is_some(),
                "app.filter.only_merges",
            ),
        ] {
            // The search itself can tell them apart, but one command cannot
            if form && typed {
                return Err(t!("app.search.twice", name = t!(name)));
            }
        }
        if filter.authors.is_empty() {
            filter.authors = own.filter.authors;
        }
        filter.since = filter.since.or(own.filter.since);
        filter.until = filter.until.or(own.filter.until);
        filter.merges = filter.merges.or(own.filter.merges);
        Ok(SearchQuery {
            words: own.words,
            filter,
        })
    }

    pub(super) fn progress(&self) -> &Progress {
        self.search
            .git
            .as_ref()
            .map_or(&Progress::Done, |git| &git.progress)
    }

    /// Brings the matches up to date with the search field, the filter and the list.
    /// `again` is for a user who asks for it: it lets Git look for typed conditions, and repeats a search that was
    /// stopped or has failed.
    pub(super) fn run_search(&mut self, again: bool, cx: &mut Context<Self>) {
        let Some(list) = self.rows(cx).cloned() else {
            return;
        };
        self.search.problem = None;
        self.search.waiting = false;
        let query = match SearchQuery::parse(&self.typed(cx)).map(SearchQuery::split) {
            Ok((query, typed)) => {
                if again || typed.is_empty() {
                    self.search.typed = typed;
                } else {
                    // Every letter of a path would start another walk through the whole history
                    self.search.waiting = typed != self.search.typed;
                }
                query
            }
            Err(error) => {
                self.search.problem = Some(explain(&error));
                self.search.query.clone()
            }
        };
        // The form only lets valid conditions through
        let form = self.form(cx).conditions().unwrap_or_default();
        let conditions = combine(form.clone(), &self.search.typed).unwrap_or_else(|problem| {
            self.search.problem = Some(problem);
            form
        });
        let is_new = self.search.query != query;
        self.search.query = query.clone();
        self.light_people(cx);
        if query.is_empty() && conditions.is_empty() {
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
        if !same_list || !same_conditions || is_new {
            self.search.generation += 1;
        }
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
        let (list, query) = (self.search.list.clone(), self.search.query.clone());
        let repo = self.repo.read(cx).repo.clone();
        let git = self
            .search
            .git
            .as_ref()
            .map(|git| (git.found.clone(), git.before.clone()));
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { find(&repo, &list, query, git) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.search.matching = false;
                if this.search.generation == generation && this.matches.is_some() {
                    let matches = found.unwrap_or_else(|error| {
                        this.search.problem = Some(format::error_title(&error));
                        Matches::default()
                    });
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
            query: self.search.query.clone(),
            list: self.search.list.clone(),
        })
    }

    /// Shows a search again. Only a changed history makes Git search once more.
    pub(super) fn show_found(&mut self, found: Option<Found>, cx: &mut Context<Self>) {
        self.stop_git();
        self.search.git = None;
        self.search.query = SearchQuery::default();
        self.search.generation += 1;
        self.matches = None;
        if let Some(found) = found
            && self.rows(cx).is_some_and(|list| found.list.is_same_load(list))
        {
            self.matches = Some(found.matches);
            self.search.git = found.git;
            self.search.query = found.query;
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

fn find(
    repo: &Repository,
    list: &CommitList,
    mut query: SearchQuery,
    git: Option<(Ids, Option<Ids>)>,
) -> gitxium_core::Result<Matches> {
    query.filter = repo.with_identity(&query.filter)?;
    let by_list = (!query.is_empty()).then(|| list.search(&query));
    let Some((found, before)) = git else {
        return Ok(Matches {
            rows: Arc::new(by_list.unwrap_or_default()),
            outside: 0,
        });
    };
    let found = lock(&found);
    let before = before.as_ref().map(lock);
    let is_hit =
        |id: &String| found.contains(id) || before.as_ref().is_some_and(|before| before.contains(id));
    if let Some(mut rows) = by_list {
        rows.retain(|ix| list.id(*ix).is_some_and(|id| is_hit(&id)));
        return Ok(Matches {
            rows: Arc::new(rows),
            outside: 0,
        });
    }
    let rows: Vec<usize> = list
        .iter()
        .enumerate()
        .filter(|(_, row)| is_hit(&row.id()))
        .map(|(ix, _)| ix)
        .collect();
    Ok(Matches {
        outside: found.len().saturating_sub(rows.len()),
        rows: Arc::new(rows),
    })
}
