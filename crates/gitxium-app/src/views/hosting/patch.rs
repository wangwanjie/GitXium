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

use super::super::{annotations, common, diff_lines::DiffLines, halves};
use crate::{
    actions::own_item,
    icons::IconName,
    settings::settings,
    state::{
        RepoState,
        patch::{PreparedDiff, copy_rows},
    },
};

/// More than this is read on the platform.
const MAX_LINES: usize = 20_000;

pub struct PatchView {
    repo: Entity<RepoState>,
    diff: Entity<DiffState>,
    lines: Entity<DiffLines>,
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
        let diff = cx.new(|cx| DiffState::new([], cx).with_mode(mode));
        let lines = cx.new(|cx| DiffLines::new(&diff, cx));
        cx.observe(&lines, |_, _, cx| cx.notify()).detach();
        Self {
            repo,
            diff,
            lines,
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
        self.lines.update(cx, |lines, cx| lines.show(None, cx));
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
                    this.lines
                        .update(cx, |lines, cx| lines.show(Some(content.clone()), cx));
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
        let (diff, lines) = (self.diff.read(cx), self.lines.read(cx));
        let rows = lines.rows(cx);
        let has_lines = if rows.is_empty() {
            Err(t!("app.reason.no_lines"))
        } else {
            Ok(())
        };
        // A remark is about one place
        let has_range = match diff.selected_lines() {
            None if lines.is_scattered() => Err(t!("app.reason.scattered_lines")),
            None => Err(t!("app.reason.no_lines")),
            Some(_) => Ok(()),
        };
        let picked = diff.selected_text(cx);
        let text = if picked.is_empty() {
            copy_rows(&content.read, &rows, false)
        } else {
            picked
        };
        let numbered = copy_rows(&content.read, &rows, true);
        let write = |text: String| {
            move |_: &mut Window, cx: &mut App| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            }
        };
        let owner = owner.clone();
        menu.item(own_item(t!("hosting.note.add"), &has_range, move |window, cx| {
            if let Some(view) = owner.upgrade() {
                Self::add_remark(&view, window, cx);
            }
        }))
        .item(own_item(t!("app.diff.copy"), &has_lines, write(text)))
        .item(own_item(
            t!("app.diff.copy_numbered"),
            &has_lines,
            write(numbered),
        ))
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
            (Some(_), Some(_)) => {
                let diff = DiffLines::decorate(&self.lines, Diff::new(&self.diff), cx)
                    .header_visible(false)
                    .soft_wrap(settings(cx).wrap_diff);
                halves::diff(diff, &self.diff, cx)
            }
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
                DiffLines::listen(&self.lines, div().id("patch-lines").test_support())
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
