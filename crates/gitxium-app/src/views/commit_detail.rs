//! Information about one commit and its files.

use std::{rc::Rc, sync::Arc};

use gitxium_core::model::{CommitDetail, DiffSource, FileChange};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        list::ListItem,
        menu::{ContextMenuExt as _, PopupMenu},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{
    common,
    preview::{Items, PreviewFile, PreviewList},
};
use crate::{
    actions::{
        item, perform, registry,
        target::{FileSource, Files, Object, Target},
    },
    format,
    icons::IconName,
    state::{Load, RepoState, repo::SLOW_AFTER},
};

pub enum CommitDetailEvent {
    OpenFile { commit: String, path: String },
    SelectCommit(String),
}

pub struct CommitDetailView {
    repo: Entity<RepoState>,
    id: Option<String>,
    detail: Load<Arc<CommitDetail>>,
    open_file: Option<String>,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<CommitDetailEvent> for CommitDetailView {}

impl CommitDetailView {
    pub fn new(repo: Entity<RepoState>, _: &mut Context<Self>) -> Self {
        Self {
            repo,
            id: None,
            detail: Load::default(),
            open_file: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn show(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.id == id {
            return;
        }
        self.id = id;
        self.open_file = None;
        // The previous commit stays visible until the next one is ready, so moving with the
        // arrow keys does not flicker; `load` drops results that arrive out of order
        self.load(cx);
        cx.notify();
    }

    pub fn set_open_file(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        self.open_file = path;
        cx.notify();
    }

    /// Commit and path of the first file, once loaded.
    pub fn first_file(&self) -> Option<(String, String)> {
        let detail = self.detail.value.as_ref()?;
        Some((detail.id.clone(), detail.files.first()?.path.clone()))
    }

    /// The opened file as an object for commands.
    pub fn selection(&self) -> Option<Object> {
        let detail = self.detail.value.as_ref()?;
        let current = Some(&detail.id) == self.id.as_ref();
        let open = self.open_file.as_ref().filter(|_| current)?;
        let file = detail.files.iter().find(|file| file.path == *open)?;
        Some(changed_file(detail, file))
    }

    /// The files of the commit, starting at the opened one.
    pub fn preview(&self) -> Option<PreviewList> {
        self.preview_of(self.id.as_ref()?, self.open_file.as_ref()?)
    }

    pub fn preview_of(&self, commit: &str, path: &str) -> Option<PreviewList> {
        let detail = self.detail.value.clone().filter(|detail| detail.id == commit)?;
        let ix = detail.files.iter().position(|file| file.path == path)?;
        Some(preview_from(&detail, ix))
    }

    /// Moves the opened file up or down.
    pub fn step_file(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        let current = detail
            .files
            .iter()
            .position(|file| Some(&file.path) == self.open_file.as_ref());
        let next = match (current, forward) {
            (None, _) => 0,
            (Some(ix), true) => (ix + 1).min(detail.files.len().saturating_sub(1)),
            (Some(ix), false) => ix.saturating_sub(1),
        };
        if let Some(file) = detail.files.get(next) {
            self.scroll
                .scroll_to_item(next, gpui_kit::ScrollStrategy::Nearest);
            cx.emit(CommitDetailEvent::OpenFile {
                commit: detail.id.clone(),
                path: file.path.clone(),
            });
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.id.clone() else {
            self.detail.clear();
            return;
        };
        let generation = self.detail.begin();
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.commit_detail(&id).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.detail.finish(generation, result) {
                    this.scroll.scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.detail.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_message(&self, detail: &CommitDetail, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let refs = self.repo.read(cx).refs.value.clone();
        let badges: Vec<_> = refs
            .iter()
            .flat_map(|refs| refs.at(&detail.id))
            .map(|info| common::ref_badge(info, cx).into_any_element())
            .collect();
        let target = Target::new(&self.repo, Object::Commit(detail.id.clone()));
        v_flex()
            .p_4()
            .gap_3()
            .child(div().font_semibold().child(if detail.subject.is_empty() {
                t!("app.history.no_subject")
            } else {
                detail.subject.clone()
            }))
            .when(!badges.is_empty(), |this| {
                this.child(h_flex().flex_wrap().gap_1().children(badges))
            })
            .when(!detail.body.trim().is_empty(), |this| {
                this.child(div().text_sm().child(detail.body.trim().to_owned()))
            })
            .child(
                h_flex()
                    .gap_3()
                    .child(common::avatar(&detail.author.name, cx))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .text_sm()
                            .child(
                                div()
                                    .truncate()
                                    .child(format!("{}  {}", detail.author.name, detail.author.email)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format::date_time(detail.author.time)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .child(
                        Button::new("copy-id")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Copy)
                            .label(format::short_id(&detail.id).to_owned())
                            .tooltip(t!("app.history.copy_id"))
                            .on_click(move |_, window, cx| {
                                perform(&registry::COPY_COMMIT, Some(target.clone()), window, cx);
                            }),
                    )
                    .children(detail.parents.iter().enumerate().map(|(ix, parent)| {
                        let target = parent.clone();
                        Button::new(("parent", ix))
                            .ghost()
                            .xsmall()
                            .label(format!("↑ {}", format::short_id(parent)))
                            .tooltip(t!("app.history.go_parent"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(CommitDetailEvent::SelectCommit(target.clone()));
                            }))
                    })),
            )
            .into_any_element()
    }

    fn render_files(&self, detail: &Arc<CommitDetail>, cx: &mut Context<Self>) -> AnyElement {
        let (detail, open) = (detail.clone(), self.open_file.clone());
        let (owner, repo) = (cx.entity().downgrade(), self.repo.clone());
        let (additions, deletions) = detail.files.iter().fold((0u32, 0u32), |(a, d), file| {
            (
                a.saturating_add(file.additions.unwrap_or(0)),
                d.saturating_add(file.deletions.unwrap_or(0)),
            )
        });
        v_flex()
            .flex_1()
            .min_h(rems(10.))
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .h_8()
                    .flex_none()
                    .px_4()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("app.common.file_count", count = detail.files.len())),
                    )
                    .child(common::counts(additions, deletions, cx)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list("commit-files", detail.files.len(), move |range, _, cx| {
                            range
                                .map(|ix| {
                                    let file = &detail.files[ix];
                                    let (commit, path) = (detail.id.clone(), file.path.clone());
                                    let owner = owner.clone();
                                    let (menu_repo, menu_detail) = (repo.clone(), detail.clone());
                                    let row = ListItem::new(("commit-file", ix))
                                        .selected(open.as_ref() == Some(&file.path))
                                        .accessibility_label(file.path.clone())
                                        .h(rems(1.87))
                                        .w_full()
                                        .px_4()
                                        .text_sm()
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap_2()
                                                .child(common::change_badge(file.kind, cx))
                                                .child(common::path_label(&file.path, cx))
                                                .child(common::line_counts(file, cx)),
                                        )
                                        .on_click(move |_, _, cx| {
                                            let _ = owner.update(cx, |_, cx| {
                                                cx.emit(CommitDetailEvent::OpenFile {
                                                    commit: commit.clone(),
                                                    path: path.clone(),
                                                });
                                            });
                                        });
                                    div()
                                        .id(("commit-file-row", ix))
                                        .test_support()
                                        .child(row)
                                        .context_menu(move |menu, _, cx| {
                                            file_menu(menu, &menu_repo, &menu_detail, ix, cx)
                                        })
                                })
                                .collect::<Vec<_>>()
                        })
                        .size_full()
                        .track_scroll(&self.scroll),
                    )
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .into_any_element()
    }
}

fn preview_from(detail: &Arc<CommitDetail>, ix: usize) -> PreviewList {
    let detail = detail.clone();
    PreviewList::Files(Items {
        count: detail.files.len(),
        ix,
        get: Rc::new(move |ix| {
            let source = DiffSource::Commit {
                id: detail.id.clone(),
            };
            Some(PreviewFile::new(source, detail.files.get(ix)?))
        }),
    })
}

fn changed_file(detail: &CommitDetail, file: &FileChange) -> Object {
    Object::Files(Files {
        source: FileSource::Commit(detail.id.clone()),
        files: vec![file.clone()],
    })
}

/// Commands for one file of a commit.
fn file_menu(
    menu: PopupMenu,
    repo: &Entity<RepoState>,
    detail: &Arc<CommitDetail>,
    ix: usize,
    cx: &App,
) -> PopupMenu {
    let Some(file) = detail.files.get(ix) else {
        return menu;
    };
    let target = Target::new(repo, changed_file(detail, file));
    let groups: [&[&'static registry::Command]; 4] = [
        &[&registry::PREVIEW_FILES],
        &[
            &registry::RESTORE_FILE,
            &registry::RESTORE_FILE_BEFORE,
            &registry::RESTORE_FILE_INDEX,
            &registry::EXPORT_FILE,
        ],
        &[&registry::BLAME, &registry::FILE_HISTORY],
        &[&registry::COPY_PATH, &registry::OPEN_FILE, &registry::REVEAL_FILE],
    ];
    groups.iter().enumerate().fold(menu, |menu, (ix, commands)| {
        let menu = if ix > 0 { menu.separator() } else { menu };
        commands
            .iter()
            .fold(menu, |menu, command| menu.item(item(command, &target, cx)))
    })
}

impl Render for CommitDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = if self.id.is_none() {
            common::empty(
                IconName::GitCommitHorizontal,
                t!("app.history.none_title"),
                t!("app.history.none_hint"),
                cx,
            )
        } else if let Some(error) = &self.detail.error {
            let owner = cx.entity().downgrade();
            common::error(
                "detail-error",
                error,
                move |_, cx: &mut App| {
                    let _ = owner.update(cx, |this, cx| this.load(cx));
                },
                window,
                cx,
            )
        } else if let Some(detail) = self.detail.value.clone() {
            v_flex()
                .size_full()
                .child(
                    div()
                        .id("commit-message")
                        .flex_none()
                        .max_h(gpui_kit::relative(0.5))
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(self.render_message(&detail, cx)),
                )
                .child(self.render_files(&detail, cx))
                .into_any_element()
        } else if self.detail.is_slow() {
            common::loading_rows(cx)
        } else {
            div().into_any_element()
        };
        div()
            .id("commit-detail")
            .size_full()
            .bg(cx.theme().background)
            .child(body)
    }
}
