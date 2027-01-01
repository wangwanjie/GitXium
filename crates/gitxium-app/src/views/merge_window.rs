//! A window that merges two versions of a file, with or without their common ancestor. Both versions are above, the
//! result, which can be edited, is below.

mod columns;
mod outside;
mod saving;
mod whole;

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use gitxium_core::{
    GitError,
    merge::{
        Choice, HunkState,
        files::{Inputs, Opened, Slot, Unfit, version_on_disk},
    },
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, Entity, FocusHandle, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TaskExt as _, TestSupportExt as _,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _, TitleBar,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, Redo, Rope, Undo},
        menu::{DropdownMenu as _, PopupMenuItem},
        resizable::{resizable_panel, v_resizable},
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use self::{columns::Columns, saving::Problem};
use super::common;
use crate::settings::{settings, update_settings};
use crate::{
    actions::{
        APP_CONTEXT, CloseTab, CloseWindow, NextChange, PreviousChange, RedoOperation, SaveFile, Search,
        TakeBoth, TakeLeft, TakeNeither, TakeRight, UndoOperation,
    },
    closing::{self, What, Work},
    icons::IconName,
    scrolling,
    state::{
        Load, RepoState,
        merging::{Goal, MergeDraft, Place, Request},
        repo::SLOW_AFTER,
        result_text::{line_count, watch_history},
    },
    windows,
};

/// Called once the result was saved where the goal says.
pub type Done = Box<dyn FnOnce(&mut App)>;

pub struct MergeView {
    request: Request,
    content: Load<()>,
    draft: Option<Entity<MergeDraft>>,
    /// Files that cannot be merged line by line.
    unfit: Option<(Arc<Opened>, Unfit)>,
    /// Where the goal wants the result, as it was when the versions were read.
    slot: Option<Slot>,
    columns: Option<Columns>,
    /// The difference that choices are about, counted from 0.
    current: usize,
    saving: bool,
    problem: Option<Problem>,
    /// Grows whenever the files are read, which makes a look at the disk from before worthless.
    loads: u64,
    /// The result was compared with the conflicted file on disk.
    has_looked: bool,
    /// That is still to be done, once there is something on show.
    look_due: bool,
    done: Option<Done>,
    focus: FocusHandle,
    _draft: Option<Subscription>,
}

/// Opens the window. `done` is told when the goal was reached, before the window closes by itself.
pub fn open(request: Request, done: Option<Done>, cx: &mut App) {
    open_window(request, done, cx).detach_and_log_err(cx);
}

fn open_window(
    request: Request,
    done: Option<Done>,
    cx: &mut App,
) -> Task<gpui_kit::Result<AnyWindowHandle>> {
    let options = windows::options(None, cx);
    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        let view = cx.new(|cx| {
            // The user may come back from an editor
            cx.observe_window_activation(window, |this: &mut MergeView, window, cx| {
                if window.is_window_active() {
                    this.look_outside(window, cx);
                }
            })
            .detach();
            MergeView::new(request, done, cx)
        });
        window.set_window_title(&view.read(cx).title());
        view.read(cx).focus.clone().focus(window, cx);
        let id = window.window_handle().window_id();
        let work = view.downgrade();
        windows::register_apart(
            window,
            move |cx| {
                work.upgrade()
                    .map_or_else(Vec::new, |view| view.read(cx).at_stake(cx))
            },
            cx,
        );
        window.on_window_should_close(cx, move |_, cx| closing::may_close(id, cx));
        view
    });
    cx.spawn(async move |cx| {
        let (handle, _) = opening.await?;
        cx.update(|cx| handle.update(cx, |_, window, cx| windows::activate(window, cx)))?;
        Ok(handle)
    })
}

/// What was done on the conflict page before the window was opened.
pub struct Begun {
    /// The result there, if somebody worked on it.
    pub text: Option<Rope>,
    /// Tells later whether more was done there meanwhile.
    pub revision: u64,
}

/// The windows of conflicts by worktree and path. Without a window it is just being opened.
#[derive(Default)]
struct ConflictWindows(HashMap<(PathBuf, String), Option<AnyWindowHandle>>);

impl Global for ConflictWindows {}

