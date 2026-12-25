//! A merge of files in a window of its own: where the versions come from, the result, and where it goes.

use std::{path::PathBuf, sync::Arc};

use gitxium_core::{
    GitError, Repository, Result,
    conflict::Resolution,
    merge::{
        Choice, Draft, HunkState, Kind, Plan,
        files::{self, Inputs, Opened, Saved, Target, Unfit},
    },
};
use gpui_kit::{App, SharedString, component::ActiveTheme as _};

use super::result_text::{HasResult, ResultText};

/// What becomes of the result.
#[derive(Clone)]
pub enum Goal {
    /// The user chooses between both files and a new one.
    Choose,
    /// This file gets it, and the window has done its work.
    File(PathBuf),
    /// It resolves a conflict that still is as `version`; see `Repository::conflict_version`.
    Conflict {
        repo: Repository,
        path: String,
        version: String,
    },
}

/// Everything a merge window needs to begin.
#[derive(Clone)]
pub struct Request {
    pub inputs: Inputs,
    /// Shown above the two sides.
    pub titles: [String; 2],
    /// The file name, for the title and the syntax colors.
    pub name: String,
    pub goal: Goal,
    /// A result that was begun elsewhere and is not saved.
    pub begun: Option<String>,
    /// The encoding of files that are not recognized.
    pub encoding: Option<String>,
}

/// What was read, ready to be shown.
pub struct Prepared {
    pub opened: Opened,
    start: Option<(Draft, SharedString)>,
}

impl Request {
    /// Reads and compares the files, so it belongs in the background.
    pub fn prepare(&self) -> Result<Prepared> {
        let opened = files::open(&self.inputs, self.encoding.as_deref())?;
        let start = opened.plan.as_ref().ok().map(|plan| match &self.begun {
            Some(text) => (Draft::resume(plan.clone(), text), text.clone().into()),
            None => {
                let (draft, text) = Draft::new(plan.clone());
                (draft, text.into())
            }
        });
        Ok(Prepared { opened, start })
    }
}

/// Where a result is to be saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Left,
    Right,
    /// A file the user named.
    Path(PathBuf),
    /// Where the goal says.
    Goal,
}

/// The work of a merge window. Exists once the files are read.
pub struct MergeDraft {
    pub opened: Opened,
    pub result: ResultText,
    /// The sections that differ, in order.
    pub sections: Arc<[usize]>,
    /// Both sides on disk, as they were when last read or written from here.
    targets: [Option<Target>; 2],
    pub last_place: Option<Place>,
}

impl HasResult for MergeDraft {
    fn result_text(&mut self) -> &mut ResultText {
        &mut self.result
    }
}

/// The color of what a section became. Left and right look like the sides they came from.
pub fn tint(state: HunkState, cx: &App) -> Option<gpui_kit::Hsla> {
    let theme = cx.theme();
    Some(match state {
        HunkState::Undecided => theme.warning.opacity(0.16),
        HunkState::Chosen(Choice::Left) => theme.chart_1.opacity(0.12),
        HunkState::Chosen(Choice::Right) => theme.chart_2.opacity(0.12),
        HunkState::Chosen(_) => theme.success.opacity(0.12),
        HunkState::Edited => theme.muted.opacity(0.7),
    })
}

impl MergeDraft {
    /// The reason instead when these files cannot be merged line by line.
    pub fn new(
        prepared: Prepared,
        name: &str,
        is_begun: bool,
    ) -> std::result::Result<Self, (Arc<Opened>, Unfit)> {
        let Prepared { opened, start } = prepared;
        let (plan, (draft, text)) = match (&opened.plan, start) {
            (Ok(plan), Some(start)) => (plan.clone(), start),
            (Err(reason), _) => {
                let reason = *reason;
                return Err((Arc::new(opened), reason));
            }
            (Ok(_), None) => return Err((Arc::new(opened), Unfit::NoText)),
        };
        let mut result = ResultText::new(draft, text, tint).named(name);
        result.touched = is_begun;
        Ok(Self {
            targets: [opened.left.target(), opened.right.target()],
            sections: differing(&plan),
            opened,
            result,
            last_place: None,
        })
    }

