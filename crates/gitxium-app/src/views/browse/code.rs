//! One file of a version: its text in colors, with the lines the commit changed, who wrote its functions, the blame of
//! every line and a small picture of the whole. What is no text is left to the content pane.

use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gitxium_core::{
    ErrorCode, Repository,
    browse::{Basis, Landmark, LineMarks, Story, landmarks, stories},
    content::{Body, ContentSource, FileContent},
    model::{BlameLine, Oid},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ContentMask, Context, Entity, EventEmitter, Focusable as _,
    Hsla, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement as _, Pixels, Point, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, TextAlign, TextRun, Window, canvas,
    component::{
        ActiveTheme as _,
        input::{
            Editor, EditorState, LineDecoration, LineDecorationProvider, RangeDecoration,
            RangeDecorationCollection, RangeDecorationStyle, RopeExt as _,
        },
    },
    div, fill, point,
    prelude::FluentBuilder as _,
    px, rems, size,
};

use crate::{
    format, scrolling,
    state::{Load, RepoState, language, marks::Marks, repo::SLOW_AFTER},
    views::{
        common,
        content_pane::{ContentPane, ContentRequest},
        overview,
        side_texts::{Blank, Pads},
    },
};

/// Longer texts are shown plainly: an editor lays out all of its lines.
const EDITOR_LIMIT: u64 = 2 << 20;
/// Files with more lines do without their stories. Blame takes seconds there.
const STORY_LINES: usize = 20_000;
/// Blame waits this long, so that files that are only passed on the way to another one do without.
const BLAME_AFTER: Duration = Duration::from_millis(150);
const BLAME_WIDTH: f32 = 17.;
const MAP_WIDTH: f32 = 84.;
/// The height of a line in the small picture, unless the text is short of it.
const MAP_LINE: f32 = 2.;
/// Functions and types around the first line that stay in sight.
const SCOPES: usize = 3;
/// Longer texts are not searched for the word at the cursor, which happens with every click.
const WORD_LIMIT: usize = 512 << 10;
const MOST_WORDS: usize = 2_000;
/// Columns that fit into the small picture.
const MAP_COLUMNS: f32 = 110.;

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub commit: Oid,
    pub parents: Vec<Oid>,
    pub basis: Basis,
    pub path: String,
}

/// What is shown besides the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extras {
    pub marks: bool,
    pub stories: bool,
    pub blame: bool,
    pub map: bool,
}

pub enum CodeEvent {
    /// Somebody wants to know more about a commit.
    Commit(Oid),
}

/// A line as the small picture shows it: where it begins and ends.
type Extent = (u16, u16);

struct Text {
    text: SharedString,
    extents: Vec<Extent>,
    landmarks: Vec<Landmark>,
}

impl Text {
    fn new(path: &str, text: String) -> Self {
        let landmarks = landmarks(path, &text);
        let extents = text
            .lines()
            .map(|line| {
                let columns =
                    |text: &str| -> usize { text.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum() };
                // Nothing further right could be seen
                let line = line.get(..400).unwrap_or(line).trim_end();
                let start = columns(&line[..line.len() - line.trim_start().len()]);
                let clamp = |columns: usize| u16::try_from(columns).unwrap_or(u16::MAX);
                (clamp(start), clamp(columns(line)))
            })
            .collect();
        Self {
            text: text.into(),
            extents,
            landmarks,
        }
    }
}

/// The first line of every change, in order.
fn starts(marks: &LineMarks) -> Vec<usize> {
    let added = marks.added.iter().map(|range| range.start);
    let mut all: Vec<usize> = added.chain(marks.removed.iter().copied()).collect();
    all.sort_unstable();
    all
}

/// Where lines were added and where some are gone, from 0 to 1, as far as that can be told apart.
fn places(marks: &LineMarks, lines: usize) -> Vec<(Range<f32>, (bool, bool))> {
    let added = marks.added.iter().map(|range| (range.clone(), (true, false)));
    let removed = marks.removed.iter().map(|line| (*line..*line, (false, true)));
    let mut all: Vec<_> = added.chain(removed).collect();
    all.sort_by_key(|(rows, _)| rows.start);
    let mut places = Marks::new(lines);
    for (rows, kind) in all {
        places.add(rows, kind, |known, one| {
            known.0 |= one.0;
            known.1 |= one.1;
        });
    }
    places.all
}

/// `None` stands for a file that is no text or too long.
type Loaded = Option<Arc<Text>>;

struct ChangedLines {
    marks: Rc<RefCell<LineMarks>>,
    shown: Rc<Cell<bool>>,
}

