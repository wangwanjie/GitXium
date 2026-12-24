//! Compact, append-only commit list shared between the UI and background searches.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gitxium_core::{
    graph::{GraphBuilder, GraphRow},
    history::Commit,
    model::Oid,
    query::{PersonMatch, QueryMatcher, SearchQuery},
};

#[derive(Debug, Clone)]
pub struct HistoryRow {
    pub commit: Commit,
    pub graph: GraphRow,
    /// Part of what is checked out.
    pub in_head: bool,
}

/// Finds out which commits belong to HEAD while the history is read, where children come before their parents.
#[derive(Debug, Default)]
pub struct Ancestry(HashSet<Oid>);

impl Ancestry {
    pub fn of(head: Option<Oid>) -> Self {
        Self(head.into_iter().collect())
    }

    /// Only the commits still expected are kept, which are about as many as there are parallel lines.
    fn contains(&mut self, commit: &Commit) -> bool {
        let found = self.0.remove(&commit.id);
        if found {
            self.0.extend(commit.parents.iter().cloned());
        }
        found
    }
}

/// Rows in chunks, so appending never copies and cloning the list is cheap.
#[derive(Debug, Clone, Default)]
pub struct CommitList {
    chunks: Vec<Arc<[HistoryRow]>>,
    /// Index of the first row of each chunk.
    starts: Vec<usize>,
    len: usize,
}

impl CommitList {
    pub fn push(&mut self, chunk: Arc<[HistoryRow]>) {
        if chunk.is_empty() {
            return;
        }
        self.starts.push(self.len);
        self.len += chunk.len();
        self.chunks.push(chunk);
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, ix: usize) -> Option<&HistoryRow> {
        let chunk = self.starts.partition_point(|start| *start <= ix).checked_sub(1)?;
        self.chunks[chunk].get(ix - self.starts[chunk])
    }

    pub fn iter(&self) -> impl Iterator<Item = &HistoryRow> {
        self.chunks.iter().flat_map(|chunk| chunk.iter())
    }

    /// Whether both come from one reading of the history, so that one continues the other.
    pub fn is_same_load(&self, other: &Self) -> bool {
        match (self.chunks.first(), other.chunks.first()) {
            (Some(one), Some(other)) => Arc::ptr_eq(one, other),
            _ => false,
        }
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        self.iter().position(|row| row.commit.id == id)
    }

    /// Rows that meet the query, as far as a commit can tell by itself.
    pub fn search(&self, query: &SearchQuery) -> Vec<usize> {
        let matcher = QueryMatcher::new(query);
        // Authors repeat for thousands of commits, so their matches are computed once each
        let mut people: HashMap<(*const u8, *const u8), PersonMatch> = HashMap::new();
        let mut hits = Vec::new();
        for (ix, row) in self.iter().enumerate() {
            let commit = &row.commit;
            let person = people
                .entry((commit.author.as_ptr(), commit.email.as_ptr()))
                .or_insert_with(|| matcher.person(&commit.author, &commit.email));
            if matcher.matches(person, commit) {
                hits.push(ix);
            }
        }
        hits
    }
}

/// Lays out one batch of commits. Without an ancestry, nothing stands back.
pub fn layout(
    builder: &mut GraphBuilder,
    mut ancestry: Option<&mut Ancestry>,
    commits: Vec<Commit>,
) -> Arc<[HistoryRow]> {
    commits
        .into_iter()
        .map(|commit| {
            let graph = builder.push(&commit.id, &commit.parents);
            let in_head = ancestry
                .as_mut()
                .is_none_or(|ancestry| ancestry.contains(&commit));
            HistoryRow {
                commit,
                graph,
                in_head,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(count: usize) -> CommitList {
        let mut list = CommitList::default();
        let mut builder = GraphBuilder::new();
        let authors: [Arc<str>; 2] = ["Ada".into(), "李雷".into()];
        for start in (0..count).step_by(700) {
            let commits = (start..(start + 700).min(count))
                .map(|ix| Commit {
                    id: format!("{ix:040x}"),
                    parents: vec![format!("{:040x}", ix + 1)],
                    author: authors[ix % 2].clone(),
                    email: "a@example.com".into(),
                    time: 0,
                    subject: format!("Fix Parser case {ix}"),
                })
                .collect();
            list.push(layout(&mut builder, None, commits));
        }
        list
    }

    #[test]
    fn indexes_across_chunks() {
        let list = list(2000);
        assert_eq!(list.len(), 2000);
        for ix in [0, 699, 700, 1399, 1400, 1999] {
            assert_eq!(list.get(ix).expect("row").commit.id, format!("{ix:040x}"));
        }
        assert!(list.get(2000).is_none());
    }

    #[test]
    fn searches_all_words_and_authors() {
        let list = list(100);
        let search = |text: &str| list.search(&SearchQuery::parse(text).expect("query"));
        assert_eq!(search("parser 42"), vec![42]);
        assert_eq!(search("李雷 case").len(), 50);
        assert_eq!(search("author:ada \"parser case\"").len(), 50);
        assert!(search("missing").is_empty() && search("\"case parser\"").is_empty());
    }

    /// The limit is the one the application promises; without optimization it only has to be close.
    #[test]
    fn a_large_history_is_searched_at_once() {
        let list = list(100_000);
        let query = SearchQuery::parse("author:ada parser 99").expect("query");
        let started = std::time::Instant::now();
        assert!(!list.search(&query).is_empty());
        let took = started.elapsed();
        println!("100,000 commits searched in {took:?}");
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }

    #[test]
    fn commits_outside_the_current_branch_are_marked() {
        // 0 and 1 are the tips of two branches that share 2 and 3; 4 is unrelated
        let parents: [&[&str]; 5] = [&["2"], &["2"], &["3"], &[], &[]];
        let commits: Vec<Commit> = parents
            .iter()
            .enumerate()
            .map(|(ix, parents)| Commit {
                id: ix.to_string(),
                parents: parents.iter().map(|id| (*id).to_owned()).collect(),
                author: "a".into(),
                email: "a".into(),
                time: 0,
                subject: String::new(),
            })
            .collect();
        let marks = |ancestry: Option<&mut Ancestry>| -> Vec<bool> {
            let rows = layout(&mut GraphBuilder::new(), ancestry, commits.clone());
            rows.iter().map(|row| row.in_head).collect()
        };
        let mut ancestry = Ancestry::of(Some("1".into()));
        assert_eq!(marks(Some(&mut ancestry)), [false, true, true, true, false]);
        assert_eq!(marks(Some(&mut Ancestry::of(None))), [false; 5]);
        assert_eq!(marks(None), [true; 5]);
    }
}
