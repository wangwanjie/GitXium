//! A window that compares two files or two folders, wherever they are. Nothing is kept here, so it can be closed any time.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use gitxium_core::{
    model::{ChangeKind, FileChange},
    pairs::{self, FolderComparison, Pair, PairSide, Transfer},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, TaskExt as _, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, TitleBar, WindowExt as _,
        button::Button,
        h_flex,
        notification::Notification,
        resizable::{h_resizable, resizable_panel},
        scroll::Scrollbar,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use super::{
    common,
    diff_pane::{DiffPane, DiffPaneEvent},
    glide::Glide,
    merge_window,
};
use crate::{
    actions::{
        APP_CONTEXT, Activate, CloseTab, CloseWindow, LIST_CONTEXT, NextChange, PreviousChange, Search,
        SelectFirst, SelectLast, SelectNext, SelectPrevious,
    },
    commands::merge_paths,
    dialogs::{self, Confirmation},
    icons::IconName,
    state::{Load, merging::Goal, repo::SLOW_AFTER},
    windows,
};

const ROW_HEIGHT: f32 = 1.87;

enum What {
    Pair(Pair),
    Folders(PathBuf, PathBuf),
}

pub struct PairView {
    what: What,
    /// The files that differ, for folders.
    content: Load<Arc<FolderComparison>>,
    cancel: Cancel,
    selected: Option<usize>,
    /// A file is being taken over to the other folder.
    busy: bool,
    diff: Entity<DiffPane>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    glide: Glide,
    _subscriptions: [Subscription; 2],
}

/// Two files or two folders. What they are is looked up in the background.
pub fn open_paths(old: PathBuf, new: PathBuf, cx: &mut App) {
    cx.spawn(async move |cx| {
        let what = cx
            .background_spawn(async move {
                if old.is_dir() && new.is_dir() {
                    What::Folders(old, new)
                } else {
                    // A file next to a folder is told apart by the error of the comparison
                    What::Pair(Pair::files(old, new))
                }
            })
            .await;
        cx.update(|cx| open(what, cx));
    })
    .detach();
}

pub fn open_pair(pair: Pair, cx: &mut App) {
    open(What::Pair(pair), cx);
}

fn open(what: What, cx: &mut App) {
    let options = windows::options(None, cx);
    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        let view = cx.new(|cx| {
            // The user may come back from an editor
            cx.observe_window_activation(window, |this: &mut PairView, window, cx| {
                if window.is_window_active() && !this.busy && !this.content.is_loading() {
                    this.load(cx);
                }
            })
            .detach();
            PairView::new(what, cx)
        });
        window.set_window_title(&view.read(cx).title());
        let focus = view.read(cx).focus.clone();
        focus.focus(window, cx);
        view
    });
    cx.spawn(async move |cx| {
        let (handle, _) = opening.await?;
        cx.update(|cx| handle.update(cx, |_, window, cx| windows::activate(window, cx)))
    })
    .detach_and_log_err(cx);
}

fn side_name(side: &PairSide) -> String {
    match side {
        PairSide::File(path) => pairs::file_name(path),
        PairSide::Text(_) => t!("diff.pair.clipboard"),
        PairSide::Nothing => t!("diff.sides.none"),
    }
}

fn side_place(side: &PairSide) -> String {
    match side {
        PairSide::File(path) => path.display().to_string(),
        other => side_name(other),
    }
}

impl PairView {
    fn new(what: What, cx: &mut Context<Self>) -> Self {
        let walks = matches!(what, What::Folders(..));
        let diff = cx.new(|cx| {
            let pane = DiffPane::for_pairs(cx);
            if walks { pane.walks() } else { pane }
        });
        let subscriptions = [
            cx.subscribe(&diff, |this, _, event: &DiffPaneEvent, cx| match event {
                DiffPaneEvent::Leave { forward } => {
                    if this.neighbour(*forward).is_some() {
                        this.diff.update(cx, |diff, _| diff.arrive(*forward));
                        this.step(*forward, cx);
                    }
                }
                DiffPaneEvent::Looked | DiffPaneEvent::Commit(_) => {}
            }),
            cx.on_release(|this, _| this.cancel.cancel()),
        ];
        let mut this = Self {
            what,
            content: Load::default(),
            cancel: Cancel::new(),
            selected: None,
            busy: false,
            diff,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
            _subscriptions: subscriptions,
        };
        this.load(cx);
        this
    }

