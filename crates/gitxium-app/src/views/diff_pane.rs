//! Diff of one file with staging by file, hunk and line.

mod editing;
mod header;
mod overview;
mod sides;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    ops::{Range, RangeInclusive},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use gitxium_core::{
    GitError, Repository,
    candidate::StagedLines,
    content::is_missing_object,
    index::LineEdit,
    model::{DiffLine, DiffOptions, DiffSource, LineKind, LineSelection, Whitespace},
    pairs::Pair,
    view::{Reach, Rest},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, ElementId, Entity, EventEmitter,
    FocusHandle, Focusable as _, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    MouseUpEvent, ParentElement as _, Pixels, Render, SharedString, Styled as _, Subscription,
    TestSupportExt as _, WeakEntity, Window,
    base::{ElementExt as _, TextSelection},
    canvas,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        diff::{
            Diff, DiffAnnotation, DiffDecoration, DiffEvent, DiffGutterMarker, DiffHunkSeparator,
            DiffInlineUnit, DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffSpanHighlight,
            DiffState,
        },
        h_flex,
        input::Copy,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        notification::Notification,
        v_flex,
    },
    div, point,
    prelude::FluentBuilder as _,
    px, rems, size,
};
use serde::{Deserialize, Serialize};

use self::sides::SidesView;
use super::{
    common,
    find::{self, FindBar, FindEvent, Finder},
};
use crate::{
    actions::{
        items, own_item, registry,
        target::{FileSource, Files, Object, Target},
    },
    commands,
    icons::IconName,
    settings::{Emphasis, settings, update_settings},
    state::{
        Load, Op, RepoState,
        patch::{self, HunkBar, PreparedDiff, copy_rows, select_rows},
        repo::SLOW_AFTER,
    },
};

/// Beyond this, a file is cut: nobody reviews such a diff line by line, and it protects memory.
const MAX_LINES: usize = 200_000;
/// More hunks than this lose their inline buttons; selecting lines still works.
const MAX_MARKERS: usize = 1_000;
/// Beside the bar of a hunk, as much as the component leaves there.
const BAR_PADDING: Pixels = px(12.);
/// Unchanged lines around each change while the rest is folded away. The user chooses how many; the hunks, by which
/// changes are staged, always have as many as Git gives them.
const CONTEXT: RangeInclusive<usize> = 0..=100;

#[derive(Debug, Clone, PartialEq)]
pub struct DiffTarget {
    pub source: DiffSource,
    pub path: String,
}

/// Takes over blocks or lines of the diff that was on screen when they were chosen.
pub type TakePart = Rc<dyn Fn(LineSelection, Arc<PreparedDiff>, &mut Window, &mut App)>;

/// For a file that does not belong to the folder of the repository, or whose blocks go somewhere else.
#[derive(Clone)]
pub struct Elsewhere {
    /// The worktree to read from; `None` reads from the repository itself.
    pub folder: Option<PathBuf>,
    /// `None` only shows the changes.
    pub take: Option<TakePart>,
}

pub enum DiffPaneEvent {
    /// Past the last change, or before the first one: go on with a neighbouring file.
    Leave { forward: bool },
    /// Something in `DiffLook` was chosen.
    Looked,
    /// Only these staged lines are to be committed.
    Commit(StagedLines),
}

/// What was chosen in a diff and stays for the files that follow. The settings hold what diffs begin with.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffLook {
    /// All unchanged lines are shown.
    unfolded: bool,
    /// Only where it is another one than in the settings.
    whitespace: Option<Whitespace>,
}

pub struct DiffPane {
    /// `None` compares files that belong to no repository.
    repo: Option<Entity<RepoState>>,
    target: Option<DiffTarget>,
    /// Shown instead of a target.
    pair: Option<Pair>,
    content: Load<Arc<PreparedDiff>>,
    diff: Entity<DiffState>,
    /// Both sides of a file without text.
    sides: Option<Entity<SidesView>>,
    whitespace: Whitespace,
    /// The choice in the settings when it was last looked at.
    usual_whitespace: Whitespace,
    /// Long files show the lines around their changes until more is asked for.
    reach: Reach,
    /// The encoding chosen for a pair; that of files in a repository is in the settings.
    pair_encoding: Option<String>,
    /// The change that was gone to last, until the user scrolls away.
    at_change: Option<usize>,
    /// The next file is entered from this direction.
    arriving: Option<bool>,
    /// The workspace can show this diff alone.
    can_fill: bool,
    /// The owner knows the neighbouring files.
    walks: bool,
    /// Files of the folder can be edited here.
    editable: bool,
    /// The editor is on show instead of the diff.
    editing: bool,
    full: bool,
    /// Somebody may have changed the edited files; looked into when there is a window at hand.
    drafts_due: bool,
    overview: Rc<Cell<Bounds<Pixels>>>,
    /// Simple mode shows the diff without staging and history commands.
    readonly: bool,
    elsewhere: Option<Elsewhere>,
    /// Reports missing objects instead of downloading them.
    offline: bool,
    /// Keeps the keyboard here while there is no text to give it to.
    focus: FocusHandle,
    find: Finder,
    /// The match on show.
    found: Option<(DiffLinePosition, Range<usize>)>,
    hovered: Hovered,
    /// The owner can commit staged lines.
    commits: bool,
    /// Rows selected one by one, which no range of the component covers. It has no selection of its own then.
    picked: BTreeSet<usize>,
    /// The selection of the component. A press clears that before anybody can ask what it was.
    range: Option<DiffLineRange>,
    /// Where a range starts that Shift extends, and where text picked within a line is.
    anchor: Option<usize>,
    /// The line the left button went down on.
    pressed: Option<DiffLinePosition>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DiffPaneEvent> for DiffPane {}

impl DiffPane {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        Self::build(Some(repo), cx)
    }

    /// For files outside of any repository.
    pub fn for_pairs(cx: &mut Context<Self>) -> Self {
        Self::build(None, cx).readonly()
    }

