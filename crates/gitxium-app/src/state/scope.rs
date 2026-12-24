//! Which part of the history is listed and how it is sorted.

use gitxium_core::{Repository, Result, history::HistoryOrder};
use gitxium_i18n::t;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeRefs {
    /// All branches and tags.
    #[default]
    All,
    /// Whatever is checked out.
    Current,
    /// Full names, never empty.
    Chosen(Vec<String>),
}

/// Belongs to a tab, because it depends on the branches of the repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryScope {
    pub refs: ScopeRefs,
    pub order: HistoryOrder,
}

/// Name without the namespace it is in.
pub fn short_ref(name: &str) -> &str {
    ["refs/heads/", "refs/remotes/", "refs/tags/", "refs/"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name)
}

impl HistoryScope {
    pub fn with_refs(&self, refs: ScopeRefs) -> Self {
        let refs = match refs {
            ScopeRefs::Chosen(names) if names.is_empty() => ScopeRefs::All,
            refs => refs,
        };
        Self {
            refs,
            order: self.order,
        }
    }

    /// What Git is asked for. Chosen branches that have been deleted are left out; without any left, everything is
    /// listed, as an empty history would look like a loss.
    pub fn revisions(&self, repo: &Repository) -> Result<Vec<String>> {
        match &self.refs {
            ScopeRefs::All => Ok(Vec::new()),
            ScopeRefs::Current => Ok(vec!["HEAD".into()]),
            ScopeRefs::Chosen(names) => repo.existing_refs(names),
        }
    }

    /// For the button that shows it.
    pub fn label(&self) -> String {
        match &self.refs {
            ScopeRefs::All => t!("app.scope.all"),
            ScopeRefs::Current => t!("app.scope.current"),
            ScopeRefs::Chosen(names) => match &names[..] {
                [only] => short_ref(only).to_owned(),
                names => t!("app.scope.several", count = names.len()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_choice_means_everything() {
        let scope = HistoryScope::default().with_refs(ScopeRefs::Chosen(Vec::new()));
        assert_eq!(scope, HistoryScope::default());
        let one = scope.with_refs(ScopeRefs::Chosen(vec!["refs/remotes/origin/a/b".into()]));
        assert_eq!(one.label(), "origin/a/b");
    }

    #[test]
    fn it_is_stored_with_the_tab() {
        let scope = HistoryScope {
            refs: ScopeRefs::Chosen(vec!["refs/heads/a".into()]),
            order: HistoryOrder::Date,
        };
        let text = serde_json::to_string(&scope).expect("write");
        assert_eq!(serde_json::from_str::<HistoryScope>(&text).expect("read"), scope);
        assert_eq!(
            serde_json::from_str::<HistoryScope>("{}").expect("read"),
            HistoryScope::default()
        );
    }
}
