//! Changes that need nothing special from `ops`: each one says itself what it does, what it depends on and how it is
//! carried out. They take the same path as every other operation, with previews, plans, policy and confirmation.

use std::{fmt::Debug, path::PathBuf, sync::Arc};

use gitxium_core::{
    Repository, Result, fingerprint::Watch, impact::Change, model::Risk, remote::Progress, runner::Cancel,
};
use serde_json::Value;

use crate::ops::{Bound, Operation, Preview};

/// Which branches a change moves, for `--protect-branch`.
#[derive(Debug, Clone, Default)]
pub struct Moves {
    pub current: bool,
    pub names: Vec<String>,
}

impl Moves {
    pub fn current() -> Self {
        Self {
            current: true,
            names: vec![],
        }
    }

    pub fn names(names: impl IntoIterator<Item = String>) -> Self {
        Self {
            current: false,
            names: names.into_iter().collect(),
        }
    }
}

/// One change. The debug output is part of the plan, so it must show everything that decides what happens.
pub trait Step: Debug + Send + Sync {
    /// Stable identifier, the same as in the journal where core records it.
    fn action(&self) -> &'static str;

    fn target(&self) -> String;

    fn risk(&self) -> Risk;

    /// How far it reaches, when that is not only this repository.
    fn scope(&self) -> Option<String> {
        None
    }

    /// The local state that decides what this does.
    fn watched(&self) -> Vec<Watch>;

    /// Whether `undo` brings everything back.
    fn undoable(&self) -> bool {
        self.risk() != Risk::Danger
    }

    /// Whether it changes something other people see.
    fn writes_remote(&self) -> bool {
        false
    }

    fn moves(&self) -> Moves {
        Moves::default()
    }

    /// Folders outside the worktree that are written to.
    fn folders(&self) -> Vec<PathBuf> {
        vec![]
    }

    /// The same change as core describes it, for those that take something away. `run` then gets the effect that was
    /// looked at in `Bound`.
    fn change(&self) -> Option<Change> {
        None
    }

    fn validate(&self) -> Result<()> {
        Ok(())
    }

    /// Fills in the summary, files, commits and notes. Changes nothing.
    fn preview(&self, repo: &Repository, cancel: &Cancel, preview: &mut Preview) -> Result<()>;

    /// Carries it out. The fields of the object returned are added to the reply; `Value::Null` adds none.
    fn run(
        &self,
        repo: &Repository,
        bound: &Bound,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value>;

    fn next_step(&self) -> Option<&'static str> {
        None
    }
}

impl<T: Step + 'static> From<T> for Operation {
    fn from(step: T) -> Self {
        Self::Step(Arc::new(step))
    }
}
