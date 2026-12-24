//! The unsaved arrangement of commits in the "organize history" dialog. Nothing here touches the repository.

use std::sync::Arc;

use gitxium_core::{
    integrate::{Combined, RebaseAction, RebaseStep, combine},
    rewrite::RebaseCommit,
    topology::misplaced,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftStep {
    /// Position in the original list.
    pub commit: usize,
    pub action: RebaseAction,
    /// A message the user wrote. For the lead of a group, or for the last squashed commit in it.
    pub message: Option<String>,
}

/// Why the draft cannot be carried out as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftProblem {
    Unchanged,
    /// The commit in this row is to be combined, but nothing kept comes before it.
    NothingBefore(usize),
    /// The commit in this row was moved or combined across a merge or a branching.
    Misplaced(usize),
    EmptyMessage,
}

/// Which step an uninterrupted stretch of typing belongs to, so that it is undone as a whole.
type Typing = Option<usize>;

pub struct RebaseDraft {
    commits: Arc<[RebaseCommit]>,
    /// Oldest first.
    steps: Vec<DraftStep>,
    past: Vec<Vec<DraftStep>>,
    future: Vec<Vec<DraftStep>>,
    typing: Typing,
}

impl RebaseDraft {
    pub fn new(commits: Vec<RebaseCommit>) -> Self {
        let mut this = Self {
            commits: commits.into(),
            steps: Vec::new(),
            past: Vec::new(),
            future: Vec::new(),
            typing: None,
        };
        this.steps = this.original();
        this
    }

    fn original(&self) -> Vec<DraftStep> {
        (0..self.commits.len())
            .map(|commit| DraftStep {
                commit,
                action: RebaseAction::Pick,
                message: None,
            })
            .collect()
    }

    pub fn steps(&self) -> &[DraftStep] {
        &self.steps
    }

    pub fn commit(&self, row: usize) -> Option<&RebaseCommit> {
        self.commits.get(self.steps.get(row)?.commit)
    }

    /// A merge stays where and what it is.
    pub fn is_merge(&self, row: usize) -> bool {
        self.commit(row).is_some_and(RebaseCommit::is_merge)
    }

    /// How many signed commits get a new version, when nothing before the first change is touched.
    pub fn signed(&self) -> usize {
        let first = self
            .steps
            .iter()
            .enumerate()
            .position(|(row, step)| step.commit != row || step.action != RebaseAction::Pick);
        let changed = &self.commits[first.unwrap_or(self.commits.len())..];
        changed.iter().filter(|commit| commit.signed).count()
    }

    pub fn is_changed(&self) -> bool {
        self.steps
            .iter()
            .enumerate()
            .any(|(row, step)| step.commit != row || step.action != RebaseAction::Pick)
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some(steps) = self.past.pop() {
            self.future.push(std::mem::replace(&mut self.steps, steps));
            self.typing = None;
        }
    }

    pub fn redo(&mut self) {
        if let Some(steps) = self.future.pop() {
            self.past.push(std::mem::replace(&mut self.steps, steps));
            self.typing = None;
        }
    }

    /// Back to the original order; can itself be undone.
    pub fn reset(&mut self) {
        self.change(self.original());
    }

    /// Moves a commit; the others keep their order.
    pub fn move_step(&mut self, from: usize, to: usize) {
        if from == to || from >= self.steps.len() || to >= self.steps.len() || self.is_merge(from) {
            return;
        }
        let mut steps = self.steps.clone();
        let step = steps.remove(from);
        steps.insert(to, step);
        self.change(steps);
    }

    pub fn set_action(&mut self, row: usize, action: RebaseAction) {
        if self.is_merge(row) {
            return;
        }
        let mut steps = self.steps.clone();
        let Some(step) = steps.get_mut(row).filter(|step| step.action != action) else {
            return;
        };
        step.action = action;
        step.message = None;
        self.change(steps);
    }

    fn change(&mut self, mut steps: Vec<DraftStep>) {
        // A message written for a combination no longer fits once other commits belong to it
        let before: Vec<(usize, Vec<usize>)> = combined_before(&self.steps);
        let after = combined_before(&steps);
        for step in &mut steps {
            let find = |list: &[(usize, Vec<usize>)]| {
                list.iter()
                    .find(|(commit, _)| *commit == step.commit)
                    .map(|(_, others)| others.clone())
            };
            if step.action == RebaseAction::Squash && find(&before) != find(&after) {
                step.message = None;
            }
        }
        if steps == self.steps {
            return;
        }
        self.past.push(std::mem::replace(&mut self.steps, steps));
        self.future.clear();
        self.typing = None;
    }

