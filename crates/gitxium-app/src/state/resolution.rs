//! The result of a conflicted file while it is being worked out, and what happens to the file meanwhile.

use std::{ops::Range, sync::Arc};

use gitxium_core::{
    conflict::{ConflictDetails, ConflictKind, ConflictSides, OnDisk, changed_words},
    merge::{Choice, HunkState, Plan},
    model::{ConflictFile, ConflictPart},
};
use gpui_kit::{
    App, Context, Entity, SharedString, Window,
    component::{
        ActiveTheme as _,
        input::{EditorState, Rope},
    },
};

use super::result_text::{Beginning, HasResult, ResultText};

/// Another version of the file on disk than the one the result was started from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outside {
    pub on_disk: OnDisk,
    version: String,
}

pub struct ConflictDraft {
    pub details: Arc<ConflictDetails>,
    pub sides: Arc<ShownSides>,
    pub result: ResultText,
    /// Someone else changed the file. Nothing is written until the result followed it or, when there is work here that
    /// would be lost, the user has decided about it.
    pub outside: Option<Outside>,
    /// The version of the file that saving may replace.
    version: String,
    /// An unsaved result for an earlier conflict in the same file.
    pub earlier: Option<SharedString>,
}

impl HasResult for ConflictDraft {
    fn result_text(&mut self) -> &mut ResultText {
        &mut self.result
    }
}

impl ConflictDraft {
    /// Prepares the text. Reads the whole file, so it belongs in the background.
    pub fn prepare(details: ConflictDetails, sides: ConflictSides) -> Prepared {
        let plan = if is_textual(&details) {
            Plan::of_conflict(&details.file)
        } else {
            Plan::default()
        };
        Prepared {
            sides: Arc::new(ShownSides::new(&details.file, sides)),
            details: Arc::new(details),
            beginning: Beginning::new(Arc::new(plan)),
        }
    }

    pub fn new(prepared: Prepared, earlier: Option<SharedString>) -> Self {
        let Prepared {
            details,
            sides,
            beginning,
        } = prepared;
        // Only what is still open stands out
        let tint =
            |state, cx: &App| (state == HunkState::Undecided).then(|| cx.theme().warning.opacity(0.12));
        let mut this = Self {
            version: details.version.clone(),
            outside: None,
            details,
            sides,
            result: ResultText::new(beginning, None, tint),
            earlier,
        };
        this.look_outside(true);
        this
    }

    /// Whether this still is about the same three versions.
    pub fn is_about(&self, details: &ConflictDetails) -> bool {
        let same = |now: &ConflictDetails| (now.kind, now.base.clone(), now.ours.clone(), now.theirs.clone());
        // The names of the two sides are only for show: they change when a branch moves
        let mut file = details.file.clone();
        file.ours_label.clone_from(&self.details.file.ours_label);
        file.theirs_label.clone_from(&self.details.file.theirs_label);
        self.details.file == file
            && self.details.rename == details.rename
            && same(&self.details) == same(details)
    }

    /// Whether something would be lost without this.
    pub fn is_written(&self) -> bool {
        self.result.touched || self.earlier.is_some()
    }

    /// The conflict was read again. The result stays, but what happened to the file in the meantime is noted.
    pub fn refresh(&mut self, details: Arc<ConflictDetails>, cx: &mut Context<Self>) {
        if *self.details == *details {
            return;
        }
        self.details = details;
        self.look_outside(false);
        cx.notify();
    }

    fn look_outside(&mut self, first: bool) {
        let details = &self.details;
        // The other kinds offer the file on disk next to the two sides, so it is always in view
        let ignored = !is_textual(details)
            // A result that followed the file has to follow it back
            || details.on_disk == OnDisk::AsGitLeftIt && (self.result.touched || !self.result.followed)
            || !first && details.version == self.version;
        self.outside = (!ignored).then(|| Outside {
            on_disk: details.on_disk.clone(),
            version: details.version.clone(),
        });
        if self.outside.is_none() {
            self.version = details.version.clone();
        }
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// Goes on with the result here; saving will replace the file on disk.
    pub fn keep_mine(&mut self, cx: &mut Context<Self>) {
        if let Some(outside) = self.outside.take() {
            self.version = outside.version;
            cx.notify();
        }
    }

    /// Whether the result goes along with the file on disk without asking, because nothing was done here yet.
    pub fn follows(&self) -> bool {
        self.outside
            .as_ref()
            .is_some_and(|outside| match &outside.on_disk {
                OnDisk::Changed(Some(_)) => !self.result.touched,
                OnDisk::AsGitLeftIt => true,
                OnDisk::Changed(None) | OnDisk::Deleted => false,
            })
    }

    /// Shows what someone did to the file elsewhere, for example in an editor, ready to be marked as resolved.
    pub fn follow_outside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.follows() {
            return;
        }
        let text = match &self.outside {
            Some(Outside {
                on_disk: OnDisk::Changed(Some(text)),
                ..
            }) => Some(text.clone().into()),
            _ => None,
        };
        self.keep_mine(cx);
        if !self.result.touched {
            self.result.follow(text, window, cx);
        }
    }

