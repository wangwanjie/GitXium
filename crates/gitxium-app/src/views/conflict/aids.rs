//! What saves work with a conflict: a resolution Git remembered, and files that are better written again by a program.

use gitxium_core::conflict::{LockFile, Resolution, lock_file};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, button::Button, h_flex, v_flex,
    },
    div, px,
};

use super::{ConflictView, can_save, sides};
use crate::{
    commands,
    icons::IconName,
    state::{ConflictDraft, Op},
};

impl ConflictView {
    /// The switch for remembering resolutions, once it is known where it stands.
    pub(super) fn render_memory(&self, cx: &Context<Self>) -> Option<Button> {
        let on = self.remembers?;
        Some(
            Button::new("remember-conflicts")
                .small()
                .icon(IconName::Save)
                .label(t!("merge_traps.memory.switch"))
                .tooltip(t!("merge_traps.memory.hint"))
                .selected(on)
                .on_click(cx.listener(move |this, _, _, cx| this.remember(!on, cx))),
        )
    }

    fn remember(&mut self, on: bool, cx: &mut Context<Self>) {
        // Shown at once; a second click must not ask for the same
        self.remembers = None;
        cx.notify();
        let work = commands::remember_conflicts(&self.repo.clone(), on, cx);
        cx.spawn(async move |this, cx| {
            let done = work.await.is_some();
            let _ = this.update(cx, |this, cx| {
                this.remembers = Some(on == done);
                cx.notify();
            });
        })
        .detach();
    }

    /// Goes back to the conflict as it was before Git filled it in.
    fn forget(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.clone().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        cx.notify();
        let (path, version) = {
            let draft = draft.read(cx);
            (draft.details.file.path.clone(), draft.version().to_owned())
        };
        let work = self.repo.update(cx, |state, cx| {
            state.run(Op::new("conflict.forget"), cx, move |repo, _, _| {
                repo.forget_resolution(&path, Some(&version))
            })
        });
        cx.spawn(async move |this, cx| {
            let done = work.await.is_some();
            // Then the result follows the file back to the open conflict
            draft.update(cx, |draft, _| draft.result.touched &= !done);
            let _ = this.update(cx, |this, cx| {
                if this.draft.as_ref() == Some(&draft) {
                    this.busy = false;
                    this.load(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn render_aids(&self, draft: &ConflictDraft, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut aids = vec![];
        if draft.details.remembered {
            aids.push(self.notice(
                "conflict-remembered",
                t!("merge_traps.memory.filled"),
                vec![
                        Button::new("accept-remembered")
                            .small()
                            .label(t!("merge_traps.memory.accept"))
                            .disabled(self.busy || !can_save(draft))
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                        Button::new("forget-remembered")
                            .small()
                            .label(t!("merge_traps.memory.forget"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.forget(cx))),
                    ],
                cx,
            ));
        }
        if let Some(file) = lock_file(&draft.details.file.path) {
            aids.push(self.render_lock_file(file, draft, cx));
        }
        aids
    }

    fn render_lock_file(&self, file: LockFile, draft: &ConflictDraft, cx: &Context<Self>) -> AnyElement {
        let blocked = self.busy || draft.outside.is_some();
        let (ours, theirs) = sides::names(draft.details.origin.cause);
        let whole = |id: &'static str, side: String, resolution: fn() -> Resolution| {
            Button::new(id)
                .small()
                .label(t!("app.conflict.whole", side = side))
                .disabled(blocked)
                .on_click(cx.listener(move |this, _, _, cx| this.resolve(resolution(), cx)))
        };
        let mut text = t!(
            "merge_traps.lock.text",
            name = file.name,
            manifest = file.manifest
        );
        let command = div()
            .id("lock-command")
            .test_support()
            .aria_label(file.command)
            .px_2()
            .rounded(cx.theme().radius)
            .bg(cx.theme().muted)
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .child(file.command);
        if file.adds_nothing {
            text = format!("{} {text}", t!("merge_traps.lock.requires"));
        }
        v_flex()
            .id("conflict-lock-file")
            .test_support()
            .role(gpui_kit::Role::Status)
            .aria_label(text.clone())
            .flex_none()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().warning.opacity(0.12))
            .text_sm()
            .child(div().min_w(px(240.)).child(text))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(command)
                    .child(
                        Button::new("copy-lock-command")
                            .small()
                            .label(t!("merge_traps.lock.copy"))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(file.command.to_owned()));
                            }),
                    )
                    .child(whole("lock-ours", ours, || Resolution::Ours))
                    .child(whole("lock-theirs", theirs, || Resolution::Theirs)),
            )
            .into_any_element()
    }
}
