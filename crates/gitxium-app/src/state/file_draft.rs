//! A file of the worktree while it is being edited next to its diff.
//!
//! Lives in the repository state, so that neither another file nor another window loses what was typed. Nothing is
//! written before the user saves, and then only over the version the text was started from.

use std::{cell::RefCell, ops::Range, rc::Rc, sync::Arc, time::Duration};

use gitxium_core::{
    edit::EditableFile,
    model::{DiffOptions, LineKind},
    pairs::{Pair, PairSide},
    view::Reach,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Hsla, SharedString, Subscription, Task, Window,
    component::{
        ActiveTheme as _,
        diff::DiffFile,
        input::{
            EditorState, InputEditsEvent, LineDecoration, LineDecorationProvider, Position, Rope, TabSize,
        },
    },
};

/// Changed lines are marked again this long after the last key.
const MARK_AFTER: Duration = Duration::from_millis(200);

/// Another version of the file on disk than the one the text was started from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outside {
    Changed(Box<EditableFile>),
    Deleted,
    /// No text any more, for example, so it cannot be taken over here.
    Other,
}

/// What a look at the disk found.
pub type Found = Result<Option<EditableFile>, gitxium_core::GitError>;

/// Colors the lines that differ from the old side of the diff.
struct ChangedLines {
    rows: Rc<RefCell<Vec<Range<usize>>>>,
    color: fn(&App) -> Hsla,
}

impl LineDecorationProvider for ChangedLines {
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

pub struct FileDraft {
    /// The version saving may replace.
    file: EditableFile,
    /// The old side of the diff.
    base: Option<Arc<str>>,
    /// Created when first shown, because it needs the window.
    editor: Option<Entity<EditorState>>,
    text: SharedString,
    /// Something was typed that is not saved.
    pub touched: bool,
    /// Grows with every edit, so that saving can tell whether more was typed meanwhile.
    pub revision: u64,
    pub saving: bool,
    /// Grows whenever saving begins or ends, which makes a look at the disk from before worthless.
    pub saves: u64,
    /// Nothing is written until the user has decided about it.
    pub outside: Option<Outside>,
    /// The next edit is the text from the disk, which nobody typed.
    following: bool,
    rows: Rc<RefCell<Vec<Range<usize>>>>,
    _mark: Task<()>,
    _edits: Option<Subscription>,
}

impl FileDraft {
    pub fn new(file: EditableFile, base: Option<String>) -> Self {
        Self {
            text: file.text.clone().into(),
            file,
            base: base.map(Into::into),
            editor: None,
            touched: false,
            revision: 0,
            saving: false,
            saves: 0,
            outside: None,
            following: false,
            rows: Rc::default(),
            _mark: Task::ready(()),
            _edits: None,
        }
    }

    pub fn file(&self) -> &EditableFile {
        &self.file
    }

