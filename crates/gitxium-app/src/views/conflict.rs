//! Resolving one conflicted file: what is being combined, a decision for each conflict, and the resulting file.

mod aids;
mod decision;
mod panes;
pub(crate) mod sides;

use std::sync::Arc;

use gitxium_core::{
    Repository, Result,
    conflict::{
        ConflictCause, ConflictDetails, OnDisk, Resolution, keep_line_endings, leftover_markers, lock_file,
    },
    merge::{Choice, HunkState, tool},
    model::{ChangeKind, ConflictPart},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ListAlignment, ListOffset, ListState, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, Redo, Undo},
        resizable::{resizable_panel, v_resizable},
        v_flex,
    },
    div, list,
    prelude::FluentBuilder as _,
    px,
};

use self::panes::Panes;
use super::{common, merge_window::Begun};
use crate::{
    commands,
    icons::IconName,
    scrolling::{self, ScrollGutter as _},
    settings::{settings, update_settings},
    state::{
        ConflictDraft, Load, Op, RepoState, repo::SLOW_AFTER, resolution::is_textual,
        result_text::watch_history,
    },
};

/// Longer sections are shortened on screen; the result always contains every line.
const MAX_SHOWN_LINES: usize = 200;
/// Above the result and the versions beside it, so that their first lines are level.
const HEAD_HEIGHT: gpui_kit::Pixels = px(32.);
/// Three texts side by side need at least this much of a window; smaller ones show them above each other.
const COLUMNS_NEED: gpui_kit::Size<gpui_kit::Pixels> = gpui_kit::Size {
    width: px(1000.),
    height: px(640.),
};
/// Unchanged lines shown around each conflict.
const CONTEXT_LINES: usize = 3;

pub struct ConflictView {
    repo: Entity<RepoState>,
    path: Option<String>,
    content: Load<Arc<ConflictDetails>>,
    /// The result of the shown file. It lives in the repository state and survives choosing another file.
    draft: Option<Entity<ConflictDraft>>,
    /// The conflict "next" and "previous" start from, counted from 0.
    current: usize,
    /// The versions beside the result; only while they are shown that way.
    panes: Option<Panes>,
    /// The window is large enough for columns.
    has_room: bool,
    /// The merge program set up in Git.
    tool: Option<String>,
    /// Whether Git remembers resolutions in this repository, once that is known.
    remembers: Option<bool>,
    /// A decision is being checked or written.
    busy: bool,
    list: ListState,
    _draft: Option<Subscription>,
}

impl ConflictView {
    pub fn new(repo: Entity<RepoState>, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self {
            repo,
            path: None,
            content: Load::default(),
            draft: None,
            current: 0,
            panes: None,
            has_room: true,
            tool: None,
            remembers: None,
            busy: false,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            _draft: None,
        }
    }

    /// What our and their side are here, as far as that is known yet.
    pub fn side_names(&self) -> (String, String) {
        let details = self.content.value.as_ref();
        sides::names(details.map_or(ConflictCause::Unknown, |details| details.origin.cause))
    }

    pub fn is_working(&self) -> bool {
        self.busy
    }