    fn build(repo: Option<Entity<RepoState>>, cx: &mut Context<Self>) -> Self {
        let look = Look::of(cx);
        let diff = cx.new(|cx| {
            DiffState::new([], cx)
                .with_mode(look.mode)
                .with_inline_unit(look.unit)
                .with_context_lines(Some(look.context))
        });
        let subscriptions = vec![
            cx.subscribe(&diff, |this, _, event: &DiffEvent, cx| match event {
                DiffEvent::SelectionStarted(range) => {
                    this.anchor = this.row(range.side(), range.start());
                }
                DiffEvent::SelectionChanged(_) => {
                    // The event may be about a selection that has been replaced since
                    this.range = this.diff.read(cx).selected_lines();
                    if this.range.is_some() {
                        this.picked.clear();
                    }
                    cx.notify();
                }
                DiffEvent::Scrolled => {
                    this.at_change = None;
                    cx.notify();
                }
                _ => {}
            }),
            cx.observe_global::<crate::settings::AppSettings>(|this, cx| {
                let look = Look::of(cx);
                this.diff.update(cx, |diff, cx| {
                    diff.set_mode(look.mode, cx);
                    diff.set_inline_unit(look.unit, cx);
                    if diff.context_lines().is_some() {
                        diff.set_context_lines(Some(look.context), cx);
                    }
                });
                // Only a new choice in the settings goes over the one made for this diff
                let whitespace = settings(cx).diff_whitespace;
                if whitespace != this.usual_whitespace {
                    this.usual_whitespace = whitespace;
                    this.set_whitespace(whitespace, cx);
                }
                cx.notify();
            }),
        ];
        Self {
            repo,
            target: None,
            pair: None,
            content: Load::default(),
            diff,
            sides: None,
            whitespace: settings(cx).diff_whitespace,
            usual_whitespace: settings(cx).diff_whitespace,
            reach: Reach::Short,
            pair_encoding: None,
            at_change: None,
            arriving: None,
            can_fill: false,
            walks: false,
            editable: false,
            editing: false,
            full: false,
            drafts_due: false,
            overview: Rc::default(),
            readonly: false,
            elsewhere: None,
            offline: false,
            focus: cx.focus_handle(),
            find: None,
            found: None,
            hovered: Hovered::default(),
            commits: false,
            picked: BTreeSet::new(),
            range: None,
            anchor: None,
            pressed: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn readonly(mut self) -> Self {
        self.readonly = true;
        self
    }

    /// The owner goes on with the next file on `DiffPaneEvent::Leave`.
    pub fn walks(mut self) -> Self {
        self.walks = true;
        self
    }

    /// The workspace finds this diff and can let it fill the window.
    pub fn fills(mut self) -> Self {
        self.can_fill = true;
        self
    }

    /// The owner commits staged lines on `DiffPaneEvent::Commit`.
    pub fn commits(mut self) -> Self {
        self.commits = true;
        self
    }

    /// Never downloads what a partial clone left out.
    pub fn offline(mut self) -> Self {
        self.offline = true;
        self
    }

    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.diff.read(cx).focus_handle(cx).contains_focused(window, cx)
    }

    pub fn target(&self) -> Option<&DiffTarget> {
        self.target.as_ref()
    }

    /// Position of the first line in view on the old side.
    #[cfg(test)]
    pub fn top_line(&self, cx: &App) -> Option<usize> {
        let line = self.diff.read(cx).top_visible_line(DiffSide::Original)?;
        Some(line.line())
    }

    /// What is highlighted, without the unchanged lines around it.
    #[cfg(test)]
    pub fn context_lines(&self, cx: &App) -> Option<usize> {
        self.diff.read(cx).context_lines()
    }

    #[cfg(test)]
    pub fn changed_lines(&self) -> Vec<String> {
        let content = self.content.value.iter();
        content
            .flat_map(|content| &content.file().hunks)
            .flat_map(|hunk| &hunk.lines)
            .filter(|line| line.kind != gitxium_core::model::LineKind::Context)
            .map(|line| line.text.clone())
            .collect()
    }

    /// The change gone to last and the number of changes, counted from 1.
    #[cfg(test)]
    pub fn place(&self) -> (usize, usize) {
        let count = self
            .content
            .value
            .as_ref()
            .map_or(0, |content| content.changes.len());
        (self.at_change.map_or(0, |at| at + 1), count)
    }

    /// How many changed lines are selected.
    #[cfg(test)]
    pub fn selected_changes(&self, cx: &App) -> usize {
        match self.selection(cx) {
            Some(LineSelection::Lines(lines)) => lines.len(),
            _ => 0,
        }
    }

    #[cfg(test)]
    pub fn edited_text(&self, cx: &App) -> Option<String> {
        Some(self.edited(cx)?.read(cx).result(cx).to_string())
    }

    /// Shows another file, or nothing.
    pub fn show(&mut self, target: Option<DiffTarget>, cx: &mut Context<Self>) {
        if self.target == target && self.pair.is_none() {
            return;
        }
        self.target = target;
        self.pair = None;
        self.restart(cx);
    }

    /// Compares two files that need not belong to a repository.
    pub fn show_pair(&mut self, pair: Option<Pair>, cx: &mut Context<Self>) {
        if pair.is_some() && self.pair == pair {
            // Keeps the place in the text
            self.reload(cx);
            return;
        }
        self.target = None;
        self.pair = pair;
        self.pair_encoding = None;
        self.restart(cx);
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.found = None;
        self.forget_rows();
        self.at_change = None;
        self.reach = Reach::Short;
        self.sides = None;
        self.content.clear();
        self.diff.update(cx, |diff, cx| diff.set_files([], cx));
        // Work that is not saved comes back into view with its file
        self.editing = self.draft(cx).is_some_and(|draft| draft.read(cx).touched);
        self.load(cx);
        cx.notify();
    }

    /// Tells whether the workspace shows nothing but this diff.
    pub fn set_full(&mut self, full: bool, cx: &mut Context<Self>) {
        self.full = full;
        cx.notify();
    }

    #[cfg(test)]
    pub fn is_full(&self) -> bool {
        self.full
    }

    /// Whether there is a file on show.
    pub fn is_open(&self) -> bool {
        self.target.is_some() || self.pair.is_some()
    }

    /// The next file begins at its first change, or at its last one.
    pub fn arrive(&mut self, forward: bool) {
        self.arriving = Some(forward);
    }

    /// Shows a file of another folder, whose blocks can be taken over.
    pub fn show_elsewhere(&mut self, elsewhere: Elsewhere, target: DiffTarget, cx: &mut Context<Self>) {
        let folder = self.elsewhere.as_ref().map(|elsewhere| &elsewhere.folder);
        let same = folder == Some(&elsewhere.folder) && self.target.as_ref() == Some(&target);
        self.elsewhere = Some(elsewhere);
        if same {
            self.reload(cx);
        } else {
            self.target = None;
            self.show(Some(target), cx);
        }
    }

    /// Whether what is on screen may be replaced any moment.
    #[cfg(test)]
    pub fn is_loading(&self) -> bool {
        self.content.is_loading()
    }

    /// Reads the same file again, keeping the scroll position. An unchanged diff is left alone.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if !self.is_open() {
            return;
        }
        self.drafts_due = true;
        let generation = self.content.begin();
        let options = DiffOptions {
            whitespace: self.whitespace,
            max_lines: MAX_LINES,
            ..DiffOptions::default()
        };
        let shown = self.content.value.clone();
        let (encoding, reach) = (self.chosen_encoding(cx), self.reach);
        let reader = self.reader(cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let view = match reader {
                        Reader::Pair(pair) => pair.view(options, encoding.as_deref(), reach)?,
                        Reader::Repo(open, target) => open()?.file_view(
                            &target.source,
                            &target.path,
                            options,
                            encoding.as_deref(),
                            reach,
                        )?,
                        Reader::Nothing => return Err(GitError::invalid("nothing to read")),
                    };
                    match shown {
                        Some(shown) if shown.read == view => Ok(shown),
                        _ => PreparedDiff::new(view),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| this.install(generation, result, cx));
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.content.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Where the sides come from, to be used in the background.
    fn reader(&self, cx: &App) -> Reader {
        if let Some(pair) = &self.pair {
            return Reader::Pair(pair.clone());
        }
        let (Some(repo), Some(target)) = (&self.repo, &self.target) else {
            return Reader::Nothing;
        };
        let (repo, offline) = (repo.read(cx).repo.clone(), self.offline);
        let folder = self
            .elsewhere
            .as_ref()
            .and_then(|elsewhere| elsewhere.folder.clone());
        let open = move || {
            let repo = match folder {
                Some(folder) => Repository::open(folder)?,
                None => repo,
            };
            Ok(if offline { repo.offline() } else { repo })
        };
        Reader::Repo(Box::new(open), target.clone())
    }

    /// `None` recognizes the encoding.
    fn chosen_encoding(&self, cx: &App) -> Option<String> {
        if self.pair.is_some() {
            return self.pair_encoding.clone();
        }
        let root = self.repo.as_ref()?.read(cx).path();
        let known = settings(cx).encoding_of(&root, &self.target.as_ref()?.path);
        known.map(str::to_owned)
    }

    fn choose_encoding(&mut self, encoding: Option<String>, cx: &mut Context<Self>) {
        if self.pair.is_some() {
            self.pair_encoding = encoding;
        } else if let (Some(repo), Some(target)) = (&self.repo, &self.target) {
            let root = repo.read(cx).path();
            update_settings(cx, |settings| {
                settings.remember_encoding(&root, &target.path, encoding);
            });
        }
        self.reload(cx);
        cx.notify();
    }

    fn set_whitespace(&mut self, whitespace: Whitespace, cx: &mut Context<Self>) {
        self.whitespace = whitespace;
        self.reload(cx);
        cx.emit(DiffPaneEvent::Looked);
        cx.notify();
    }

    fn install(
        &mut self,
        generation: u64,
        result: gitxium_core::Result<Arc<PreparedDiff>>,
        cx: &mut Context<Self>,
    ) {
        let before = self.content.value.clone();
        if !self.content.finish(generation, result) {
            return;
        }
        cx.notify();
        let Some(after) = self.content.value.clone() else {
            return;
        };
        if before.as_ref().is_some_and(|before| Arc::ptr_eq(before, &after)) {
            // Two versions of an image have the same diff, which only says that they differ
            self.show_sides(&after, cx);
            return;
        }
        if let Some((bar, _)) = &self.find {
            self.found = None;
            bar.update(cx, |bar, cx| bar.refresh(cx));
        }
        self.at_change = None;
        // Rows of the previous diff mean other lines in this one
        self.forget_rows();
        self.show_sides(&after, cx);
        self.diff.update(cx, |diff, cx| {
            let line = before.and_then(|_| diff.top_visible_line(DiffSide::Modified));
            diff.set_files(after.view.clone(), cx);
            if let Some(line) = line.filter(|line| line.line() > 1 && diff.has_line(line)) {
                diff.scroll_to_line(line, cx);
            }
        });
        if let Some(forward) = self.arriving.take()
            && !after.changes.is_empty()
        {
            self.go_to_change(if forward { 0 } else { after.changes.len() - 1 }, cx);
        }
    }

    /// Files without text show their bytes or their images instead.
    fn show_sides(&mut self, content: &PreparedDiff, cx: &mut Context<Self>) {
        let file = content.file();
        if !file.binary || file.change.is_submodule {
            self.sides = None;
            return;
        }
        let (reader, old_path) = (self.reader(cx), file.change.old_path.clone());
        let view = self.sides.get_or_insert_with(|| cx.new(SidesView::new));
        view.update(cx, |view, cx| view.load(reader, old_path, cx));
    }

    // ---- From change to change ----

    fn go_to_change(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(change) = self
            .content
            .value
            .as_ref()
            .and_then(|content| content.changes.get(ix))
        else {
            return;
        };
        self.at_change = Some(ix);
        let line = change.first.clone();
        self.diff.update(cx, |diff, cx| diff.scroll_to_line(line, cx));
        cx.notify();
    }

    /// Goes to the next or previous change, and on to the neighbouring file after the last one.
    pub fn step_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(sides) = &self.sides
            && sides.update(cx, |sides, cx| sides.step(forward, cx))
        {
            return;
        }
        let count = self
            .content
            .value
            .as_ref()
            .map_or(0, |content| content.changes.len());
        match self.next_change(forward, cx) {
            Some(ix) => self.go_to_change(ix, cx),
            None if self.walks => cx.emit(DiffPaneEvent::Leave { forward }),
            None if count > 0 => self.go_to_change(if forward { 0 } else { count - 1 }, cx),
            None => {}
        }
    }

