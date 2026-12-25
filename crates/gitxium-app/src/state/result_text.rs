//! The text that comes out of a merge, in an editor. Shared by the conflict page and the merge window.
//!
//! The text in the editor is the only truth: choosing a side replaces the lines of that section in it, typing changes
//! it directly, and the draft follows both. So one undo history covers everything.

use std::{cell::RefCell, ops::Range, rc::Rc, sync::Arc};

use gitxium_core::merge::{Choice, Draft, HunkState, Place, Plan, Replacement};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Hsla, SharedString, Subscription, Window,
    component::input::{
        EditorState, InputEditsEvent, LineDecoration, LineDecorationProvider, Position, Rope, RopeExt as _,
        TabSize,
    },
};

use super::language;

/// Whoever keeps such a text and is told about its edits.
pub trait HasResult: Sized + 'static {
    fn result_text(&mut self) -> &mut ResultText;
}

/// The color behind the lines of a section, by what was decided.
pub type Tint = fn(HunkState, &App) -> Option<Hsla>;

#[derive(Default)]
struct Shown {
    places: Vec<Place>,
    text: Rope,
}

/// Colors the lines of the sections in view.
struct SectionLines {
    shown: Rc<RefCell<Shown>>,
    tint: Tint,
}

impl LineDecorationProvider for SectionLines {
    fn line_decorations(&self, visible: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let shown = self.shown.borrow();
        let end = if visible.end < line_count(&shown.text) {
            shown.text.line_start_offset(visible.end)
        } else {
            shown.text.len()
        };
        let first = shown
            .places
            .partition_point(|place| rows_of(&shown.text, &place.range).end <= visible.start);
        shown.places[first..]
            .iter()
            .take_while(|place| place.range.start <= end)
            .filter_map(|place| Some((rows_of(&shown.text, &place.range), (self.tint)(place.state, cx)?)))
            .flat_map(|(rows, color)| {
                (rows.start.max(visible.start)..rows.end.min(visible.end))
                    .map(move |row| LineDecoration::new(row).with_background(color))
            })
            .collect()
    }
}

pub fn line_count(text: &Rope) -> usize {
    text.offset_to_point(text.len()).row + 1
}

/// The lines a part of the text has. Empty for an empty part.
pub fn rows_of(text: &Rope, range: &Range<usize>) -> Range<usize> {
    let start = text.offset_to_point(range.start).row;
    // The last line of a file may do without a line break
    let end = text.offset_to_point(range.end);
    start..(end.row + usize::from(end.column > 0 && !range.is_empty())).max(start)
}

/// What was decided about each section, always as it is now.
#[derive(Clone)]
pub struct States(Rc<RefCell<Shown>>);

impl States {
    pub fn of(&self, section: usize) -> Option<HunkState> {
        let places = &self.0.borrow().places;
        let ix = places
            .binary_search_by_key(&section, |place| place.section)
            .ok()?;
        Some(places[ix].state)
    }
}

pub struct ResultText {
    draft: Draft,
    /// Created when first shown, because it needs the window.
    editor: Option<Entity<EditorState>>,
    text: SharedString,
    /// The user did something that would be missed.
    pub touched: bool,
    /// Grows with every edit, so a check can tell whether it is still about the same text.
    pub revision: u64,
    /// The line where the last attempt to save found a marker.
    pub leftover: Option<usize>,
    /// Whole texts with their places. Undo comes back to these, and finding the places again could fail.
    known: Vec<(Rope, Draft)>,
    shown: Rc<RefCell<Shown>>,
    tint: Tint,
    /// The file name, for syntax colors.
    name: Option<String>,
    _edits: Option<Subscription>,
}

impl ResultText {
    /// `text` is what `draft` is about.
    pub fn new(draft: Draft, text: SharedString, tint: Tint) -> Self {
        let mut this = Self {
            draft,
            editor: None,
            text,
            touched: false,
            revision: 0,
            leftover: None,
            known: vec![],
            shown: Rc::default(),
            tint,
            name: None,
            _edits: None,
        };
        this.mark(Rope::from(this.text.as_ref()));
        this
    }

    /// Shows line numbers and the syntax colors of a file with this name.
    pub fn named(mut self, name: &str) -> Self {
        self.name = Some(name.to_owned());
        self
    }

    pub fn states(&self) -> States {
        States(self.shown.clone())
    }

    pub fn draft(&self) -> &Draft {
        &self.draft
    }

    pub fn plan(&self) -> &Arc<Plan> {
        self.draft.plan()
    }

