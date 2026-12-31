//! What going back to a version would change, before doing it: a file list with the differences, and the choice
//! between the whole version and a single file.

use std::sync::Arc;

use gitxium_core::model::{ChangeKind, DiffSource, FileChange};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::Button,
        h_flex,
        resizable::{h_resizable, resizable_panel},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use super::timeline::OpenVersion;
use crate::{
    actions::{LIST_CONTEXT, SelectFirst, SelectLast, SelectNext, SelectPrevious},
    commands,
    icons::IconName,
    state::{Load, RepoEvent, RepoState, repo::SLOW_AFTER},
    views::{
        common::{self, Split},
        diff_pane::{DiffPane, DiffTarget},
        glide::Glide,
    },
};

pub struct CompareView {
    repo: Entity<RepoState>,
    id: String,
    subject: String,
    files: Load<Arc<Vec<FileChange>>>,
    current: Option<String>,
    diff: Entity<DiffPane>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    glide: Glide,
    _subscriptions: Vec<Subscription>,
}

impl CompareView {
    pub fn new(repo: Entity<RepoState>, id: String, subject: String, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
            // The files on disk are one side of the comparison
            if matches!(event, RepoEvent::Status) {
                this.load(cx);
            }
        })];
        let mut this = Self {
            diff: cx.new(|cx| DiffPane::new(repo.clone(), cx).readonly()),
            repo,
            id,
            subject,
            files: Load::default(),
            current: None,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
            _subscriptions: subscriptions,
        };
        this.load(cx);
        this
    }

    pub fn version(&self) -> OpenVersion {
        OpenVersion::Compared {
            id: self.id.clone(),
            subject: self.subject.clone(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn search(&self, window: &mut Window, cx: &mut App) {
        self.diff.update(cx, |diff, cx| diff.search(window, cx));
    }

    fn source(&self) -> DiffSource {
        DiffSource::Restoring { id: self.id.clone() }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let generation = self.files.begin();
        let repo = self.repo.read(cx).repo.clone();
        let source = self.source();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.changed_files(&source).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.files.finish(generation, result) {
                    this.show_current(cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.files.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn current_ix(&self) -> Option<usize> {
        let current = self.current.as_ref()?;
        self.files
            .value
            .as_ref()?
            .iter()
            .position(|file| file.path == *current)
    }

    fn show_current(&mut self, cx: &mut Context<Self>) {
        if self.current_ix().is_none() {
            let files = self.files.value.as_ref();
            self.current = files.and_then(|files| files.first().map(|file| file.path.clone()));
        }
        let source = self.source();
        let target = self.current.clone().map(|path| DiffTarget { source, path });
        self.diff.update(cx, |diff, cx| {
            if diff.target() == target.as_ref() {
                diff.reload(cx);
            } else {
                diff.show(target, cx);
            }
        });
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(file) = self.files.value.as_ref().and_then(|files| files.get(ix)) else {
            return;
        };
        self.current = Some(file.path.clone());
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        self.show_current(cx);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let ix = match (self.current_ix(), forward) {
            (Some(ix), true) => ix + 1,
            (Some(ix), false) => ix.saturating_sub(1),
            (None, _) => 0,
        };
        self.select(ix, cx);
    }

    /// Goes to the first or last row.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        let count = self.files.value.as_ref().map_or(0, |files| files.len());
        if count > 0 {
            self.select(if last { count - 1 } else { 0 }, cx);
        }
    }

    fn render_file(&self, file: &FileChange, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.current.as_ref() == Some(&file.path);
        let active = common::selection(cx);
        let exists_there = file.kind != ChangeKind::Deleted;
        h_flex()
            .id(SharedString::from(format!("compared:{}", file.path)))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(file.path.clone())
            .aria_selected(selected)
            .relative()
            .h(rems(2.4))
            .w_full()
            .px_3()
            .gap_2()
            .text_sm()
            .when(selected, |this| this.bg(active))
            .when(!selected, |this| this.child(self.glide.row(ix.into())))
            .child(common::path_label(&file.path, cx))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(common::change_color(file.kind, cx))
                    .child(match file.kind {
                        ChangeKind::Added => t!("app.compare.returns"),
                        ChangeKind::Deleted => t!("app.compare.leaves"),
                        _ => t!("app.compare.differs"),
                    }),
            )
            .when(selected && exists_there, |this| {
                let (repo, id, path) = (self.repo.clone(), self.id.clone(), file.path.clone());
                this.child(
                    Button::new("restore-file")
                        .xsmall()
                        .label(t!("app.compare.restore_file"))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            commands::restore_file(&repo, id.clone(), path.clone(), window, cx);
                        }),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.select(ix, cx);
            }))
            .into_any_element()
    }

    fn render_files(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(files) = self.files.value.clone() else {
            if let Some(error) = self.files.error.clone() {
                let view = cx.entity();
                return common::error(
                    "compare-error",
                    &error,
                    move |_, cx| view.update(cx, |this, cx| this.load(cx)),
                    window,
                    cx,
                );
            }
            return if self.files.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        };
        if files.is_empty() {
            return common::empty(
                IconName::Check,
                t!("app.compare.same_title"),
                t!("app.compare.same_hint"),
                cx,
            );
        }
        let view = cx.entity();
        let list = uniform_list("compared-files", files.len(), move |range, _, cx| {
            view.update(cx, |this, cx| {
                range
                    .map(|ix| this.render_file(&files[ix], ix, cx))
                    .collect::<Vec<_>>()
            })
        })
        .size_full()
        .track_scroll(&self.scroll);
        self.glide.behind(list, px(0.), cx).into_any_element()
    }
}

impl Render for CompareView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (repo, id) = (self.repo.clone(), self.id.clone());
        let differs = self.files.value.as_ref().is_some_and(|files| !files.is_empty());
        let heading = h_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .child(t!("app.compare.title", name = self.subject)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("app.compare.note")),
                    ),
            )
            .when(differs, |this| {
                this.child(
                    Button::new("restore-compared")
                        .small()
                        .label(t!("app.simple.restore_version"))
                        .on_click(move |_, window, cx| {
                            commands::restore_version(&repo, id.clone(), window, cx);
                        }),
                )
            });
        let list = div()
            .id("compared-list")
            .test_support()
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .key_context(LIST_CONTEXT)
            .role(gpui_kit::Role::List)
            .aria_label(t!("app.compare.files"))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.jump(false, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.jump(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .child(self.render_files(window, cx))
            .child(Scrollbar::vertical(&self.scroll));
        v_flex().size_full().child(heading).child(
            div().flex_1().min_h_0().child(
                h_resizable("compare-split")
                    .on_resize(Split::VersionCompare.keep())
                    .child(
                        resizable_panel()
                            .size(Split::VersionCompare.size(px(360.), cx))
                            .size_range(px(260.)..px(640.))
                            .child(list),
                    )
                    .child(
                        resizable_panel()
                            .size_range(px(300.)..px(10_000.))
                            .child(self.diff.clone()),
                    ),
            ),
        )
    }
}
