//! The text that comes out of a merge, in an editor. Shared by the conflict page and the merge window.
//!
//! The text in the editor is the only truth: choosing a side replaces the lines of that section in it, typing changes
//! it directly, and the draft follows both. So one undo history covers everything.

use std::{cell::RefCell, ops::Range, rc::Rc, sync::Arc, time::Duration};

use gitxium_core::merge::{Choice, Draft, HunkState, Place, Plan, Replacement};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Hsla, InteractiveElement, SharedString, Subscription, Task,
    Window,
    component::input::{
        EditorState, InputEditsEvent, LineDecoration, LineDecorationProvider, Position, Redo, Rope,
        RopeExt as _, TabSize, Undo,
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

/// The sections of a text are looked for this long after the last key.
const RESUME_AFTER: Duration = Duration::from_millis(200);

/// A text with what is known about it. Made in the background, as the text may be long.
#[derive(Clone)]
pub struct Beginning {
    draft: Draft,
    text: SharedString,
    rope: Rope,
}

impl Beginning {
    /// Nothing is decided yet.
    pub fn new(plan: Arc<Plan>) -> Self {
        let (draft, text) = Draft::new(plan);
        Self {
            draft,
            rope: Rope::from(text.as_str()),
            text: text.into(),
        }
    }

    /// Goes on with a text for the same plan.
    pub fn resume(&self, rope: Rope) -> Self {
        let text = rope.to_string();
        Self {
            draft: Draft::resume(self.draft.plan().clone(), &text),
            text: text.into(),
            rope,
        }
    }
}

pub struct ResultText {
    draft: Draft,
    /// What `start_over` goes back to.
    beginning: Beginning,
    /// Created when first shown, because it needs the window.
    editor: Option<Entity<EditorState>>,
    text: SharedString,
    /// The user did something that would be missed.
    pub touched: bool,
    /// The text was taken from the file on disk without the user doing anything, so nothing would be lost.
    pub followed: bool,
    /// The next edit is the text from the disk, which nobody typed.
    following: bool,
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
    /// Looks for sections that were lost.
    resuming: Option<Task<()>>,
    /// The step through the history that the next edit belongs to; whether it goes forward.
    replaying: Option<bool>,
    /// How many steps can be made again.
    undone: usize,
    _edits: Option<Subscription>,
}

/// Lets a result know when its history is gone through, which the editor does not tell. At the end of the history
/// nothing else is undone instead.
pub fn watch_history<O: HasResult, E: InteractiveElement>(element: E, owner: &Entity<O>) -> E {
    let note = |replaying: Option<bool>| {
        let owner = owner.clone();
        move |_: &mut Window, cx: &mut App| {
            owner.update(cx, |owner, _| owner.result_text().replaying = replaying);
        }
    };
    let (undo, redo) = (note(Some(false)), note(Some(true)));
    // These are only reached when the editor had nothing to do
    let (no_undo, no_redo) = (note(None), note(None));
    element
        .capture_action(move |_: &Undo, window, cx| undo(window, cx))
        .capture_action(move |_: &Redo, window, cx| redo(window, cx))
        .on_action(move |_: &Undo, window, cx| no_undo(window, cx))
        .on_action(move |_: &Redo, window, cx| no_redo(window, cx))
}

impl ResultText {
    /// Shows `begun` where the work was begun already.
    pub fn new(beginning: Beginning, begun: Option<Beginning>, tint: Tint) -> Self {
        let Beginning { draft, text, rope } = begun.unwrap_or_else(|| beginning.clone());
        let mut this = Self {
            draft,
            beginning,
            editor: None,
            text,
            touched: false,
            followed: false,
            following: false,
            revision: 0,
            leftover: None,
            known: vec![],
            shown: Rc::default(),
            tint,
            name: None,
            resuming: None,
            replaying: None,
            undone: 0,
            _edits: None,
        };
        this.mark(rope);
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
            owner.result_text().on_edits(event, cx);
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
            self.undone = 0;
            // Sections are found by their place in the text, which stays the same
            self.text = editor.read(cx).text().to_string().into();
        }
    }

    fn on_edits<O: HasResult>(&mut self, event: &InputEditsEvent, cx: &mut Context<O>) {
        let Some((_, latest)) = event.edits().last() else {
            return;
        };
        self.touched |= !std::mem::take(&mut self.following);
        self.revision += 1;
        self.undone = match self.replaying.take() {
            Some(true) => self.undone.saturating_sub(1),
            Some(false) => self.undone + 1,
            None => 0,
        };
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
        self.resuming = None;
        if !self.draft.is_located() {
            // Many sections were decided, replaced, restored or deleted at once
            let mut known = self.known.iter();
            match known.find(|(text, _)| text.len() == latest.len() && text == latest) {
                Some((_, draft)) => self.draft = draft.clone(),
                None => self.resume_later(latest.clone(), cx),
            }
        }
        self.mark(latest.clone());
    }

    /// Finds the sections again in the background. The next edit begins this anew.
    fn resume_later<O: HasResult>(&mut self, text: Rope, cx: &mut Context<O>) {
        let (plan, revision) = (self.plan().clone(), self.revision);
        self.resuming = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RESUME_AFTER).await;
            let looking = text.clone();
            let draft = cx
                .background_spawn(async move { Draft::resume(plan, &looking.to_string()) })
                .await;
            let _ = this.update(cx, |owner, cx| {
                let this = owner.result_text();
                if this.revision == revision {
                    this.resuming = None;
                    this.draft = draft;
                    this.mark(text);
                    cx.notify();
                }
            });
        }));
    }

    /// Whether it is still being found out what is open.
    pub fn is_resuming(&self) -> bool {
        self.resuming.is_some()
    }

    pub fn can_redo(&self) -> bool {
        self.undone > 0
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
    pub fn replace_all<O: HasResult>(
        &mut self,
        text: SharedString,
        window: &mut Window,
        cx: &mut Context<O>,
    ) {
        self.remember(cx);
        let editor = self.editor(window, cx);
        editor.update(cx, |editor, cx| editor.replace_all(text, window, cx));
    }

    /// Back to nothing decided. Undo brings back the result from before.
    pub fn start_over<O: HasResult>(&mut self, window: &mut Window, cx: &mut Context<O>) {
        let Beginning { draft, text, rope } = self.beginning.clone();
        self.replace_all(text, window, cx);
        self.known.push((rope, draft));
    }

    /// Goes along with the file on disk: its text, or `None` when it is back to how Git left it. Unlike the other edits
    /// this does not count as work of the user, but undo brings back the text from before all the same.
    pub fn follow<O: HasResult>(
        &mut self,
        text: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<O>,
    ) {
        self.followed = text.is_some();
        let wanted = text.as_ref().unwrap_or(&self.beginning.text);
        // Without a difference there is no edit that would take the note back
        if self.text(cx) == wanted.as_ref() {
            return;
        }
        let editor = self.editor(window, cx);
        let cursor = editor.read(cx).cursor_position();
        self.following = true;
        match text {
            Some(text) => self.replace_all(text, window, cx),
            None => self.start_over(window, cx),
        }
        // Stays about where the user was looking instead of jumping to the end
        editor.update(cx, |editor, cx| editor.set_cursor_position(cursor, window, cx));
    }

    /// Whether the text is the one on disk, with nothing left to find out about it.
    pub fn is_loaded(&self) -> bool {
        self.followed && !self.touched && !self.is_resuming()
    }

    /// Whether the text is another one than at the beginning, so that there is something to go back from.
    pub fn is_begun(&self) -> bool {
        self.touched || self.followed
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