    fn names(&self) -> (String, String) {
        match &self.what {
            What::Pair(pair) => (side_name(&pair.old), side_name(&pair.new)),
            What::Folders(old, new) => (pairs::file_name(old), pairs::file_name(new)),
        }
    }

    fn title(&self) -> String {
        let (old, new) = self.names();
        format!("{old} → {new}")
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let (old, new) = match &self.what {
            What::Pair(pair) => {
                let pair = pair.clone();
                self.diff.update(cx, |diff, cx| diff.show_pair(Some(pair), cx));
                return;
            }
            What::Folders(old, new) => (old.clone(), new.clone()),
        };
        self.cancel.cancel();
        self.cancel = Cancel::new();
        let (generation, cancel) = (self.content.begin(), self.cancel.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { pairs::compare_folders(&old, &new, &cancel).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let before = this.selected_file().map(|file| file.path.clone());
                if this.content.finish(generation, result) {
                    let files = this
                        .content
                        .value
                        .as_ref()
                        .map_or(&[][..], |content| &content.files);
                    // Other files may have come before it. Otherwise whatever follows the file that was just dealt with
                    let same = files.iter().position(|file| Some(&file.path) == before.as_ref());
                    let next = this.selected.unwrap_or(0).min(files.len().saturating_sub(1));
                    this.select(same.unwrap_or(next), cx);
                    cx.notify();
                }
            });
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

    fn swap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &mut self.what {
            What::Pair(pair) => std::mem::swap(&mut pair.old, &mut pair.new),
            What::Folders(old, new) => std::mem::swap(old, new),
        }
        window.set_window_title(&self.title());
        self.content.clear();
        self.selected = None;
        self.load(cx);
        cx.notify();
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let What::Folders(old, new) = &self.what else {
            return;
        };
        let file = self
            .content
            .value
            .as_ref()
            .and_then(|content| content.files.get(ix));
        let pair = file.map(|file| pairs::in_folders(old, new, file));
        self.selected = pair.is_some().then_some(ix);
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        self.diff.update(cx, |diff, cx| diff.show_pair(pair, cx));
        cx.notify();
    }

    fn selected_file(&self) -> Option<&FileChange> {
        self.content.value.as_ref()?.files.get(self.selected?)
    }

    /// The files on show, as long as both exist.
    fn merged_paths(&self) -> Option<(PathBuf, PathBuf)> {
        let pair = match &self.what {
            What::Pair(pair) => pair.clone(),
            What::Folders(old, new) => pairs::in_folders(old, new, self.selected_file()?),
        };
        match (pair.old, pair.new) {
            (PairSide::File(old), PairSide::File(new)) => Some((old, new)),
            _ => None,
        }
    }

    fn merge(&mut self, cx: &mut Context<Self>) {
        if let Some((old, new)) = self.merged_paths() {
            merge_window::open(merge_paths(None, old, new, Goal::Choose), None, cx);
        }
    }