impl LineDecorationProvider for ChangedLines {
    fn line_decorations(&self, visible: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        if !self.shown.get() {
            return vec![];
        }
        let color = cx.theme().success.opacity(0.16);
        let marks = self.marks.borrow();
        let first = marks.added.partition_point(|range| range.end <= visible.start);
        marks.added[first..]
            .iter()
            .take_while(|range| range.start < visible.end)
            .flat_map(|range| range.start.max(visible.start)..range.end.min(visible.end))
            .map(|row| LineDecoration::new(row).with_background(color))
            .collect()
    }
}

pub struct CodeView {
    repo: Entity<RepoState>,
    request: Option<Request>,
    text: Load<Loaded>,
    marks: Rc<RefCell<LineMarks>>,
    marks_shown: Rc<Cell<bool>>,
    marks_generation: u64,
    /// Made from the marks once, as a file can have thousands and is drawn with every step of scrolling.
    changes: Vec<usize>,
    places: Vec<(Range<f32>, (bool, bool))>,
    /// How often Git was asked for the blame.
    #[cfg(test)]
    pub blames: usize,
    blame: Load<Arc<Vec<BlameLine>>>,
    stories: Rc<RefCell<Vec<Story>>>,
    /// Rows above lines, which hold the stories.
    pads: Pads,
    editor: Option<Entity<EditorState>>,
    /// Pictures, links and whatever else has no text.
    other: Entity<ContentPane>,
    extras: Extras,
    cancel: Cancel,
    /// The change that was gone to last.
    at_change: Option<usize>,
    /// Gone to once the marks are known.
    begin_at_change: bool,
    /// Scrolled to once the text is laid out, before which nobody knows where its lines are.
    waiting: Option<usize>,
    /// Where else the word at the cursor is.
    words: Option<RangeDecorationCollection>,
    word: Option<(Range<usize>, usize)>,
    strip: Rc<Cell<Bounds<Pixels>>>,
    map: Rc<Cell<Bounds<Pixels>>>,
    _watch: Option<Subscription>,
    _release: Subscription,
}

impl EventEmitter<CodeEvent> for CodeView {}

impl CodeView {
    pub fn new(repo: Entity<RepoState>, extras: Extras, cx: &mut Context<Self>) -> Self {
        Self {
            other: cx.new(|cx| ContentPane::new(repo.clone(), cx)),
            repo,
            request: None,
            text: Load::default(),
            marks: Rc::default(),
            marks_shown: Rc::new(Cell::new(extras.marks)),
            marks_generation: 0,
            changes: vec![],
            places: vec![],
            #[cfg(test)]
            blames: 0,
            blame: Load::default(),
            stories: Rc::default(),
            pads: Rc::default(),
            editor: None,
            extras,
            cancel: Cancel::new(),
            at_change: None,
            begin_at_change: false,
            waiting: None,
            words: None,
            word: None,
            strip: Rc::default(),
            map: Rc::default(),
            _watch: None,
            _release: cx.on_release(|this, _| this.cancel.cancel()),
        }
    }

    pub fn show(&mut self, request: Option<Request>, window: &mut Window, cx: &mut Context<Self>) {
        if self.request == request {
            return;
        }
        let is_same_text = match (&self.request, &request) {
            (Some(old), Some(new)) => old.commit == new.commit && old.path == new.path,
            _ => false,
        };
        self.request = request;
        if is_same_text {
            // Only compared with something else
            self.load_marks(cx);
            return;
        }
        self.cancel.cancel();
        self.cancel = Cancel::new();
        self.text.clear();
        self.blame.clear();
        // Those of the file before may still be on their way
        self.marks_generation += 1;
        self.set_marks(LineMarks::default());
        self.stories.take();
        self.pads.borrow_mut().clear();
        self.editor = None;
        self._watch = None;
        self.at_change = None;
        self.waiting = None;
        self.begin_at_change = true;
        self.other.update(cx, |other, cx| other.show(None, cx));
        self.load(window, cx);
        cx.notify();
    }

