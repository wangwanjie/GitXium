//! Compact, append-only commit list shared between the UI and background searches.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gitxium_core::{
    graph::{GraphBuilder, GraphRow, GraphRows},
    history::{Commit, CommitRow, HistoryStore},
    model::Oid,
    people::Written,
    query::{PersonMatch, QueryMatcher, SearchQuery},
};

/// An owned copy of one row, made for what is on screen.
#[derive(Debug, Clone)]
pub struct HistoryRow {
    pub commit: Commit,
    /// Part of what is checked out.
    pub in_head: bool,
}

/// One batch of commits with its part of the graph. Never changes, so the list on screen, searches in the
/// background and a reload can share it.
#[derive(Debug)]
pub struct HistoryChunk {
    commits: HistoryStore,
    graph: GraphRows,
    in_head: Vec<bool>,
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
    chunks: Vec<Arc<HistoryChunk>>,
    /// Index of the first row of each chunk.
    starts: Vec<usize>,
    len: usize,
}

impl CommitList {
    pub fn push(&mut self, chunk: Arc<HistoryChunk>) {
        if chunk.commits.is_empty() {
            return;
        }
        self.starts.push(self.len);
        self.len += chunk.commits.len();
        self.chunks.push(chunk);
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The chunk with this row, and the place of the row in it.
    fn locate(&self, ix: usize) -> Option<(&HistoryChunk, usize)> {
        let chunk = self.starts.partition_point(|start| *start <= ix).checked_sub(1)?;
        Some((&*self.chunks[chunk], ix - self.starts[chunk]))
    }

    /// Copies the row; use [`Self::row`] or [`Self::iter`] to look through many.
    pub fn get(&self, ix: usize) -> Option<HistoryRow> {
        let (chunk, row) = self.locate(ix)?;
        Some(HistoryRow {
            commit: chunk.commits.get(row)?,
            in_head: chunk.in_head[row],
        })
    }

    pub fn row(&self, ix: usize) -> Option<CommitRow<'_>> {
        let (chunk, row) = self.locate(ix)?;
        chunk.commits.row(row)
    }

    pub fn id(&self, ix: usize) -> Option<Oid> {
        self.row(ix).map(|row| row.id())
    }

    /// Puts together the lines of one row, which is meant for rows on screen.
    pub fn graph(&self, ix: usize) -> Option<GraphRow> {
        let (chunk, row) = self.locate(ix)?;
        chunk.graph.get(row)
    }

