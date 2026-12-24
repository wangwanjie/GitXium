//! Rearranging commits in a range that contains merges, without flattening it.
//!
//! The range falls into stretches: commits in a row, without a merge or a branching between them. Commits can be
//! rearranged and combined within their stretch. The merges stay where they are and are made again from the new versions
//! of their parents.

use std::collections::HashMap;

use crate::{
    error::{GitError, Result},
    integrate::{RebaseAction, RebaseStep, combine},
    model::Oid,
    rebuild::{Built, Obstacle, Rebuild, answer},
    repo::Repository,
    rewrite::{RebaseCommit, RebasePlan},
};

/// What a rearrangement would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopologyPreview {
    /// How many of the old commits get a new version or disappear.
    pub rewritten: usize,
    /// How many of those are published.
    pub published: usize,
    /// How many of those are signed. New versions are not.
    pub signed: usize,
    pub same_files: bool,
}

/// The number of the stretch each commit belongs to. A merge is always alone.
fn stretches(commits: &[RebaseCommit]) -> Vec<usize> {
    let mut children: HashMap<&str, usize> = HashMap::new();
    for parent in commits.iter().flat_map(|commit| &commit.parents) {
        *children.entry(parent).or_default() += 1;
    }
    let mut known: HashMap<&str, (usize, bool)> = HashMap::new();
    let mut found = vec![];
    let mut count = 0;
    for commit in commits {
        let before = match commit.parents.as_slice() {
            [only] if children.get(only.as_str()) == Some(&1) => known.get(only.as_str()),
            _ => None,
        };
        let stretch = match before {
            Some((stretch, false)) => *stretch,
            _ => {
                count += 1;
                count - 1
            }
        };
        known.insert(&commit.id, (stretch, commit.is_merge()));
        found.push(stretch);
    }
    found
}

/// The first row that a merge or a branching does not allow: a commit that left its stretch, one that would be
/// combined across its beginning, or a merge that is not simply kept.
///
/// `commits` are oldest first, as in `RebasePlan`.
pub fn misplaced(commits: &[RebaseCommit], steps: &[RebaseStep]) -> Option<usize> {
    if !commits.iter().any(RebaseCommit::is_merge) {
        return None;
    }
    let stretches = stretches(commits);
    let rows: HashMap<&str, usize> = commits
        .iter()
        .enumerate()
        .map(|(row, commit)| (commit.id.as_str(), row))
        .collect();
    let mut kept = None;
    for (row, step) in steps.iter().enumerate() {
        let Some(original) = rows.get(step.commit.as_str()) else {
            return Some(row);
        };
        let stretch = stretches[*original];
        if stretches.get(row) != Some(&stretch) {
            return Some(row);
        }
        match step.action {
            RebaseAction::Pick => {}
            _ if commits[*original].is_merge() => return Some(row),
            RebaseAction::Squash | RebaseAction::Fixup if kept != Some(stretch) => return Some(row),
            _ => {}
        }
        if step.action != RebaseAction::Drop {
            kept = Some(stretch);
        }
    }
    None
}

impl Repository {
    /// Tries a rearrangement of a range with merges without changing anything.
    pub fn rebuild_preview(
        &self,
        plan: &RebasePlan,
        steps: &[RebaseStep],
    ) -> Result<std::result::Result<TopologyPreview, Obstacle>> {
        let (rebuild, head) = match answer(self.prepare_topology(plan, steps))? {
            Ok(prepared) => prepared,
            Err(obstacle) => return Ok(Err(obstacle)),
        };
        let mut preview = TopologyPreview {
            rewritten: 0,
            published: 0,
            signed: 0,
            same_files: rebuild.view.tree_id(&plan.head)? == rebuild.view.tree_id(&head)?,
        };
        for commit in rebuild.rewritten() {
            let known = plan.commits.iter().find(|known| known.id == commit.id);
            preview.rewritten += 1;
            preview.published += usize::from(known.is_some_and(|known| known.published));
            preview.signed += usize::from(commit.is_signed());
        }
        Ok(Ok(preview))
    }

