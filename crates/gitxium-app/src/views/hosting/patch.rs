//! The diff of one file as the platform sent it. Remarks on its lines are kept with all others.

use std::sync::Arc;

use gitxium_core::{annotate::Origin, hosting::PullFile};
use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, TestSupportExt as _, WeakEntity, Window,
    component::{
        ActiveTheme as _,
        diff::{Diff, DiffMode, DiffState},
        h_flex,
        menu::{ContextMenuExt as _, PopupMenu},
        v_flex,
    },
    div,
};

use super::super::{annotations, common};
use crate::{
    actions::own_item,
    icons::IconName,
    settings::settings,
    state::{
        RepoState,
        patch::{PreparedDiff, copy_lines},
    },
};

/// More than this is read on the platform.
const MAX_LINES: usize = 20_000;

pub struct PatchView {
    repo: Entity<RepoState>,
    diff: Entity<DiffState>,
    /// Name of the file, and the pull request as it was read.
    shown: Option<(String, (String, Option<Origin>))>,
    content: Option<Arc<PreparedDiff>>,
    generation: u64,
}

impl PatchView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        let mode = if settings(cx).split_diff {
            DiffMode::Split
        } else {
            DiffMode::Unified
        };
        Self {
            repo,
            diff: cx.new(|cx| DiffState::new([], cx).with_mode(mode)),
            shown: None,
            content: None,
            generation: 0,
        }
    }

    pub fn path(&self) -> Option<&str> {
        self.shown.as_ref().map(|(path, _)| path.as_str())
    }

    /// Shows a file of a pull request, or nothing.
    pub fn show(&mut self, file: Option<(PullFile, u64, Origin)>, cx: &mut Context<Self>) {
        self.generation += 1;
        self.content = None;
        self.diff.update(cx, |diff, cx| diff.set_files([], cx));
        self.shown = file.as_ref().map(|(file, number, origin)| {
            (file.change.path.clone(), (source(*number), Some(origin.clone())))
        });
        cx.notify();
        let Some((file, ..)) = file else {
            return;
        };
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let work = cx.background_spawn(async move {
                let patch = file.patch.as_deref().unwrap_or_default();
                PreparedDiff::new(gitxium_core::view::FileView::plain(
                    gitxium_core::diff::parse_file_patch(file.change.clone(), patch, MAX_LINES),
                ))
            });
            // What a platform sends may be no diff at all; then there is just nothing to show
            let Ok(content) = work.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.diff
                        .update(cx, |diff, cx| diff.set_files(content.view.clone(), cx));
                    this.content = Some(content);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    #[cfg(test)]
    pub fn select(this: &Entity<Self>, line: usize, cx: &mut App) {
        use gpui_kit::component::diff::{DiffLineRange, DiffSide};
        let Some(view) = this
            .read(cx)
            .content
            .as_ref()
            .and_then(|content| content.view.as_ref())
        else {
            return;
        };
        let range = DiffLineRange::new(view.path().clone(), DiffSide::Modified, line, line);
        this.read(cx)
            .diff
            .clone()
            .update(cx, |diff, cx| diff.set_selected_lines(Some(range), cx));
    }

    /// Asks for a remark about the selected lines.
    pub fn add_remark(this: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let view = this.read(cx);
        let range = view.diff.read(cx).selected_lines();
        let (repo, content, shown) = (view.repo.clone(), view.content.clone(), view.shown.clone());
        if let (Some(content), Some((_, source)), Some(range)) = (content, shown, range) {
            annotations::add(&repo, &content.read, &range, source, window, cx);
        }
    }

    fn menu(&self, menu: PopupMenu, owner: &WeakEntity<Self>, cx: &App) -> PopupMenu {
        let Some(content) = &self.content else {
            return menu;
        };
        let range = self.diff.read(cx).selected_lines();
        let check = match &range {
            Some(_) => Ok(()),
            None => Err(t!("app.reason.no_lines")),
        };
        let text = range
            .as_ref()
            .map(|range| copy_lines(&content.read, range, false))
            .unwrap_or_default();
        let owner = owner.clone();
        menu.item(own_item(t!("hosting.note.add"), &check, move |window, cx| {
            if let Some(view) = owner.upgrade() {
                Self::add_remark(&view, window, cx);
            }
        }))
        .item(own_item(t!("app.diff.copy"), &check, move |_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        }))
    }
}

/// How remarks on a pull request are marked, so that a review can take them along.
pub fn source(number: u64) -> String {
    format!("pull request #{number}")
}

impl Render for PatchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.entity().downgrade();
        let has_text = self
            .content
            .as_ref()
            .is_some_and(|content| content.view.is_some());
        let cut = self
            .content
            .as_ref()
            .is_some_and(|content| content.file().truncated);
        let body = match (&self.shown, &self.content) {
            (None, _) => common::empty(
                IconName::FileDiff,
                t!("app.diff.none_title"),
                t!("hosting.pick_file"),
                cx,
            ),
            (Some(_), Some(_)) if !has_text => common::empty(
                IconName::File,
                t!("app.diff.no_text_title"),
                t!("hosting.no_patch"),
                cx,
            ),
            (Some(_), Some(_)) => Diff::new(&self.diff)
                .header_visible(false)
                .soft_wrap(settings(cx).wrap_diff)
                .into_any_element(),
            (Some(_), None) => div().into_any_element(),
        };
        let title = self.path().map(|path| {
            h_flex()
                .h_10()
                .flex_none()
                .px_3()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_sm()
                .child(common::path_label(path, cx))
                .children(annotations::button(&self.repo, cx))
        });
        v_flex()
            .id("patch-view")
            .test_support()
            .size_full()
            .children(title)
            .children(cut.then(|| {
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("app.diff.truncated", count = MAX_LINES))
            }))
            .child(
                div()
                    .id("patch-lines")
                    .flex_1()
                    .min_h_0()
                    .child(body)
                    .context_menu(move |menu, _, cx| match owner.upgrade() {
                        Some(view) => view.read(cx).menu(menu, &owner, cx),
                        None => menu,
                    }),
            )
    }
}