    pub fn set_extras(&mut self, extras: Extras, cx: &mut Context<Self>) {
        if self.extras == extras {
            return;
        }
        self.extras = extras;
        self.marks_shown.set(extras.marks);
        self.load_blame(cx);
        self.place_stories(cx);
        if let Some(editor) = &self.editor {
            editor.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.request.clone() else {
            return;
        };
        let generation = self.text.begin();
        let (repo, cancel) = (self.repo.read(cx).repo.clone(), self.cancel.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { read(&repo, &request, &cancel) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.text.finish(generation, result) {
                    this.arrive(window, cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.text.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn arrive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.request.clone() else {
            return;
        };
        let Some(Some(text)) = self.text.value.clone() else {
            // Also says what is wrong with the file, if that is the reason
            let content = ContentRequest::At {
                source: ContentSource::Commit { id: request.commit },
                path: request.path,
            };
            self.other.update(cx, |other, cx| other.show(Some(content), cx));
            return;
        };
        let lines = Rc::new(ChangedLines {
            marks: self.marks.clone(),
            shown: self.marks_shown.clone(),
        });
        let language = language::of(&request.path, text.extents.len());
        let pads = self.pads.clone();
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .active_line_only_when_focused(true)
                .soft_wrap(false)
                .default_value(text.text.clone());
            editor.create_line_decorations_collection(lines, cx);
            editor.set_spacer_provider(Some(Rc::new(Blank(pads))), cx);
            editor
        });
        self.words = Some(editor.update(cx, |editor, cx| {
            editor.create_range_decorations_collection(vec![], cx)
        }));
        self.word = None;
        self._watch = Some(cx.observe_in(&editor, window, |this, editor, window, cx| {
            // Before somebody clicks into the text no word is meant
            if editor.read(cx).focus_handle(cx).contains_focused(window, cx) {
                this.follow_word(cx);
            }
            cx.notify();
        }));
        self.editor = Some(editor);
        self.load_marks(cx);
        self.load_blame(cx);
    }

    fn load_marks(&mut self, cx: &mut Context<Self>) {
        self.marks_generation += 1;
        let generation = self.marks_generation;
        let Some(Request {
            commit,
            parents,
            basis,
            path,
        }) = self.request.clone()
        else {
            return;
        };
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let marks = cx
                .background_spawn(async move { repo.line_marks(&commit, &parents, basis, &path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.marks_generation != generation {
                    return;
                }
                // The text can be read without them, and a diff says what went wrong
                this.set_marks(marks.unwrap_or_default());
                this.at_change = None;
                if std::mem::take(&mut this.begin_at_change) && this.extras.marks {
                    this.go_to_change(0, cx);
                }
                if let Some(editor) = &this.editor {
                    editor.update(cx, |_, cx| cx.notify());
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_marks(&mut self, marks: LineMarks) {
        self.changes = starts(&marks);
        self.places = places(&marks, self.line_count());
        self.marks.replace(marks);
    }

    /// Needed for the stories as well as for the lines themselves.
    fn load_blame(&mut self, cx: &mut Context<Self>) {
        let (Some(request), Some(Some(text))) = (self.request.clone(), self.text.value.clone()) else {
            return;
        };
        let wanted = self.extras.blame || (self.extras.stories && text.extents.len() <= STORY_LINES);
        if !wanted || self.blame.value.is_some() || self.blame.is_loading() || self.blame.error.is_some() {
            return;
        }
        let generation = self.blame.begin();
        // Looking at a file downloads nothing
        let (repo, cancel) = (self.repo.read(cx).repo.offline(), self.cancel.clone());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BLAME_AFTER).await;
            let wanted = this.update(cx, |this, _| {
                let wanted = this.blame.is_current(generation);
                #[cfg(test)]
                {
                    this.blames += usize::from(wanted);
                }
                wanted
            });
            if !matches!(wanted, Ok(true)) {
                return;
            }
            let result = cx
                .background_spawn(async move {
                    let blame = repo.blame_until(&request.path, Some(&request.commit), &cancel)?;
                    let stories = stories(text.landmarks.clone(), &blame);
                    Ok((Arc::new(blame), stories))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let (blame, stories) = match result {
                    Ok((blame, stories)) => (Ok(blame), stories),
                    Err(error) => (Err(error), vec![]),
                };
                if this.blame.finish(generation, blame) {
                    this.stories.replace(stories);
                    this.place_stories(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Makes room for the stories, without moving what is being read.
    fn place_stories(&mut self, cx: &mut Context<Self>) {
        let pads: Vec<(usize, usize)> = if self.extras.stories {
            let mut lines: Vec<usize> = self
                .stories
                .borrow()
                .iter()
                .map(|story| story.landmark.top)
                .collect();
            lines.dedup();
            lines.into_iter().map(|line| (line, 1)).collect()
        } else {
            vec![]
        };
        if *self.pads.borrow() == pads {
            return;
        }
        let first = self.visible_in(cx).map_or(0, |lines| lines.start);
        let before = rows_above(&self.pads.borrow(), first);
        let after = rows_above(&pads, first);
        *self.pads.borrow_mut() = pads;
        let Some(editor) = &self.editor else {
            return;
        };
        editor.update(cx, |editor, cx| {
            editor.refresh_spacers(cx);
            if let Some(height) = editor.line_height()
                && first > 0
            {
                let moved = (after as f64 - before as f64) * f64::from(f32::from(height));
                editor.scroll_by_y_f64(-moved, cx);
            }
        });
    }

    pub fn visible_in(&self, cx: &App) -> Option<Range<usize>> {
        self.editor.as_ref()?.read(cx).visible_row_range()
    }

    /// Marks the word at the cursor wherever it occurs.
    fn follow_word(&mut self, cx: &mut Context<Self>) {
        let (Some(Some(text)), Some(editor), Some(words)) = (&self.text.value, &self.editor, &self.words)
        else {
            return;
        };
        let at = editor.read(cx).selected_range();
        let word = (text.text.len() <= WORD_LIMIT)
            .then(|| word_at(&text.text, at.start))
            .flatten()
            .filter(|word| at.end <= word.end);
        if word == self.word.as_ref().map(|(range, _)| range.clone()) {
            return;
        }
        let places = word.as_ref().map_or_else(Vec::new, |word| {
            let name = &text.text[word.clone()];
            let whole =
                |start: &usize| word_at(&text.text, *start).is_some_and(|found| found.len() == name.len());
            text.text
                .match_indices(name)
                .map(|(start, _)| start)
                .filter(whole)
                .take(MOST_WORDS)
                .collect()
        });
        let length = word.as_ref().map_or(0, Range::len);
        self.word = word.map(|word| (word, places.len()));
        // One that stands alone has nothing to lead to
        let shown = if places.len() > 1 { places } else { vec![] };
        let color = cx.theme().foreground.opacity(0.12);
        let marks = shown.into_iter().map(|start| {
            RangeDecoration::new(start..start + length)
                .with_style(RangeDecorationStyle::Fill)
                .with_color(color)
        });
        words.clone().set(marks.collect(), cx);
    }

    /// How often the word at the cursor occurs, if it does more than once.
    pub fn same_words(&self) -> Option<usize> {
        self.word
            .as_ref()
            .map(|(_, count)| *count)
            .filter(|count| *count > 1)
    }

    // ---- Changes ----

    /// Which change was gone to, counted from 1, and how many there are.
    pub fn place(&self) -> (usize, usize) {
        let count = self.changes.len();
        (self.at_change.map_or(0, |ix| (ix + 1).min(count)), count)
    }

    pub fn step_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.changes.len();
        let next = match self.at_change {
            Some(ix) if forward => (ix + 1).min(count.saturating_sub(1)),
            Some(ix) => ix.saturating_sub(1),
            None => 0,
        };
        self.go_to_change(next, cx);
    }

    fn go_to_change(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(line) = self.changes.get(ix).copied() else {
            return;
        };
        self.at_change = Some(ix);
        self.scroll_to(line, cx);
    }

    /// Brings a line to the upper part of the window.
    fn scroll_to(&mut self, line: usize, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let row = line + rows_above(&self.pads.borrow(), line);
        let Some(height) = editor.read(cx).line_height() else {
            self.waiting = Some(line);
            cx.notify();
            return;
        };
        self.waiting = None;
        let above = 6;
        let y = -f64::from(f32::from(height)) * row.saturating_sub(above) as f64;
        editor.update(cx, |editor, cx| editor.set_scroll_y_f64(y, cx));
        cx.notify();
    }

    pub fn search(&self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.editor {
            Some(editor) => editor.update(cx, |editor, cx| editor.open_search(false, cx)),
            None => {
                let back = window.focused(cx).unwrap_or_else(|| cx.focus_handle());
                self.other.update(cx, |other, cx| other.search(back, window, cx));
            }
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.read(cx).focus_handle(cx).contains_focused(window, cx))
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if let Some(editor) = &self.editor {
            editor.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    /// First and last selected line, counted from 1.
    pub fn selected_lines(&self, cx: &App) -> Option<(u32, u32)> {
        let editor = self.editor.as_ref()?.read(cx);
        let range = editor.selected_range();
        if range.is_empty() {
            return None;
        }
        let line = |offset| u32::try_from(editor.text().offset_to_point(offset).row + 1).ok();
        // A selection of whole lines ends where the next one begins, which does not belong to it
        Some((line(range.start)?, line(range.end - 1)?))
    }

    /// Selects whole lines, counted from 0.
    #[cfg(test)]
    pub fn select_lines(&self, lines: Range<usize>, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| {
                let at = |line| editor.text().line_start_offset(line);
                editor.set_selected_range(at(lines.start)..at(lines.end), cx);
            });
        }
    }

    #[cfg(test)]
    pub fn put_cursor(&self, at: usize, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.set_selected_range(at..at, cx));
        }
    }

    #[cfg(test)]
    pub fn story_lines(&self) -> Vec<usize> {
        self.pads.borrow().iter().map(|(line, _)| *line).collect()
    }

    #[cfg(test)]
    pub fn marks(&self) -> LineMarks {
        self.marks.borrow().clone()
    }

    #[cfg(test)]
    pub fn text(&self) -> Option<SharedString> {
        Some(self.text.value.as_ref()?.as_ref()?.text.clone())
    }

    #[cfg(test)]
    pub fn blamed(&self) -> bool {
        self.extras.blame && self.blame.value.is_some()
    }

    // ---- Drawing ----

    fn render_blame(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        div()
            .id("browse-blame-lines")
            .test_support()
            .flex_none()
            .w(rems(BLAME_WIDTH))
            .h_full()
            .bg(cx.theme().sidebar.opacity(0.6))
            .border_r_1()
            .border_color(cx.theme().border)
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let line = this.line_at(event.position.y, cx);
                    let blame = this.blame.value.as_ref();
                    if let Some(line) = line.and_then(|line| blame?.get(line)) {
                        cx.emit(CodeEvent::Commit(line.commit.clone()));
                    }
                }),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
                        let Some(owner) = owner.upgrade() else {
                            return;
                        };
                        // The text is laid out by now, so this is where its lines are
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            owner.update(cx, |this, cx| this.paint_blame(bounds, window, cx));
                        });
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn line_at(&self, y: Pixels, cx: &App) -> Option<usize> {
        let editor = self.editor.as_ref()?.read(cx);
        editor.visible_row_range()?.find(|line| {
            editor
                .row_bounds(*line)
                .is_some_and(|row| row.top() <= y && y < row.bottom())
        })
    }

    fn paint_blame(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(blame), Some(editor)) = (&self.blame.value, &self.editor) else {
            return;
        };
        let (quiet, line_color) = (cx.theme().muted_foreground, cx.theme().border.opacity(0.6));
        let rows: Vec<(usize, Bounds<Pixels>)> = {
            let editor = editor.read(cx);
            let visible = editor.visible_row_range().unwrap_or_default();
            visible
                .filter_map(|line| Some((line, editor.row_bounds(line)?)))
                .collect()
        };
        let mut before: Option<&str> = None;
        for (line, row) in rows {
            let Some(known) = blame.get(line) else {
                continue;
            };
            // Repeating the same commit on every line would only add noise
            if before == Some(known.commit.as_str()) {
                continue;
            }
            let is_start = line == 0 || blame[line - 1].commit != known.commit;
            before = Some(&known.commit);
            if is_start && line > 0 {
                let edge = Bounds::new(point(bounds.left(), row.top()), size(bounds.size.width, px(1.)));
                window.paint_quad(fill(edge, line_color));
            }
            let text = format!(
                "{}  {}  {}",
                format::relative(known.time),
                known.author,
                known.summary
            );
            let origin = point(bounds.left() + px(8.), row.top());
            paint_text(text, origin, row.size.height, quiet, window, cx);
        }
    }

    /// The stories above their functions, and small signs where lines are gone.
    fn paint_over(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else {
            return;
        };
        let (quiet, gone) = (cx.theme().muted_foreground, cx.theme().danger);
        let (visible, text_left, left) = {
            let editor = editor.read(cx);
            let left = editor.input_bounds().left();
            let text = left + editor.text_origin_offset().unwrap_or_default() + editor.scroll_offset().x;
            (editor.visible_row_range().unwrap_or_default(), text, left)
        };
        if self.extras.stories {
            let stories = self.stories.borrow().clone();
            let column = window.rem_size() * 0.5;
            let mut last = None;
            for story in &stories {
                let top = story.landmark.top;
                if top < visible.start || top > visible.end || last == Some(top) {
                    continue;
                }
                last = Some(top);
                let Some(row) = editor.read(cx).row_bounds(top) else {
                    continue;
                };
                let indent = self.extent(top).map_or(0, |(start, _)| start);
                let height = editor.read(cx).line_height().unwrap_or(row.size.height);
                let origin = point(text_left + column * f32::from(indent), row.top() - height);
                paint_text(story_text(story), origin, height, quiet, window, cx);
            }
        }
        if self.extras.marks {
            let marks = self.marks.borrow();
            let near = marks.removed.partition_point(|line| *line < visible.start);
            let removed = marks.removed[near..].iter().copied();
            for line in removed.take_while(|line| *line <= visible.end) {
                let editor = editor.read(cx);
                // Behind the last line there is only the end of that
                let row = editor
                    .row_bounds(line)
                    .map(|row| row.top())
                    .or_else(|| Some(editor.row_bounds(line.checked_sub(1)?)?.bottom()));
                if let Some(y) = row {
                    let sign = Bounds::new(point(left, y - px(1.5)), size(text_left - left, px(3.)));
                    window.paint_quad(fill(sign, gone));
                }
            }
        }
    }

    /// The functions and types that began above the first line on screen, so that one knows where one is.
    fn scopes(&self, cx: &App) -> Vec<Landmark> {
        let (Some(Some(text)), Some(visible)) = (&self.text.value, self.visible_in(cx)) else {
            return vec![];
        };
        let around = text
            .landmarks
            .iter()
            .filter(|mark| mark.line < visible.start && visible.start + 1 < mark.end);
        let mut around: Vec<Landmark> = around.cloned().collect();
        // The innermost ones say most
        let first = around.len().saturating_sub(SCOPES);
        around.drain(..first);
        around
    }

    fn render_scopes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let scopes = self.scopes(cx);
        let Some(Some(text)) = &self.text.value else {
            return None;
        };
        let editor = self.editor.as_ref()?.read(cx);
        let height = editor.line_height()?;
        let gutter = editor.text_origin_offset().unwrap_or_default();
        let theme = cx.theme();
        let rows: Vec<AnyElement> = scopes
            .iter()
            .filter_map(|scope| {
                let line = scope.line;
                let name = text.text.lines().nth(line)?.replace('\t', "    ");
                Some(
                    div()
                        .id(("browse-scope", line))
                        .test_support()
                        .aria_label(SharedString::from(name.trim().to_owned()))
                        .flex()
                        .items_center()
                        .h(height)
                        .cursor_pointer()
                        .hover(|this| this.bg(theme.list_hover))
                        .child(
                            div()
                                .flex_none()
                                .w(gutter)
                                .px_2()
                                .text_color(theme.muted_foreground)
                                .child((line + 1).to_string()),
                        )
                        .child(div().whitespace_nowrap().child(name))
                        .on_click(cx.listener(move |this, _, _, cx| this.scroll_to(line, cx)))
                        .into_any_element(),
                )
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        Some(
            div()
                .id("browse-scopes")
                .test_support()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .overflow_hidden()
                .occlude()
                .bg(theme.background)
                .border_b_1()
                .border_color(theme.border)
                .when(theme.shadow, |this| this.shadow_sm())
                .font_family(theme.mono_font_family.clone())
                .text_size(theme.mono_font_size)
                .children(rows)
                .into_any_element(),
        )
    }

    fn extent(&self, line: usize) -> Option<Extent> {
        self.text.value.as_ref()?.as_ref()?.extents.get(line).copied()
    }

    fn line_count(&self) -> usize {
        match &self.text.value {
            Some(Some(text)) => text.extents.len().max(1),
            _ => 1,
        }
    }

    /// Changes as parts of the whole height, with their colors.
    fn map_marks(&self, cx: &App) -> Vec<(Range<f32>, Hsla)> {
        if !self.extras.marks {
            return vec![];
        }
        let theme = cx.theme();
        let places = self.places.iter().map(|(place, kind)| {
            let color = match kind {
                (true, true) => theme.warning,
                (true, false) => theme.success,
                _ => theme.danger,
            };
            (place.clone(), color)
        });
        places.collect()
    }

    fn render_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        overview::strip(
            "browse-overview",
            t!("diff.overview"),
            self.map_marks(cx),
            None,
            self.strip.clone(),
            move |place, _, cx| {
                let _ = owner.update(cx, |this, cx| {
                    let line = (place * this.line_count() as f32) as usize;
                    // To a change if one is near, as those are what the strip shows
                    let near = this.line_count() / 50 + 1;
                    let changes = &this.changes;
                    let nearest = (0..changes.len()).min_by_key(|ix| changes[*ix].abs_diff(line));
                    match nearest.filter(|ix| changes[*ix].abs_diff(line) <= near) {
                        Some(ix) => this.go_to_change(ix, cx),
                        None => this.scroll_to(line, cx),
                    }
                });
            },
            cx,
        )
        .into_any_element()
    }

    /// Where the small picture begins and how high its lines are. One that is too long moves along with the text.
    fn map_layout(&self, height: Pixels, cx: &App) -> (f32, Range<f32>) {
        let total = self.line_count() as f32;
        let visible = self.visible_in(cx).unwrap_or_default();
        let shown = visible.start as f32..visible.end as f32;
        let fits = f32::from(height) / MAP_LINE;
        let hidden = (total - fits).max(0.);
        let room = (total - (shown.end - shown.start)).max(1.);
        (hidden * (shown.start / room).min(1.), shown)
    }

    fn render_map(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let known = self.map.clone();
        let go = |this: &mut Self, at: Point<Pixels>, cx: &mut Context<Self>| {
            let bounds = this.map.get();
            let (first, shown) = this.map_layout(bounds.size.height, cx);
            let line = first + f32::from(at.y - bounds.top()) / MAP_LINE;
            // The part that is pointed at comes to the middle
            let half = (shown.end - shown.start) / 2.;
            let line = (line - half).max(0.) as usize;
            this.scroll_to(line + 6 * usize::from(line > 0), cx);
        };
        div()
            .id("browse-map")
            .test_support()
            .role(gpui_kit::Role::Navigation)
            .aria_label(t!("browse.map"))
            .flex_none()
            .w(px(MAP_WIDTH))
            .h_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| go(this, event.position, cx)),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    go(this, event.position, cx);
                }
            }))
            .child(
                canvas(
                    move |bounds, _, _| known.set(bounds),
                    move |bounds, (), window, cx| {
                        let Some(owner) = owner.upgrade() else {
                            return;
                        };
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            owner.read_with(cx, |this, cx| this.paint_map(bounds, window, cx));
                        });
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn paint_map(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &App) {
        let Some(Some(text)) = &self.text.value else {
            return;
        };
        let theme = cx.theme();
        let (first, shown) = self.map_layout(bounds.size.height, cx);
        let rows = (f32::from(bounds.size.height) / MAP_LINE).ceil() as usize + 1;
        let start = first as usize;
        let end = (start + rows).min(text.extents.len());
        let y = |line: f32| bounds.top() + px((line - first) * MAP_LINE);
        let marks = self.marks.borrow();
        if self.extras.marks {
            let near = marks.added.partition_point(|range| range.end <= start);
            for range in marks.added[near..].iter().take_while(|range| range.start < end) {
                let area = Bounds::from_corners(
                    point(bounds.left(), y(range.start as f32)),
                    point(bounds.right(), y(range.end as f32)),
                );
                window.paint_quad(fill(area, theme.success.opacity(0.35)));
            }
        }
        let column = (MAP_WIDTH - 8.) / MAP_COLUMNS;
        let ink = theme.foreground.opacity(0.35);
        for (ix, (from, to)) in text.extents[start..end].iter().enumerate() {
            let from = f32::from(*from).min(MAP_COLUMNS);
            let to = f32::from(*to).min(MAP_COLUMNS);
            if to > from {
                let origin = point(bounds.left() + px(4. + from * column), y((start + ix) as f32));
                window.paint_quad(fill(
                    Bounds::new(origin, size(px((to - from) * column), px(MAP_LINE * 0.6))),
                    ink,
                ));
            }
        }
        let view = Bounds::from_corners(
            point(bounds.left(), y(shown.start)),
            point(bounds.right(), y(shown.end)),
        );
        window.paint_quad(fill(view, theme.foreground.opacity(0.08)));
    }

    fn render_text(&self, editor: &Entity<EditorState>, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let path = self.request.as_ref().map(|request| request.path.clone());
        div()
            .id("browse-code")
            .test_support()
            .flex()
            .size_full()
            .items_stretch()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(scrolling::editor(
                        editor,
                        Editor::new(editor)
                            .h(gpui_kit::relative(1.))
                            .bordered(false)
                            .readonly(true)
                            .aria_label(path.unwrap_or_default()),
                    ))
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, (), window, cx| {
                                let Some(owner) = owner.upgrade() else {
                                    return;
                                };
                                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                                    owner.update(cx, |this, cx| this.paint_over(window, cx));
                                });
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .children(self.render_scopes(cx)),
            )
            .when(self.extras.marks, |this| this.child(self.render_strip(cx)))
            .when(self.extras.map, |this| this.child(self.render_map(cx)))
            .into_any_element()
    }
}