/// Merges a conflicted file of a repository. A conflict has only one window, which comes to the front when it is asked
/// for again.
pub fn open_conflict(state: &Entity<RepoState>, path: String, begun: Begun, cx: &mut App) {
    let repo = state.read(cx).repo.clone();
    let key = (repo.root().to_owned(), path.clone());
    match cx.default_global::<ConflictWindows>().0.get(&key).copied() {
        Some(None) => return,
        Some(Some(window)) => {
            // Fails once it was closed
            if window
                .update(cx, |_, window, cx| windows::activate(window, cx))
                .is_ok()
            {
                return;
            }
        }
        None => {}
    }
    cx.default_global::<ConflictWindows>().0.insert(key.clone(), None);
    let reading = cx.background_spawn({
        let (repo, path) = (repo.clone(), path.clone());
        async move { repo.conflict_inputs(&path) }
    });
    let state = state.clone();
    cx.spawn(async move |cx| {
        let opened = match reading.await {
            Ok((inputs, version)) => {
                let request = Request {
                    titles: inputs.labels.clone(),
                    inputs,
                    name: path.clone(),
                    goal: Goal::Conflict {
                        repo,
                        path: path.clone(),
                        version,
                    },
                    begun: begun.text,
                    encoding: None,
                };
                let done = resolved(&state, path, begun.revision);
                cx.update(|cx| open_window(request, Some(done), cx)).await.ok()
            }
            Err(error) => {
                cx.update(|cx| {
                    windows::in_window_of(&state, cx, |window, cx| {
                        crate::dialogs::show_error(error, window, cx);
                    });
                });
                None
            }
        };
        cx.update(|cx| {
            let known = &mut cx.default_global::<ConflictWindows>().0;
            match opened {
                Some(window) => known.insert(key, Some(window)),
                None => known.remove(&key),
            };
        });
    })
    .detach();
}

/// What follows once a conflict was resolved in its window.
fn resolved(state: &Entity<RepoState>, path: String, revision: u64) -> Done {
    let owner = state.downgrade();
    Box::new(move |cx| {
        if let Some(state) = owner.upgrade() {
            crate::commands::offer_memory(&state, cx);
        }
        let _ = owner.update(cx, |state, cx| {
            // The window went on with the text of the page. What was typed there afterwards is not in the result, so
            // it is kept: when the file has a conflict again, the page offers it
            let draft = state.conflict_drafts.get(&path);
            if draft.is_some_and(|draft| draft.read(cx).result.revision == revision) {
                state.conflict_drafts.remove(&path);
            }
            state.refresh_all(cx);
        });
    })
}

