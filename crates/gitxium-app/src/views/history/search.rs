//! Searching the history: by text in memory, or by changed content through Git.

use std::{collections::HashSet, sync::Arc};

use futures::{StreamExt as _, channel::mpsc};
use gitxium_core::runner::Cancel;
use gpui_kit::{AppContext as _, Context, ScrollStrategy};

use super::{HistoryView, Matches};
use crate::state::CommitList;

impl HistoryView {
    pub(super) fn run_search(&mut self, cx: &mut Context<Self>) {
        self.search_cancel.cancel();
        self.search_generation += 1;
        let generation = self.search_generation;
        let query = self.search.read(cx).value().trim().to_owned();
        let (Some(list), false) = (self.rows(cx).cloned(), query.is_empty()) else {
            if self.matches.take().is_some()
                && let Some(ix) = self.selected_ix
            {
                self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
            }
            cx.notify();
            return;
        };
        let shown = self
            .matches
            .take()
            .map(|matches| matches.rows)
            .unwrap_or_default();
        self.matches = Some(Matches {
            rows: shown,
            searching: true,
        });
        cx.notify();
        if self.search_content {
            self.run_content_search(query, list, generation, cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            let rows = cx.background_spawn(async move { list.search(&query) }).await;
            let _ = this.update(cx, |this, cx| this.show_matches(generation, rows, false, cx));
        })
        .detach();
    }

    /// Finds commits that added or removed the text; hits appear while Git is still searching.
    fn run_content_search(
        &mut self,
        query: String,
        list: CommitList,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.search_cancel = Cancel::new();
        let (repo, cancel) = (self.repo.read(cx).repo.clone(), self.search_cancel.clone());
        let (sender, receiver) = mpsc::unbounded::<String>();
        cx.background_spawn(async move {
            // A failed or cancelled search simply ends with the hits found so far
            let _ = repo.search_content(&query, &cancel, &mut |id| sender.unbounded_send(id).is_ok());
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let mut hits = HashSet::new();
            let mut batches = receiver.ready_chunks(256);
            while let Some(batch) = batches.next().await {
                hits.extend(batch);
                let (wanted, list) = (hits.clone(), list.clone());
                let rows = cx
                    .background_spawn(async move {
                        let matches = list.iter().enumerate();
                        matches
                            .filter(|(_, row)| wanted.contains(&row.commit.id))
                            .map(|(ix, _)| ix)
                            .collect()
                    })
                    .await;
                let current = this.update(cx, |this, cx| this.show_matches(generation, rows, true, cx));
                if !matches!(current, Ok(true)) {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.search_generation == generation
                    && let Some(matches) = &mut this.matches
                {
                    matches.searching = false;
                    if hits.is_empty() {
                        matches.rows = Arc::default();
                        this.marks.clear();
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_matches(
        &mut self,
        generation: u64,
        rows: Vec<usize>,
        searching: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.search_generation != generation {
            return false;
        }
        self.marks.retain(|ix| rows.binary_search(&ix).is_ok());
        self.matches = Some(Matches {
            rows: Arc::new(rows),
            searching,
        });
        cx.notify();
        true
    }
}