    pub fn plan(&self) -> &Arc<Plan> {
        self.result.plan()
    }

    /// Whether a side is a file that can be written.
    pub fn has_target(&self, place: &Place) -> bool {
        match place {
            Place::Left => self.targets[0].is_some(),
            Place::Right => self.targets[1].is_some(),
            Place::Path(_) | Place::Goal => true,
        }
    }

    /// Nothing is open any more.
    pub fn is_decided(&self) -> bool {
        self.result.draft().undecided() == 0
    }

    /// The work of saving `text`, to be done in the background. `replace` agrees to whatever is in the file by now.
    pub fn saving(&self, place: &Place, goal: &Goal, replace: bool) -> Option<Writing> {
        // The left side is the file that the result continues
        let leading = if self.opened.left.size.is_some() {
            &self.opened.left
        } else {
            &self.opened.right
        };
        let format = leading.format.clone()?;
        let known = match place {
            Place::Left => self.targets[0].clone(),
            Place::Right => self.targets[1].clone(),
            _ => None,
        };
        Some(match (place, known, goal) {
            (Place::Left | Place::Right, None, _) => return None,
            (_, Some(target), _) if replace => Writing::Named(target.path, target.format),
            (_, Some(target), _) => Writing::Known(target),
            (Place::Path(path), ..) | (_, _, Goal::File(path)) => Writing::Named(path.clone(), format),
            (_, _, Goal::Conflict { repo, path, version }) => Writing::Conflict {
                repo: repo.clone(),
                path: path.clone(),
                version: version.clone(),
                format,
            },
            (_, _, Goal::Choose) => return None,
        })
    }

    /// `revision` is what was saved; whatever was typed since remains to be saved.
    pub fn saved(&mut self, place: Place, saved: Option<&Saved>, revision: u64) {
        let known = match place {
            Place::Left => Some(&mut self.targets[0]),
            Place::Right => Some(&mut self.targets[1]),
            _ => None,
        };
        if let (Some(known), Some(saved)) = (known, saved) {
            *known = Some(saved.target.clone());
        }
        self.result.touched = self.result.revision != revision;
        self.last_place = Some(place);
    }
}

fn differing(plan: &Plan) -> Arc<[usize]> {
    let sections = plan.sections().iter().enumerate();
    sections
        .filter(|(_, section)| section.kind != Kind::Same)
        .map(|(ix, _)| ix)
        .collect()
}

/// A result on its way to the disk.
pub enum Writing {
    /// Only over the version that was read.
    Known(Target),
    /// Over whatever is there.
    Named(PathBuf, gitxium_core::edit::EditableFile),
    Conflict {
        repo: Repository,
        path: String,
        version: String,
        format: gitxium_core::edit::EditableFile,
    },
}

impl Writing {
    /// Returns what is on disk now, where this was not up to Git, and whether it can be undone.
    pub fn run(self, text: &str) -> Result<(Option<Saved>, bool)> {
        let target = match self {
            Self::Known(target) => target,
            Self::Named(path, format) => Target::at(&path, &format)?,
            Self::Conflict {
                repo,
                path,
                version,
                format,
            } => {
                // Git keeps such files in UTF-8 only
                let text = String::from_utf8(format.bytes(text)?)
                    .map_err(|_| GitError::invalid(format!("the result of {path} is not UTF-8 text")))?;
                let resolution = Resolution::Content(text);
                repo.resolve_conflict_if(&path, &resolution, Some(&version))?;
                return Ok((None, true));
            }
        };
        let saved = files::save(&target, text)?;
        let undoable = saved.undoable;
        Ok((Some(saved), undoable))
    }
}