impl MergeView {
    fn new(request: Request, done: Option<Done>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            request,
            content: Load::default(),
            draft: None,
            unfit: None,
            slot: None,
            columns: None,
            current: 0,
            saving: false,
            problem: None,
            loads: 0,
            has_looked: false,
            look_due: false,
            done,
            focus: cx.focus_handle(),
            _draft: None,
        };
        this.load(cx);
        this
    }

    fn title(&self) -> String {
        t!("merging.title", name = self.request.name)
    }

    /// What would be lost with the window.
    fn at_stake(&self, cx: &App) -> Vec<Work> {
        let draft = self.draft.as_ref().map(|draft| draft.read(cx));
        let mut work = vec![];
        if self.saving {
            work.push(Work::running(self.title(), None));
        } else if draft.is_some_and(|draft| draft.result.touched) {
            work.push(Work::unsaved(t!("merging.unsaved", name = self.request.name)));
        }
        work
    }

    /// Reads the files. What was decided before is dropped.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.load_with(false, cx);
    }

    /// `renew` asks Git for the versions of a conflict again.
    fn load_with(&mut self, renew: bool, cx: &mut Context<Self>) {
        let generation = self.content.begin();
        self.loads += 1;
        let mut request = self.request.clone();
        let is_begun = request.begun.is_some();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if renew {
                        request.renew()?;
                    }
                    let prepared = request.prepare()?;
                    Ok((request, prepared))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let (finished, prepared) = match result {
                    Ok(prepared) => (Ok(()), Some(prepared)),
                    Err(error) => {
                        // Behind what is on show it would go unnoticed
                        if this.draft.is_some() {
                            this.explain_text(&error);
                        }
                        (Err(error), None)
                    }
                };
                if !this.content.finish(generation, finished) {
                    return;
                }
                cx.notify();
                let Some((request, prepared)) = prepared else {
                    return;
                };
                this.request = request;
                this.slot.clone_from(&prepared.slot);
                this.problem = None;
                this.columns = None;
                this.unfit = None;
                this.draft = None;
                // Work that comes along was begun knowing the file as it is
                this.has_looked = is_begun;
                this.look_due = !is_begun && matches!(this.request.goal, Goal::Conflict { .. });
                match MergeDraft::new(prepared, &this.request.name, is_begun) {
                    Ok(draft) => this.install(draft, cx),
                    Err((opened, reason)) => this.unfit = Some((opened, reason)),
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

    fn install(&mut self, draft: MergeDraft, cx: &mut Context<Self>) {
        // The first question comes first
        let open = |section: &usize| draft.result.draft().state(*section) == Some(HunkState::Undecided);
        self.current = draft.sections.iter().position(open).unwrap_or(0);
        let draft = cx.new(|_| draft);
        self._draft = Some(cx.observe(&draft, |_, _, cx| cx.notify()));
        self.draft = Some(draft);
    }

    /// Asks before what was decided is dropped.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.request.goal, Goal::Conflict { .. }) {
            if !self.saving {
                let draft = self.draft.as_ref().map(|draft| &draft.read(cx).result);
                // The result goes along, as far as the differences are still the same
                self.request.begun = draft
                    .filter(|result| result.touched)
                    .map(|result| result.text(cx));
                self.load_with(true, cx);
            }
            return;
        }
        self.confirm_loss(window, cx, |this, _, cx| {
            this.request.begun = None;
            this.load(cx);
        });
    }

    fn swap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_loss(window, cx, |this, _, cx| {
            let inputs = &mut this.request.inputs;
            std::mem::swap(&mut inputs.left, &mut inputs.right);
            inputs.labels.swap(0, 1);
            this.request.titles.swap(0, 1);
            this.request.begun = None;
            this.load(cx);
        });
    }

    fn confirm_loss(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.saving {
            return;
        }
        if self.at_stake(cx).is_empty() {
            then(self, window, cx);
            return;
        }
        let owner = cx.entity().downgrade();
        let spec = crate::dialogs::Confirmation {
            title: t!("merging.drop_title"),
            effect: t!("merging.drop_effect"),
            scope: t!("diff.edit.discard_scope"),
            undo: t!("diff.edit.discard_undo"),
            confirm: t!("merging.drop"),
        };
        crate::dialogs::confirm(spec, window, cx, move |window, cx| {
            let _ = owner.update(cx, |this, cx| then(this, window, cx));
        });
    }

    // ---- Going from one difference to the next ----

    fn count(&self, cx: &App) -> usize {
        self.draft
            .as_ref()
            .map_or(0, |draft| draft.read(cx).sections.len())
    }

    fn section(&self, cx: &App) -> Option<usize> {
        self.draft.as_ref()?.read(cx).sections.get(self.current).copied()
    }

    /// Makes a difference the one that choices are about.
    fn pick(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.current = ix;
        if let Some(columns) = &self.columns {
            columns.current.set(ix);
        }
        cx.notify();
    }

    fn go_to(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.pick(ix, cx);
        if let (Some(section), Some(draft)) = (self.section(cx), &self.draft) {
            draft.update(cx, |draft, cx| draft.result.show(section, window, cx));
        }
        if let Some(columns) = &mut self.columns {
            columns.show(ix, cx);
        }
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.count(cx);
        if count > 0 {
            let next = self.current + if forward { 1 } else { count - 1 };
            self.go_to(next % count, window, cx);
        }
    }

    /// The next difference that is still open.
    fn step_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.draft else {
            return;
        };
        let next = {
            let draft = draft.read(cx);
            let count = draft.sections.len();
            let is_open =
                |ix: &usize| draft.result.draft().state(draft.sections[*ix]) == Some(HunkState::Undecided);
            (1..=count)
                .map(|step| (self.current + step) % count)
                .find(is_open)
        };
        if let Some(next) = next {
            self.go_to(next, window, cx);
        }
    }

    // ---- Deciding ----

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(section), Some(draft)) = (self.section(cx), &self.draft) else {
            return;
        };
        draft.update(cx, |draft, cx| {
            let is_offered = draft.plan().offers(section, choice);
            let is_chosen = draft.result.draft().state(section) == Some(HunkState::Chosen(choice));
            // Taking the same side twice is no wish to take it back, unlike on a button that shows the choice
            if is_offered && !is_chosen {
                draft.result.choose(section, choice, window, cx);
            }
        });
    }

    fn with_result(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut MergeDraft, &mut Window, &mut Context<MergeDraft>),
    ) {
        if let Some(draft) = &self.draft {
            draft.update(cx, |draft, cx| run(draft, window, cx));
        }
    }

    /// One history for choices and typing, which is that of the editor.
    fn edit_history(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.with_result(window, cx, |draft, window, cx| {
            let editor = draft.result.editor(window, cx);
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        });
        let action: Box<dyn gpui_kit::Action> = if forward { Box::new(Redo) } else { Box::new(Undo) };
        window.dispatch_action(action, cx);
    }

    // ---- On screen ----

    fn render_titles(&self, cx: &Context<Self>) -> AnyElement {
        let side = |id: &'static str, title: &str, color| {
            let title: SharedString = title.to_owned().into();
            h_flex()
                .id(id)
                .test_support()
                .aria_label(title.clone())
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(div().flex_none().size(px(8.)).rounded_full().bg(color))
                .child(div().min_w_0().truncate().child(title.clone()))
                .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
        };
        let [left, right] = &self.request.titles;
        let is_free = matches!(self.request.goal, Goal::Choose);
        h_flex()
            .h_9()
            .flex_none()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(side("merge-title-left", left, cx.theme().chart_1))
            .when(is_free, |this| {
                this.child(
                    common::icon_button("merge-swap", IconName::Replace, t!("app.compare.swap"))
                        .on_click(cx.listener(|this, _, window, cx| this.swap(window, cx))),
                )
            })
            .child(side("merge-title-right", right, cx.theme().chart_2))
            .child(
                common::icon_button("merge-reload", IconName::RefreshCw, t!("merging.reload"))
                    .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
            )
            .into_any_element()
    }

    fn render_toolbar(&self, draft: &Entity<MergeDraft>, cx: &Context<Self>) -> AnyElement {
        let count = self.count(cx);
        let section = self.section(cx);
        let shown = draft.read(cx);
        let state = section.and_then(|section| shown.result.draft().state(section));
        let offers = |choice| section.is_some_and(|section| shown.plan().offers(section, choice));
        let has_base = shown.plan().has_base();
        let simple = shown.result.draft().simple().count();
        let is_located = shown.result.draft().is_located();
        let choice = |id: &'static str, label: String, choice: Choice, cx: &Context<Self>| {
            Button::new(id)
                .small()
                .label(label)
                .selected(state == Some(HunkState::Chosen(choice)))
                .disabled(state.is_none() || !offers(choice))
                .on_click(cx.listener(move |this, _, window, cx| this.choose(choice, window, cx)))
        };
        let place = if count == 0 {
            t!("merging.no_differences")
        } else {
            t!("merging.place", number = self.current + 1, count = count)
        };
        let neither = if has_base {
            t!("merging.base")
        } else {
            t!("merging.neither")
        };
        let owner = cx.entity().downgrade();
        h_flex()
            .flex_none()
            .flex_wrap()
            .px_3()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(
                common::icon_button("merge-previous", IconName::ArrowUp, t!("diff.command.previous"))
                    .disabled(count == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.step(false, window, cx))),
            )
            .child(
                common::icon_button("merge-next", IconName::ArrowDown, t!("diff.command.next"))
                    .disabled(count == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx))),
            )
            .child(
                div()
                    .id("merge-place")
                    .test_support()
                    .aria_label(place.clone())
                    .flex_none()
                    .px_2()
                    .child(place),
            )
            .child(choice("merge-take-left", t!("merging.left"), Choice::Left, cx).icon(IconName::ArrowLeft))
            .child(
                choice("merge-take-right", t!("merging.right"), Choice::Right, cx).icon(IconName::ArrowRight),
            )
            .child(choice("merge-take-both", t!("merging.both"), Choice::Both, cx))
            .child(choice(
                "merge-take-reversed",
                t!("merging.both_reversed"),
                Choice::BothReversed,
                cx,
            ))
            .child(choice("merge-take-neither", neither, Choice::Neither, cx))
            .when(offers(Choice::Words), |this| {
                this.child(
                    choice("merge-take-words", t!("merge.use_words"), Choice::Words, cx)
                        .tooltip(t!("merge.combine_hint")),
                )
            })
            .child(div().flex_1())
            .when(simple > 0, |this| {
                this.child(
                    Button::new("merge-combine")
                        .small()
                        .label(t!("merge.combine_all", count = simple))
                        .tooltip(t!("merge.combine_hint"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.with_result(window, cx, |draft, window, cx| {
                                draft.result.combine_words(window, cx);
                            });
                        })),
                )
            })
            .when(has_base, |this| {
                this.child(
                    Button::new("merge-show-base")
                        .small()
                        .label(t!("app.conflict.show_base"))
                        .selected(settings(cx).conflict_base)
                        .on_click(cx.listener(|_, _, _, cx| {
                            update_settings(cx, |settings| settings.conflict_base ^= true);
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("merge-all")
                    .small()
                    .label(t!("merging.all"))
                    .disabled(count == 0 || !is_located)
                    .dropdown_menu(move |menu, _, _| {
                        let item = |label: String, choice: Choice| {
                            let owner = owner.clone();
                            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.with_result(window, cx, |draft, window, cx| {
                                        draft.result.choose_all(choice, window, cx);
                                    });
                                });
                            })
                        };
                        menu.item(item(t!("merging.all_left"), Choice::Left))
                            .item(item(t!("merging.all_right"), Choice::Right))
                    }),
            )
            .into_any_element()
    }

    /// The common ancestor of the current difference.
    fn render_base(&self, draft: &Entity<MergeDraft>, cx: &App) -> Option<AnyElement> {
        let text = draft.read(cx).plan().base_text(self.section(cx)?)?;
        let empty = text.is_empty();
        // Only looked at, so more would not help
        let shown: String = text.lines().take(200).collect::<Vec<_>>().join("\n");
        Some(
            v_flex()
                .id("merge-base")
                .test_support()
                .flex_none()
                .max_h(px(140.))
                .overflow_y_scroll()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted.opacity(0.4))
                .text_xs()
                .child(div().font_semibold().child(t!("app.conflict.base")))
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(if empty {
                            t!("app.conflict.empty_side")
                        } else {
                            shown
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_result(
        &self,
        draft: &Entity<MergeDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = draft.update(cx, |draft, cx| draft.result.editor(window, cx));
        // Saving does not end the history
        let (touched, can_redo) = {
            let result = &draft.read(cx).result;
            (result.revision > 0, result.can_redo())
        };
        let lines = line_count(&draft.read(cx).result.text(cx));
        watch_history(v_flex(), draft)
            .id("merge-result")
            .test_support()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .h_8()
                    .px_3()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_sm()
                    .child(div().font_semibold().child(t!("app.conflict.result")))
                    .child(
                        div()
                            .flex_1()
                            .px_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("merging.lines", count = lines)),
                    )
                    .child(
                        common::icon_button("merge-undo", IconName::Undo2, t!("app.conflict.undo"))
                            .disabled(!touched)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.edit_history(false, window, cx)),
                            ),
                    )
                    .child(
                        common::icon_button("merge-redo", IconName::Redo2, t!("app.conflict.redo"))
                            .disabled(!can_redo)
                            .on_click(cx.listener(|this, _, window, cx| this.edit_history(true, window, cx))),
                    )
                    .child(
                        Button::new("merge-start-over")
                            .small()
                            .ghost()
                            .label(t!("app.conflict.start_over"))
                            .disabled(!touched)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.with_result(window, cx, |draft, window, cx| {
                                    draft.result.start_over(window, cx);
                                });
                            })),
                    ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    // Not read-only while it is saved, as that would end the undo history
                    scrolling::editor(
                        &editor,
                        Editor::new(&editor)
                            .h(gpui_kit::relative(1.))
                            .bordered(false)
                            .aria_label(t!("app.conflict.result")),
                    ),
                ),
            )
            .into_any_element()
    }

    fn render_merge(
        &mut self,
        draft: &Entity<MergeDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_new = self.columns.as_ref().is_none_or(|columns| !columns.is_of(draft));
        if is_new {
            // Before the columns, whose first look at the result needs its editor
            draft.update(cx, |draft, cx| draft.result.editor(window, cx));
            self.columns = Some(Columns::new(draft, &self.request.name, window, cx));
            if self.count(cx) > 0 {
                self.go_to(self.current, window, cx);
            }
        }
        if let Some(columns) = &mut self.columns {
            columns.compare_words(cx);
        }
        let sides = self
            .columns
            .as_ref()
            .map(|columns| columns.render(&self.request.titles, cx));
        let base = settings(cx)
            .conflict_base
            .then(|| self.render_base(draft, cx))
            .flatten();
        v_flex()
            .size_full()
            .child(self.render_toolbar(draft, cx))
            .children(base)
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("merge-split")
                        .on_resize(common::Split::Merge.keep())
                        .child(
                            resizable_panel()
                                .when_some(common::Split::Merge.chosen(cx), |this, size| this.size(size))
                                .size_range(px(120.)..px(10_000.))
                                .children(sides),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(120.)..px(10_000.))
                                .child(self.render_result(draft, window, cx)),
                        ),
                ),
            )
            .child(self.render_footer(draft, cx))
            .into_any_element()
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(draft) = self.draft.clone() {
            return self.render_merge(&draft, window, cx);
        }
        if let Some((opened, reason)) = self.unfit.clone() {
            return self.render_whole(&opened, reason, cx);
        }
        if let Some(error) = self.content.error.clone() {
            return self.render_error(&error, window, cx);
        }
        if self.content.is_slow() {
            common::loading_rows(cx)
        } else {
            div().into_any_element()
        }
    }

    fn render_error(&self, error: &GitError, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        common::error(
            "merge-error",
            error,
            move |_, cx| {
                let _ = owner.update(cx, |this, cx| this.load(cx));
            },
            window,
            cx,
        )
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        closing::request(What::Window(window.window_handle().window_id()), cx);
    }
}

