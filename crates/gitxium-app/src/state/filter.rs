//! What the filter form of the history contains, and the filters kept for each repository.

use std::path::{Path, PathBuf};

use gitxium_core::{
    query::{QueryError, day},
    search::HistoryFilter,
};
use gitxium_i18n::t;
use gpui_kit::App;
use jiff::ZonedDateTime;
use serde::{Deserialize, Serialize};

use crate::settings::{settings, update_settings};

const MAX_RECENT: usize = 8;
const MAX_SAVED: usize = 30;
const MAX_REPOS: usize = 50;

/// The conditions as they were typed. Dates are days in local time; authors, branches and paths may be several,
/// separated by semicolons.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterForm {
    pub author: String,
    pub from: String,
    pub to: String,
    pub branch: String,
    pub content: String,
    /// The content is a regular expression.
    pub regex: bool,
    pub path: String,
    pub only_merges: bool,
    pub no_merges: bool,
    pub first_parent: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedFilter {
    pub name: String,
    /// What the search field contained.
    pub text: String,
    pub form: FilterForm,
}

/// Filters of one repository, stored in the settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoFilters {
    pub repo: PathBuf,
    pub saved: Vec<SavedFilter>,
    /// Newest first.
    pub recent: Vec<FilterForm>,
}

/// Why a query or a form cannot be carried out.
pub fn explain(error: &QueryError) -> String {
    match error {
        QueryError::Date(text) => t!("app.filter.bad_date", text = text),
        QueryError::Range => t!("app.filter.bad_range"),
        QueryError::Merges => t!("app.filter.bad_merges"),
        QueryError::Content => t!("app.search.one_content"),
    }
}

/// Values separated by semicolons, also by the wide ones of Chinese and Japanese keyboards.
fn several(text: &str) -> Vec<String> {
    text.split([';', '；'])
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Adds the conditions typed into the search field. Both can only name the same thing once, as Git cannot look for
/// commits that touch one path and also another.
pub fn combine(mut form: HistoryFilter, typed: &HistoryFilter) -> Result<HistoryFilter, String> {
    let twice = |name: String| Err(t!("app.search.twice", name = name));
    for (own, other, name) in [
        (&mut form.paths, &typed.paths, "app.filter.path"),
        (&mut form.branches, &typed.branches, "app.filter.branch"),
    ] {
        if own.is_empty() {
            own.clone_from(other);
        } else if !other.is_empty() && own != other {
            return twice(t!(name));
        }
    }
    if form.content.is_empty() {
        form.content.clone_from(&typed.content);
        form.regex = typed.regex;
    } else if !typed.content.is_empty() {
        return twice(t!("app.filter.content"));
    }
    Ok(form)
}

impl FilterForm {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The conditions for Git, or an explanation of what is wrong with them.
    pub fn conditions(&self) -> Result<HistoryFilter, String> {
        let now = ZonedDateTime::now();
        let date = |text: &str| match text {
            "" => Ok(None),
            text => day(text, &now).map(Some).map_err(|error| explain(&error)),
        };
        let (from, to) = (date(&self.from)?, date(&self.to)?);
        if from.zip(to).is_some_and(|(from, to)| from.0 >= to.1) {
            return Err(t!("app.filter.bad_range"));
        }
        if self.only_merges && self.no_merges {
            return Err(t!("app.filter.bad_merges"));
        }
        Ok(HistoryFilter {
            authors: several(&self.author),
            since: from.map(|(start, _)| start),
            until: to.map(|(_, end)| end - 1),
            paths: several(&self.path),
            // Names of refs cannot contain spaces
            branches: several(&self.branch)
                .iter()
                .flat_map(|names| names.split_whitespace().map(str::to_owned))
                .collect(),
            merges: match (self.only_merges, self.no_merges) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            },
            first_parent: self.first_parent,
            content: self.content.clone(),
            regex: self.regex && !self.content.is_empty(),
        })
    }

    /// `Author: Ada · Only merge commits`
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        for (label, value) in [
            (t!("app.filter.author"), &self.author),
            (t!("app.filter.from"), &self.from),
            (t!("app.filter.to"), &self.to),
            (t!("app.filter.path"), &self.path),
            (t!("app.filter.branch"), &self.branch),
            (
                if self.regex {
                    t!("app.search.regex_label")
                } else {
                    t!("app.filter.content")
                },
                &self.content,
            ),
        ] {
            if !value.is_empty() {
                parts.push(t!("app.filter.condition", name = label, value = value));
            }
        }
        for (label, on) in [
            (t!("app.filter.only_merges"), self.only_merges),
            (t!("app.filter.no_merges"), self.no_merges),
            (t!("app.filter.first_parent"), self.first_parent),
        ] {
            if on {
                parts.push(label);
            }
        }
        parts.join(" · ")
    }
}