    pub fn editor<O: HasResult>(&mut self, window: &mut Window, cx: &mut Context<O>) -> Entity<EditorState> {
        if let Some(editor) = &self.editor {
            return editor.clone();
        }
        let hard_tabs = self.text.starts_with('\t') || self.text.contains("\n\t");
        let provider = Rc::new(SectionLines {
            shown: self.shown.clone(),
            tint: self.tint,
        });
        let lines = line_count(&self.shown.borrow().text);
        let language = self.name.as_ref().map(|name| language::of(name, lines));
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx);
            if let Some(language) = language {
                // Its own color would hide that of the section
                editor = editor
                    .language(language)
                    .line_number(true)
                    .active_line_only_when_focused(true);
            }
            let mut editor = editor
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs,
                })
                .soft_wrap(false)
                .default_value(self.text.clone());
            editor.create_line_decorations_collection(provider, cx);
            editor
        });
        self._edits = Some(cx.subscribe(&editor, |owner, _, event: &InputEditsEvent, cx| {
            owner.result_text().on_edits(event);
            cx.notify();
        }));
        self.editor = Some(editor.clone());
        editor
    }

    /// The editor, if it was shown already.
    pub fn shown_editor(&self) -> Option<Entity<EditorState>> {
        self.editor.clone()
    }

    pub fn has_editor(&self, editor: &Entity<EditorState>) -> bool {
        self.editor.as_ref() == Some(editor)
    }

    /// Keeps the text and drops the editor, which belongs to a window. The next one makes its own.
    pub fn leave_window(&mut self, cx: &App) {
        if let Some(editor) = self.editor.take() {
            self._edits = None;
            // Sections are found by their place in the text, which stays the same
            self.text = editor.read(cx).text().to_string().into();
        }
    }

    fn on_edits(&mut self, event: &InputEditsEvent) {
        let Some((_, latest)) = event.edits().last() else {
            return;
        };
        self.touched = true;
        self.revision += 1;
        self.leftover = None;
        for (edit, text) in event.edits() {
            let read = |range: Range<usize>| text.slice(range).to_string();
            let new_len = edit.new_end_byte - edit.start_byte;
            if !self
                .draft
                .follow(edit.start_byte..edit.old_end_byte, new_len, read)
            {
                break;
            }
        }
        if !self.draft.is_located() {
            // Rare: many sections were decided, replaced, restored or deleted at once
            let known = self.known.iter().find(|(text, _)| text == latest);
            self.draft = match known {
                Some((_, draft)) => draft.clone(),
                None => Draft::resume(self.plan().clone(), &latest.to_string()),
            };
        }
        self.mark(latest.clone());
    }

    fn mark(&mut self, text: Rope) {
        *self.shown.borrow_mut() = Shown {
            places: self.draft.places().to_vec(),
            text,
        };
    }

    /// The result as it is now. Cheap; turning it into a string is not.
    pub fn text(&self, cx: &App) -> Rope {
        match &self.editor {
            Some(editor) => editor.read(cx).text().clone(),
            None => Rope::from(self.text.as_ref()),
        }
    }

    /// The lines of each section in the result, in order, and the number of all lines.
    pub fn rows(&self) -> (Vec<Range<usize>>, usize) {
        let shown = self.shown.borrow();
        let rows = shown
            .places
            .iter()
            .map(|place| rows_of(&shown.text, &place.range));
        (rows.collect(), line_count(&shown.text))
    }

    /// The lines of one section.
    pub fn rows_of_section(&self, section: usize) -> Option<Range<usize>> {
        let range = &self.draft.place(section)?.range;
        Some(rows_of(&self.shown.borrow().text, range))
    }

    /// Puts a text in the place of the whole result. Undo brings back the one from before.
    pub fn replace_all<O: HasResult>(&mut self, text: String, window: &mut Window, cx: &mut Context<O>) {
        self.remember(cx);
        let editor = self.editor(window, cx);
        editor.update(cx, |editor, cx| editor.replace_all(text, window, cx));
    }

    /// Back to nothing decided. Undo brings back the result from before.
    pub fn start_over<O: HasResult>(&mut self, window: &mut Window, cx: &mut Context<O>) {
        let (draft, text) = Draft::new(self.plan().clone());
        self.replace_all(text.clone(), window, cx);
        self.known.push((Rope::from(text.as_str()), draft));
    }

    /// Decides a section. Choosing the same again takes the choice back.
    pub fn choose<O: HasResult>(
        &mut self,
        section: usize,
        choice: Choice,
        window: &mut Window,
        cx: &mut Context<O>,
    ) {
        if let Some(replacement) = self.draft.choose(section, choice) {
            self.put(replacement, window, cx);
        }
    }

    pub fn combine_words<O: HasResult>(&mut self, window: &mut Window, cx: &mut Context<O>) {
        let text = self.text(cx);
        let edit = self.draft.combine_words(|range| text.slice(range).to_string());
        self.put_many(edit, window, cx);
    }

    pub fn choose_all<O: HasResult>(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<O>) {
        let text = self.text(cx);
        let edit = self
            .draft
            .choose_all(choice, |range| text.slice(range).to_string());
        self.put_many(edit, window, cx);
    }

    fn put_many<O: HasResult>(
        &mut self,
        edit: Option<(Draft, Replacement)>,
        window: &mut Window,
        cx: &mut Context<O>,
    ) {
        if let Some((after, replacement)) = edit {
            self.remember(cx);
            self.put(replacement, window, cx);
            self.known.push((self.text(cx), after));
        }
    }

    fn remember(&mut self, cx: &App) {
        if self.draft.is_located() {
            self.known.push((self.text(cx), self.draft.clone()));
        }
    }

    fn put<O: HasResult>(&mut self, replacement: Replacement, window: &mut Window, cx: &mut Context<O>) {
        let Replacement { range, text } = replacement;
        self.editor(window, cx).update(cx, |editor, cx| {
            editor.set_selected_range(range.clone(), cx);
            editor.replace(text, window, cx);
            // Keeps the beginning in view instead of the end
            editor.set_selected_range(range.start..range.start, cx);
        });
    }

    /// Scrolls to a section.
    pub fn show<O: HasResult>(&mut self, section: usize, window: &mut Window, cx: &mut Context<O>) {
        if let Some(start) = self.draft.place(section).map(|place| place.range.start) {
            self.editor(window, cx)
                .update(cx, |editor, cx| editor.set_selected_range(start..start, cx));
        }
    }

    /// Puts the cursor on the line, counted from 1, where a marker was found.
    pub fn show_leftover<O: HasResult>(&mut self, line: usize, window: &mut Window, cx: &mut Context<O>) {
        self.leftover = Some(line);
        let row = u32::try_from(line.saturating_sub(1)).unwrap_or(u32::MAX);
        self.editor(window, cx).update(cx, |editor, cx| {
            editor.set_cursor_position(Position::new(row, 0), window, cx);
        });
        cx.notify();
    }
}