    /// Makes the file on one side like the other. Asks before anything is replaced or deleted.
    fn take_over(&mut self, to_new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (What::Folders(old, new), Some(file)) = (&self.what, self.selected_file()) else {
            return;
        };
        if self.busy {
            return;
        }
        let (old, new, path) = (old.clone(), new.clone(), file.path.clone());
        self.busy = true;
        cx.notify();
        let look = cx.background_spawn(async move { Transfer::new(&old, &new, &path, to_new) });
        cx.spawn_in(window, async move |this, cx| {
            let transfer = look.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                cx.notify();
                match transfer {
                    Ok(transfer) if transfer.is_destructive() => this.confirm_transfer(transfer, window, cx),
                    Ok(transfer) => this.transfer(transfer, window, cx),
                    Err(error) => dialogs::show_error(error, window, cx),
                }
            });
        })
        .detach();
    }

    fn confirm_transfer(&mut self, transfer: Transfer, window: &mut Window, cx: &mut Context<Self>) {
        let name = transfer.target().display().to_string();
        let (title, effect, confirm) = if transfer.deletes() {
            (
                t!("merging.delete_title"),
                t!("merging.delete_effect", name = name),
                t!("app.common.delete"),
            )
        } else {
            (
                t!("merging.replace_title"),
                t!("merging.replace_effect", name = name),
                t!("merging.replace"),
            )
        };
        let spec = Confirmation {
            title,
            effect,
            scope: t!("diff.edit.discard_scope"),
            undo: t!("merging.replace_undo"),
            confirm,
        };
        let owner = cx.entity().downgrade();
        dialogs::confirm(spec, window, cx, move |window, cx| {
            let _ = owner.update(cx, |this, cx| this.transfer(transfer.clone(), window, cx));
        });
    }

    fn transfer(&mut self, transfer: Transfer, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let work = cx.background_spawn(async move { transfer.run() });
        cx.spawn_in(window, async move |this, cx| {
            let done = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match done {
                    Ok(undoable) => {
                        let text = if undoable {
                            t!("merging.saved_undoable")
                        } else {
                            t!("merging.saved")
                        };
                        window.push_notification(Notification::success(text), cx);
                    }
                    Err(error) => dialogs::show_error(error, window, cx),
                }
                this.load(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// What can be done with the file on show.
    fn render_actions(&self, cx: &Context<Self>) -> Vec<Button> {
        let mut actions = vec![];
        if let (What::Folders(..), Some(file)) = (&self.what, self.selected_file()) {
            let (left, right) = match file.kind {
                ChangeKind::Added => (t!("merging.copy_left"), t!("merging.delete_right")),
                ChangeKind::Deleted => (t!("merging.delete_left"), t!("merging.copy_right")),
                _ => (t!("merging.copy_left"), t!("merging.copy_right")),
            };
            for (id, label, to_new) in [("pair-to-left", left, false), ("pair-to-right", right, true)] {
                actions.push(
                    Button::new(id)
                        .small()
                        .label(label)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, window, cx| this.take_over(to_new, window, cx))),
                );
            }
        }
        if self.merged_paths().is_some() {
            actions.push(
                Button::new("pair-merge")
                    .small()
                    .icon(IconName::GitMerge)
                    .label(t!("merging.open_window"))
                    .on_click(cx.listener(|this, _, _, cx| this.merge(cx))),
            );
        }
        actions
    }

    fn neighbour(&self, forward: bool) -> Option<usize> {
        let count = self.content.value.as_ref()?.files.len();
        let at = self.selected?;
        let next = if forward { at + 1 } else { at.checked_sub(1)? };
        (next < count).then_some(next)
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(next) = self.neighbour(forward) {
            self.select(next, cx);
        }
    }

    /// Goes to the first or last row.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        let count = self
            .content
            .value
            .as_ref()
            .map_or(0, |content| content.files.len());
        if count > 0 {
            self.select(if last { count - 1 } else { 0 }, cx);
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let place = |path: &Path| path.display().to_string();
        let (old, new) = match &self.what {
            What::Pair(pair) => (side_place(&pair.old), side_place(&pair.new)),
            What::Folders(old, new) => (place(old), place(new)),
        };
        let end = |id: &'static str, text: String| {
            let text: SharedString = text.into();
            div()
                .id(id)
                .test_support()
                .aria_label(text.clone())
                .min_w_0()
                .truncate()
                .child(text.clone())
                .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
        };
        h_flex()
            .h_10()
            .flex_none()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(end("pair-old", old))
            .child(
                Icon::new(IconName::ArrowRight)
                    .small()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(end("pair-new", new))
            .child(div().flex_1())
            .children(self.render_actions(cx))
            .child(
                common::icon_button("pair-swap", IconName::Replace, t!("app.compare.swap"))
                    .on_click(cx.listener(|this, _, window, cx| this.swap(window, cx))),
            )
            .child(
                common::icon_button("pair-reload", IconName::RefreshCw, t!("app.command.refresh"))
                    .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
            )
            .into_any_element()
    }

    fn render_file(&self, ix: usize, file: &FileChange, cx: &mut Context<Self>) -> AnyElement {
        let active = self.selected == Some(ix);
        h_flex()
            .id(SharedString::from(format!("pair-file:{}", file.path)))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(file.path.clone())
            .aria_selected(active)
            .relative()
            .h(rems(ROW_HEIGHT))
            .w_full()
            .px_3()
            .gap_2()
            .text_sm()
            .when(active, |this| this.bg(common::selection(cx)))
            .when(!active, |this| this.child(self.glide.row(ix.into())))
            .child(common::change_badge(file.kind, cx))
            .child(common::path_label(&file.path, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.select(ix, cx);
            }))
            .into_any_element()
    }

    fn render_folders(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(content) = self.content.value.clone() else {
            if let Some(error) = self.content.error.clone() {
                let owner = cx.entity().downgrade();
                return common::error(
                    "pair-error",
                    &error,
                    move |_, cx| {
                        let _ = owner.update(cx, |this, cx| this.load(cx));
                    },
                    window,
                    cx,
                );
            }
            return if self.content.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        };
        if content.files.is_empty() {
            return div()
                .id("pair-same")
                .test_support()
                .size_full()
                .child(common::empty(
                    IconName::Check,
                    t!("diff.same_title"),
                    t!("diff.pair.same_files", count = content.same),
                    cx,
                ))
                .into_any_element();
        }
        let mut facts = vec![
            t!("diff.pair.differing", count = content.files.len()),
            t!("diff.pair.same_files", count = content.same),
        ];
        if content.truncated {
            facts.push(t!("diff.pair.truncated", count = pairs::MAX_FILES));
        }
        let view = cx.entity();
        let list = uniform_list("pair-files", content.files.len(), move |range, _, cx| {
            view.update(cx, |this, cx| {
                range
                    .filter_map(|ix| Some(this.render_file(ix, content.files.get(ix)?, cx)))
                    .collect()
            })
        });
        h_resizable("pair-split")
            .on_resize(common::Split::Pair.keep())
            .child(
                resizable_panel()
                    .size(common::Split::Pair.size(px(320.), cx))
                    .size_range(px(200.)..px(640.))
                    .child(
                        v_flex()
                            .size_full()
                            .child(
                                div()
                                    .flex_none()
                                    .px_3()
                                    .py_1()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(facts.join(" · ")),
                            )
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .child(self.glide.behind(
                                        list.size_full().track_scroll(&self.scroll),
                                        px(0.),
                                        cx,
                                    ))
                                    .child(Scrollbar::vertical(&self.scroll)),
                            ),
                    ),
            )
            .child(
                resizable_panel()
                    .size_range(px(300.)..px(10_000.))
                    .child(self.diff.clone()),
            )
            .into_any_element()
    }
}