    /// Sets the message of the resulting commit that the row belongs to.
    pub fn set_message(&mut self, row: usize, text: &str) {
        if self.message(row).as_deref() == Some(text) {
            return;
        }
        let Some(target) = self.message_row(row).filter(|row| !self.is_merge(*row)) else {
            return;
        };
        let mut steps = self.steps.clone();
        let original = self.commit(target).map(|commit| commit.message.clone());
        let step = &mut steps[target];
        if step.action == RebaseAction::Squash {
            step.message = Some(text.to_owned());
        } else if original.as_deref() == Some(text) {
            step.action = RebaseAction::Pick;
            step.message = None;
        } else {
            step.action = RebaseAction::Reword;
            step.message = Some(text.to_owned());
        }
        if self.typing == Some(target) {
            self.steps = steps;
            self.future.clear();
        } else {
            self.past.push(std::mem::replace(&mut self.steps, steps));
            self.future.clear();
            self.typing = Some(target);
        }
    }

    /// The rows that end up in the same commit as this one; empty when it is dropped.
    fn group(&self, row: usize) -> Vec<usize> {
        let mut group: Vec<usize> = Vec::new();
        for (ix, step) in self.steps.iter().enumerate() {
            match step.action {
                RebaseAction::Drop => continue,
                RebaseAction::Squash | RebaseAction::Fixup if !group.is_empty() => {}
                _ if group.contains(&row) => break,
                _ => group.clear(),
            }
            group.push(ix);
        }
        if group.contains(&row) { group } else { Vec::new() }
    }

    /// The step that carries the message of the resulting commit.
    fn message_row(&self, row: usize) -> Option<usize> {
        let group = self.group(row);
        group
            .iter()
            .rev()
            .find(|ix| self.steps[**ix].action == RebaseAction::Squash)
            .or(group.first())
            .copied()
    }

    /// The message of the resulting commit that the row belongs to; `None` when it is dropped.
    pub fn message(&self, row: usize) -> Option<String> {
        let target = &self.steps[self.message_row(row)?];
        // An emptied message stays empty here instead of falling back to the generated one
        if let Some(text) = &target.message {
            return Some(text.clone());
        }
        let ix = self.result_ix(row)?;
        self.result().into_iter().nth(ix).map(|(message, _)| message)
    }

    /// Position of the row's commit among the results.
    pub fn result_ix(&self, row: usize) -> Option<usize> {
        let group = self.group(row);
        let lead = *group.first()?;
        let leads = |ix: &usize| {
            let step = &self.steps[*ix];
            step.action != RebaseAction::Drop && self.group(*ix).first() == Some(ix)
        };
        // Squashed rows never lead, so counting the picked ones before is enough
        Some(
            (0..lead)
                .filter(|ix| match self.steps[*ix].action {
                    RebaseAction::Pick | RebaseAction::Reword => true,
                    RebaseAction::Drop => false,
                    RebaseAction::Squash | RebaseAction::Fixup => leads(ix),
                })
                .count(),
        )
    }

    /// The commits this draft produces, as message and number of combined commits, oldest first.
    pub fn result(&self) -> Vec<(String, usize)> {
        let message = |id: &str| {
            self.commits
                .iter()
                .find(|commit| commit.id == id)
                .map_or_else(String::new, |commit| commit.message.clone())
        };
        let groups: Vec<Combined> = combine(&self.plan(), &mut |id| Ok(message(id))).unwrap_or_default();
        groups
            .into_iter()
            .map(|group| {
                let text = group.message.unwrap_or_else(|| message(&group.commits[0]));
                (text, group.commits.len())
            })
            .collect()
    }

    pub fn dropped(&self) -> usize {
        self.steps
            .iter()
            .filter(|step| step.action == RebaseAction::Drop)
            .count()
    }

    pub fn problem(&self) -> Option<DraftProblem> {
        if !self.is_changed() {
            return Some(DraftProblem::Unchanged);
        }
        let first = self
            .steps
            .iter()
            .position(|step| step.action != RebaseAction::Drop);
        if let Some(row) = first
            && matches!(self.steps[row].action, RebaseAction::Squash | RebaseAction::Fixup)
        {
            return Some(DraftProblem::NothingBefore(row));
        }
        if let Some(row) = misplaced(&self.commits, &self.plan()) {
            return Some(DraftProblem::Misplaced(row));
        }
        self.steps
            .iter()
            .any(|step| step.message.as_ref().is_some_and(|text| text.trim().is_empty()))
            .then_some(DraftProblem::EmptyMessage)
    }

    /// The steps as the core expects them.
    pub fn plan(&self) -> Vec<RebaseStep> {
        self.steps
            .iter()
            .map(|step| RebaseStep {
                action: step.action,
                commit: self.commits[step.commit].id.clone(),
                message: step.message.clone(),
            })
            .collect()
    }
}

