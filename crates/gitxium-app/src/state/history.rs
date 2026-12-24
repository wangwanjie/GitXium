//! Compact, append-only commit list shared between the UI and background searches.

use std::{collections::HashMap, sync::Arc};

use gitxium_core::{
    graph::{GraphBuilder, GraphRow},
    history::Commit,
};

#[derive(Debug, Clone)]
pub struct HistoryRow {
    pub commit: Commit,
    pub graph: GraphRow,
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

    /// Rows matching every word of the query in subject, author, email, or as an ID prefix.
    pub fn search(&self, query: &str) -> Vec<usize> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        // Authors repeat for thousands of commits, so their matches are computed once each
        let mut authors: HashMap<*const u8, Vec<bool>> = HashMap::new();
        let mut hits = Vec::new();
        for (ix, row) in self.iter().enumerate() {
            let commit = &row.commit;
            let author = authors.entry(commit.author.as_ptr()).or_insert_with(|| {
                let text = format!("{} {}", commit.author, commit.email).to_lowercase();
                words.iter().map(|word| text.contains(word)).collect()
            });
            let matches = words.iter().zip(author.iter()).all(|(word, by_author)| {
                *by_author || commit.id.starts_with(word.as_str()) || contains_folded(&commit.subject, word)
            });
            if matches {
                hits.push(ix);
            }
        }
        hits
    }
}

/// Case-insensitive search; `needle` is already lowercase. ASCII text avoids allocating per commit.
fn contains_folded(text: &str, needle: &str) -> bool {
    if !text.is_ascii() {
        return text.to_lowercase().contains(needle);
    }
    let needle = needle.as_bytes();
    text.as_bytes()
        .windows(needle.len().max(1))
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Lays out one batch of commits.
pub fn layout(builder: &mut GraphBuilder, commits: Vec<Commit>) -> Arc<[HistoryRow]> {
    commits
        .into_iter()
        .map(|commit| {
            let graph = builder.push(&commit.id, &commit.parents);
            HistoryRow { commit, graph }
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
            list.push(layout(&mut builder, commits));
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
        assert_eq!(list.search("parser 42"), vec![42]);
        assert_eq!(list.search("李雷 case").len(), 50);
        assert!(list.search("missing").is_empty());
    }
}