    /// Shows a file. The same path is read again, because a later rebase step may conflict there too, or somebody may
    /// have worked on the file.
    pub fn show(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.content.clear();
            self.close_panes(cx);
            self.draft = None;
            self._draft = None;
            self.busy = false;
            cx.notify();
        }
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let generation = self.content.begin();
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let path = path.clone();
                    async move {
                        // Only an offer, so settings that cannot be read are no reason to fail
                        let tool = repo.merge_tool().unwrap_or_default();
                        let prepared = repo.conflict_details(&path).and_then(|details| {
                            let sides = repo.conflict_sides(&details.file)?;
                            Ok(ConflictDraft::prepare(details, sides))
                        });
                        (prepared, tool, repo.remembers_conflicts().ok())
                    }
                })
                .await;
            let (result, tool, remembers) = result;
            let _ = this.update(cx, |this, cx| {
                this.tool = tool;
                this.remembers = remembers;
                let (details, prepared) = match result {
                    Ok(prepared) => (Ok(prepared.details.clone()), Some(prepared)),
                    Err(error) => (Err(error), None),
                };
                if !this.content.finish(generation, details) {
                    return;
                }
                if let Some(prepared) = prepared {
                    this.install(path, prepared, cx);
                }
                cx.notify();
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

    /// Goes on with the result begun for this conflict, or begins one.
    fn install(
        &mut self,
        path: String,
        prepared: crate::state::resolution::Prepared,
        cx: &mut Context<Self>,
    ) {
        let known = self.repo.read(cx).conflict_drafts.get(&path).cloned();
        let draft = match known {
            Some(draft) if draft.read(cx).is_about(&prepared.details) => {
                draft.update(cx, |draft, cx| draft.refresh(prepared.details, cx));
                draft
            }
            known => {
                // Work on another conflict in the same file is not thrown away without a word
                let earlier = known.and_then(|draft| {
                    let draft = draft.read(cx);
                    if draft.result.touched {
                        Some(draft.result(cx).to_string().into())
                    } else {
                        draft.earlier.clone()
                    }
                });
                let draft = cx.new(|_| ConflictDraft::new(prepared, earlier));
                self.repo.update(cx, |state, _| {
                    state.conflict_drafts.insert(path, draft.clone());
                });
                draft
            }
        };
        if self.draft.as_ref() == Some(&draft) {
            return;
        }
        self.current = 0;
        self.list.reset(draft.read(cx).details.file.parts.len() + 1);
        self._draft = Some(cx.observe(&draft, |this, _, cx| {
            if let Some(panes) = &mut this.panes {
                panes.level(cx);
            }
            cx.notify();
        }));
        self.draft = Some(draft);
    }

    /// Runs a decision, unless the file is no longer as shown. The draft does not count as unsaved once it went through.
    fn decide(
        &mut self,
        draft: Entity<ConflictDraft>,
        work: impl FnOnce(&Repository) -> Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        cx.notify();
        let repo = self.repo.read(cx).repo.clone();
        let (details, version) = {
            let draft = draft.read(cx);
            (draft.details.clone(), draft.version().to_owned())
        };
        // The change itself checks again. Looking first means that the new state is shown instead of an error
        let current = cx.background_spawn(async move { repo.conflict_is_current(&details, &version) });
        cx.spawn(async move |this, cx| {
            let is_stale = matches!(current.await, Ok(false));
            let running = this.update(cx, |this, cx| {
                if is_stale {
                    this.busy &= this.draft.as_ref() != Some(&draft);
                    this.load(cx);
                    cx.notify();
                    return None;
                }
                Some(this.repo.update(cx, |state, cx| {
                    state.run(Op::new("conflict.resolve"), cx, |repo, _, _| work(repo))
                }))
            });
            let Ok(Some(running)) = running else {
                return;
            };
            let saved = running.await.is_some();
            draft.update(cx, |draft, _| draft.result.touched &= !saved);
            let _ = this.update(cx, |this, cx| {
                if saved && is_textual(&draft.read(cx).details) {
                    commands::offer_memory(&this.repo, cx);
                }
                if this.draft.as_ref() == Some(&draft) {
                    this.busy = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Decides about the whole file, provided it still is as shown.
    fn resolve(&mut self, resolution: Resolution, cx: &mut Context<Self>) {
        if let Some(draft) = self.draft.clone() {
            self.resolve_draft(draft, resolution, cx);
        }
    }

    fn resolve_draft(
        &mut self,
        draft: Entity<ConflictDraft>,
        resolution: Resolution,
        cx: &mut Context<Self>,
    ) {
        let (path, version) = {
            let draft = draft.read(cx);
            (draft.details.file.path.clone(), draft.version().to_owned())
        };
        self.decide(
            draft,
            move |repo| repo.resolve_conflict_if(&path, &resolution, Some(&version)),
            cx,
        );
    }

    /// Checks the result for forgotten markers, then saves it.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.clone() else {
            return;
        };
        if self.busy || !can_save(draft.read(cx)) {
            return;
        }
        self.busy = true;
        cx.notify();
        let (text, revision) = {
            let draft = draft.read(cx);
            (draft.result(cx), draft.result.revision)
        };
        let details = draft.read(cx).details.clone();
        let check = cx.background_spawn(async move {
            let text = text.to_string();
            let leftover = leftover_markers(&text, &details.file).first().copied();
            (leftover, keep_line_endings(text, &details.file))
        });
        cx.spawn_in(window, async move |this, cx| {
            let (leftover, text) = check.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Going to another file meanwhile does not take the decision back
                let is_shown = this.draft.as_ref() == Some(&draft);
                this.busy &= !is_shown;
                cx.notify();
                // Typed in the meantime: what was checked is not what would be expected in the file
                if draft.read(cx).result.revision != revision || !can_save(draft.read(cx)) {
                    return;
                }
                match leftover {
                    Some(line) if is_shown => {
                        draft.update(cx, |draft, cx| draft.result.show_leftover(line, window, cx));
                    }
                    Some(line) => draft.update(cx, |draft, _| draft.result.leftover = Some(line)),
                    None => this.resolve_draft(draft, Resolution::Content(text), cx),
                }
            });
        })
        .detach();
    }

    /// Goes to a conflict in the list and in the result.
    fn go_to(&mut self, conflict: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.draft else {
            return;
        };
        let Some(part) = draft.read(cx).part_of(conflict) else {
            return;
        };
        self.current = conflict;
        self.list.scroll_to(ListOffset {
            item_ix: part + 1,
            offset_in_item: px(0.),
        });
        draft.update(cx, |draft, cx| draft.result.show(part, window, cx));
        if let Some(panes) = &self.panes {
            panes.show(conflict, cx);
        }
        cx.notify();
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.draft.as_ref().map_or(0, |draft| draft.read(cx).count());
        if count > 0 {
            let next = self.current + if forward { 1 } else { count - 1 };
            self.go_to(next % count, window, cx);
        }
    }

    fn choose(&mut self, part: usize, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = &self.draft {
            self.current = draft.read(cx).conflict_of(part).unwrap_or(0);
            draft.update(cx, |draft, cx| draft.choose(part, choice, window, cx));
        }
    }

    /// Decides the conflict that is offered now. Returns whether there is one on show.
    pub fn decide_current(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let part = self
            .draft
            .as_ref()
            .and_then(|draft| draft.read(cx).part_of(self.current));
        let (Some(part), Some(draft)) = (part, &self.draft) else {
            return false;
        };
        let draft = draft.read(cx);
        let is_new = draft.state_of(part) != Some(HunkState::Chosen(choice));
        if is_new && draft.result.plan().offers(part, choice) {
            self.choose(part, choice, window, cx);
        }
        true
    }

    /// Goes on in a merge window, together with what was done here. Returns whether a text file is on show.
    pub fn open_window(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(draft) = self.draft.as_ref().map(|draft| draft.read(cx)) else {
            return false;
        };
        // The window would take the file as it is by now for the one that was decided about
        if self.busy || draft.outside.is_some() || !is_textual(&draft.details) {
            return false;
        }
        let begun = Begun {
            text: draft.result.touched.then(|| draft.result(cx)),
            revision: draft.result.revision,
        };
        let path = draft.details.file.path.clone();
        super::merge_window::open_conflict(&self.repo, path, begun, cx);
        true
    }

    /// Hands the file to the merge program set up in Git and waits for its result. The repository stays free meanwhile.
    fn open_tool(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.clone().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        cx.notify();
        let (path, version) = {
            let draft = draft.read(cx);
            (draft.details.file.path.clone(), draft.version().to_owned())
        };
        let op = Op {
            long: true,
            ..Op::new("conflict.mergetool")
        };
        let work = self.repo.update(cx, |state, cx| {
            state.run(op, cx, move |repo, cancel, _| {
                repo.resolve_with_tool(&path, &version, cancel)
            })
        });
        cx.spawn(async move |this, cx| {
            let saved = work.await.is_some();
            draft.update(cx, |draft, _| draft.result.touched &= !saved);
            let _ = this.update(cx, |this, cx| {
                this.busy &= this.draft.as_ref() != Some(&draft);
                cx.notify();
            });
        })
        .detach();
    }

    /// Undo and redo inside the result, never of the repository.
    fn edit_history(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.draft else {
            return;
        };
        let editor = draft.update(cx, |draft, cx| draft.editor(window, cx));
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        let action: Box<dyn gpui_kit::Action> = if forward { Box::new(Redo) } else { Box::new(Undo) };
        window.dispatch_action(action, cx);
    }

    /// Other files with results that are not saved yet.
    fn unsaved_elsewhere(&self, cx: &App) -> Vec<String> {
        let state = self.repo.read(cx);
        let open = state.status().map(|status| status.conflicts.as_slice());
        open.unwrap_or_default()
            .iter()
            .filter(|file| Some(&file.path) != self.path.as_ref())
            .filter(|file| {
                let draft = state.conflict_drafts.get(&file.path);
                draft.is_some_and(|draft| draft.read(cx).result.touched)
            })
            .map(|file| file.path.clone())
            .collect()
    }

    fn render_header(&self, details: &ConflictDetails, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(common::change_badge(ChangeKind::Conflicted, cx))
                    .child(common::path_label(&details.file.path, cx)),
            )
            .child(
                div()
                    .id("conflict-operation")
                    .test_support()
                    .aria_label(sides::operation(&details.origin))
                    .text_sm()
                    .child(sides::operation(&details.origin)),
            )
            .into_any_element()
    }

    /// Scrolls with the conflicts, so that a small window keeps room for them and the result.
    fn render_intro(&self, details: &ConflictDetails, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .child(sides::sources(details, settings(cx).simple, cx))
            .child(self.render_file_actions(details, cx))
            .into_any_element()
    }

    /// What can be done with a text file as a whole.
    fn render_file_actions(&self, details: &ConflictDetails, cx: &Context<Self>) -> AnyElement {
        let blocked = self.busy
            || self
                .draft
                .as_ref()
                .is_none_or(|draft| draft.read(cx).outside.is_some());
        let (ours, theirs) = sides::names(details.origin.cause);
        let whole = |id: &'static str, side: String, resolution: fn() -> Resolution| {
            Button::new(id)
                .small()
                .label(t!("app.conflict.whole", side = side))
                .disabled(blocked)
                .on_click(cx.listener(move |this, _, _, cx| this.resolve(resolution(), cx)))
        };
        h_flex()
            .flex_wrap()
            .gap_2()
            // For lock files the notice above offers the same
            .when(lock_file(&details.file.path).is_none(), |this| {
                this.child(whole("take-ours", ours, || Resolution::Ours))
                    .child(whole("take-theirs", theirs, || Resolution::Theirs))
            })
            .child(
                Button::new("merge-window")
                    .small()
                    .icon(IconName::GitMerge)
                    .label(t!("merging.open_window"))
                    .disabled(blocked)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_window(cx);
                    })),
            )
            // When Git starts GitXium itself, that is the window above
            .when(
                !settings(cx).simple && self.tool.as_deref() != Some(tool::NAME),
                |this| {
                    let hint = match &self.tool {
                        Some(tool) => t!("merge.tool_hint", name = tool),
                        None => t!("merge.tool_missing"),
                    };
                    this.child(
                        Button::new("merge-tool")
                            .small()
                            .label(t!("merge.tool"))
                            .tooltip(hint)
                            .disabled(blocked || self.tool.is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.open_tool(cx))),
                    )
                },
            )
            .child(
                Button::new("conflict-layout")
                    .small()
                    .icon(IconName::Columns2)
                    .label(t!("merge.columns"))
                    .selected(!settings(cx).stacked_conflicts && self.has_room)
                    .disabled(!self.has_room)
                    .when(!self.has_room, |this| this.tooltip(t!("merge.columns_need_room")))
                    .on_click(cx.listener(|_, _, _, cx| {
                        update_settings(cx, |settings| {
                            settings.stacked_conflicts = !settings.stacked_conflicts;
                        });
                        cx.notify();
                    })),
            )
            .when(details.base.is_some(), |this| {
                this.child(
                    Button::new("show-base")
                        .small()
                        .label(t!("app.conflict.show_base"))
                        .selected(settings(cx).conflict_base)
                        .on_click(cx.listener(|this, _, _, cx| {
                            update_settings(cx, |settings| settings.conflict_base ^= true);
                            this.list.remeasure();
                            cx.notify();
                        })),
                )
            })
            .children(self.render_memory(cx))
            .child(
                Button::new("explain-conflict")
                    .small()
                    .label(t!("hosting.explain.conflict"))
                    .on_click({
                        let file = details.file.clone();
                        move |_, window, cx| super::explain::conflict(&file, window, cx)
                    }),
            )
            .into_any_element()
    }

    fn notice(&self, id: &'static str, text: String, buttons: Vec<Button>, cx: &App) -> AnyElement {
        h_flex()
            .id(id)
            .test_support()
            .role(gpui_kit::Role::Status)
            .flex_none()
            .flex_wrap()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().warning.opacity(0.12))
            .text_sm()
            .child(div().flex_1().min_w(px(240.)).child(text))
            .children(buttons)
            .into_any_element()
    }

    /// Something that has to be known before going on.
    fn render_notices(&self, draft: &ConflictDraft, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut notices = self.render_aids(draft, cx);
        if let Some(outside) = draft.outside.as_ref().filter(|_| !draft.follows()) {
            let keep = Button::new("keep-mine")
                .small()
                .label(t!("app.conflict.outside_keep"))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(draft) = &this.draft {
                        draft.update(cx, |draft, cx| draft.keep_mine(cx));
                    }
                }));
            let (text, take) = match &outside.on_disk {
                OnDisk::Changed(Some(_)) => (
                    t!("app.conflict.outside"),
                    Button::new("take-outside")
                        .label(t!("app.conflict.outside_take"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(draft) = &this.draft {
                                draft.update(cx, |draft, cx| draft.take_outside(window, cx));
                            }
                        })),
                ),
                other => (
                    if *other == OnDisk::Deleted {
                        t!("app.conflict.outside_deleted")
                    } else {
                        t!("app.conflict.outside_other")
                    },
                    Button::new("take-disk")
                        .label(t!("app.conflict.take_disk"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(draft) = &this.draft {
                                draft.update(cx, |draft, cx| draft.keep_mine(cx));
                            }
                            this.resolve(Resolution::Worktree, cx);
                        })),
                ),
            };
            notices.push(self.notice(
                "conflict-outside",
                text,
                vec![take.small().disabled(self.busy), keep],
                cx,
            ));
        }
        if let Some(earlier) = &draft.earlier {
            let earlier = earlier.clone();
            let copy = Button::new("copy-earlier")
                .small()
                .label(t!("app.common.copy"))
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(earlier.to_string()));
                });
            let close = Button::new("drop-earlier")
                .small()
                .label(t!("app.common.close"))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(draft) = &this.draft {
                        draft.update(cx, |draft, cx| {
                            draft.earlier = None;
                            cx.notify();
                        });
                    }
                }));
            notices.push(self.notice(
                "conflict-earlier",
                t!("app.conflict.earlier"),
                vec![copy, close],
                cx,
            ));
        }
        notices
    }

    fn render_result(
        &self,
        draft: &Entity<ConflictDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = draft.update(cx, |draft, cx| draft.editor(window, cx));
        let (is_begun, can_redo) = {
            let result = &draft.read(cx).result;
            (result.is_begun(), result.can_redo())
        };
        // At the end of the history of this text, undo must not go on with the repository
        watch_history(v_flex(), draft)
            .id("conflict-result")
            .test_support()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .h(HEAD_HEIGHT)
                    .px_3()
                    .gap_1()
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_semibold()
                            .child(t!("app.conflict.result")),
                    )
                    // With columns it stands in the row above them, where there is room
                    .children(self.render_combine(draft, cx).filter(|_| self.panes.is_none()))
                    .child(
                        common::icon_button("result-undo", IconName::Undo2, t!("app.conflict.undo"))
                            .disabled(!is_begun)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.edit_history(false, window, cx)),
                            ),
                    )
                    .child(
                        common::icon_button("result-redo", IconName::Redo2, t!("app.conflict.redo"))
                            .disabled(!can_redo)
                            .on_click(cx.listener(|this, _, window, cx| this.edit_history(true, window, cx))),
                    )
                    .child(
                        Button::new("result-reset")
                            .small()
                            .ghost()
                            .label(t!("app.conflict.start_over"))
                            .disabled(!is_begun)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(draft) = &this.draft {
                                    draft.update(cx, |draft, cx| draft.result.start_over(window, cx));
                                }
                            })),
                    ),
            )
            .child(
                div().flex_1().min_h_0().child(scrolling::editor(
                    &editor,
                    Editor::new(&editor)
                        .h(gpui_kit::relative(1.))
                        .bordered(false)
                        .aria_label(t!("app.conflict.result")),
                )),
            )
            .into_any_element()
    }

    fn render_footer(&self, draft: &ConflictDraft, cx: &Context<Self>) -> AnyElement {
        let (count, undecided) = (draft.count(), draft.undecided());
        let text = if draft.outside.is_some() {
            t!("app.conflict.outside_first")
        } else if let Some(line) = draft.result.leftover {
            t!("app.conflict.marker_line", line = line)
        } else {
            match undecided {
                Some(0) | None if draft.result.is_loaded() => t!("app.conflict.outside_loaded"),
                Some(0) => t!("app.conflict.ready"),
                Some(open) => t!("app.conflict.remaining", count = open, total = count),
                None => t!("app.conflict.unlocated"),
            }
        };
        let taken = draft.sides.sides.taken();
        let elsewhere = self.unsaved_elsewhere(cx);
        v_flex()
            .flex_none()
            .border_t_1()
            .border_color(cx.theme().border)
            .when(!elsewhere.is_empty(), |this| {
                this.child(
                    div()
                        .id("conflict-unsaved")
                        .test_support()
                        .px_3()
                        .pt_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .truncate()
                        .child(t!("app.conflict.unsaved_elsewhere", names = elsewhere.join(", "))),
                )
            })
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .child(
                        common::icon_button(
                            "previous-conflict",
                            IconName::ArrowUp,
                            t!("app.conflict.previous"),
                        )
                        .disabled(count == 0)
                        .on_click(cx.listener(|this, _, window, cx| this.step(false, window, cx))),
                    )
                    .child(
                        common::icon_button("next-conflict", IconName::ArrowDown, t!("app.conflict.next"))
                            .disabled(count == 0)
                            .on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx))),
                    )
                    .when(count > 0, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_sm()
                                .child(format!("{}/{count}", self.current + 1)),
                        )
                    })
                    // On the left, because notices cover the right corner
                    .child(
                        Button::new("save-resolution")
                            .primary()
                            .label(t!("app.conflict.save"))
                            .disabled(self.busy || !can_save(draft))
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    )
                    .child(
                        div()
                            .id("conflict-state")
                            .test_support()
                            .role(gpui_kit::Role::Status)
                            .aria_label(text.clone())
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(text)
                            .when(taken > 0, |this| {
                                this.child(div().text_xs().child(t!("merge.taken", count = taken)))
                            }),
                    ),
            )
            .into_any_element()
    }

    /// The first item is the introduction, the others are the parts of the file.
    fn render_item(&self, item: usize, cx: &Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let details = draft.read(cx).details.clone();
        let Some(ix) = item.checked_sub(1) else {
            return self.render_intro(&details, cx);
        };
        match details.file.parts.get(ix) {
            Some(ConflictPart::Common { text }) => {
                render_common(text, ix == 0, ix + 1 == details.file.parts.len(), cx)
            }
            Some(ConflictPart::Conflict { ours, base, theirs }) => {
                self.render_conflict(ix, draft, &details, [ours, theirs], base.as_deref(), cx)
            }
            None => div().into_any_element(),
        }
    }

    fn render_conflict(
        &self,
        ix: usize,
        draft: &Entity<ConflictDraft>,
        details: &ConflictDetails,
        [ours, theirs]: [&str; 2],
        base: Option<&str>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (state, is_current) = {
            let draft = draft.read(cx);
            (draft.state_of(ix), draft.part_of(self.current) == Some(ix))
        };
        let chosen = |choice: Choice| state == Some(HunkState::Chosen(choice));
        let uses = |choice: Choice| {
            chosen(choice) || (chosen(Choice::Both) || chosen(Choice::Words)) && choice != Choice::Neither
        };
        let dimmed = |choice: Choice| matches!(state, Some(HunkState::Chosen(_))) && !uses(choice);
        let theme = cx.theme();
        let (ours_color, theirs_color, base_color) = (theme.chart_1, theme.chart_2, theme.muted_foreground);
        let (ours_name, theirs_name) = sides::names(details.origin.cause);
        let side = |title: String, text: &str, color: Hsla, dimmed: bool, cx: &App| {
            v_flex()
                .flex_1()
                .min_w_0()
                .when(dimmed, |this| this.opacity(0.45))
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .font_semibold()
                        .truncate()
                        .bg(color.opacity(0.16))
                        .child(title),
                )
                .child(render_lines(text, Some(color.opacity(0.07)), cx))
        };
        let line = || div().w(px(1.)).flex_none().bg(cx.theme().border);
        let base = base.filter(|_| settings(cx).conflict_base);
        div()
            .px_3()
            .py_2()
            .child(
                v_flex()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(match state {
                        Some(HunkState::Undecided) => cx.theme().warning,
                        _ if is_current => cx.theme().primary,
                        _ => cx.theme().border,
                    })
                    .overflow_hidden()
                    .child(self.render_choices(ix, draft, details, base.is_some(), cx))
                    .child(
                        h_flex()
                            .items_stretch()
                            .child(side(ours_name, ours, ours_color, dimmed(Choice::Left), cx))
                            .when_some(base, |this, base| {
                                this.child(line()).child(side(
                                    t!("app.conflict.base"),
                                    base,
                                    base_color,
                                    dimmed(Choice::Neither),
                                    cx,
                                ))
                            })
                            .child(line())
                            .child(side(theirs_name, theirs, theirs_color, dimmed(Choice::Right), cx)),
                    ),
            )
            .into_any_element()
    }

    /// Decides everything at once that is no question of content.
    fn render_combine(&self, draft: &Entity<ConflictDraft>, cx: &Context<Self>) -> Option<Button> {
        let count = draft.read(cx).simple_count();
        (count > 0).then(|| {
            Button::new("combine-words")
                .small()
                .label(t!("merge.combine_all", count = count))
                .tooltip(t!("merge.combine_hint"))
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(draft) = &this.draft {
                        draft.update(cx, |draft, cx| draft.result.combine_words(window, cx));
                    }
                }))
        })
    }

    /// The ways to decide one conflict.
    fn render_choices(
        &self,
        ix: usize,
        draft: &Entity<ConflictDraft>,
        details: &ConflictDetails,
        with_base: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (state, has_words) = {
            let draft = draft.read(cx);
            (draft.state_of(ix), draft.has_words(ix))
        };
        let (ours, theirs) = sides::names(details.origin.cause);
        let button = |id: &'static str, label: String, value: Choice| {
            Button::new((id, ix))
                .small()
                .label(label)
                .selected(state == Some(HunkState::Chosen(value)))
                .disabled(state.is_none())
                .on_click(cx.listener(move |this, _, window, cx| this.choose(ix, value, window, cx)))
        };
        let use_side = |side: &String| t!("app.conflict.use", side = side);
        h_flex()
            .p_2()
            .gap_2()
            .flex_wrap()
            .child(button("use-ours", use_side(&ours), Choice::Left))
            .child(button("use-theirs", use_side(&theirs), Choice::Right))
            .child(button("use-both", t!("app.conflict.use_both"), Choice::Both))
            .when(has_words, |this| {
                this.child(
                    button("use-words", t!("merge.use_words"), Choice::Words)
                        .tooltip(t!("merge.combine_hint")),
                )
            })
            .when(with_base, |this| {
                this.child(button("use-base", t!("app.conflict.use_base"), Choice::Neither))
            })
            .when(state == Some(HunkState::Edited), |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("app.conflict.edited")),
                )
            })
            .into_any_element()
    }

    /// The current conflict above the columns: its number, its choices and, when asked for, the common ancestor.
    fn render_current(&self, draft: &Entity<ConflictDraft>, cx: &Context<Self>) -> AnyElement {
        let details = draft.read(cx).details.clone();
        let count = draft.read(cx).count();
        let part = draft.read(cx).part_of(self.current);
        let base = match part.and_then(|part| details.file.parts.get(part)) {
            Some(ConflictPart::Conflict { base: Some(base), .. }) if settings(cx).conflict_base => {
                Some(base.clone())
            }
            _ => None,
        };
        v_flex()
            .id("current-conflict")
            .test_support()
            .flex_none()
            .border_y_1()
            .border_color(cx.theme().border)
            .children(part.map(|part| {
                h_flex()
                    .pl_3()
                    .child(div().flex_none().text_sm().child(t!(
                        "merge.current",
                        number = self.current + 1,
                        count = count
                    )))
                    .child(self.render_choices(part, draft, &details, settings(cx).conflict_base, cx))
                    .children(self.render_combine(draft, cx))
            }))
            .children(base.map(|base| {
                v_flex()
                    .id("current-base")
                    .test_support()
                    .max_h(px(140.))
                    .overflow_y_scroll()
                    .child(
                        div()
                            .px_3()
                            .text_xs()
                            .font_semibold()
                            .child(t!("app.conflict.base")),
                    )
                    .child(render_lines(
                        &base,
                        Some(cx.theme().muted_foreground.opacity(0.07)),
                        cx,
                    ))
            }))
            .into_any_element()
    }

    /// Both versions above, what comes out of them below.
    fn render_merge(
        &self,
        draft: &Entity<ConflictDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let parts = div()
            .relative()
            .size_full()
            .child(
                list(
                    self.list.clone(),
                    cx.processor(|this, ix: usize, _, cx| this.render_item(ix, cx)),
                )
                .size_full(),
            )
            .scroll_gutter(&self.list);
        v_resizable("conflict-split")
            .on_resize(common::Split::Conflict.keep())
            .child(
                resizable_panel()
                    .when_some(common::Split::Conflict.chosen(cx), |this, size| this.size(size))
                    .size_range(px(90.)..px(10_000.))
                    .child(parts),
            )
            .child(
                resizable_panel()
                    .size_range(px(90.)..px(10_000.))
                    .child(self.render_result(draft, window, cx)),
            )
            .into_any_element()
    }
}