    /// Takes over the text on disk. Undo brings back the result from before.
    pub fn take_outside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = match &self.outside {
            Some(Outside {
                on_disk: OnDisk::Changed(Some(text)),
                ..
            }) => text.clone(),
            _ => return,
        };
        self.keep_mine(cx);
        self.result.replace_all(text.into(), window, cx);
    }

    pub fn editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<EditorState> {
        self.result.editor(window, cx)
    }

    /// Keeps the text and drops the editor, which belongs to a window.
    pub fn leave_window(&mut self, cx: &mut Context<Self>) {
        self.result.leave_window(cx);
    }

    /// The result as it is now. Cheap; turning it into a string is not.
    pub fn result(&self, cx: &App) -> Rope {
        self.result.text(cx)
    }

    /// How many conflicts the file has.
    pub fn count(&self) -> usize {
        conflicts(&self.details.file).count()
    }

    /// `None` when the conflicts can no longer be told apart.
    pub fn undecided(&self) -> Option<usize> {
        self.result.draft().undecided()
    }

    pub fn state_of(&self, part: usize) -> Option<HunkState> {
        self.result.draft().state(part)
    }

    /// The part that holds the given conflict, counted from 0.
    pub fn part_of(&self, conflict: usize) -> Option<usize> {
        conflicts(&self.details.file).nth(conflict)
    }

    /// The conflict that a part holds, counted from 0.
    pub fn conflict_of(&self, part: usize) -> Option<usize> {
        conflicts(&self.details.file).position(|known| known == part)
    }

    /// Takes a side for one conflict. Choosing the same side again takes the choice back.
    pub fn choose(&mut self, part: usize, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        self.result.choose(part, choice, window, cx);
    }

    pub fn has_words(&self, part: usize) -> bool {
        self.result.plan().has_words(part)
    }

    /// How many open conflicts can be decided without a question of content.
    pub fn simple_count(&self) -> usize {
        self.result.draft().simple().count()
    }
}

/// Both versions with the words that differ from their common ancestor.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ShownSides {
    pub sides: ConflictSides,
    /// Byte ranges in our and their text.
    pub ours_words: Vec<Range<usize>>,
    pub theirs_words: Vec<Range<usize>>,
    /// Rows an editor shows for our and their text. Counted once, as the files may be long.
    pub row_counts: [usize; 2],
}

impl ShownSides {
    fn new(file: &ConflictFile, sides: ConflictSides) -> Self {
        let mark = |text: &str, places: &[Range<usize>], ours: bool| -> Vec<Range<usize>> {
            let mut starts = vec![0];
            starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
            let bases = conflicts(file).zip(places).filter_map(|(part, lines)| {
                let ConflictPart::Conflict {
                    ours: mine,
                    base: Some(base),
                    theirs,
                } = &file.parts[part]
                else {
                    return None;
                };
                let start = *starts.get(lines.start)?;
                Some((start, changed_words(base, if ours { mine } else { theirs })))
            });
            bases
                .flat_map(|(start, words)| {
                    words
                        .into_iter()
                        .map(move |word| start + word.start..start + word.end)
                })
                .filter(|word| word.end <= text.len())
                .collect()
        };
        let rows = |text: &str| text.split('\n').count();
        Self {
            row_counts: [rows(&sides.ours.text), rows(&sides.theirs.text)],
            ours_words: mark(&sides.ours.text, &sides.ours.conflicts, true),
            theirs_words: mark(&sides.theirs.text, &sides.theirs.conflicts, false),
            sides,
        }
    }
}

/// A result ready to be shown.
pub struct Prepared {
    pub details: Arc<ConflictDetails>,
    sides: Arc<ShownSides>,
    beginning: Beginning,
}

fn conflicts(file: &ConflictFile) -> impl Iterator<Item = usize> + '_ {
    file.parts
        .iter()
        .enumerate()
        .filter(|(_, part)| matches!(part, ConflictPart::Conflict { .. }))
        .map(|(ix, _)| ix)
}

/// Whether the file can be merged section by section.
pub fn is_textual(details: &ConflictDetails) -> bool {
    details.kind == ConflictKind::Text && details.ours.is_some() && details.theirs.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conflict(ours: &str, base: Option<&str>, theirs: &str) -> ConflictPart {
        ConflictPart::Conflict {
            ours: ours.into(),
            base: base.map(str::to_owned),
            theirs: theirs.into(),
        }
    }

    fn file(parts: Vec<ConflictPart>) -> ConflictFile {
        ConflictFile {
            path: "a.txt".into(),
            binary: false,
            ours_label: "main".into(),
            theirs_label: "topic".into(),
            ours_deleted: false,
            theirs_deleted: false,
            parts,
        }
    }

    #[test]
    fn words_that_differ_are_marked_in_the_whole_version() {
        let file = file(vec![conflict(
            "let a = 1;\n",
            Some("let b = 1;\n"),
            "let b = 2;\n",
        )]);
        let sides = ConflictSides {
            ours: gitxium_core::conflict::ConflictSide {
                text: "top\nlet a = 1;\n".into(),
                conflicts: std::iter::once(1..2).collect(),
                taken: vec![],
            },
            ..ConflictSides::default()
        };
        let shown = ShownSides::new(&file, sides);
        let words: Vec<&str> = shown
            .ours_words
            .iter()
            .map(|range| &shown.sides.ours.text[range.clone()])
            .collect();
        assert_eq!(words, ["a"]);
    }
}
