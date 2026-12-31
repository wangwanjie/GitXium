//! Information about one commit and its files.

mod files;
mod tree;

use std::{cell::Cell, collections::HashMap, ops::Deref, rc::Rc, sync::Arc};

use gitxium_core::{
    containing::ContainingRef,
    model::{CommitDetail, FileChange},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, DragMoveEvent, Empty, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle,
    Window, canvas,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::PopupMenu,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    relative,
};

use super::{
    common, edge,
    glide::Glide,
    list::RowAnchor,
    selection::{self, Selection},
};
use crate::{
    actions::{
        items, perform, registry,
        target::{FileSource, Files, Object, Target},
    },
    commands::custom_items,
    format,
    icons::IconName,
    settings::{AppSettings, settings, update_settings},
    state::{Load, RepoState, repo::SLOW_AFTER},
    views::signature::SignatureView,
};
use files::Listing;
use tree::Tree;

/// Whatever the window, neither message nor files take all of the page.
const LEAST_SHARE: f32 = 0.15;
const MOST_SHARE: f32 = 0.85;
/// What dragging leaves of the message and of the files, in pixels, where there is room for both.
const LEAST_MESSAGE: f32 = 48.;
const LEAST_FILES: f32 = 96.;

/// Branches and tags shown of those that contain a commit; an old one is in thousands.
const MAX_CONTAINING: usize = 60;

impl selection::Row for String {
    type Id = Self;

    fn id(&self) -> &Self {
        self
    }
}

pub enum CommitDetailEvent {
    OpenFile {
        commit: String,
        path: String,
    },
    SelectCommit(String),
    /// The keyboard goes on into the diff.
    EnterDiff,
}

/// A commit with everything about its files that takes a look at all of them.
struct Loaded {
    detail: CommitDetail,
    tree: Tree,
    /// Where each path is in the list of files.
    index: HashMap<String, usize>,
    /// Added and deleted lines.
    totals: (u32, u32),
}

impl Loaded {
    fn new(detail: CommitDetail) -> Self {
        let paths: Vec<&str> = detail.files.iter().map(|file| file.path.as_str()).collect();
        let tree = Tree::build(&paths);
        let paths = detail.files.iter().enumerate();
        let index = paths.map(|(ix, file)| (file.path.clone(), ix)).collect();
        let totals = detail
            .files
            .iter()
            .fold((0u32, 0u32), |(additions, deletions), file| {
                (
                    additions.saturating_add(file.additions.unwrap_or(0)),
                    deletions.saturating_add(file.deletions.unwrap_or(0)),
                )
            });
        Self {
            detail,
            tree,
            index,
            totals,
        }
    }
}

impl Deref for Loaded {
    type Target = CommitDetail;

    fn deref(&self) -> &CommitDetail {
        &self.detail
    }
}

pub struct CommitDetailView {
    repo: Entity<RepoState>,
    id: Option<String>,
    detail: Load<Arc<Loaded>>,
    signature: Entity<SignatureView>,
    /// Branches and tags that contain the commit, once somebody has asked.
    containing: Load<Arc<Vec<ContainingRef>>>,
    containing_cancel: Cancel,
    open_file: Option<String>,
    /// The file the keyboard is on, which need not be open.
    current: Option<String>,
    /// The files commands are about. Going to or opening a file selects that one alone.
    selected: Selection<String>,
    anchor: RowAnchor,
    focus: FocusHandle,
    /// Around message and files.
    whole: FocusHandle,
    scroll: UniformListScrollHandle,
    glide: Glide,
    listing: Listing,
    /// Message and files, and the message alone, as of the last frame.
    page: Measure,
    message: Measure,
    /// Where the pointer took hold of the line between them, and the height of the message at that moment.
    grab: Option<(Pixels, f32)>,
    _settings: Subscription,
}

impl EventEmitter<CommitDetailEvent> for CommitDetailView {}

