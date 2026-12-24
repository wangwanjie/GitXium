//! Resolving one conflicted file: section by section, as a whole, or by editing the result.

use std::sync::Arc;

use gitxium_core::{
    conflict::Resolution,
    model::{ConflictFile, ConflictPart},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ListAlignment, ListState, ParentElement as _, Render, SharedString, Styled as _, TestSupportExt as _,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Textarea, TextareaState},
        scroll::Scrollbar,
        v_flex,
    },
    div, list,
    prelude::FluentBuilder as _,
    px,
};

use super::common;
use crate::{
    commands,
    icons::IconName,
    settings::settings,
    state::{Load, Op, RepoState, repo::SLOW_AFTER},
};

/// Longer sections are shortened on screen; the result always contains every line.
const MAX_SHOWN_LINES: usize = 200;
/// Unchanged lines shown around each conflict.
const CONTEXT_LINES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Ours,
    Theirs,
    Both,
}

/// Choices and edits that are not saved, for the window their tab moves to.
pub struct ConflictDraft {
    path: String,
    file: Arc<ConflictFile>,
    choices: Vec<Option<Choice>>,
    text: Option<String>,
}

pub struct ConflictView {
    repo: Entity<RepoState>,
    path: Option<String>,
    file: Load<Arc<ConflictFile>>,
    /// One entry per part; always `None` for common parts.
    choices: Vec<Option<Choice>>,
    /// The whole result as text once the user chose to edit it.
    editor: Option<Entity<TextareaState>>,
    list: ListState,
}

impl ConflictView {
    pub fn new(repo: Entity<RepoState>, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self {
            repo,
            path: None,
            file: Load::default(),
            choices: Vec::new(),
            editor: None,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
        }
    }

