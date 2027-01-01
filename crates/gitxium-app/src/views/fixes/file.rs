//! A file that should not have been committed: which one, and what becomes of it here.

use gitxium_core::{
    fixes::{RemovalPlan, RemovalRequest, UnpushedFile},
    safety::FindingKind,
};
use gpui_kit::{
    Focusable as _, UniformListScrollHandle,
    component::{
        Sizable as _,
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
    },
    uniform_list,
};

use super::*;
use crate::{
    scrolling::ScrollGutter as _,
    views::{commit_box::finding_name, common, rebase_plan::caption},
};

pub struct FileView {
    preview: Preview<RemovalPlan>,
    /// To choose from; empty when the file was given.
    files: Vec<UnpushedFile>,
    /// Rows of `files` that match what was typed.
    matching: Vec<usize>,
    filter: Entity<InputState>,
    path: Option<String>,
    keep: bool,
    ignore: bool,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

/// Opens the dialog for one file, or with a list to choose it from.
pub fn open(
    repo: &Entity<RepoState>,
    files: Vec<UnpushedFile>,
    path: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("fixes.file.filter")));
        let subscription = cx.subscribe(&filter, |this: &mut FileView, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.search(cx);
            }
        });
        FileView {
            preview: Preview::new(repo, cx),
            matching: (0..files.len()).collect(),
            files,
            filter,
            path,
            keep: true,
            ignore: true,
            scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
        }
    });
    let state = view.read(cx);
    let focus = state.path.is_none().then(|| state.filter.focus_handle(cx));
    show(view, t!("fixes.file.title"), focus, window, cx);
}

impl FileView {
    fn search(&mut self, cx: &mut Context<Self>) {
        let typed = self.filter.read(cx).value().trim().to_lowercase();
        self.matching = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| file.path.to_lowercase().contains(&typed))
            .map(|(ix, _)| ix)
            .collect();
        cx.notify();
    }

    fn choose(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        self.path = path;
        self.preview.plan = None;
        replan(self, Duration::ZERO, cx);
    }

    fn ready(&self) -> bool {
        self.preview
            .current()
            .is_some_and(|plan| plan.blockers.is_empty())
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready() {
            return;
        }
        if let Some(plan) = self.preview.current().cloned() {
            carry_out(
                self,
                "commit.remove_file",
                move |repo| repo.remove_from_commits(&plan),
                window,
                cx,
            );
        }
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let count = self.matching.len();
        v_flex()
            .gap_2()
            .child(t!("fixes.file.choose"))
            .child(Input::new(&self.filter).aria_label(t!("fixes.file.filter")))
            .child(if count == 0 {
                caption(t!("fixes.file.none"), cx).into_any_element()
            } else {
                div()
                    .h(rems(18.))
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        uniform_list(
                            "take-out-files",
                            count,
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                range
                                    .filter_map(|row| this.render_file(row, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .size_full()
                        .track_scroll(&self.scroll),
                    )
                    .scroll_gutter(&self.scroll)
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_file(&self, row: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let file = self.files.get(*self.matching.get(row)?)?;
        let path = file.path.clone();
        let note = file.note.map(|note| match note {
            FindingKind::LargeFile => finding_name(FindingKind::LargeFile),
            _ => finding_name(FindingKind::Unwanted),
        });
        Some(
            h_flex()
                .w_full()
                .px_1()
                .gap_2()
                .child(
                    Button::new(("take-out", row))
                        .ghost()
                        .small()
                        .flex_1()
                        .min_w_0()
                        .accessibility_label(path.clone())
                        // The button centres its content, so the name takes all of the width
                        .child(div().flex_1().min_w_0().truncate().child(path.clone()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose(Some(path.clone()), cx);
                        })),
                )
                .children(note.map(|note| {
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(note)
                }))
                .child(
                    div()
                        .flex_none()
                        .px_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format::size(file.size)),
                )
                .into_any_element(),
        )
    }

    fn tell(plan: &RemovalPlan) -> Told {
        let mut told = Told {
            warnings: vec![],
            effects: vec![t!(
                "fixes.file.effect",
                count = plan.commits.len(),
                size = format::size(plan.largest)
            )],
        };
        if !plan.dropped.is_empty() {
            told.effects.push(t!(
                "fixes.file.dropped",
                count = plan.dropped.len(),
                names = subjects(&plan.dropped)
            ));
        }
        told.effects.extend(describe_rewriting(
            t!("fixes.rewritten", count = plan.rewritten),
            plan.signed,
            &plan.kept_by,
        ));
        if plan.is_published() {
            told.warnings.push(t!("fixes.file.published"));
        }
        if !plan.still_in.is_empty() {
            told.warnings
                .push(t!("fixes.file.still_in", names = listed(&plan.still_in)));
        }
        told
    }
}

impl Fix for FileView {
    type Request = RemovalRequest;
    type Plan = RemovalPlan;

    fn preview(&mut self) -> &mut Preview<RemovalPlan> {
        &mut self.preview
    }

    fn request(&self, _: &App) -> Option<RemovalRequest> {
        Some(RemovalRequest {
            path: self.path.clone()?,
            keep_file: self.keep,
            ignore: self.ignore,
        })
    }

    fn look(repo: &Repository, request: &RemovalRequest) -> Result<RemovalPlan> {
        repo.removal_plan(request)
    }
}

impl Render for FileView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = v_flex().id("take-out-view").test_support().gap_3().text_sm();
        let Some(path) = self.path.clone() else {
            return view.child(self.render_list(cx)).child(
                h_flex().justify_end().child(
                    Button::new("fix-cancel")
                        .label(t!("app.common.cancel"))
                        .on_click(cx.listener(|this, _, window, cx| close(this, window, cx))),
                ),
            );
        };
        let told = match &self.preview.plan {
            None => None,
            Some(Err(error)) => Some(warning(describe_error(error), cx).into_any_element()),
            Some(Ok(plan)) => blocked(&plan.blockers, cx).or_else(|| Some(render_told(Self::tell(plan), cx))),
        };
        let usable = self
            .preview
            .known()
            .filter(|plan| plan.blockers.is_empty())
            .map(|plan| (plan.tracked, plan.can_ignore()));
        let back = (!self.files.is_empty()).then(|| {
            Button::new("take-out-back")
                .label(t!("fixes.file.other"))
                .disabled(self.preview.running)
                .on_click(cx.listener(|this, _, _, cx| this.choose(None, cx)))
                .into_any_element()
        });
        view.child(common::path_label(&path, cx))
            .children(told)
            .when(usable.is_some_and(|(tracked, _)| tracked), |this| {
                this.child(
                    Checkbox::new("take-out-keep")
                        .label(t!("fixes.file.keep"))
                        .checked(self.keep)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.keep = *checked;
                            replan(this, Duration::ZERO, cx);
                        })),
                )
            })
            .when(usable.is_some_and(|(_, can_ignore)| can_ignore), |this| {
                this.child(
                    Checkbox::new("take-out-ignore")
                        .label(t!("fixes.file.ignore"))
                        .checked(self.ignore)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.ignore = *checked;
                            replan(this, Duration::ZERO, cx);
                        })),
                )
            })
            // Always, because nobody can tell from here what was pushed and by whom it was seen
            .child(warning(t!("fixes.file.revoke"), cx))
            .child(caption(t!("fixes.file.undo"), cx))
            .child(render_buttons(
                t!("fixes.file.confirm"),
                self.ready(),
                self.preview.running,
                back,
                cx,
                Self::apply,
            ))
    }
}