    fn next_change(&self, forward: bool, cx: &App) -> Option<usize> {
        let changes = &self.content.value.as_ref()?.changes;
        let next = match self.at_change {
            Some(at) if forward => at + 1,
            Some(at) => at.checked_sub(1)?,
            None => {
                let top = self.diff.read(cx).top_visible_line(DiffSide::Modified);
                let top = top.map_or(0, |line| line.line());
                if forward {
                    changes.partition_point(|change| change.new_line <= top)
                } else {
                    changes
                        .partition_point(|change| change.new_line < top)
                        .checked_sub(1)?
                }
            }
        };
        (next < changes.len()).then_some(next)
    }

    /// Reads the unchanged lines of a long file as well.
    fn read_rest(&mut self, cx: &mut Context<Self>) {
        self.reach = Reach::Whole;
        self.reload(cx);
        cx.notify();
    }

    fn has_unread(&self) -> bool {
        let content = self.content.value.as_ref();
        content.is_some_and(|content| content.read.rest == Rest::Unread)
    }

    /// Whether all unchanged lines are shown.
    fn is_unfolded(&self, cx: &App) -> bool {
        self.diff.read(cx).context_lines().is_none()
    }

    fn set_unfolded(&mut self, unfolded: bool, cx: &mut Context<Self>) {
        let lines = (!unfolded).then(|| Look::of(cx).context);
        self.diff.update(cx, |diff, cx| {
            diff.set_context_lines(lines, cx);
            if !unfolded {
                diff.collapse_unchanged(cx);
            }
        });
        cx.emit(DiffPaneEvent::Looked);
        cx.notify();
    }