/// For every squashed commit, the ones before it in the same group.
fn combined_before(steps: &[DraftStep]) -> Vec<(usize, Vec<usize>)> {
    let mut found = Vec::new();
    let mut group: Vec<usize> = Vec::new();
    for step in steps {
        match step.action {
            RebaseAction::Drop => continue,
            RebaseAction::Pick | RebaseAction::Reword => group.clear(),
            RebaseAction::Squash => found.push((step.commit, group.clone())),
            RebaseAction::Fixup => {}
        }
        group.push(step.commit);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitxium_core::integrate::RebaseAction::*;

    fn draft() -> RebaseDraft {
        RebaseDraft::new(
            ["a", "b", "c", "d", "e"]
                .map(|name| RebaseCommit {
                    id: name.into(),
                    message: name.into(),
                    parents: vec![],
                    published: false,
                    signed: false,
                })
                .into(),
        )
    }

    fn results(draft: &RebaseDraft) -> Vec<String> {
        draft.result().into_iter().map(|(message, _)| message).collect()
    }

    #[test]
    fn moves_combines_and_undoes() {
        let mut draft = draft();
        assert_eq!(draft.problem(), Some(DraftProblem::Unchanged));
        draft.move_step(4, 1);
        draft.set_action(1, Squash);
        draft.set_action(2, Fixup);
        draft.set_action(3, Drop);
        // a, squash e, fixup b, drop c, d
        assert_eq!(results(&draft), ["a\n\ne", "d"]);
        assert_eq!(draft.problem(), None);
        assert_eq!(
            (draft.result_ix(2), draft.result_ix(3), draft.result_ix(4)),
            (Some(0), None, Some(1))
        );
        assert_eq!(draft.message(3), None);
        draft.set_message(0, "A and E");
        draft.set_message(0, "A and E together");
        assert_eq!(results(&draft), ["A and E together", "d"]);
        draft.undo();
        assert_eq!(results(&draft), ["a\n\ne", "d"], "typing is undone as a whole");
        draft.redo();
        assert_eq!(draft.message(2).as_deref(), Some("A and E together"));
        draft.reset();
        assert!(!draft.is_changed());
        draft.undo();
        assert_eq!(results(&draft), ["A and E together", "d"]);
        while draft.can_undo() {
            draft.undo();
        }
        assert!(!draft.is_changed());
    }

    #[test]
    fn a_combined_message_does_not_outlive_its_combination() {
        let mut draft = draft();
        draft.set_action(1, Squash);
        draft.set_message(1, "both");
        // An unrelated move keeps it
        draft.move_step(4, 3);
        assert_eq!(draft.message(0).as_deref(), Some("both"));
        draft.move_step(1, 2);
        assert_eq!(draft.message(2).as_deref(), Some("c\n\nb"));
    }

    #[test]
    fn rewording_back_is_no_change() {
        let mut draft = draft();
        draft.set_message(2, "better");
        assert_eq!(draft.steps()[2].action, Reword);
        draft.set_message(2, "");
        assert_eq!(draft.problem(), Some(DraftProblem::EmptyMessage));
        assert_eq!(draft.message(2).as_deref(), Some(""));
        draft.set_message(2, "c");
        assert_eq!(draft.problem(), Some(DraftProblem::Unchanged));
    }

    #[test]
    fn a_merge_stays_and_nothing_crosses_it() {
        let commit = |id: &str, parents: &[&str]| RebaseCommit {
            id: id.into(),
            message: id.into(),
            parents: parents.iter().map(|id| (*id).to_owned()).collect(),
            published: false,
            signed: id == "e",
        };
        let commits = vec![
            commit("a", &["base"]),
            commit("b", &["a"]),
            commit("side", &["base"]),
            commit("m", &["b", "side"]),
            commit("d", &["m"]),
            commit("e", &["d"]),
        ];
        let mut draft = RebaseDraft::new(commits);
        draft.set_action(3, Drop);
        draft.move_step(3, 4);
        draft.set_message(3, "other");
        assert!(!draft.is_changed());
        assert_eq!(draft.signed(), 0);
        draft.set_action(5, Fixup);
        assert_eq!((draft.problem(), draft.signed()), (None, 1));
        draft.set_action(4, Squash);
        assert_eq!(draft.problem(), Some(DraftProblem::Misplaced(4)));
        draft.reset();
        draft.move_step(0, 1);
        assert_eq!(draft.problem(), None);
        draft.move_step(1, 2);
        assert_eq!(draft.problem(), Some(DraftProblem::Misplaced(1)));
    }

    #[test]
    fn the_first_kept_commit_cannot_be_combined() {
        let mut draft = draft();
        draft.set_action(0, Drop);
        draft.set_action(1, Fixup);
        assert_eq!(draft.problem(), Some(DraftProblem::NothingBefore(1)));
        draft.move_step(1, 2);
        assert_eq!(draft.problem(), None);
        assert_eq!(draft.dropped(), 1);
    }
}