/// Where the conflicts cannot be told apart, the text was written as a whole. Saving looks for markers in any case, and
/// nothing that is still open is without them.
fn can_save(draft: &ConflictDraft) -> bool {
    let is_open = draft.undecided().is_some_and(|open| open > 0);
    draft.outside.is_none() && !is_open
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
        let root = v_flex().id("conflict-view").test_support().size_full().min_w_0();
        let Some(draft) = self.draft.clone() else {
            if let Some(error) = self.content.error.clone() {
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
            return root.when(self.content.is_slow(), |this| {
                this.child(common::loading_rows(cx))
            });
        };
        let details = draft.read(cx).details.clone();
        let root = root.child(self.render_header(&details, cx));
        if !is_textual(&details) {
            return root.child(self.render_decision(&details, cx));
        }
        // Not while a decision is under way, which is about the file as it was
        if !self.busy && draft.read(cx).follows() {
            let draft = draft.clone();
            window.defer(cx, move |window, cx| {
                draft.update(cx, |draft, cx| draft.follow_outside(window, cx));
            });
        }
        self.has_room = {
            let window = window.viewport_size();
            window.width >= COLUMNS_NEED.width && window.height >= COLUMNS_NEED.height
        };
        let stacked = settings(cx).stacked_conflicts || !self.has_room;
        let merge = if stacked {
            self.close_panes(cx);
            self.render_merge(&draft, window, cx)
        } else {
            self.render_columns(&draft, window, cx)
        };
        // With columns the sources and the choices do not scroll, as there is room for them
        let top = (!stacked).then(|| {
            v_flex()
                .flex_none()
                .child(self.render_intro(&details, cx))
                .child(self.render_current(&draft, cx))
        });
        let shown = draft.read(cx);
        root.children(self.render_notices(shown, cx))
            .children(top)
            .child(div().flex_1().min_h_0().child(merge))
            .child(self.render_footer(shown, cx))
    }
}