    pub fn look(&self, cx: &App) -> DiffLook {
        DiffLook {
            unfolded: self.is_unfolded(cx),
            whitespace: (self.whitespace != self.usual_whitespace).then_some(self.whitespace),
        }
    }

    pub fn unpack(&mut self, look: &DiffLook, cx: &mut Context<Self>) {
        if look.unfolded {
            self.set_unfolded(true, cx);
        }
        if let Some(whitespace) = look.whitespace {
            self.set_whitespace(whitespace, cx);
        }
    }

    fn is_staged(&self) -> Option<bool> {
        match self.target.as_ref()?.source {
            DiffSource::Unstaged => Some(false),
            DiffSource::Staged => Some(true),
            _ => None,
        }
    }

    /// Core's line indices are only valid for the default diff options.
    fn allows_partial(&self) -> bool {
        !self.readonly
            && self.whitespace == Whitespace::Exact
            && self
                .content
                .value
                .as_ref()
                .is_some_and(|content| !content.file().lossy && !content.file().truncated)
    }

    /// Takes parts of this file over; `None` while its lines are not what core counts.
    fn take(&self) -> Option<TakePart> {
        let content = self.content.value.as_ref()?;
        let take = self.elsewhere.as_ref()?.take.clone()?;
        (self.whitespace == Whitespace::Exact && !content.file().truncated).then_some(take)
    }

    // ---- Selected lines ----

    /// Whether lines can be selected for a command. Elsewhere the pointer only picks text.
    fn picks_lines(&self) -> bool {
        self.has_text() && (self.take().is_some() || self.is_staged().is_some() && self.allows_partial())
    }

    fn row(&self, side: DiffSide, line: usize) -> Option<usize> {
        patch::row_of(self.content.value.as_ref()?.read.hunks(), side, line)
    }

    fn forget_rows(&mut self) {
        self.picked.clear();
        self.range = None;
        self.anchor = None;
        self.pressed = None;
    }

    /// The selected rows, however they were selected.
    fn rows(&self, cx: &App) -> BTreeSet<usize> {
        let Some(content) = &self.content.value else {
            return BTreeSet::new();
        };
        if !self.picked.is_empty() {
            return self.picked.clone();
        }
        let diff = self.diff.read(cx);
        if let Some(range) = diff.selected_lines() {
            return patch::covered_rows(content.read.hunks(), &range);
        }
        // Text picked within a line stands for that line
        let line = self.anchor.filter(|_| self.picks_lines());
        line.filter(|_| !diff.selected_text(cx).is_empty())
            .into_iter()
            .collect()
    }

    /// Selects exactly these rows. Where a range of the component covers them it is used, as the keyboard extends that.
    fn set_rows(&mut self, rows: BTreeSet<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(content) = self.content.value.clone() else {
            return;
        };
        let Some(view) = &content.view else {
            return;
        };
        let across = self.diff.read(cx).mode() == DiffMode::Unified;
        let range = patch::range_of(content.read.hunks(), view.path(), &rows, across);
        self.picked = if range.is_some() { BTreeSet::new() } else { rows };
        self.range = range.clone();
        TextSelection::clear(window, cx);
        // The component hears of the cleared text later and would drop lines that are selected before that
        cx.defer_in(window, move |this, _, cx| {
            this.range = range.clone();
            this.diff
                .update(cx, |diff, cx| diff.set_selected_lines(range, cx));
            cx.notify();
        });
        cx.notify();
    }

    /// A press with the primary key adds a line or takes it out again, with Shift it selects up to that line.
    /// Returns whether the press was one of these.
    fn press_with_key(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (add, extend) = (event.modifiers.secondary(cx), event.modifiers.shift);
        if event.button != MouseButton::Left || !(add || extend) || !self.picks_lines() {
            return false;
        }
        let line = self.hovered.line();
        let Some(row) = line.and_then(|line| self.row(line.side(), line.line())) else {
            return false;
        };
        let Some(content) = self.content.value.clone() else {
            return false;
        };
        let rows = if extend {
            let start = *self.anchor.get_or_insert(row);
            self.span(start, row, cx)
        } else {
            // This very press has made the component forget its range
            let mut rows = match &self.range {
                Some(range) => patch::covered_rows(content.read.hunks(), range),
                None => self.picked.clone(),
            };
            if !rows.remove(&row) {
                rows.insert(row);
            }
            self.anchor = Some(row);
            rows
        };
        self.pressed = None;
        self.set_rows(rows, window, cx);
        self.focus(window, cx);
        true
    }

    /// A plain press on a line begins a new selection. Told before the component hears of the press, so that lines
    /// selected afterwards are known to be its own.
    fn press(&mut self, cx: &mut Context<Self>) {
        // Buttons between the lines keep their presses to themselves
        self.pressed = None;
        if self.hovered.line().is_some() && self.picks_lines() {
            self.picked.clear();
            self.range = None;
            self.diff.update(cx, |diff, cx| diff.set_selected_lines(None, cx));
            cx.notify();
        }
    }

    /// Everything between two rows. Side by side only the lines on the side of the first one are next to each other.
    fn span(&self, from: usize, to: usize, cx: &App) -> BTreeSet<usize> {
        let mut rows: BTreeSet<usize> = (from.min(to)..=from.max(to)).collect();
        let content = self.content.value.as_ref();
        if self.diff.read(cx).mode() == DiffMode::Split
            && let Some(content) = content
        {
            let lines: Vec<&DiffLine> = content.lines().collect();
            let kind = |row: usize| lines.get(row).map(|line| line.kind);
            let ends = [kind(from), kind(to)];
            let other = match ends {
                _ if ends.contains(&Some(LineKind::Removed)) && ends.contains(&Some(LineKind::Added)) => None,
                _ if ends.contains(&Some(LineKind::Removed)) => Some(LineKind::Added),
                _ if ends.contains(&Some(LineKind::Added)) => Some(LineKind::Removed),
                _ => None,
            };
            rows.retain(|row| other.is_none() || kind(*row) != other);
        }
        rows
    }

