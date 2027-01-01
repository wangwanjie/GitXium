//! Editing the file on disk in place of its diff. The text lives in the repository state until it is saved.

use gitxium_core::{ErrorCode, model::ChangeKind};
use gpui_kit::component::{
    Disableable as _,
    input::{Editor, Redo, Undo},
};

use gpui_kit::StatefulInteractiveElement as _;

use super::{header::notice, *};
use crate::{
    dialogs::{self, Confirmation, confirm},
    scrolling,
    state::{FileDraft, file_draft::Outside},
};

impl DiffPane {
    /// Offers to edit files of the folder.
    pub fn editable(mut self) -> Self {
        self.editable = true;
        self
    }

    /// The path, where the new side of the diff is the file on disk.
    fn live_path(&self) -> Option<&String> {
        let target = self.target.as_ref().filter(|_| self.editable)?;
        let live = matches!(target.source, DiffSource::Unstaged | DiffSource::Worktree);
        live.then_some(&target.path)
    }

    /// What is being written for the file on show, saved or not.
    pub(super) fn draft(&self, cx: &App) -> Option<Entity<FileDraft>> {
        let drafts = &self.repo.as_ref()?.read(cx).file_drafts;
        drafts.get(self.live_path()?).cloned()
    }

    /// The draft while its editor is on show.
    pub(super) fn edited(&self, cx: &App) -> Option<Entity<FileDraft>> {
        self.draft(cx).filter(|_| self.editing)
    }

    /// Whether the file on show can be edited here, or why not.
    pub fn may_edit(&self) -> Result<(), String> {
        if self.live_path().is_none() {
            return Err(t!("diff.edit.not_on_disk"));
        }
        self.edit_check()
    }

    fn edit_check(&self) -> Result<(), String> {
        let Some(content) = &self.content.value else {
            return Err(t!("app.reason.loading"));
        };
        let file = content.file();
        if file.change.kind == ChangeKind::Deleted {
            Err(t!("app.reason.deleted"))
        } else if file.binary || file.change.is_submodule {
            Err(t!("diff.edit.no_text"))
        } else {
            Ok(())
        }
    }