/// The name around an offset. Numbers and single letters are everywhere, so they are none.
fn word_at(text: &str, at: usize) -> Option<Range<usize>> {
    let is_part = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_' || !byte.is_ascii();
    let bytes = text.as_bytes();
    let at = at.min(bytes.len());
    let start = at - bytes[..at].iter().rev().take_while(|byte| is_part(byte)).count();
    let end = at + bytes[at..].iter().take_while(|byte| is_part(byte)).count();
    (end - start > 1 && !bytes[start].is_ascii_digit()).then_some(start..end)
}

/// Blank rows above a line and at it.
fn rows_above(pads: &[(usize, usize)], line: usize) -> usize {
    let until = pads.partition_point(|(at, _)| *at <= line);
    pads[..until].iter().map(|(_, rows)| rows).sum()
}

fn story_text(story: &Story) -> String {
    let mut parts = vec![story.author.clone(), format::relative(story.time)];
    if story.authors > 1 {
        parts.push(t!("browse.story.authors", count = story.authors));
    }
    parts.push(t!("browse.story.commits", count = story.commits));
    parts.join(" · ")
}

fn paint_text(
    text: String,
    origin: Point<Pixels>,
    height: Pixels,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let font_size = window.rem_size() * 0.75;
    let line = window.text_system().shape_line(
        SharedString::from(text.replace('\n', " ")),
        font_size,
        &[run],
        None,
    );
    // A line that cannot be drawn is only missing
    let _ = line.paint(origin, height, TextAlign::Left, None, window, cx);
}