    /// The button went up: a click selects its line, and text picked over several lines becomes these lines.
    fn release(&mut self, clicks: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pressed) = self.pressed.take() else {
            return;
        };
        if !self.picks_lines() {
            return;
        }
        let Some(content) = self.content.value.clone() else {
            return;
        };
        let Some(start) = self.row(pressed.side(), pressed.line()) else {
            return;
        };
        let text = self.diff.read(cx).selected_text(cx);
        let hovered = self.hovered.line();
        let end = match hovered.and_then(|line| self.row(line.side(), line.line())) {
            Some(end) => end,
            // Outside of the text, where it may have scrolled on
            None => patch::text_end(content.read.hunks(), start, pressed.side(), &text),
        };
        self.anchor = Some(start);
        if start != end || text.is_empty() && clicks == 1 {
            let rows = self.span(start, end, cx);
            self.set_rows(rows, window, cx);
        }
        cx.notify();
    }

    /// The component copies its own selection; lines selected one by one are only known here.
    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        match &self.content.value {
            Some(content) if !self.picked.is_empty() && !self.editing => {
                let text = copy_rows(&content.read, &self.picked, false);
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            _ => cx.propagate(),
        }
    }

    fn selection(&self, cx: &App) -> Option<LineSelection> {
        let content = self.content.value.as_ref()?;
        let rows = self.rows(cx);
        if rows.is_empty() {
            return None;
        }
        let selection = select_rows(&content.file().hunks, content.read.hunks(), &rows);
        match &selection {
            LineSelection::Lines(lines) if lines.is_empty() => None,
            _ => Some(selection),
        }
    }

    fn apply(&mut self, action: Partial, selection: LineSelection, cx: &mut Context<Self>) {
        // While a newer diff is loading, the indices on screen may no longer match the file
        if self.content.is_loading() {
            return;
        }
        let Some(target) = &self.target else {
            return;
        };
        let path = target.path.clone();
        // Another action may still be waiting for the repository, so what is on screen goes along
        let (Some(seen), Some(repo)) = (self.content.value.clone(), self.repo.clone()) else {
            return;
        };
        if let (Partial::Commit, LineSelection::Lines(lines)) = (action, &selection) {
            // The lines stay selected, as nothing happens to them before there is a message
            cx.emit(DiffPaneEvent::Commit(StagedLines {
                path,
                lines: lines.clone(),
                seen: seen.file().hunks.clone(),
            }));
            return;
        }
        self.forget_rows();
        self.diff.update(cx, |diff, cx| diff.set_selected_lines(None, cx));
        let (op, edit) = match action {
            Partial::Stage => (Op::quiet("stage.lines"), LineEdit::Stage),
            Partial::Unstage => (Op::quiet("unstage.lines"), LineEdit::Unstage),
            Partial::Discard => (Op::new("discard.lines"), LineEdit::Discard),
            // Whole hunks are not offered for this
            Partial::Commit => return,
            Partial::Stash => {
                commands::run(&repo, Op::new("stash.lines"), cx, move |repo| {
                    repo.stash_lines(&path, &selection, &seen.file().hunks, None)
                });
                return;
            }
        };
        commands::run(&repo, op, cx, move |repo| {
            repo.edit_seen_lines(edit, &path, &selection, &seen.file().hunks)
        });
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if let Some(draft) = self.edited(cx) {
            let editor = draft.update(cx, |draft, cx| draft.editor(window, cx));
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        } else if self.has_text() {
            self.diff.read(cx).focus_handle(cx).focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    fn has_text(&self) -> bool {
        let content = self.content.value.as_ref();
        content.is_some_and(|content| content.view.is_some())
    }

    /// Finds text in the shown diff.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.edited(cx) {
            let editor = draft.update(cx, |draft, cx| draft.editor(window, cx));
            editor.update(cx, |editor, cx| editor.open_search(false, cx));
            return;
        }
        find::show(|this: &mut Self| &mut this.find, self, Self::on_find, window, cx);
    }

    fn on_find(
        &mut self,
        bar: Entity<FindBar>,
        event: &FindEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FindEvent::Query(query) => {
                let Some(content) = self.content.value.clone() else {
                    return;
                };
                let query = query.clone();
                let work = move || {
                    content
                        .lines()
                        .enumerate()
                        .filter(|(_, line)| find::contains(&line.text, &query))
                        .map(|(ix, _)| ix)
                        .collect()
                };
                bar.update(cx, |bar, cx| bar.search(0, work, cx));
            }
            FindEvent::Go(ix) => {
                let query = bar.read(cx).query(cx);
                let found = self.content.value.as_ref().and_then(|content| {
                    let line = content.lines().nth(*ix)?;
                    Some((position(content, line)?, span(&line.text, &query)))
                });
                if let Some((line, _)) = &found {
                    self.diff
                        .update(cx, |diff, cx| diff.scroll_to_line(line.clone(), cx));
                }
                self.found = found;
            }
            FindEvent::Close => {
                self.found = None;
                self.focus(window, cx);
            }
        }
    }

    /// The file on show, as an object for menus.
    pub fn file_target(&self) -> Option<Target> {
        // Commands would look for the file in this folder
        if self
            .elsewhere
            .as_ref()
            .is_some_and(|elsewhere| elsewhere.folder.is_some())
        {
            return None;
        }
        let source = match &self.target.as_ref()?.source {
            DiffSource::Unstaged | DiffSource::Local { commit: None, .. } => FileSource::Unstaged,
            DiffSource::Staged => FileSource::Staged,
            DiffSource::Worktree => FileSource::Worktree,
            DiffSource::Commit { id }
            | DiffSource::Range { to: id, .. }
            | DiffSource::Restoring { id }
            | DiffSource::Local { commit: Some(id), .. } => FileSource::Commit(id.clone()),
        };
        let files = vec![self.content.value.as_ref()?.file().change.clone()];
        Some(Target::new(
            self.repo.as_ref()?,
            Object::Files(Files::new(source, files)),
        ))
    }

    /// Why lines cannot be staged and so on right now.
    fn partial_check(&self, cx: &App) -> Result<(), String> {
        let content = self.content.value.as_ref();
        let content = content.ok_or_else(|| t!("app.reason.loading"))?;
        if self.content.is_loading() {
            Err(t!("app.reason.loading"))
        } else if self.whitespace != Whitespace::Exact {
            Err(t!("app.reason.whitespace_ignored"))
        } else if content.file().lossy {
            Err(t!("app.reason.not_utf8"))
        } else if content.file().truncated {
            Err(t!("app.reason.truncated"))
        } else if self.selection(cx).is_none() {
            Err(t!("app.reason.no_lines"))
        } else {
            Ok(())
        }
    }

    /// A right click on another line is about that line, inside the selection about all of it.
    fn point_at(&mut self, cx: &mut Context<Self>) {
        let Some(line) = self.hovered.line() else {
            return;
        };
        let Some(row) = self.row(line.side(), line.line()) else {
            return;
        };
        // Text picked within a line is a selection of its own
        let diff = self.diff.read(cx);
        let has_lines = !self.picked.is_empty() || diff.selected_lines().is_some();
        let has_text = !has_lines && !diff.selected_text(cx).is_empty();
        if has_text || self.rows(cx).contains(&row) {
            return;
        }
        let single = DiffLineRange::new(line.path().clone(), line.side(), line.line(), line.line());
        self.picked.clear();
        self.range = Some(single.clone());
        self.anchor = Some(row);
        self.diff
            .update(cx, |diff, cx| diff.set_selected_lines(Some(single), cx));
    }

    fn line_menu(&self, menu: PopupMenu, owner: &WeakEntity<Self>, cx: &App) -> PopupMenu {
        let Some(content) = self.content.value.clone() else {
            return menu;
        };
        let range = self.diff.read(cx).selected_lines();
        let picked = self.diff.read(cx).selected_text(cx);
        let rows = self.rows(cx);
        let has_lines = if rows.is_empty() {
            Err(t!("app.reason.no_lines"))
        } else {
            Ok(())
        };
        // A remark is about one place
        let has_range = match &range {
            None if !self.picked.is_empty() => Err(t!("app.reason.scattered_lines")),
            None => Err(t!("app.reason.no_lines")),
            Some(_) => Ok(()),
        };
        let count = self.selection(cx).map_or(0, |selection| match selection {
            LineSelection::Lines(lines) => lines.len(),
            _ => 0,
        });
        let mut menu = menu;
        if count > 0 {
            menu = menu.label(t!("app.diff.selected", count = count));
        }
        if let Some(staged) = self.is_staged().filter(|_| !self.readonly) {
            let check = self.partial_check(cx);
            // A click on the entry may already clear the selection, so the menu keeps the lines it is about.
            // They are indices into this very diff and mean nothing in a newer one.
            let lines = self.selection(cx);
            let run = |action: Partial| {
                let (owner, lines, content) = (owner.clone(), lines.clone(), content.clone());
                move |window: &mut Window, cx: &mut App| {
                    let _ = owner.update(cx, |this, cx| {
                        let current = this.content.value.as_ref();
                        let same = current.is_some_and(|current| Arc::ptr_eq(current, &content));
                        if let Some(lines) = lines.clone().filter(|_| same && !this.content.is_loading()) {
                            this.apply(action, lines, cx);
                        } else {
                            window.push_notification(Notification::warning(t!("app.reason.changed")), cx);
                        }
                    });
                }
            };
            menu = if staged {
                menu.item(own_item(
                    t!("app.diff.unstage_lines"),
                    &check,
                    run(Partial::Unstage),
                ))
                .when(self.commits, |menu| {
                    menu.item(own_item(t!("diff.commit_lines"), &check, run(Partial::Commit)))
                })
            } else {
                menu.item(own_item(t!("app.diff.stage_lines"), &check, run(Partial::Stage)))
                    .item(own_item(t!("repo.stash.lines"), &check, run(Partial::Stash)))
                    .item(own_item(
                        t!("app.diff.discard_lines"),
                        &check,
                        run(Partial::Discard),
                    ))
            }
            .separator();
        } else if let Some(take) = self.take()
            && let Some(lines) = self.selection(cx)
        {
            let content = content.clone();
            menu = menu
                .item(
                    PopupMenuItem::new(t!("app.handover.take_lines"))
                        .on_click(move |_, window, cx| take(lines.clone(), content.clone(), window, cx)),
                )
                .separator();
        }
        let text = if picked.is_empty() {
            copy_rows(&content.read, &rows, false)
        } else {
            picked
        };
        let has_text = if text.is_empty() {
            has_lines.clone()
        } else {
            Ok(())
        };
        let numbered = copy_rows(&content.read, &rows, true);
        let write = |text: String| {
            move |_: &mut Window, cx: &mut App| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            }
        };
        let menu = menu
            .item(own_item(t!("app.diff.copy"), &has_text, write(text)))
            .item(own_item(
                t!("app.diff.copy_numbered"),
                &has_lines,
                write(numbered),
            ));
        let menu = match self.annotate_item(&content, range, &has_range) {
            Some(annotate) => menu.item(annotate),
            None => menu,
        };
        let Some(mut target) = self.file_target().filter(|_| !self.readonly) else {
            return menu;
        };
        if let Object::Files(files) = &mut target.object {
            // Line numbers of the index or of a commit do not hold for the file on disk
            let on_disk = matches!(files.source, FileSource::Unstaged | FileSource::Worktree);
            let first = rows.first().and_then(|row| content.lines().nth(*row));
            files.line = first.filter(|_| on_disk).and_then(|line| line.new_line);
        }
        items(
            menu.separator(),
            &[
                &registry::BLAME_LINE,
                &registry::OPEN_FILE,
                &registry::REVEAL_FILE,
            ],
            &target,
            cx,
        )
    }

    /// Keeps a remark about the selected lines for whoever changes the code next.
    fn annotate_item(
        &self,
        content: &Arc<PreparedDiff>,
        range: Option<DiffLineRange>,
        check: &Result<(), String>,
    ) -> Option<PopupMenuItem> {
        let (repo, content) = (self.repo.clone()?, content.clone());
        let source = self
            .target
            .as_ref()
            .map(|target| super::annotations::source_name(&target.source));
        Some(own_item(t!("hosting.note.add"), check, move |window, cx| {
            if let (Some(range), Some(source)) = (&range, &source) {
                super::annotations::add(&repo, &content.read, range, (source.clone(), None), window, cx);
            }
        }))
    }

    /// Commands for the selected lines. Without any it tells how to select them and keeps its place: if it came and went,
    /// the text would jump under the pointer with every click.
    fn render_selection_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.picks_lines() {
            return None;
        }
        let bar = h_flex()
            .id("selection-bar")
            .test_support()
            // A press on its buttons is about the selection and must not clear it
            .keep_text_selection("keep-lines")
            .h_9()
            .flex_none()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm();
        let text = |text: String| div().flex_1().min_w_0().truncate().child(text);
        let Some(LineSelection::Lines(lines)) = self.selection(cx) else {
            let key = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl" };
            let hint = text(t!("diff.select_hint", key = key));
            return Some(
                bar.text_color(cx.theme().muted_foreground)
                    .child(hint)
                    .into_any_element(),
            );
        };
        let bar = bar
            .bg(common::selection(cx))
            .child(text(t!("app.diff.selected", count = lines.len())));
        if let Some(take) = self.take() {
            let button = Button::new("take-lines")
                .small()
                .primary()
                .label(t!("app.handover.take_lines"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let (Some(lines), Some(content)) = (this.selection(cx), this.content.value.clone()) {
                        take(lines, content, window, cx);
                    }
                }));
            return Some(bar.child(button).into_any_element());
        }
        let button = |id: &'static str, label: String, action: Partial| {
            Button::new(id)
                .small()
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(selection) = this.selection(cx) {
                        this.apply(action, selection, cx);
                    }
                }))
        };
        let bar = if self.is_staged()? {
            bar.child(button("stage-lines", t!("app.diff.unstage_lines"), Partial::Unstage).primary())
                .when(self.commits, |bar| {
                    bar.child(button("commit-lines", t!("diff.commit_lines"), Partial::Commit))
                })
        } else {
            bar.child(button("stage-lines", t!("app.diff.stage_lines"), Partial::Stage).primary())
                .child(button("stash-lines", t!("repo.stash.lines"), Partial::Stash))
                .child(button(
                    "discard-lines",
                    t!("app.diff.discard_lines"),
                    Partial::Discard,
                ))
        };
        Some(bar.into_any_element())
    }

    /// Puts a bar with the commands for the whole hunk above each one.
    fn with_hunk_bars(
        &self,
        diff: Diff,
        content: &Arc<PreparedDiff>,
        staged: bool,
        cx: &mut Context<Self>,
    ) -> Diff {
        // Without lines around the changes, the one above a hunk is folded away
        let is_bare = self.diff.read(cx).context_lines() == Some(0);
        let bars = content.hunk_bars(is_bare).into_iter().enumerate();
        let bars = bars.map(|(ix, place)| match place {
            HunkBar::Top(path) => DiffAnnotation::file(("hunk-bar", ix), path),
            HunkBar::Below(line) => DiffAnnotation::line(("hunk-bar", ix), line),
        });
        let count = content.anchors.len();
        let owner = cx.entity().downgrade();
        diff.annotations(bars).render_annotation(move |bar, _, cx| {
            let ElementId::NamedInteger(_, ix) = bar.id() else {
                return div().into_any_element();
            };
            let ix = usize::try_from(*ix).unwrap_or_default();
            let button = |name: &'static str, label: String, action: Partial| {
                let owner = owner.clone();
                let button = Button::new((name, ix)).xsmall().label(label);
                // What is lost and what is kept must not look alike
                let button = match action {
                    Partial::Stage => button.primary().outline(),
                    Partial::Discard => button.danger().outline(),
                    _ => button,
                };
                button.on_click(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.apply(action, LineSelection::Hunks(vec![ix]), cx);
                    });
                })
            };
            let bar = h_flex()
                .size_full()
                .gap_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().min_w_0().truncate().child(t!(
                    "app.diff.hunk_number",
                    number = ix + 1,
                    count = count
                )));
            let bar = if staged {
                bar.child(button(
                    "unstage-hunk",
                    t!("app.diff.unstage_hunk"),
                    Partial::Unstage,
                ))
            } else {
                bar.child(button("stage-hunk", t!("app.diff.stage_hunk"), Partial::Stage))
                    .child(button(
                        "discard-hunk",
                        t!("app.diff.discard_hunk"),
                        Partial::Discard,
                    ))
            };
            in_view(bar.into_any_element()).into_any_element()
        })
    }

    fn render_text(&self, content: &Arc<PreparedDiff>, cx: &mut Context<Self>) -> AnyElement {
        let hovered = self.hovered.clone();
        let path = content.view.as_ref().map(|view| view.path().clone());
        let picked = patch::stretches(content.read.hunks(), &path.unwrap_or_default(), &self.picked);
        let color = cx.theme().selection;
        let diff = Diff::new(&self.diff)
            .on_line_hover(move |line, _, cx| hovered.set(line, cx))
            .decorations(
                picked
                    .into_iter()
                    .map(|range| DiffDecoration::new(range).with_background(color)),
            )
            .header_visible(false)
            // One hunk with the whole file needs no heading; the folds tell how much is left out
            .hunk_separator(if content.read.whole.is_some() {
                DiffHunkSeparator::LineInfo
            } else {
                DiffHunkSeparator::Metadata
            })
            .soft_wrap(settings(cx).wrap_diff)
            .span_highlights(
                self.found
                    .clone()
                    .map(|(line, span)| DiffSpanHighlight::new(line, span)),
            );
        let take = self.take();
        let staged = self.is_staged().filter(|_| self.allows_partial());
        if staged.is_none() && take.is_none() {
            return diff.into_any_element();
        }
        let staged = staged.unwrap_or(false);
        if content.anchors.len() > MAX_MARKERS {
            return diff.into_any_element();
        }
        let owner = cx.entity().downgrade();
        let markers = content.anchors.iter().enumerate().map(|(ix, position)| {
            DiffGutterMarker::new(("hunk", ix), position.clone()).with_label(t!("app.diff.hunk_actions"))
        });
        let positions: Arc<[_]> = content.anchors.clone().into();
        let shown = content.clone();
        let diff = if take.is_none() {
            self.with_hunk_bars(diff, content, staged, cx)
        } else {
            diff
        };
        diff.gutter_markers(markers)
            .render_gutter_marker(move |marker, _, _| {
                let ix = positions
                    .iter()
                    .position(|position| position == marker.position())
                    .unwrap_or(0);
                let (owner, take, shown) = (owner.clone(), take.clone(), shown.clone());
                Button::new(("hunk-actions", ix))
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(Icon::new(if staged { IconName::Minus } else { IconName::Plus }))
                    .accessibility_label(marker.label().clone())
                    .tooltip(marker.label().clone())
                    .dropdown_menu(move |menu, _, _| {
                        if let Some(take) = take.clone() {
                            let shown = shown.clone();
                            return menu.item(PopupMenuItem::new(t!("app.handover.take_block")).on_click(
                                move |_, window, cx| {
                                    take(LineSelection::Hunks(vec![ix]), shown.clone(), window, cx);
                                },
                            ));
                        }
                        let item = |label: String, action: Partial| {
                            let owner = owner.clone();
                            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.apply(action, LineSelection::Hunks(vec![ix]), cx);
                                });
                            })
                        };
                        if staged {
                            menu.item(item(t!("app.diff.unstage_hunk"), Partial::Unstage))
                        } else {
                            menu.item(item(t!("app.diff.stage_hunk"), Partial::Stage))
                                .item(item(t!("repo.stash.hunk"), Partial::Stash))
                                .item(item(t!("app.diff.discard_hunk"), Partial::Discard).danger())
                        }
                    })
            })
            .into_any_element()
    }

    fn render_body(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if !self.is_open() {
            return common::empty(
                IconName::FileDiff,
                t!("app.diff.none_title"),
                t!("app.diff.none_hint"),
                cx,
            );
        }
        if let Some(content) = &self.content.value {
            if content.view.is_some() {
                let overview = settings(cx)
                    .diff_overview
                    .then(|| self.render_overview(content, cx));
                return h_flex()
                    .size_full()
                    .items_stretch()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_text(content, cx)),
                    )
                    .children(overview)
                    .into_any_element();
            }
            if let Some(sides) = &self.sides {
                return sides.clone().into_any_element();
            }
            let (title, hint) = if content.file().change.is_submodule {
                (t!("app.diff.submodule_title"), t!("app.diff.submodule_hint"))
            } else if self.pair.is_some() || self.whitespace != Whitespace::Exact {
                (t!("diff.same_title"), self.same_hint())
            } else {
                (t!("app.diff.no_text_title"), t!("app.diff.no_text_hint"))
            };
            return common::empty(IconName::File, title, hint, cx);
        }
        if let Some(error) = &self.content.error {
            if is_missing_object(error) {
                return super::content_pane::missing(cx);
            }
            let owner = cx.entity().downgrade();
            return common::error(
                "diff-error",
                error,
                move |_, cx| {
                    let _ = owner.update(cx, |this, cx| this.reload(cx));
                },
                window,
                cx,
            );
        }
        if self.content.is_slow() {
            return common::loading_rows(cx);
        }
        div().into_any_element()
    }
}