pub fn filters(repo: &Path, cx: &App) -> RepoFilters {
    let known = settings(cx).filters.iter().find(|filters| filters.repo == repo);
    known.cloned().unwrap_or_default()
}

fn edit(repo: &Path, cx: &mut App, edit: impl FnOnce(&mut RepoFilters)) {
    let mut filters = filters(repo, cx);
    repo.clone_into(&mut filters.repo);
    edit(&mut filters);
    filters.recent.truncate(MAX_RECENT);
    update_settings(cx, |settings| {
        settings.filters.retain(|other| other.repo != filters.repo);
        settings.filters.insert(0, filters);
        settings.filters.truncate(MAX_REPOS);
    });
}

pub fn remember_filter(repo: &Path, form: &FilterForm, cx: &mut App) {
    // A search for a leaked password must not leave that password in the settings file
    if form.is_empty() || !form.content.is_empty() {
        return;
    }
    edit(repo, cx, |filters| {
        filters.recent.retain(|other| other != form);
        filters.recent.insert(0, form.clone());
    });
}

/// Keeps a filter under a name; an existing one of that name is replaced.
pub fn save_filter(repo: &Path, saved: SavedFilter, cx: &mut App) {
    edit(repo, cx, |filters| {
        match filters.saved.iter_mut().find(|other| other.name == saved.name) {
            Some(other) => *other = saved,
            None => filters.saved.push(saved),
        }
        let extra = filters.saved.len().saturating_sub(MAX_SAVED);
        filters.saved.drain(..extra);
    });
}

pub fn remove_filter(repo: &Path, name: &str, cx: &mut App) {
    edit(repo, cx, |filters| {
        filters.saved.retain(|other| other.name != name);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(edit: impl FnOnce(&mut FilterForm)) -> FilterForm {
        let mut form = FilterForm::default();
        edit(&mut form);
        form
    }

    #[test]
    fn a_day_includes_its_last_second() {
        let one = form(|form| {
            form.from = "2026-12-24".into();
            form.to = "2026-12-24".into();
        });
        let filter = one.conditions().expect("valid");
        let (since, until) = (filter.since.expect("since"), filter.until.expect("until"));
        // Not 86399 where clocks change that day
        assert!((82_799..=89_999).contains(&(until - since)), "{since} {until}");
        assert_eq!(crate::format::date_time(since), "2026-12-24 00:00");
        assert_eq!(crate::format::date_time(until), "2026-12-24 23:59");
    }

    #[test]
    fn several_values_are_separated_by_semicolons() {
        let filter = form(|form| {
            form.author = "Ada Lovelace; me；李雷 ;".into();
            form.branch = "main topic;v1".into();
            form.path = "src/a b.rs;docs".into();
            form.regex = true;
        })
        .conditions()
        .expect("valid");
        assert_eq!(filter.authors, ["Ada Lovelace", "me", "李雷"]);
        assert_eq!(filter.branches, ["main", "topic", "v1"]);
        assert_eq!(filter.paths, ["src/a b.rs", "docs"]);
        assert!(!filter.regex, "nothing to look for");
    }

    #[test]
    fn typed_conditions_join_the_form_unless_both_name_the_same() {
        let filter = |path: &str, content: &str| HistoryFilter {
            paths: several(path),
            content: content.into(),
            ..HistoryFilter::default()
        };
        let both = combine(filter("a", ""), &filter("", "x")).expect("different");
        assert_eq!(both, filter("a", "x"));
        assert!(combine(filter("a", ""), &filter("a", "")).is_ok());
        assert!(combine(filter("a", ""), &filter("b", "")).is_err());
        assert!(combine(filter("", "a"), &filter("", "a")).is_err());
    }

    #[test]
    fn contradictions_and_wrong_dates_are_explained() {
        for wrong in [
            form(|form| form.from = "24.12.2026".into()),
            form(|form| form.to = "2026-02-30".into()),
            form(|form| form.to = "20261224".into()),
            form(|form| {
                form.from = "2026-12-25".into();
                form.to = "2026-12-24".into();
            }),
            form(|form| {
                form.only_merges = true;
                form.no_merges = true;
            }),
        ] {
            assert!(!wrong.conditions().expect_err("invalid").is_empty());
        }
        assert!(FilterForm::default().conditions().expect("valid").is_empty());
    }
}