    /// `None` when nothing has been decided yet.
    pub fn pack(&self, cx: &App) -> Option<ConflictDraft> {
        let (Some(path), Some(file)) = (&self.path, &self.file.value) else {
            return None;
        };
        let text = self
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).value().to_string());
        let typed = text
            .as_ref()
            .is_some_and(|text| *text != compose(file, &self.choices));
        (typed || self.choices.iter().any(Option::is_some)).then(|| ConflictDraft {
            path: path.clone(),
            file: file.clone(),
            choices: self.choices.clone(),
            text,
        })
    }

    pub fn unpack(&mut self, draft: ConflictDraft, window: &mut Window, cx: &mut Context<Self>) {
        self.list.reset(draft.file.parts.len());
        self.path = Some(draft.path);
        self.file.value = Some(draft.file);
        self.choices = draft.choices;
        self.editor = draft.text.map(|text| Self::new_editor(text, window, cx));
        // The file is read again; the choices stay as long as it is the same
        self.load(cx);
        cx.notify();
    }

    fn new_editor(text: String, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextareaState> {
        let editor = cx.new(|cx| TextareaState::new(window, cx).default_value(text));
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        editor
    }

    /// Shows a file. The same path is read again, because a later rebase step may conflict there too.
    pub fn show(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.file.clear();
            self.choices.clear();
            self.editor = None;
            cx.notify();
        }
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let generation = self.file.begin();
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.conflict(&path).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let before = this.file.value.clone();
                if !this.file.finish(generation, result) {
                    return;
                }
                if let Some(file) = &this.file.value
                    && before.as_ref() != Some(file)
                {
                    this.choices = vec![None; file.parts.len()];
                    this.editor = None;
                    this.list.reset(file.parts.len());
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.file.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn unresolved(&self) -> usize {
        let Some(file) = &self.file.value else {
            return 0;
        };
        file.parts
            .iter()
            .zip(&self.choices)
            .filter(|(part, choice)| matches!(part, ConflictPart::Conflict { .. }) && choice.is_none())
            .count()
    }

    fn choose(&mut self, ix: usize, choice: Choice, cx: &mut Context<Self>) {
        if let Some(slot) = self.choices.get_mut(ix) {
            // Choosing the same side again takes the choice back
            *slot = Some(choice).filter(|choice| *slot != Some(*choice));
            self.list.remeasure_items(ix..ix + 1);
            cx.notify();
        }
    }

    fn resolve(&mut self, resolution: Resolution, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        commands::run(&self.repo, Op::new("conflict.resolve"), cx, move |repo| {
            repo.resolve_conflict(&path, &resolution)
        });
    }

    fn toggle_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.take().is_none()
            && let Some(file) = &self.file.value
        {
            let text = compose(file, &self.choices);
            let editor = Self::new_editor(text, window, cx);
            editor.update(cx, |editor, cx| editor.focus(window, cx));
            self.editor = Some(editor);
        }
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let text = match (&self.editor, &self.file.value) {
            (Some(editor), _) => editor.read(cx).value().to_string(),
            (None, Some(file)) => compose(file, &self.choices),
            (None, None) => return,
        };
        self.resolve(Resolution::Content(text), cx);
    }

    fn render_header(&self, file: &ConflictFile, cx: &mut Context<Self>) -> AnyElement {
        let simple = settings(cx).simple;
        let textual = is_textual(file);
        let whole = |id: &'static str, label: String, resolution: fn() -> Resolution| {
            Button::new(id)
                .small()
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| this.resolve(resolution(), cx)))
        };
        v_flex()
            .flex_none()
            .p_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(common::change_badge(
                        gitxium_core::model::ChangeKind::Conflicted,
                        cx,
                    ))
                    .child(common::path_label(&file.path, cx)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(describe(file, simple)),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(whole(
                        "take-ours",
                        if file.ours_deleted {
                            t!("app.conflict.delete_file")
                        } else {
                            t!("app.conflict.whole_ours")
                        },
                        || Resolution::Ours,
                    ))
                    .child(whole(
                        "take-theirs",
                        if file.theirs_deleted {
                            t!("app.conflict.delete_file")
                        } else {
                            t!("app.conflict.whole_theirs")
                        },
                        || Resolution::Theirs,
                    ))
                    .when(textual, |this| {
                        this.child(
                            Button::new("edit-result")
                                .small()
                                .icon(IconName::Pencil)
                                .label(t!("app.conflict.edit"))
                                .selected(self.editor.is_some())
                                .on_click(cx.listener(|this, _, window, cx| this.toggle_editor(window, cx))),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let edited = self.editor.as_ref().map(|editor| editor.read(cx).value());
        let (ready, text) = match edited {
            Some(text) if has_markers(&text) => (false, t!("app.conflict.markers_left")),
            Some(_) => (true, t!("app.conflict.ready")),
            None => match self.unresolved() {
                0 => (true, t!("app.conflict.ready")),
                count => (false, t!("app.conflict.remaining", count = count)),
            },
        };
        h_flex()
            .flex_none()
            .p_3()
            .gap_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(text),
            )
            .child(
                Button::new("save-resolution")
                    .primary()
                    .label(t!("app.conflict.save"))
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .into_any_element()
    }

    fn render_part(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(file) = self.file.value.clone() else {
            return div().into_any_element();
        };
        match file.parts.get(ix) {
            Some(ConflictPart::Common { text }) => {
                render_common(text, ix == 0, ix + 1 == file.parts.len(), cx)
            }
            Some(ConflictPart::Conflict { ours, theirs, .. }) => {
                self.render_conflict(ix, &file, ours, theirs, cx)
            }
            None => div().into_any_element(),
        }
    }

    fn render_conflict(
        &self,
        ix: usize,
        file: &ConflictFile,
        ours: &str,
        theirs: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let choice = self.choices.get(ix).copied().flatten();
        let (ours_color, theirs_color) = (cx.theme().chart_1, cx.theme().chart_2);
        let button = |id: &'static str, label: String, value: Choice| {
            Button::new((id, ix))
                .small()
                .label(label)
                .selected(choice == Some(value))
                .on_click(cx.listener(move |this, _, _, cx| this.choose(ix, value, cx)))
        };
        let side = |title: String, label: &str, text: &str, color: Hsla, used: bool, cx: &App| {
            v_flex()
                .flex_1()
                .min_w_0()
                .when(choice.is_some() && !used, |this| this.opacity(0.45))
                .child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .text_xs()
                        .bg(color.opacity(0.16))
                        .child(div().flex_none().font_semibold().child(title))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(label.to_owned()),
                        ),
                )
                .child(render_lines(text, Some(color.opacity(0.07)), cx))
        };
        div()
            .px_3()
            .py_2()
            .child(
                v_flex()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(if choice.is_some() {
                        cx.theme().border
                    } else {
                        cx.theme().warning
                    })
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .p_2()
                            .gap_2()
                            .flex_wrap()
                            .child(button("use-ours", t!("app.conflict.use_ours"), Choice::Ours))
                            .child(button(
                                "use-theirs",
                                t!("app.conflict.use_theirs"),
                                Choice::Theirs,
                            ))
                            .child(button("use-both", t!("app.conflict.use_both"), Choice::Both)),
                    )
                    .child(
                        h_flex()
                            .items_stretch()
                            .child(side(
                                t!("app.conflict.ours"),
                                &file.ours_label,
                                ours,
                                ours_color,
                                matches!(choice, Some(Choice::Ours | Choice::Both)),
                                cx,
                            ))
                            .child(div().w(px(1.)).flex_none().bg(cx.theme().border))
                            .child(side(
                                t!("app.conflict.theirs"),
                                &file.theirs_label,
                                theirs,
                                theirs_color,
                                matches!(choice, Some(Choice::Theirs | Choice::Both)),
                                cx,
                            )),
                    ),
            )
            .into_any_element()
    }
}