/// Lays out a bar in the part of its place that can be seen. At the start of a file that place is as wide as the longest
/// line and moves sideways with the text, which would take the buttons on the right out of view.
fn in_view(mut bar: AnyElement) -> impl IntoElement {
    canvas(
        move |place, window, cx| {
            let seen = window.content_mask().bounds;
            let left = place.left().max(seen.left() + BAR_PADDING);
            let right = place.right().min(seen.right() - BAR_PADDING).max(left);
            let area = size(right - left, place.size.height);
            bar.layout_as_root(area.into(), window, cx);
            bar.prepaint_at(point(left, place.top()), window, cx);
            bar
        },
        |_, mut bar, window, cx| bar.paint(window, cx),
    )
    // The component leaves more room around it than one line of commands needs
    .my(rems(-0.5))
    .w_full()
    .h(rems(1.25))
}

#[derive(Debug, Clone, Copy)]
enum Partial {
    Stage,
    Unstage,
    Discard,
    Stash,
    Commit,
}

/// The line under the pointer.
#[derive(Clone, Default)]
struct Hovered {
    line: Rc<RefCell<Option<DiffLinePosition>>>,
    /// Set during the event that brought the pointer here.
    fresh: Rc<Cell<bool>>,
}

impl Hovered {
    fn line(&self) -> Option<DiffLinePosition> {
        self.line.borrow().clone()
    }