    pub(super) fn render_edit_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.live_path()?;
        let check = self.edit_check();
        let label = match &check {
            Ok(()) => t!("diff.edit.start"),
            Err(reason) => t!(
                "app.menu.unavailable",
                name = t!("diff.edit.start"),
                reason = reason
            ),
        };
        Some(
            common::icon_button("diff-edit", IconName::Pencil, label)
                .disabled(check.is_err())
                .on_click(cx.listener(|this, _, window, cx| this.start_editing(window, cx)))
                .into_any_element(),
        )
    }

    /// Opens the editor at the line that is on top of the diff.
    pub fn start_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(repo), Some(path)) = (self.repo.clone(), self.live_path().cloned()) else {
            return;
        };
        let line = self.diff.read(cx).top_visible_line(DiffSide::Modified);
        let line = line.map_or(1, |line| line.line());
        if self.draft(cx).is_some() {
            self.show_editor(line, window, cx);
            return;
        }
        let git = repo.read(cx).repo.clone();
        let encoding = self.chosen_encoding(cx);
        let encoding = encoding.or_else(|| {
            let content = self.content.value.as_ref()?;
            content.read.encoding.map(str::to_owned)
        });
        let Some(source) = self.target.as_ref().map(|target| target.source.clone()) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let opened = cx
                .background_spawn({
                    let path = path.clone();
                    async move {
                        let file = git.open_for_edit(&path, encoding.as_deref())?;
                        let base = git.edit_base(&source, &file)?;
                        Ok::<_, GitError>((file, base))
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match opened {
                Ok((file, base)) => {
                    let draft = cx.new(|_| FileDraft::new(file, base));
                    repo.update(cx, |state, cx| {
                        state.file_drafts.entry(path.clone()).or_insert(draft);
                        cx.notify();
                    });
                    if this.live_path() == Some(&path) {
                        this.show_editor(line, window, cx);
                    }
                }
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
    }

    fn show_editor(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = true;
        if let Some(draft) = self.draft(cx) {
            draft.update(cx, |draft, cx| draft.go_to(line, window, cx));
        }
        self.focus(window, cx);
        cx.notify();
    }

    /// Back to the diff. Text that is not saved is kept, and the diff says so.
    fn stop_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = false;
        if let Some(draft) = self.draft(cx)
            && !draft.read(cx).touched
            && !draft.read(cx).saving
        {
            self.forget_draft(cx);
        }
        self.focus(window, cx);
        cx.notify();
    }

    fn forget_draft(&mut self, cx: &mut Context<Self>) {
        self.editing = false;
        if let (Some(repo), Some(path)) = (self.repo.clone(), self.live_path().cloned()) {
            repo.update(cx, |state, cx| {
                state.file_drafts.remove(&path);
                cx.notify();
            });
        }
        cx.notify();
    }

    fn discard_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.live_path().cloned() else {
            return;
        };
        let owner = cx.entity().downgrade();
        confirm(
            Confirmation {
                title: t!("diff.edit.discard_title", name = path),
                effect: t!("diff.edit.discard_effect"),
                scope: t!("diff.edit.discard_scope"),
                undo: t!("diff.edit.discard_undo"),
                confirm: t!("diff.edit.discard"),
            },
            window,
            cx,
            move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    // Another file may be on show by now
                    if this.live_path() == Some(&path) {
                        this.forget_draft(cx);
                        this.focus(window, cx);
                    }
                });
            },
        );
    }

    /// Saves what is being edited. Returns whether there was something to save here.
    pub fn save_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(draft) = self.edited(cx) else {
            return false;
        };
        self.save_draft(draft, cx);
        true
    }

    fn save_draft(&mut self, draft: Entity<FileDraft>, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let (file, text, revision) = {
            let draft = draft.read(cx);
            if draft.saving || draft.outside.is_some() || !draft.touched {
                return;
            }
            (draft.file().clone(), draft.result(cx), draft.revision)
        };
        draft.update(cx, |draft, cx| draft.begin_save(cx));
        let saved = repo.update(cx, |state, cx| {
            state.run(Op::new("file.edit"), cx, move |repo, _, _| {
                repo.save_edit(&file, &text.to_string())
            })
        });
        cx.spawn(async move |this, cx| {
            let saved = saved.await;
            draft.update(cx, |draft, cx| draft.end_save(saved, revision, cx));
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Looks whether somebody else has changed the files that are being edited.
    pub(super) fn check_drafts(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.as_ref().filter(|_| self.editable) else {
            return;
        };
        let state = repo.read(cx);
        for (path, draft) in &state.file_drafts {
            let (git, path) = (state.repo.clone(), path.clone());
            let (encoding, saves) = {
                let draft = draft.read(cx);
                (draft.file().encoding, draft.saves)
            };
            let draft = draft.downgrade();
            cx.spawn_in(window, async move |_, cx| {
                let look = async move {
                    match git.open_for_edit(&path, Some(encoding)) {
                        Ok(file) => Ok(Some(file)),
                        Err(error) if error.code == ErrorCode::NotFound => Ok(None),
                        Err(error) => Err(error),
                    }
                };
                let found = cx.background_spawn(look).await;
                let _ = draft.update_in(cx, |draft, window, cx| {
                    // Saving has made this look worthless
                    if draft.saves == saves && !draft.saving {
                        draft.look_outside(found, window, cx);
                    }
                });
            })
            .detach();
        }
    }

    // ---- Rendering ----

    pub(super) fn render_edit_buttons(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = self.edited(cx) else {
            return div().into_any_element();
        };
        let (touched, busy, blocked) = {
            let draft = draft.read(cx);
            (draft.touched, draft.saving, draft.outside.is_some())
        };
        let history = |id: &'static str, icon: IconName, label: String, forward: bool| {
            common::icon_button(id, icon, label).on_click(cx.listener(move |this, _, window, cx| {
                // Undo and redo inside the text, never of the repository
                this.focus(window, cx);
                let action: Box<dyn gpui_kit::Action> = if forward { Box::new(Redo) } else { Box::new(Undo) };
                window.dispatch_action(action, cx);
            }))
        };
        h_flex()
            .flex_none()
            .gap_1()
            .child(history(
                "edit-undo",
                IconName::Undo2,
                t!("app.common.undo"),
                false,
            ))
            .child(history("edit-redo", IconName::Redo2, t!("app.common.redo"), true))
            .when(touched, |this| {
                this.child(
                    Button::new("edit-discard")
                        .small()
                        .ghost()
                        .label(t!("diff.edit.discard"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| this.discard_edit(window, cx))),
                )
            })
            .child(
                Button::new("edit-close")
                    .small()
                    .label(t!("diff.edit.back"))
                    .on_click(cx.listener(|this, _, window, cx| this.stop_editing(window, cx))),
            )
            .child(
                Button::new("edit-save")
                    .small()
                    .primary()
                    .label(t!("app.common.save"))
                    .loading(busy)
                    .disabled(!touched || blocked)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save_edit(cx);
                    })),
            )
            .into_any_element()
    }

    pub(super) fn render_editor(
        &self,
        draft: &Entity<FileDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = draft.update(cx, |draft, cx| draft.editor(window, cx));
        let outside = draft.read(cx).outside.clone();
        v_flex()
            .id("diff-editor")
            .test_support()
            .flex_1()
            .min_h_0()
            // At the end of the history of this text, undo must not go on with the repository
            .on_action(|_: &Undo, _, _| {})
            .on_action(|_: &Redo, _, _| {})
            .children(outside.map(|outside| self.render_outside(&outside, cx)))
            .child(
                div().flex_1().min_h_0().child(scrolling::editor(
                    &editor,
                    Editor::new(&editor)
                        .h(gpui_kit::relative(1.))
                        .appearance(false)
                        .aria_label(t!("diff.edit.start")),
                )),
            )
            .into_any_element()
    }

    /// The file on disk is not the one the text was started from.
    fn render_outside(&self, outside: &Outside, cx: &mut Context<Self>) -> AnyElement {
        let act = |act: fn(&mut FileDraft, &mut Window, &mut Context<FileDraft>)| {
            cx.listener(move |this: &mut Self, _: &gpui_kit::ClickEvent, window, cx| {
                if let Some(draft) = this.draft(cx) {
                    draft.update(cx, |draft, cx| act(draft, window, cx));
                }
            })
        };
        let text = match outside {
            Outside::Changed(_) => t!("diff.edit.outside"),
            Outside::Deleted => t!("diff.edit.outside_deleted"),
            Outside::Other => t!("diff.edit.outside_other"),
        };
        h_flex()
            .id("edit-outside")
            .test_support()
            .role(gpui_kit::Role::Status)
            .aria_label(text.clone())
            .flex_none()
            .flex_wrap()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().warning.opacity(0.12))
            .text_sm()
            .child(div().flex_1().min_w(gpui_kit::px(240.)).child(text))
            .when(matches!(outside, Outside::Changed(_)), |this| {
                this.child(
                    Button::new("take-outside")
                        .small()
                        .label(t!("diff.edit.take_outside"))
                        .on_click(act(FileDraft::take_outside)),
                )
            })
            .when(*outside != Outside::Other, |this| {
                this.child(
                    Button::new("keep-mine")
                        .small()
                        .label(t!("diff.edit.keep_mine"))
                        .on_click(act(|draft, _, cx| draft.keep_mine(cx))),
                )
            })
            .into_any_element()
    }

    /// Text that is not saved and not on screen: of this file, or of others.
    pub(super) fn render_drafts(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(repo) = self.repo.as_ref().filter(|_| self.editable) else {
            return vec![];
        };
        let mut notices = vec![];
        if !self.editing && self.draft(cx).is_some_and(|draft| draft.read(cx).touched) {
            let resume = Button::new("edit-resume")
                .xsmall()
                .label(t!("diff.edit.resume"))
                .on_click(cx.listener(|this, _, window, cx| this.start_editing(window, cx)));
            notices.push(notice(
                "edit-unsaved",
                t!("diff.edit.unsaved_here"),
                Some(resume),
                cx,
            ));
        }
        let here = self.live_path();
        let mut others: Vec<(String, Entity<FileDraft>)> = repo
            .read(cx)
            .file_drafts
            .iter()
            .filter(|(path, draft)| Some(*path) != here && draft.read(cx).touched)
            .map(|(path, draft)| (path.clone(), draft.clone()))
            .collect();
        others.sort_by(|a, b| a.0.cmp(&b.0));
        if !others.is_empty() {
            let names: Vec<&str> = others.iter().map(|(path, _)| path.as_str()).collect();
            let text = t!("diff.edit.unsaved_others", names = names.join(", "));
            let drafts: Vec<_> = others.iter().map(|(_, draft)| draft.clone()).collect();
            let blocked = drafts.iter().any(|draft| draft.read(cx).outside.is_some());
            // Without a look at them, only what replaces nothing unseen may be written
            let save = (!blocked).then(|| {
                Button::new("save-others")
                    .xsmall()
                    .label(t!("diff.edit.save_others"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        for draft in drafts.clone() {
                            this.save_draft(draft, cx);
                        }
                    }))
            });
            notices.push(notice("edit-others", text, save, cx));
        }
        notices
    }
}