    pub fn iter(&self) -> impl Iterator<Item = CommitRow<'_>> {
        self.chunks.iter().flat_map(|chunk| chunk.commits.iter())
    }

    /// Whether both come from one reading of the history, so that one continues the other.
    pub fn is_same_load(&self, other: &Self) -> bool {
        match (self.chunks.first(), other.chunks.first()) {
            (Some(one), Some(other)) => Arc::ptr_eq(one, other),
            _ => false,
        }
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        let mut chunks = self.chunks.iter().zip(&self.starts);
        chunks.find_map(|(chunk, start)| Some(start + chunk.commits.find(id)?))
    }

    /// Everybody who wrote something, each way of writing a name and an address once.
    pub fn authors(&self) -> Vec<Written> {
        // Authors repeat for thousands of commits and are stored once per chunk, so the text is only looked at once
        let mut known: HashMap<(*const u8, *const u8), usize> = HashMap::new();
        let mut places: HashMap<(String, String), usize> = HashMap::new();
        let mut all: Vec<Written> = Vec::new();
        for commit in self.iter() {
            let (name, email) = (commit.author(), commit.email());
            let place = *known.entry((name.as_ptr(), email.as_ptr())).or_insert_with(|| {
                let text = (name.to_string(), email.to_string());
                *places.entry(text).or_insert_with_key(|(name, email)| {
                    all.push(Written {
                        name: name.clone(),
                        email: email.clone(),
                        commits: 0,
                    });
                    all.len() - 1
                })
            });
            all[place].commits += 1;
        }
        all
    }

    /// Rows that meet the query, as far as a commit can tell by itself.
    pub fn search(&self, query: &SearchQuery) -> Vec<usize> {
        let matcher = QueryMatcher::new(query);
        // Authors repeat for thousands of commits, so their matches are computed once each
        let mut people: HashMap<(*const u8, *const u8), PersonMatch> = HashMap::new();
        let mut hits = Vec::new();
        for (ix, commit) in self.iter().enumerate() {
            let person = people
                .entry((commit.author().as_ptr(), commit.email().as_ptr()))
                .or_insert_with(|| matcher.person(commit.author(), commit.email()));
            if matcher.matches(person, &commit) {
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
) -> Arc<HistoryChunk> {
    let mut chunk = HistoryChunk {
        commits: HistoryStore::with_capacity(commits.len()),
        graph: GraphRows::with_capacity(commits.len()),
        in_head: Vec::with_capacity(commits.len()),
    };
    for commit in commits {
        chunk.graph.push(builder, &commit.id, &commit.parents);
        let in_head = ancestry
            .as_mut()
            .is_none_or(|ancestry| ancestry.contains(&commit));
        chunk.in_head.push(in_head);
        chunk.commits.push(&commit);
    }
    chunk.graph.shrink_to_fit();
    chunk.commits.shrink_to_fit();
    Arc::new(chunk)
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
    fn counts_authors_across_chunks() {
        let mut authors = list(2001).authors();
        authors.sort_by_key(|author| author.commits);
        let found: Vec<_> = authors
            .iter()
            .map(|author| (author.name.as_str(), author.commits))
            .collect();
        assert_eq!(found, [("李雷", 1000), ("Ada", 1001)]);
        assert!(CommitList::default().authors().is_empty());
    }

    #[test]
    fn indexes_across_chunks() {
        let list = list(2000);
        assert_eq!(list.len(), 2000);
        for ix in [0, 699, 700, 1399, 1400, 1999] {
            assert_eq!(list.get(ix).expect("row").commit.id, format!("{ix:040x}"));
        }
        assert!(list.get(2000).is_none() && list.id(2000).is_none() && list.graph(2000).is_none());
    }

    #[test]
    fn rows_are_the_same_in_every_form() {
        let list = list(1500);
        for ix in [0, 699, 700, 1499] {
            let copy = list.get(ix).expect("row").commit;
            assert_eq!(copy.subject, format!("Fix Parser case {ix}"));
            // The last parent of a chunk is in the next one
            assert_eq!(copy.parents, [format!("{:040x}", ix + 1)]);
            assert_eq!(list.id(ix).as_ref(), Some(&copy.id));
            assert_eq!(list.position(&copy.id), Some(ix));
            let graph = list.graph(ix).expect("row");
            assert_eq!((graph.lane, graph.has_child, graph.edges.len()), (0, ix > 0, 1));
        }
        assert_eq!(list.position(&format!("{:040x}", 1500)), None);
        assert_eq!(list.position("main"), None);
        assert!(
            list.iter()
                .map(|row| row.id())
                .eq((0..1500).map(|ix| format!("{ix:040x}")))
        );
    }

    /// Compared with `Vec<Commit>` and stored lines this was ten times as much with many branches.
    #[test]
    fn a_long_history_with_many_branches_stays_small() {
        let (branches, count) = (300, 10_000);
        let commits = (0..count)
            .map(|ix| Commit {
                id: format!("{:08x}{ix:032x}", ix * 7919),
                parents: vec![format!("{:08x}{:032x}", (ix + branches) * 7919, ix + branches)],
                author: "Ada".into(),
                email: "a@example.com".into(),
                time: 0,
                subject: "Fix the parser".into(),
            })
            .collect();
        let chunk = layout(&mut GraphBuilder::new(), None, commits);
        assert_eq!(chunk.graph.get(count - 1).expect("row").edges.len(), branches);
        let bytes = chunk.commits.memory_usage() + chunk.graph.memory_usage() + chunk.in_head.capacity();
        assert!(bytes / count < 200, "{} bytes per commit", bytes / count);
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
        let id = |ix: usize| format!("{ix:040x}");
        let parents: [&[usize]; 5] = [&[2], &[2], &[3], &[], &[]];
        let commits: Vec<Commit> = parents
            .iter()
            .enumerate()
            .map(|(ix, parents)| Commit {
                id: id(ix),
                parents: parents.iter().map(|ix| id(*ix)).collect(),
                author: "a".into(),
                email: "a".into(),
                time: 0,
                subject: String::new(),
            })
            .collect();
        let marks = |ancestry: Option<&mut Ancestry>| -> Vec<bool> {
            let rows = layout(&mut GraphBuilder::new(), ancestry, commits.clone());
            rows.in_head.clone()
        };
        let mut ancestry = Ancestry::of(Some(id(1)));
        assert_eq!(marks(Some(&mut ancestry)), [false, true, true, true, false]);
        assert_eq!(marks(Some(&mut Ancestry::of(None))), [false; 5]);
        assert_eq!(marks(None), [true; 5]);
    }
}