impl Render for MergeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.look_due) {
            self.look_outside(window, cx);
        }
        let body = self.render_body(window, cx);
        let title: SharedString = self.title().into();
        let owner = cx.entity().downgrade();
        v_flex()
            .id("merge-view")
            .test_support()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .key_context(APP_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &NextChange, window, cx| this.step(true, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousChange, window, cx| this.step(false, window, cx)))
            .on_action(cx.listener(|this, _: &TakeLeft, window, cx| this.choose(Choice::Left, window, cx)))
            .on_action(cx.listener(|this, _: &TakeRight, window, cx| this.choose(Choice::Right, window, cx)))
            .on_action(cx.listener(|this, _: &TakeBoth, window, cx| this.choose(Choice::Both, window, cx)))
            .on_action(cx.listener(|this, _: &TakeNeither, window, cx| {
                this.choose(Choice::Neither, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &UndoOperation, window, cx| this.edit_history(false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &RedoOperation, window, cx| this.edit_history(true, window, cx)))
            .on_action(cx.listener(|this, _: &SaveFile, window, cx| this.save_again(window, cx)))
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                if let Some(columns) = &this.columns {
                    columns.search(window, cx);
                }
            }))
            .child(
                TitleBar::new()
                    .on_close_window(move |_, window, cx| {
                        let _ = owner.update(cx, |this, cx| this.close(window, cx));
                    })
                    .h_10()
                    .child(common::title_content(h_flex().size_full().pr_3().child(
                        div().min_w_0().text_sm().font_medium().truncate().child(title),
                    ))),
            )
            .child(self.render_titles(cx))
            .children(self.render_problem(cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}