    fn set(&self, line: Option<&DiffLinePosition>, cx: &mut App) {
        if line.is_some() {
            self.fresh.set(true);
            let fresh = self.fresh.clone();
            cx.defer(move |_| fresh.set(false));
        } else if self.fresh.get() {
            // Going from line to line, the new one may be told before the old one is left
            return;
        }
        *self.line.borrow_mut() = line.cloned();
    }
}

fn position(content: &PreparedDiff, line: &DiffLine) -> Option<DiffLinePosition> {
    patch::position(content.view.as_ref()?.path(), line)
}

/// Where the text is in the line; the whole line when upper and lower case differ in length.
fn span(text: &str, query: &str) -> Range<usize> {
    let lower = text.to_lowercase();
    match lower.find(query) {
        Some(start) if lower.len() == text.len() && text.is_char_boundary(start) => {
            start..(start + query.len()).min(text.len())
        }
        _ => 0..text.len(),
    }
}

/// Reads the sides of a diff. Opening another folder takes git, so that waits for the background.
enum Reader {
    Pair(Pair),
    Repo(
        Box<dyn FnOnce() -> gitxium_core::Result<Repository> + Send>,
        DiffTarget,
    ),
    Nothing,
}

/// How the settings want changes to be shown.
pub struct Look {
    pub mode: DiffMode,
    pub unit: Option<DiffInlineUnit>,
    /// Unchanged lines around each change.
    pub context: usize,
}