    pub fn editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<EditorState> {
        if let Some(editor) = &self.editor {
            return editor.clone();
        }
        let hard_tabs = self.text.starts_with('\t') || self.text.contains("\n\t");
        let provider = Rc::new(ChangedLines {
            rows: self.rows.clone(),
            color: |cx| cx.theme().success.opacity(0.12),
        });
        let language = language(&self.file.path);
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs,
                })
                .soft_wrap(false)
                .default_value(self.text.clone());
            editor.create_line_decorations_collection(provider, cx);
            editor
        });
        self._edits = Some(cx.subscribe(&editor, |this, _, _: &InputEditsEvent, cx| {
            this.touched |= !std::mem::take(&mut this.following);
            this.revision += 1;
            this.mark_changes(MARK_AFTER, cx);
            cx.notify();
        }));
        self.editor = Some(editor.clone());
        self.mark_changes(Duration::ZERO, cx);
        editor
    }

    /// Keeps the text and drops the editor, which belongs to a window. The next one makes its own.
    pub fn leave_window(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.take() {
            self._edits = None;
            self.text = editor.read(cx).text().to_string().into();
        }
    }

    /// The text as it is now. Cheap; turning it into a string is not.
    pub fn result(&self, cx: &App) -> Rope {
        match &self.editor {
            Some(editor) => editor.read(cx).text().clone(),
            None => Rope::from(self.text.as_ref()),
        }
    }

    pub fn go_to(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let row = u32::try_from(line.saturating_sub(1)).unwrap_or(u32::MAX);
        self.editor(window, cx).update(cx, |editor, cx| {
            editor.set_cursor_position(Position::new(row, 0), window, cx);
        });
    }

    fn replace_all(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor(window, cx)
            .update(cx, |editor, cx| editor.replace_all(text, window, cx));
    }

    fn mark_changes(&mut self, after: Duration, cx: &mut Context<Self>) {
        let Some(base) = self.base.clone() else {
            return;
        };
        let text = self.result(cx);
        // Replacing the task drops the one for an earlier text
        self._mark = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let rows = cx
                .background_spawn(async move { changed_rows(&base, text.to_string()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                *this.rows.borrow_mut() = rows;
                cx.notify();
            });
        });
    }

    // ---- The file on disk ----

    /// Notes what the file on disk is by now. Without anything typed, the text simply follows it.
    pub fn look_outside(&mut self, found: Found, window: &mut Window, cx: &mut Context<Self>) {
        let known = |file: &EditableFile| file.version == self.file.version;
        let outside = match found {
            Ok(Some(file)) if known(&file) => None,
            Ok(Some(file)) => Some(Outside::Changed(Box::new(file))),
            Ok(None) if self.file.version.is_empty() => None,
            Ok(None) => Some(Outside::Deleted),
            Err(_) => Some(Outside::Other),
        };
        if self.outside == outside {
            return;
        }
        self.outside = outside;
        if !self.touched && matches!(self.outside, Some(Outside::Changed(_))) {
            self.take_outside(window, cx);
        }
        cx.notify();
    }

    /// Goes on with the text here; saving will replace the file on disk.
    pub fn keep_mine(&mut self, cx: &mut Context<Self>) {
        match self.outside.take() {
            Some(Outside::Changed(file)) => self.file.version = file.version,
            Some(Outside::Deleted) => self.file = self.file.clone().without_original(),
            // Nothing to agree to: it cannot be replaced from here
            other => self.outside = other,
        }
        cx.notify();
    }

    /// Takes over the text on disk. Undo in the editor brings back the one from before.
    pub fn take_outside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Outside::Changed(file)) = self.outside.take() else {
            return;
        };
        let text = file.text.clone();
        self.file = *file;
        match &self.editor {
            Some(editor) => {
                if *editor.read(cx).text() != text.as_str() {
                    self.following = true;
                    self.replace_all(text, window, cx);
                }
            }
            None => self.text = text.into(),
        }
        self.touched = false;
        cx.notify();
    }

    pub fn begin_save(&mut self, cx: &mut Context<Self>) {
        self.saving = true;
        self.saves += 1;
        cx.notify();
    }

    /// `None` when saving failed. Whatever was typed meanwhile remains to be saved.
    pub fn end_save(&mut self, saved: Option<EditableFile>, revision: u64, cx: &mut Context<Self>) {
        self.saving = false;
        self.saves += 1;
        if let Some(saved) = saved {
            self.file = saved;
            self.outside = None;
            self.touched = self.revision != revision;
        }
        cx.notify();
    }
}

/// The name of the language, found in the same way as for diffs.
fn language(path: &str) -> SharedString {
    let name = path.rsplit('/').next().unwrap_or(path);
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    if !name.chars().all(safe) {
        return "text".into();
    }
    let patch = format!("--- a/{name}\n+++ b/{name}\n@@ -1 +1 @@\n-a\n+b\n");
    let file = DiffFile::parse(&patch)
        .ok()
        .and_then(|files| files.into_iter().next());
    file.map_or_else(|| "text".into(), |file| file.language())
}

/// Rows of the text that the old version does not have.
fn changed_rows(base: &str, text: String) -> Vec<Range<usize>> {
    let pair = Pair {
        old: PairSide::Text(base.to_owned()),
        new: PairSide::Text(text),
        name: "text".into(),
    };
    let options = DiffOptions {
        context: 0,
        ..DiffOptions::default()
    };
    // Only colors depend on it
    let Ok(view) = pair.view(options, Some("UTF-8"), Reach::Short) else {
        return vec![];
    };
    let mut rows: Vec<Range<usize>> = vec![];
    for line in view.diff.hunks.iter().flat_map(|hunk| &hunk.lines) {
        let (LineKind::Added, Some(new)) = (line.kind, line.new_line) else {
            continue;
        };
        let row = new as usize - 1;
        match rows.last_mut().filter(|last| last.end == row) {
            Some(last) => last.end = row + 1,
            None => rows.push(row..row + 1),
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_that_differ_are_found() {
        let rows = |base: &str, text: &str| changed_rows(base, text.into());
        assert_eq!(rows("a\nb\nc\n", "a\nx\ny\nc\nz"), [1..3, 4..5]);
        assert!(rows("a\n", "a\n").is_empty());
        assert!(rows("a\nb\n", "a\n").is_empty());
    }

    #[test]
    fn languages_follow_the_name() {
        assert_eq!(language("src/main.rs").as_ref(), "rust");
        assert_eq!(language("说明 文件").as_ref(), "text");
    }
}
