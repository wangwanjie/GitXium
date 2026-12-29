//! A merge of files in a window of its own: where the versions come from, the result, and where it goes.

use std::{path::PathBuf, sync::Arc};

use gitxium_core::{
    GitError, Repository, Result,
    conflict::Resolution,
    edit::EditableFile,
    merge::{
        Choice, HunkState, Kind, Plan,
        files::{self, Inputs, Opened, Saved, Slot, Target, Unfit},
    },
};
use gpui_kit::{
    App,
    component::{ActiveTheme as _, input::Rope},
};

use super::result_text::{Beginning, HasResult, ResultText};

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
    pub begun: Option<Rope>,
    /// The encoding of files that are not recognized.
    pub encoding: Option<String>,
}

/// What was read, ready to be shown.
pub struct Prepared {
    pub opened: Opened,
    /// Where the goal wants the result, as it was before anybody could see the versions.
    pub slot: Option<Slot>,
    start: Option<(Beginning, Option<Beginning>)>,
}

impl Request {
    /// Reads and compares the files, so it belongs in the background.
    pub fn prepare(&self) -> Result<Prepared> {
        let slot = match &self.goal {
            Goal::File(path) => Some(Slot::at(path)?),
            _ => None,
        };
        let opened = files::open(&self.inputs, self.encoding.as_deref())?;
        let start = opened.plan.as_ref().ok().map(|plan| {
            let beginning = Beginning::new(plan.clone());
            let begun = self.begun.clone().map(|text| beginning.resume(text));
            (beginning, begun)
        });
        Ok(Prepared { opened, slot, start })
    }

    /// A conflict as it is by now; its versions are no files that could be read again. Asks Git, so it belongs in the
    /// background as well.
    pub fn renew(&mut self) -> Result<()> {
        if let Goal::Conflict { repo, path, version } = &mut self.goal {
            (self.inputs, *version) = repo.conflict_inputs(path)?;
            self.titles.clone_from(&self.inputs.labels);
        }
        Ok(())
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
    /// What may be written over in each place: the file as it was when last read or written from here.
    known: Vec<(Place, Target)>,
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
        let Prepared { opened, slot, start } = prepared;
        let (plan, (beginning, begun)) = match (&opened.plan, start) {
            (Ok(plan), Some(start)) => (plan.clone(), start),
            (Err(reason), _) => {
                let reason = *reason;
                return Err((Arc::new(opened), reason));
            }
            (Ok(_), None) => return Err((Arc::new(opened), Unfit::NoText)),
        };
        let mut result = ResultText::new(beginning, begun, tint).named(name);
        result.touched = is_begun;
        let sides = [
            (Place::Left, opened.left.target()),
            (Place::Right, opened.right.target()),
        ];
        let sides = sides
            .into_iter()
            .filter_map(|(place, target)| Some((place, target?)));
        let goal = slot
            .zip(leading_format(&opened))
            .map(|(slot, format)| (Place::Goal, slot.target(format)));
        Ok(Self {
            known: sides.chain(goal).collect(),
            sections: differing(&plan),
            opened,
            result,
            last_place: None,
        })
    }

    pub fn plan(&self) -> &Arc<Plan> {
        self.result.plan()
    }

    fn known(&self, place: &Place) -> Option<&Target> {
        let mut known = self.known.iter();
        known.find(|(known, _)| known == place).map(|(_, target)| target)
    }

    /// Both sides as they were last read or written, where they are files that stay.
    pub fn side_targets(&self) -> Vec<Target> {
        let sides = [Place::Left, Place::Right];
        sides
            .iter()
            .filter_map(|place| self.known(place).cloned())
            .collect()
    }

    /// Whether a result can be saved over a side: only over a file that stays.
    pub fn has_target(&self, place: &Place) -> bool {
        self.known(place).is_some()
    }

    /// Whether there is nothing left to ask. `None` when only the user can tell, as the differences were lost in the
    /// text.
    pub fn is_decided(&self) -> Option<bool> {
        match self.result.draft().undecided() {
            Some(open) => Some(open == 0),
            None => (!self.plan().has_conflicts()).then_some(true),
        }
    }

    /// The work of saving, to be done in the background. `replace` agrees to whatever is in the file by now.
    pub fn saving(&self, place: &Place, goal: &Goal, replace: bool) -> Option<Writing> {
        let known = self.known(place).cloned();
        Some(match (place, known, goal) {
            (_, Some(target), _) if replace => Writing::Named(target.path, target.format),
            (_, Some(target), _) => Writing::Known(target),
            (Place::Path(path), ..) => Writing::Named(path.clone(), leading_format(&self.opened)?.clone()),
            (Place::Goal, _, Goal::Conflict { repo, path, version }) => Writing::Conflict {
                repo: repo.clone(),
                path: path.clone(),
                version: version.clone(),
                format: leading_format(&self.opened)?.clone(),
            },
            _ => return None,
        })
    }

    /// `revision` is what was saved; whatever was typed since remains to be saved.
    pub fn saved(&mut self, place: Place, saved: Option<&Saved>, revision: u64) {
        if let Some(Saved { target, .. }) = saved {
            // Several places may be the same file
            for (_, known) in self
                .known
                .iter_mut()
                .filter(|(_, known)| known.path == target.path)
            {
                known.format.version.clone_from(&target.format.version);
            }
            if self.known(&place).is_none() {
                self.known.push((place.clone(), target.clone()));
            }
        }
        self.result.touched = self.result.revision != revision;
        self.last_place = Some(place);
    }
}

/// The left side is the file that the result continues.
fn leading_format(opened: &Opened) -> Option<&EditableFile> {
    let leading = if opened.left.size.is_some() {
        &opened.left
    } else {
        &opened.right
    };
    leading.format.as_ref()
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
    Named(PathBuf, EditableFile),
    Conflict {
        repo: Repository,
        path: String,
        version: String,
        format: EditableFile,
    },
}

impl Writing {
    /// Returns what is on disk now, where this was not up to Git, and whether it can be undone.
    pub fn run(self, text: &str) -> Result<(Option<Saved>, bool)> {
        let target = match self {
            Self::Known(target) => target,
            Self::Named(path, format) => Slot::at(&path)?.target(&format),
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