/// Whether the file can be merged section by section.
fn is_textual(file: &ConflictFile) -> bool {
    !file.binary && !file.ours_deleted && !file.theirs_deleted
}

fn describe(file: &ConflictFile, simple: bool) -> String {
    if file.ours_deleted || file.theirs_deleted {
        t!("app.conflict.deleted_hint")
    } else if file.binary {
        t!("app.conflict.binary_hint")
    } else if simple {
        t!("app.conflict.simple_hint")
    } else {
        t!("app.conflict.hint")
    }
}

/// The resulting file. Undecided conflicts keep standard markers, so editing starts from something familiar.
fn compose(file: &ConflictFile, choices: &[Option<Choice>]) -> String {
    let mut text = String::new();
    for (part, choice) in file.parts.iter().zip(choices) {
        match (part, choice) {
            (ConflictPart::Common { text: common }, _) => text.push_str(common),
            (ConflictPart::Conflict { ours, .. }, Some(Choice::Ours)) => text.push_str(ours),
            (ConflictPart::Conflict { theirs, .. }, Some(Choice::Theirs)) => text.push_str(theirs),
            (ConflictPart::Conflict { ours, theirs, .. }, Some(Choice::Both)) => {
                push_lines(&mut text, ours);
                text.push_str(theirs);
            }
            (ConflictPart::Conflict { ours, theirs, .. }, None) => {
                text.push_str(&format!("<<<<<<< {}\n", file.ours_label));
                push_lines(&mut text, ours);
                text.push_str("=======\n");
                push_lines(&mut text, theirs);
                text.push_str(&format!(">>>>>>> {}\n", file.theirs_label));
            }
        }
    }
    text
}

/// Appends text that something else follows, so it must end with a newline.
fn push_lines(target: &mut String, text: &str) {
    target.push_str(text);
    if !text.is_empty() && !text.ends_with('\n') {
        target.push('\n');
    }
}

