//! The result of a conflicted file while it is being worked out.
//!
//! The text in the editor is the only truth: choosing a side replaces the lines of that conflict in it, typing changes
//! it directly, and what is still open is read back from it. So choices and typing can be mixed in any order, and one
//! undo history covers both.

use std::{cell::RefCell, collections::BTreeMap, ops::Range, rc::Rc, sync::Arc};

use gitxium_core::{
    conflict::{
        ConflictDetails, ConflictKind, ConflictSides, OnDisk, changed_words, leftover_markers, merge_words,
    },
    model::{ConflictFile, ConflictPart},
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Hsla, SharedString, Subscription, Window,
    component::{
        ActiveTheme as _,
        input::{
            EditorState, InputEditsEvent, LineDecoration, LineDecorationProvider, Rope, RopeExt as _, TabSize,
        },
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Ours,
    Theirs,
    Both,
    /// Undoes what both sides did.
    Base,
    /// Both sides changed different words of the same lines.
    Words,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunkState {
    Undecided,
    Chosen(Choice),
    /// The user wrote something of their own.
    Edited,
}

/// Where each conflict is in the result.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hunk {
    /// Index of the part in the file.
    part: usize,
    range: Range<usize>,
    state: HunkState,
}

/// What an edit means for the known places.
#[derive(Debug, PartialEq, Eq)]
enum Effect {
    /// Text of this conflict changed.
    Hunk(usize),
    Elsewhere,
    /// More than single conflicts were replaced, so they have to be found again.
    Unclear,
}

/// Appends text that something else follows, so it must end with a newline.
fn push_lines(target: &mut String, text: &str) {
    target.push_str(text);
    if !text.is_empty() && !text.ends_with('\n') {
        target.push('\n');
    }
}

/// The lines a conflict has in the result. Undecided ones keep standard markers, so editing starts from something
/// familiar.
fn hunk_text(file: &ConflictFile, part: usize, choice: Option<Choice>) -> String {
    let Some(ConflictPart::Conflict { ours, base, theirs }) = file.parts.get(part) else {
        return String::new();
    };
    match choice {
        Some(Choice::Ours) => ours.clone(),
        Some(Choice::Theirs) => theirs.clone(),
        Some(Choice::Base) => base.clone().unwrap_or_default(),
        Some(Choice::Words) => base
            .as_ref()
            .and_then(|base| merge_words(base, ours, theirs))
            .unwrap_or_default(),
        Some(Choice::Both) => {
            let mut text = String::new();
            push_lines(&mut text, ours);
            text.push_str(theirs);
            text
        }
        None => {
            // The markers go the same way as the lines around them
            let end = if ours.contains("\r\n") || theirs.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            let mut text = format!("<<<<<<< {}{end}", file.ours_label);
            push_lines(&mut text, ours);
            text.push_str(&format!("======={end}"));
            push_lines(&mut text, theirs);
            text.push_str(&format!(">>>>>>> {}{end}", file.theirs_label));
            text
        }
    }
}

fn hunk_state(file: &ConflictFile, part: usize, text: &str) -> HunkState {
    let has_base = matches!(
        file.parts.get(part),
        Some(ConflictPart::Conflict { base: Some(_), .. })
    );
    for choice in [Choice::Ours, Choice::Theirs, Choice::Both, Choice::Base] {
        if (choice != Choice::Base || has_base) && hunk_text(file, part, Some(choice)) == text {
            return HunkState::Chosen(choice);
        }
    }
    if leftover_markers(text, file).is_empty() {
        HunkState::Edited
    } else {
        HunkState::Undecided
    }
}

/// The whole result with nothing decided.
fn compose(file: &ConflictFile) -> (String, Vec<Hunk>) {
    let (mut text, mut hunks) = (String::new(), vec![]);
    for (part, content) in file.parts.iter().enumerate() {
        match content {
            ConflictPart::Common { text: common } => text.push_str(common),
            ConflictPart::Conflict { .. } => {
                let start = text.len();
                text.push_str(&hunk_text(file, part, None));
                hunks.push(Hunk {
                    part,
                    range: start..text.len(),
                    state: HunkState::Undecided,
                });
            }
        }
    }
    (text, hunks)
}

/// Finds the conflicts in a text that was replaced as a whole, by the unchanged parts between them. `None` unless their
/// places are beyond doubt: a wrong guess would let a choice replace the wrong lines.
fn locate(file: &ConflictFile, text: &str) -> Option<Vec<Hunk>> {
    let mut hunks: Vec<Hunk> = vec![];
    let mut at = 0;
    let last = file.parts.len().checked_sub(1)?;
    for (part, content) in file.parts.iter().enumerate() {
        let ConflictPart::Common { text: common } = content else {
            hunks.push(Hunk {
                part,
                range: at..at,
                state: HunkState::Undecided,
            });
            continue;
        };
        let rest = &text[at..];
        let start = if part == 0 {
            rest.starts_with(common.as_str()).then_some(0)?
        } else if part == last {
            rest.ends_with(common.as_str())
                .then(|| rest.len() - common.len())?
        } else {
            let mut found = rest.match_indices(common.as_str());
            let (start, _) = found.next()?;
            if found.next().is_some() {
                return None;
            }
            start
        };
        // Has to begin a line, or it is part of something else
        if start > 0 && !rest[..start].ends_with('\n') {
            return None;
        }
        if let Some(hunk) = hunks.last_mut() {
            hunk.range.end = at + start;
        }
        at += start + common.len();
    }
    if let Some(hunk) = hunks.last_mut()
        && hunk.part == last
    {
        hunk.range.end = text.len();
    } else if at != text.len() {
        return None;
    }
    for hunk in &mut hunks {
        hunk.state = hunk_state(file, hunk.part, &text[hunk.range.clone()]);
    }
    Some(hunks)
}

/// Moves the known places along with an edit that replaced `old` by `new_len` bytes.
fn follow(hunks: &mut [Hunk], old: Range<usize>, new_len: usize) -> Effect {
    let new_end = old.start + new_len;
    let moved = |at: usize| at - old.end + new_end;
    let mut effect = Effect::Elsewhere;
    for (ix, hunk) in hunks.iter_mut().enumerate() {
        let Range { start, end } = hunk.range;
        if old == hunk.range {
            hunk.range.end = new_end;
        } else if old.end <= start {
            hunk.range = moved(start)..moved(end);
            continue;
        } else if old.start >= end {
            continue;
        } else if old.start <= start && old.end >= end || effect != Effect::Elsewhere {
            return Effect::Unclear;
        } else {
            // What was typed over the border of a conflict belongs to it from now on
            hunk.range = start.min(old.start)..if old.end > end { new_end } else { moved(end) };
        }
        effect = Effect::Hunk(ix);
    }
    effect
}

/// Colors the lines that are still open.
struct OpenLines {
    rows: Rc<RefCell<Vec<Range<usize>>>>,
    color: fn(&App) -> Hsla,
}

impl LineDecorationProvider for OpenLines {
    fn line_decorations(&self, visible: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let color = (self.color)(cx);
        self.rows
            .borrow()
            .iter()
            .flat_map(|rows| rows.start.max(visible.start)..rows.end.min(visible.end))
            .map(|row| LineDecoration::new(row).with_background(color))
            .collect()
    }
}

/// Another version of the file on disk than the one the result was started from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outside {
    pub on_disk: OnDisk,
    version: String,
}