impl Look {
    pub fn of(cx: &App) -> Self {
        let settings = settings(cx);
        Self {
            mode: if settings.split_diff {
                DiffMode::Split
            } else {
                DiffMode::Unified
            },
            unit: match settings.diff_emphasis {
                Emphasis::Line => None,
                Emphasis::Word => Some(DiffInlineUnit::Word),
                Emphasis::Character => Some(DiffInlineUnit::Character),
            },
            context: settings.diff_context.clamp(*CONTEXT.start(), *CONTEXT.end()),
        }
    }
}

impl Render for DiffPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.drafts_due) {
            self.check_drafts(window, cx);
        }
        if self.focus.is_focused(window) && self.has_text() {
            // The text has arrived, and with it the keys to scroll and select
            let text = self.diff.read(cx).focus_handle(cx);
            window.defer(cx, move |window, cx| text.focus(window, cx));
        }
        let owner = cx.entity().downgrade();
        let editor = self
            .edited(cx)
            .map(|draft| self.render_editor(&draft, window, cx));
        let is_editing = editor.is_some();
        v_flex()
            .id("diff-pane")
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(self.render_header(cx))
            .children(self.render_drafts(cx))
            .when(!is_editing, |this| {
                this.children(self.find.as_ref().map(|(bar, _)| bar.clone()))
                    .children(self.render_notices(cx))
            })
            .children(editor)
            .when(!is_editing, |this| {
                // The bar appears with the selection a right click makes. The click has to stay inside this element, or
                // its menu would not show
                this.child(
                    v_flex()
                        .id("diff-lines")
                        .test_support()
                        .flex_1()
                        .min_h_0()
                        .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            if event.button == MouseButton::Right {
                                this.point_at(cx);
                            } else if this.press_with_key(event, window, cx) {
                                cx.stop_propagation();
                            } else if event.button == MouseButton::Left {
                                this.press(cx);
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                // The line numbers select lines by themselves
                                let selects = this.diff.read(cx).selected_lines().is_none();
                                this.pressed = this.hovered.line().filter(|_| selects && this.picks_lines());
                            }),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseUpEvent, window, cx| {
                                this.release(event.click_count, window, cx);
                            }),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseUpEvent, window, cx| {
                                this.release(event.click_count, window, cx);
                            }),
                        )
                        .on_action(cx.listener(Self::copy))
                        .children(self.render_selection_bar(cx))
                        .child(div().flex_1().min_h_0().child(self.render_body(window, cx)))
                        .context_menu(move |menu, _, cx| match owner.upgrade() {
                            Some(view) => view.read(cx).line_menu(menu, &owner, cx),
                            None => menu,
                        }),
                )
            })
    }
}