fn read(repo: &Repository, request: &Request, cancel: &Cancel) -> gitxium_core::Result<Loaded> {
    let source = ContentSource::Commit {
        id: request.commit.clone(),
    };
    match repo.read_content(&source, &request.path, EDITOR_LIMIT, cancel) {
        Ok(FileContent {
            body: Body::Text { text, .. },
            truncated: false,
            ..
        }) if !text.is_empty() => Ok(Some(Arc::new(Text::new(&request.path, text)))),
        Ok(_) => Ok(None),
        Err(error) if error.code == ErrorCode::Cancelled => Err(error),
        // The pane for everything else explains it
        Err(_) => Ok(None),
    }
}

impl Render for CodeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(line) = self.waiting {
            // The text is laid out with this frame
            cx.on_next_frame(window, move |this, _, cx| {
                if this.waiting == Some(line) {
                    this.scroll_to(line, cx);
                }
            });
        }
        let body = match (&self.text.value, self.editor.clone()) {
            (Some(Some(_)), Some(editor)) => div()
                .relative()
                .size_full()
                .when(self.extras.blame, |this| this.pl(rems(BLAME_WIDTH)))
                .child(self.render_text(&editor, cx))
                // Painted after the text, whose lines it follows
                .when(self.extras.blame, |this| {
                    this.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .h_full()
                            .child(self.render_blame(cx)),
                    )
                })
                .into_any_element(),
            (Some(None), _) => self.other.clone().into_any_element(),
            _ if self.text.is_slow() => common::loading_rows(cx),
            _ => div().into_any_element(),
        };
        div().size_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::marks::MAX_MARKS;

    #[test]
    fn lines_are_measured_for_the_small_picture() {
        let text = Text::new("a.rs", "fn a() {\n\tone\n\n    two  \n}".into());
        assert_eq!(text.extents, [(0, 8), (4, 7), (0, 0), (4, 7), (0, 1)]);
        assert_eq!(Text::new("a", "长".repeat(1000)).extents.len(), 1);
    }

    #[test]
    fn many_changes_become_few_places() {
        let marks = LineMarks {
            added: (0..10_000).map(|ix| ix * 2..ix * 2 + 1).collect(),
            removed: vec![20_000],
        };
        assert_eq!(starts(&marks).len(), 10_001);
        assert!(places(&marks, 20_000).len() <= MAX_MARKS);
        // Apart from each other they stay so, in the order of the text
        let few = LineMarks {
            added: vec![90..95, 97..98],
            removed: vec![10],
        };
        let kinds: Vec<_> = places(&few, 100).into_iter().map(|(_, kind)| kind).collect();
        assert_eq!(kinds, [(false, true), (true, false), (true, false)]);
    }

    #[test]
    fn a_word_is_a_whole_name() {
        let text = "let one_two = 12 + x;";
        assert_eq!(word_at(text, 6), Some(4..11));
        // At either end as well, as a cursor stands between letters
        assert_eq!(word_at(text, 4), Some(4..11));
        assert_eq!(word_at(text, 11), Some(4..11));
        assert_eq!(
            [word_at(text, 15), word_at(text, 19), word_at(text, 12)],
            [None, None, None]
        );
        assert_eq!(word_at("名字 a", 3), Some(0..6));
        assert_eq!(word_at("", 5), None);
    }

    #[test]
    fn rows_are_counted_up_to_a_line() {
        let pads = [(2, 1), (5, 1)];
        assert_eq!(
            [0, 2, 4, 5, 9].map(|line| rows_above(&pads, line)),
            [0, 1, 1, 2, 2]
        );
    }
}