    /// The part of `rebase_planned` for a range with merges. Either all of it is done or nothing.
    pub(crate) fn rebuild_planned(&self, plan: &RebasePlan, steps: &[RebaseStep]) -> Result<()> {
        let (rebuild, head) = self.prepare_topology(plan, steps)?;
        let expected = plan.clone();
        self.adopt(
            ("rebase.interactive", &plan.base.id),
            &rebuild.view,
            (&plan.head, &head),
            move |repo| repo.recheck_rebase(&expected),
        )
    }

    fn prepare_topology(&self, plan: &RebasePlan, steps: &[RebaseStep]) -> Built<(Rebuild, Oid)> {
        if steps.len() != plan.commits.len() {
            return Err(GitError::invalid("the steps do not cover every commit once")
                .with_hint("List every commit, and mark the ones to remove as dropped.")
                .into());
        }
        if let Some(row) = misplaced(&plan.commits, steps) {
            let id = &steps[row].commit;
            return Err(GitError::invalid(format!(
                "{} cannot be moved or combined across a merge or a branching",
                id.get(..10).unwrap_or(id)
            ))
            .with_hint("Merges stay where they are; rearrange the commits between them.")
            .into());
        }
        let ids: Vec<Oid> = plan.commits.iter().map(|commit| commit.id.clone()).collect();
        let mut seen: Vec<&Oid> = steps.iter().map(|step| &step.commit).collect();
        seen.sort();
        seen.dedup();
        if seen.len() != ids.len() {
            return Err(GitError::invalid("a commit appears twice").into());
        }
        let mut rebuild = Rebuild::new(self, &ids)?;
        let stretches = stretches(&plan.commits);
        let mut done = vec![false; ids.len()];
        for (row, commit) in plan.commits.iter().enumerate() {
            let stretch = stretches[row];
            if std::mem::replace(&mut done[stretch], true) {
                continue;
            }
            if commit.is_merge() {
                rebuild.carry(&commit.id)?;
                continue;
            }
            let rows: Vec<usize> = (row..ids.len())
                .filter(|row| stretches[*row] == stretch)
                .collect();
            let own: Vec<RebaseStep> = rows.iter().map(|row| steps[*row].clone()).collect();
            let end = rebuild_stretch(&mut rebuild, plan, commit, &own)?;
            // Whatever comes after the stretch builds on its new end, whichever commit that is
            if let Some(last) = rows.last() {
                rebuild.becomes(&ids[*last], end);
            }
        }
        let head = rebuild
            .now(&plan.head)
            .ok_or_else(|| GitError::invalid("nothing would be left"))?;
        Ok((rebuild, head))
    }
}

/// Writes the new commits of one stretch and returns the last one. `first` was its first commit.
fn rebuild_stretch(
    rebuild: &mut Rebuild,
    plan: &RebasePlan,
    first: &RebaseCommit,
    steps: &[RebaseStep],
) -> Built<Option<Oid>> {
    let message = |id: &str| {
        let commit = plan.commits.iter().find(|commit| commit.id == id);
        commit.map_or("", |commit| commit.message.as_str())
    };
    let mut end = first.parents.first().and_then(|parent| rebuild.now(parent));
    for group in combine(steps, &mut |id| Ok(message(id).to_owned()))? {
        let lead = &group.commits[0];
        let onto = rebuild.tree(end.as_ref())?;
        let mut tree = onto.clone();
        let mut empty = true;
        for id in &group.commits {
            tree = rebuild.repeat(id, &tree)?;
            let commit = rebuild.commit(id)?.clone();
            empty &= commit.tree == rebuild.tree(commit.parents.first())?;
        }
        if tree == onto && !empty {
            return Err(Obstacle::Emptied(rebuild.view.title(lead)?).into());
        }
        let text = group.message.as_deref();
        let text = text.filter(|text| text.trim_end() != message(lead));
        let parents: Vec<Oid> = end.into_iter().collect();
        let new = rebuild.write(lead, &tree, &parents, text, true)?;
        for id in &group.commits {
            rebuild.becomes(id, Some(new.clone()));
        }
        end = Some(new);
    }
    for step in steps.iter().filter(|step| step.action == RebaseAction::Drop) {
        rebuild.becomes(&step.commit, None);
    }
    Ok(end)
}

#[cfg(test)]
mod tests;