fn has_markers(text: &str) -> bool {
    text.lines()
        .any(|line| line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> "))
}

/// Unchanged text, reduced to the lines next to a conflict.
fn render_common(text: &str, first: bool, last: bool, cx: &App) -> AnyElement {
    let lines: Vec<&str> = text.lines().collect();
    let head = if first { 0 } else { CONTEXT_LINES };
    let tail = if last { 0 } else { CONTEXT_LINES };
    if lines.len() <= head + tail + 1 {
        return render_lines(text, None, cx).into_any_element();
    }
    let hidden = lines.len() - head - tail;
    v_flex()
        .when(head > 0, |this| {
            this.child(render_lines(&lines[..head].join("\n"), None, cx))
        })
        .child(
            div()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(t!("app.conflict.unchanged", count = hidden)),
        )
        .when(tail > 0, |this| {
            this.child(render_lines(&lines[lines.len() - tail..].join("\n"), None, cx))
        })
        .into_any_element()
}

fn render_lines(text: &str, background: Option<Hsla>, cx: &App) -> impl IntoElement + use<> {
    let count = text.lines().count();
    let mut shown: String = text.lines().take(MAX_SHOWN_LINES).collect::<Vec<_>>().join("\n");
    if count > MAX_SHOWN_LINES {
        shown.push_str(&format!("\n… +{}", count - MAX_SHOWN_LINES));
    }
    let empty = shown.is_empty();
    div()
        .flex_1()
        .w_full()
        .px_3()
        .py_1()
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .when_some(background, |this, color| this.bg(color))
        .map(|this| {
            if empty {
                this.text_color(cx.theme().muted_foreground)
                    .child(t!("app.conflict.empty_side"))
            } else {
                this.child(SharedString::from(shown))
            }
        })
}

impl Render for ConflictView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .id("conflict-view")
            .test_support()
            .size_full()
            .min_w_0()
            .bg(cx.theme().background);
        let Some(file) = self.file.value.clone() else {
            if let Some(error) = self.file.error.clone() {
                let owner = cx.entity().downgrade();
                return root.child(common::error(
                    "conflict-error",
                    &error,
                    move |_, cx| {
                        let _ = owner.update(cx, |this, cx| this.load(cx));
                    },
                    window,
                    cx,
                ));
            }
            return root.when(self.file.is_slow(), |this| this.child(common::loading_rows(cx)));
        };
        let textual = is_textual(&file);
        let body = if let Some(editor) = &self.editor {
            div()
                .size_full()
                .p_3()
                .font_family(cx.theme().mono_font_family.clone())
                .child(Textarea::new(editor).h_full().aria_label(t!("app.conflict.edit")))
                .into_any_element()
        } else if textual {
            div()
                .relative()
                .size_full()
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, ix: usize, _, cx| this.render_part(ix, cx)),
                    )
                    .size_full(),
                )
                .child(Scrollbar::vertical(&self.list))
                .into_any_element()
        } else {
            common::empty(
                IconName::File,
                t!("app.conflict.choose_title"),
                t!("app.conflict.choose_hint"),
                cx,
            )
        };
        root.child(self.render_header(&file, cx))
            .child(div().flex_1().min_h_0().child(body))
            .when(textual, |this| this.child(self.render_footer(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> ConflictFile {
        ConflictFile {
            path: "a.txt".into(),
            binary: false,
            ours_label: "main".into(),
            theirs_label: "topic".into(),
            ours_deleted: false,
            theirs_deleted: false,
            parts: vec![
                ConflictPart::Common { text: "top\n".into() },
                ConflictPart::Conflict {
                    ours: "one\n".into(),
                    base: None,
                    theirs: "two".into(),
                },
            ],
        }
    }

    #[test]
    fn composes_each_choice() {
        let with = |choice| compose(&file(), &[None, choice]);
        assert_eq!(with(Some(Choice::Ours)), "top\none\n");
        assert_eq!(with(Some(Choice::Theirs)), "top\ntwo");
        assert_eq!(with(Some(Choice::Both)), "top\none\ntwo");
        let undecided = with(None);
        assert!(has_markers(&undecided));
        assert_eq!(undecided, "top\n<<<<<<< main\none\n=======\ntwo\n>>>>>>> topic\n");
    }
}