impl Render for PairView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.what {
            What::Pair(_) => self.diff.clone().into_any_element(),
            What::Folders(..) => self.render_folders(window, cx),
        };
        let title: SharedString = self.title().into();
        v_flex()
            .id("pair-view")
            .test_support()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .key_context(APP_CONTEXT)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .on_action(|_: &CloseTab, window, _| window.remove_window())
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                this.diff.update(cx, |diff, cx| diff.search(window, cx));
            }))
            .on_action(cx.listener(|this, _: &NextChange, _, cx| {
                this.diff.update(cx, |diff, cx| diff.step_change(true, cx));
            }))
            .on_action(cx.listener(|this, _: &PreviousChange, _, cx| {
                this.diff.update(cx, |diff, cx| diff.step_change(false, cx));
            }))
            .child(
                TitleBar::new()
                    .on_close_window(|_, window, _| window.remove_window())
                    .h_10()
                    .child(common::title_content(h_flex().size_full().pr_3().child(
                        div().min_w_0().text_sm().font_medium().truncate().child(title),
                    ))),
            )
            .child(self.render_header(cx))
            .child(
                div()
                    .id("pair-body")
                    .flex_1()
                    .min_h_0()
                    .track_focus(&self.focus)
                    .key_context(LIST_CONTEXT)
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
                    .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.jump(false, cx)))
                    .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.jump(true, cx)))
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
                    .on_action(cx.listener(|this, _: &Activate, window, cx| {
                        this.diff.update(cx, |diff, cx| diff.focus(window, cx));
                    }))
                    .child(body),
            )
    }
}