pub struct ConflictDraft {
    pub details: Arc<ConflictDetails>,
    pub sides: Arc<ShownSides>,
    /// What comes out of combining the words of both sides, for the conflicts where that works.
    words: Arc<BTreeMap<usize, String>>,
    /// Created when first shown, because it needs the window.
    editor: Option<Entity<EditorState>>,
    /// `None` when the conflicts can no longer be told apart in the text.
    hunks: Option<Vec<Hunk>>,
    text: SharedString,
    /// The user did something that would be missed.
    pub touched: bool,
    /// Grows with every edit, so a check can tell whether it is still about the same text.
    pub revision: u64,
    /// Someone else changed the file; nothing is written until the user has decided about it.
    pub outside: Option<Outside>,
    /// The version of the file that saving may replace.
    version: String,
    /// An unsaved result for an earlier conflict in the same file.
    pub earlier: Option<SharedString>,
    /// The line where the last attempt to save found a marker.
    pub leftover: Option<usize>,
    open_rows: Rc<RefCell<Vec<Range<usize>>>>,
    /// The lines of each conflict in the result, in order; empty when they cannot be told apart.
    pub rows: Vec<Range<usize>>,
    /// Lines of the result.
    pub row_count: usize,
    _edits: Option<Subscription>,
}

impl ConflictDraft {
    /// Prepares the text. Reads the whole file, so it belongs in the background.
    pub fn prepare(details: ConflictDetails, sides: ConflictSides) -> Prepared {
        let (text, hunks) = if is_textual(&details) {
            compose(&details.file)
        } else {
            (String::new(), vec![])
        };
        let words = conflicts(&details.file)
            .filter_map(|part| match &details.file.parts[part] {
                ConflictPart::Conflict {
                    ours,
                    base: Some(base),
                    theirs,
                } => Some((part, merge_words(base, ours, theirs)?)),
                _ => None,
            })
            .collect();
        Prepared {
            sides: Arc::new(ShownSides::new(&details.file, sides)),
            words: Arc::new(words),
            details: Arc::new(details),
            text: text.into(),
            hunks,
        }
    }