impl CommitDetailView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        Self {
            signature: cx.new(|cx| SignatureView::new(repo.clone(), cx)),
            repo,
            id: None,
            detail: Load::default(),
            containing: Load::default(),
            containing_cancel: Cancel::new(),
            open_file: None,
            current: None,
            selected: Selection::default(),
            anchor: RowAnchor::default(),
            focus: cx.focus_handle().tab_stop(true),
            whole: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
            listing: Listing::new(cx),
            page: Measure::default(),
            message: Measure::default(),
            grab: None,
            _settings: cx.observe_global::<AppSettings>(Self::sync_look),
        }
    }

    pub fn show(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.id == id {
            return;
        }
        self.id = id;
        self.open_file = None;
        self.current = None;
        self.selected = Selection::default();
        self.listing.folder = None;
        self.containing_cancel.cancel();
        self.containing.clear();
        // The previous commit stays visible until the next one is ready, so moving with the
        // arrow keys does not flicker; `load` drops results that arrive out of order
        self.load(cx);
        cx.notify();
    }

    pub fn set_open_file(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if let Some(path) = &path {
            self.go_to(path.clone());
            self.reveal(path);
        }
        self.open_file = path;
        cx.notify();
    }

    /// Commit and path of the first file, once loaded.
    pub fn first_file(&self) -> Option<(String, String)> {
        let detail = self.detail.value.as_ref()?;
        Some((detail.id.clone(), self.file_at(0)?.path.clone()))
    }

    /// The commit that was asked for last, once it is read.
    pub fn ready(&self) -> Option<&CommitDetail> {
        let is_ready = self.id.is_some() && !self.detail.is_loading() && self.detail.error.is_none();
        self.detail
            .value
            .as_ref()
            .map(|loaded| &loaded.detail)
            .filter(|_| is_ready)
    }

    pub fn has_failed(&self) -> bool {
        self.detail.error.is_some() && !self.detail.is_loading()
    }

    /// The file to begin with: the one the user is on, otherwise `wanted` or what is likely to be the same file under
    /// an earlier folder, otherwise the first.
    pub fn file_to_open(&self, wanted: Option<&str>) -> Option<String> {
        let files = &self.ready()?.files;
        let find = |is_it: &dyn Fn(&FileChange) -> bool| files.iter().find(|file| is_it(file));
        let current = self.open_file.as_ref().or(self.current.as_ref());
        let name = wanted.map(|path| format::split_path(path).1);
        let found = find(&|file| Some(&file.path) == current)
            .or_else(|| find(&|file| Some(file.path.as_str()) == wanted))
            .or_else(|| find(&|file| Some(format::split_path(&file.path).1) == name))
            .or_else(|| self.file_at(0));
        found.map(|file| file.path.clone())
    }

    /// The file below the pointer.
    #[cfg(test)]
    pub fn pointed_file(&self) -> Option<gpui_kit::ElementId> {
        self.glide.target()
    }

    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.whole.contains_focused(window, cx)
    }

    /// Gives the keyboard to the files, if there are any.
    pub fn focus_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ready().is_some_and(|detail| !detail.files.is_empty()) {
            self.focus.focus(window, cx);
            cx.notify();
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
                .background_spawn(async move {
                    repo.commit_detail(&id)
                        .map(|detail| Arc::new(Loaded::new(detail)))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.detail.finish(generation, result) {
                    this.start_listing();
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

    /// Walks much of the history, so only on request.
    fn load_containing(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.id.clone() else {
            return;
        };
        self.containing_cancel = Cancel::new();
        let generation = self.containing.begin();
        let (repo, cancel) = (self.repo.read(cx).repo.clone(), self.containing_cancel.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.refs_containing(&id, &cancel).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.containing.finish(generation, result) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn render_containing(&self, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let error = self.containing.error.as_ref().map(format::error_title);
        let Some(found) = self.containing.value.as_ref().filter(|_| error.is_none()) else {
            return h_flex()
                .gap_2()
                .text_xs()
                .text_color(quiet)
                .child(
                    Button::new("containing")
                        .ghost()
                        .xsmall()
                        .icon(IconName::GitBranch)
                        .label(t!("app.containing.ask"))
                        .tooltip(t!("app.containing.ask_hint"))
                        .loading(self.containing.is_loading())
                        .on_click(cx.listener(|this, _, _, cx| this.load_containing(cx))),
                )
                .children(error)
                .into_any_element();
        };
        let names: Vec<&str> = found.iter().map(|found| found.name.as_str()).collect();
        let label = if names.is_empty() {
            t!("app.containing.none")
        } else {
            t!("app.containing.title", count = names.len())
        };
        let badges = found.iter().take(MAX_CONTAINING).map(|found| {
            h_flex()
                .gap_1()
                .child(Icon::new(common::ref_icon(found.kind)).size_3())
                .child(found.name.clone())
        });
        let more = found.len().saturating_sub(MAX_CONTAINING);
        v_flex()
            .id("containing-refs")
            .test_support()
            .aria_label(format!("{label} {}", names.join(" ")))
            .gap_1()
            .text_xs()
            .child(div().text_color(quiet).child(label))
            .child(h_flex().flex_wrap().gap_x_3().gap_y_1().children(badges))
            .when(more > 0, |this| {
                this.child(
                    div()
                        .text_color(quiet)
                        .child(t!("app.containing.more", count = more)),
                )
            })
            .into_any_element()
    }

    fn render_message(&self, detail: &CommitDetail, cx: &mut Context<Self>) -> AnyElement {
        self.signature
            .update(cx, |signature, cx| signature.show(&detail.id, cx));
        let theme = cx.theme();
        let refs = self.repo.read(cx).refs.value.clone();
        let badges: Vec<_> = refs
            .iter()
            .flat_map(|refs| refs.at(&detail.id))
            .map(|info| common::ref_badge(info, None, cx).into_any_element())
            .collect();
        let target = Target::new(&self.repo, Object::Commit(detail.id.clone()));
        let message = target.clone();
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
            .child(self.signature.clone())
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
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
                    .child(
                        Button::new("copy-message")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Copy)
                            .label(t!("app.commit.message_label"))
                            .tooltip(t!("app.history.copy_message"))
                            .on_click(move |_, window, cx| {
                                perform(&registry::COPY_MESSAGE, Some(message.clone()), window, cx);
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
            .child(self.render_containing(cx))
            .into_any_element()
    }
}

fn changed_file(detail: &CommitDetail, file: &FileChange) -> Object {
    let source = FileSource::Commit(detail.id.clone());
    Object::Files(Files::new(source, vec![file.clone()]))
}

/// Opening is about the file on disk, so it is refused once that is gone or a new one of the same name.
fn file_menu(menu: PopupMenu, target: &Target, cx: &App) -> PopupMenu {
    let groups: [&[&'static registry::Command]; 4] = [
        &[
            &registry::PREVIEW_FILES,
            &registry::OPEN_VERSION,
            &registry::EDIT_OUTSIDE,
            &registry::OPEN_FILE,
            &registry::REVEAL_FILE,
        ],
        &[
            &registry::EXTERNAL_DIFF,
            &registry::FILE_HISTORY,
            &registry::LINE_HISTORY,
            &registry::BLAME,
            &registry::EXPLAIN_FILES,
        ],
        &[
            &registry::RESTORE_FILE,
            &registry::RESTORE_FILE_BEFORE,
            &registry::RESTORE_FILE_INDEX,
            &registry::TAKE_OUT_FILE,
        ],
        &[
            &registry::COPY_PATH,
            &registry::COPY_FULL_PATH,
            &registry::WEB_FILE,
            &registry::EXPORT_FILE,
        ],
    ];
    let menu = crate::commands::with_submodule_item(menu, target, cx);
    let menu = groups.iter().enumerate().fold(menu, |menu, (ix, group)| {
        let menu = if ix > 0 { menu.separator() } else { menu };
        items(menu, group, target, cx)
    });
    custom_items(menu, target, cx)
}

/// The line between message and files on its way.
struct MessageEdge;

impl CommitDetailView {
    /// The line above the files. Two clicks let the message have the height of its text again.
    fn render_message_edge(&self, cx: &mut Context<Self>) -> AnyElement {
        edge::edge("edge-message", false, cx)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.click_count > 1 {
                        this.grab = None;
                        update_settings(cx, |settings| settings.history.message_share = None);
                    } else {
                        this.grab = Some((event.position.y, this.message.height()));
                    }
                }),
            )
            .on_drag(MessageEdge, |_, _, _, cx| cx.new(|_| Empty))
            .into_any_element()
    }

    fn drag_message(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let (Some((from, before)), page) = (self.grab, self.page.height()) else {
            return;
        };
        if page <= 0. {
            return;
        }
        let share = share_of(before + f32::from(y - from), page);
        update_settings(cx, |settings| settings.history.message_share = Some(share));
        cx.notify();
    }
}

/// The part of the page a message of this height takes, so that something is left of both.
fn share_of(height: f32, page: f32) -> f32 {
    let least = (LEAST_MESSAGE / page).clamp(LEAST_SHARE, 0.5);
    let most = (1. - LEAST_FILES / page).clamp(0.5, MOST_SHARE);
    (height / page).clamp(least, most)
}

/// Where something was in the last frame.
#[derive(Clone, Default)]
struct Measure(Rc<Cell<Pixels>>);

impl Measure {
    /// A child for what is measured, which must be positioned.
    fn mark(&self) -> impl IntoElement + use<> {
        let height = self.0.clone();
        canvas(move |area, _, _| height.set(area.size.height), |_, _, _, _| {})
            .absolute()
            .top_0()
            .left_0()
            .size_full()
    }

    fn height(&self) -> f32 {
        self.0.get().into()
    }
}

impl Render for CommitDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.anchor.clear();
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
            let share = settings(cx)
                .history
                .message_share
                .filter(|share| share.is_finite());
            let message = div()
                .relative()
                .w_full()
                .map(|this| match share {
                    // The files keep the space they need, and the message a part whatever is left
                    Some(share) if !detail.files.is_empty() => {
                        let share = share.clamp(LEAST_SHARE, MOST_SHARE);
                        this.h(relative(share))
                            .flex_shrink(1.)
                            .min_h(relative(LEAST_SHARE))
                    }
                    _ if detail.files.is_empty() => this.flex_shrink(1.).min_h_0().max_h(relative(0.8)),
                    _ => this
                        .flex_shrink(1.)
                        .min_h(relative(LEAST_SHARE))
                        .max_h(relative(0.5)),
                })
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("commit-message")
                        .test_support()
                        .w_full()
                        // As high as its text, or as what there is for it
                        .flex_auto()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(self.render_message(&detail, cx)),
                )
                .child(self.message.mark());
            v_flex()
                .size_full()
                .relative()
                .child(self.page.mark())
                .on_drag_move(cx.listener(|this, event: &DragMoveEvent<MessageEdge>, _, cx| {
                    this.drag_message(event.event.position.y, cx);
                }))
                .child(message)
                .child(self.render_files(&detail, window, cx))
                .into_any_element()
        } else if self.detail.is_slow() {
            common::loading_rows(cx)
        } else {
            div().into_any_element()
        };
        div()
            .id("commit-detail")
            .track_focus(&self.whole)
            .size_full()
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neither_message_nor_files_disappear() {
        assert_eq!(share_of(200., 400.), 0.5);
        assert_eq!(share_of(-50., 400.), LEAST_SHARE);
        assert_eq!(share_of(4000., 400.), 0.76);
        // No room for both, so that they share it
        assert_eq!(share_of(0., 80.), 0.5);
        assert_eq!(share_of(500., 80.), 0.5);
    }
}