    pub fn new(prepared: Prepared, earlier: Option<SharedString>) -> Self {
        let Prepared {
            details,
            sides,
            words,
            text,
            hunks,
        } = prepared;
        let mut this = Self {
            version: details.version.clone(),
            outside: None,
            details,
            sides,
            words,
            editor: None,
            hunks: Some(hunks),
            text,
            touched: false,
            revision: 0,
            earlier,
            leftover: None,
            open_rows: Rc::default(),
            rows: vec![],
            row_count: 0,
            _edits: None,
        };
        this.look_outside(true);
        this.mark_open_rows(Rope::from(this.text.as_ref()));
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
        self.touched || self.earlier.is_some()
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
            || details.on_disk == OnDisk::AsGitLeftIt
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
        self.replace_all(text, window, cx);
    }

    /// Back to nothing decided. Undo brings back the result from before.
    pub fn start_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_all(compose(&self.details.file).0, window, cx);
    }

    fn replace_all(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor(window, cx);
        editor.update(cx, |editor, cx| editor.replace_all(text, window, cx));
    }

    pub fn editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<EditorState> {
        if let Some(editor) = &self.editor {
            return editor.clone();
        }
        let hard_tabs = self.text.starts_with('\t') || self.text.contains("\n\t");
        let provider = Rc::new(OpenLines {
            rows: self.open_rows.clone(),
            color: |cx| cx.theme().warning.opacity(0.12),
        });
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs,
                })
                .soft_wrap(false)
                .default_value(self.text.clone());
            editor.create_line_decorations_collection(provider, cx);
            editor
        });
        self._edits = Some(cx.subscribe(&editor, |this, _, event: &InputEditsEvent, cx| {
            this.on_edits(event, cx);
        }));
        self.mark_open_rows(editor.read(cx).text().clone());
        self.editor = Some(editor.clone());
        editor
    }

    pub fn has_editor(&self, editor: &Entity<EditorState>) -> bool {
        self.editor.as_ref() == Some(editor)
    }

    /// Keeps the text and drops the editor, which belongs to a window. The next one makes its own.
    pub fn leave_window(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.take() {
            self._edits = None;
            // Conflicts are found by their place in the text, which stays the same
            self.text = editor.read(cx).text().to_string().into();
        }
    }

    fn on_edits(&mut self, event: &InputEditsEvent, cx: &mut Context<Self>) {
        let Some((_, latest)) = event.edits().last() else {
            return;
        };
        self.touched = true;
        self.revision += 1;
        self.leftover = None;
        for (edit, text) in event.edits() {
            let Some(hunks) = &mut self.hunks else {
                break;
            };
            let old = edit.start_byte..edit.old_end_byte;
            match follow(hunks, old, edit.new_end_byte - edit.start_byte) {
                Effect::Elsewhere => {}
                Effect::Hunk(ix) => {
                    let hunk = &mut hunks[ix];
                    let part = text.slice(hunk.range.clone()).to_string();
                    hunk.state = match self.words.get(&hunk.part) {
                        Some(words) if *words == part => HunkState::Chosen(Choice::Words),
                        _ => hunk_state(&self.details.file, hunk.part, &part),
                    };
                }
                Effect::Unclear => self.hunks = None,
            }
        }
        if self.hunks.is_none() {
            // Rare: a replaced or restored whole text, or a deletion across several conflicts
            let text = latest.to_string();
            self.hunks = locate(&self.details.file, &text);
            for hunk in self.hunks.iter_mut().flatten() {
                if self
                    .words
                    .get(&hunk.part)
                    .is_some_and(|words| *words == text[hunk.range.clone()])
                {
                    hunk.state = HunkState::Chosen(Choice::Words);
                }
            }
        }
        self.mark_open_rows(latest.clone());
        cx.notify();
    }

    fn mark_open_rows(&mut self, text: Rope) {
        let row = |at: usize| text.offset_to_point(at).row;
        self.row_count = row(text.len()) + 1;
        self.rows = self
            .hunks
            .iter()
            .flatten()
            .map(|hunk| {
                let start = row(hunk.range.start);
                // The last line of a file may do without a line break
                let end = text.offset_to_point(hunk.range.end);
                start..(end.row + usize::from(end.column > 0)).max(start)
            })
            .collect();
        *self.open_rows.borrow_mut() = self
            .hunks
            .iter()
            .flatten()
            .filter(|hunk| hunk.state == HunkState::Undecided && !hunk.range.is_empty())
            .map(|hunk| row(hunk.range.start)..row(hunk.range.end - 1) + 1)
            .collect();
    }

    /// The result as it is now. Cheap; turning it into a string is not.
    pub fn result(&self, cx: &App) -> Rope {
        match &self.editor {
            Some(editor) => editor.read(cx).text().clone(),
            None => Rope::from(self.text.as_ref()),
        }
    }

    /// Whether the conflicts can still be told apart, which choosing a side needs.
    pub fn is_located(&self) -> bool {
        self.hunks.is_some()
    }

    /// How many conflicts the file has.
    pub fn count(&self) -> usize {
        conflicts(&self.details.file).count()
    }

    pub fn undecided(&self) -> usize {
        self.hunks
            .iter()
            .flatten()
            .filter(|hunk| hunk.state == HunkState::Undecided)
            .count()
    }

    pub fn state_of(&self, part: usize) -> Option<HunkState> {
        let hunk = self.hunks.iter().flatten().find(|hunk| hunk.part == part)?;
        Some(hunk.state)
    }

    /// The part that holds the given conflict, counted from 0.
    pub fn part_of(&self, conflict: usize) -> Option<usize> {
        conflicts(&self.details.file).nth(conflict)
    }

    /// Takes a side for one conflict. Choosing the same side again takes the choice back.
    pub fn choose(&mut self, part: usize, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hunk) = self.hunks.iter().flatten().find(|hunk| hunk.part == part) else {
            return;
        };
        let choice = Some(choice).filter(|choice| hunk.state != HunkState::Chosen(*choice));
        let text = hunk_text(&self.details.file, part, choice);
        let range = hunk.range.clone();
        self.editor(window, cx).update(cx, |editor, cx| {
            editor.set_selected_range(range.clone(), cx);
            editor.replace(text, window, cx);
            // Keeps the beginning in view instead of the end
            editor.set_selected_range(range.start..range.start, cx);
        });
    }

    pub fn has_words(&self, part: usize) -> bool {
        self.words.contains_key(&part)
    }

    /// How many open conflicts can be decided without a question of content.
    pub fn simple_count(&self) -> usize {
        self.hunks
            .iter()
            .flatten()
            .filter(|hunk| hunk.state == HunkState::Undecided && self.has_words(hunk.part))
            .count()
    }

    /// Combines the words of both sides wherever they do not touch. Everything else stays open.
    pub fn combine_words(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parts: Vec<usize> = self
            .hunks
            .iter()
            .flatten()
            .filter(|hunk| hunk.state == HunkState::Undecided && self.has_words(hunk.part))
            .map(|hunk| hunk.part)
            .collect();
        let editor = self.editor(window, cx);
        // From the end, so that the places before stay where they are until the edits are followed
        for part in parts.into_iter().rev() {
            let range = self
                .hunks
                .iter()
                .flatten()
                .find(|hunk| hunk.part == part)
                .map(|hunk| hunk.range.clone());
            if let (Some(range), Some(text)) = (range, self.words.get(&part).cloned()) {
                editor.update(cx, |editor, cx| {
                    editor.set_selected_range(range.clone(), cx);
                    editor.replace(text, window, cx);
                    editor.set_selected_range(range.start..range.start, cx);
                });
            }
        }
    }

    /// Scrolls the result to a conflict.
    pub fn show_conflict(&mut self, part: usize, window: &mut Window, cx: &mut Context<Self>) {
        let start = self
            .hunks
            .iter()
            .flatten()
            .find(|hunk| hunk.part == part)
            .map(|hunk| hunk.range.start);
        if let Some(start) = start {
            self.editor(window, cx)
                .update(cx, |editor, cx| editor.set_selected_range(start..start, cx));
        }
    }

    /// Puts the cursor on the line, counted from 1, where a marker was found.
    pub fn show_leftover(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.leftover = Some(line);
        let position = gpui_kit::component::input::Position::new(
            u32::try_from(line.saturating_sub(1)).unwrap_or(u32::MAX),
            0,
        );
        self.editor(window, cx)
            .update(cx, |editor, cx| editor.set_cursor_position(position, window, cx));
        cx.notify();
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
    words: Arc<BTreeMap<usize, String>>,
    text: SharedString,
    hunks: Vec<Hunk>,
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

    fn common(text: &str) -> ConflictPart {
        ConflictPart::Common { text: text.into() }
    }

    fn sample() -> ConflictFile {
        file(vec![
            common("top\n"),
            conflict("one\n", Some("zero\n"), "two\n"),
            common("middle\n"),
            conflict("", Some("old\n"), "new"),
        ])
    }

    #[test]
    fn composes_each_choice() {
        let file = file(vec![common("top\n"), conflict("one\n", None, "two")]);
        let with = |choice| hunk_text(&file, 1, choice);
        assert_eq!(with(Some(Choice::Ours)), "one\n");
        assert_eq!(with(Some(Choice::Theirs)), "two");
        assert_eq!(with(Some(Choice::Both)), "one\ntwo");
        let (text, hunks) = compose(&file);
        assert_eq!(text, "top\n<<<<<<< main\none\n=======\ntwo\n>>>>>>> topic\n");
        assert_eq!(hunks[0].range, 4..text.len());
        for choice in [Choice::Ours, Choice::Theirs, Choice::Both] {
            assert_eq!(
                hunk_state(&file, 1, &with(Some(choice))),
                HunkState::Chosen(choice)
            );
        }
        assert_eq!(hunk_state(&file, 1, &with(None)), HunkState::Undecided);
        assert_eq!(hunk_state(&file, 1, "one\n=======\n"), HunkState::Undecided);
        assert_eq!(hunk_state(&file, 1, "mine\n"), HunkState::Edited);
        // Without a common ancestor there is no such choice, although nothing would be left
        assert_eq!(hunk_state(&file, 1, ""), HunkState::Edited);
    }

    #[test]
    fn different_words_of_a_line_are_one_more_choice() {
        let file = file(vec![conflict(
            "let a = 1;\n",
            Some("let b = 1;\n"),
            "let b = 2;\n",
        )]);
        assert_eq!(hunk_text(&file, 0, Some(Choice::Words)), "let a = 2;\n");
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

    #[test]
    fn markers_use_the_line_ending_of_the_lines_around_them() {
        let file = file(vec![conflict("one\r\n", None, "two\r\n")]);
        assert_eq!(
            hunk_text(&file, 0, None),
            "<<<<<<< main\r\none\r\n=======\r\ntwo\r\n>>>>>>> topic\r\n"
        );
    }

    #[test]
    fn places_follow_edits() {
        let hunk = |range: Range<usize>| Hunk {
            part: 0,
            range,
            state: HunkState::Undecided,
        };
        let after = |old: Range<usize>, new_len: usize| {
            let mut hunks = [hunk(10..20), hunk(30..30)];
            let effect = follow(&mut hunks, old, new_len);
            (effect, hunks.map(|hunk| hunk.range))
        };
        assert_eq!(after(10..20, 3), (Effect::Hunk(0), [10..13, 23..23]));
        assert_eq!(after(0..4, 0), (Effect::Elsewhere, [6..16, 26..26]));
        assert_eq!(after(10..10, 2), (Effect::Elsewhere, [12..22, 32..32]));
        assert_eq!(after(20..20, 2), (Effect::Elsewhere, [10..20, 32..32]));
        assert_eq!(after(15..16, 5), (Effect::Hunk(0), [10..24, 34..34]));
        // An emptied conflict still takes in what is put there
        assert_eq!(after(30..30, 7), (Effect::Hunk(1), [10..20, 30..37]));
        // Over the end and over the beginning of a conflict
        assert_eq!(after(18..22, 1), (Effect::Hunk(0), [10..19, 27..27]));
        assert_eq!(after(8..12, 1), (Effect::Hunk(0), [8..17, 27..27]));
        assert_eq!(after(5..25, 1).0, Effect::Unclear);
        assert_eq!(after(0..40, 40).0, Effect::Unclear);
    }

    #[test]
    fn conflicts_are_found_again_only_without_doubt() {
        let file = sample();
        let (text, hunks) = compose(&file);
        assert_eq!(locate(&file, &text), Some(hunks));
        let found = locate(&file, "top\nmine\nmiddle\nnew").unwrap();
        assert_eq!(
            (found[0].range.clone(), found[0].state),
            (4..9, HunkState::Edited)
        );
        assert_eq!(
            (found[1].range.clone(), found[1].state),
            (16..19, HunkState::Chosen(Choice::Theirs))
        );
        let empty = locate(&file, "top\nmiddle\n").unwrap();
        assert_eq!((empty[0].range.clone(), empty[1].range.clone()), (4..4, 11..11));
        for text in [
            "",
            "other\nmiddle\n",
            "top\nmiddle\nmiddle\n",
            "top\nxmiddle\n",
            "top\nx\n",
        ] {
            assert_eq!(locate(&file, text), None, "{text:?}");
        }
    }
}
