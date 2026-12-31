//! Commits on the wrong branch: which ones, and where they belong.

use gitxium_core::{
    fixes::{MovableCommit, MovePlan, MoveRequest, MoveTarget},
    model::RefKind,
};
use gpui_kit::{
    Focusable as _,
    component::{
        Selectable as _, Sizable as _,
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
    },
};

use super::*;
use crate::views::rebase_plan::caption;

/// Branches suggested for what was typed.
const SUGGESTED: usize = 6;

pub struct MoveView {
    preview: Preview<MovePlan>,
    /// Newest first.
    commits: Vec<MovableCommit>,
    /// What was chosen in the history, until something else is chosen here.
    given: Vec<String>,
    /// Row of the oldest commit that goes; `None` while `given` counts.
    oldest: Option<usize>,
    existing: bool,
    name: Entity<InputState>,
    switch: bool,
    /// The user knows that others may have the commits.
    accepted: bool,
    _subscription: Subscription,
}

/// Opens the dialog for these commits, or for all that were not pushed yet.
pub fn open(
    repo: &Entity<RepoState>,
    commits: Vec<MovableCommit>,
    given: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| MoveView::new(repo, commits, given, window, cx));
    let focus = view.read(cx).name.focus_handle(cx);
    show(view, t!("fixes.move.title"), Some(focus), window, cx);
}

impl MoveView {
    fn new(
        repo: &Entity<RepoState>,
        commits: Vec<MovableCommit>,
        given: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(t!("fixes.move.name")));
        let subscription =
            cx.subscribe_in(
                &name,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => replan(this, TYPING, cx),
                    InputEvent::PressEnter { .. } => this.apply(window, cx),
                    _ => {}
                },
            );
        let oldest = if given.is_empty() {
            let own = commits.iter().take_while(|commit| !commit.published).count();
            // Where nothing ever was pushed, only the latest one is certain
            let some = commits.iter().any(|commit| commit.published);
            Some(if some { own.saturating_sub(1) } else { 0 })
        } else {
            commits
                .iter()
                .rposition(|commit| given.contains(&commit.title.id))
        };
        Self {
            preview: Preview::new(repo, cx),
            commits,
            given,
            oldest,
            existing: false,
            name,
            switch: true,
            accepted: false,
            _subscription: subscription,
        }
    }

    /// Checking a commit takes along what comes later; unchecking it leaves out what comes before.
    fn choose(&mut self, row: usize, included: bool, cx: &mut Context<Self>) {
        let oldest = if included { Some(row) } else { row.checked_sub(1) };
        if let Some(oldest) = oldest {
            self.oldest = Some(oldest);
            self.given.clear();
            self.accepted = false;
            replan(self, Duration::ZERO, cx);
        }
    }

    fn aim(&mut self, existing: bool, cx: &mut Context<Self>) {
        self.existing = existing;
        // Whoever has the commits there already usually wants to stay, and a new branch is where work goes on
        self.switch = !existing;
        replan(self, Duration::ZERO, cx);
    }

    fn ready(&self) -> bool {
        self.preview
            .current()
            .is_some_and(|plan| plan.blockers.is_empty() && (plan.published() == 0 || self.accepted))
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready() {
            return;
        }
        let Some(plan) = self.preview.current().cloned() else {
            return;
        };
        let accepted = self.accepted;
        carry_out(
            self,
            "commit.move",
            move |repo| repo.move_commits(&plan, accepted),
            window,
            cx,
        );
    }

    fn render_commits(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let rows = self.commits.iter().enumerate().map(|(row, commit)| {
            let subject = subject_of(&commit.title.subject);
            h_flex()
                .gap_2()
                .px_2()
                .py_1()
                .child(
                    Checkbox::new(("move-commit", row))
                        .checked(self.oldest.is_some_and(|oldest| row <= oldest))
                        .accessibility_label(subject.clone())
                        .on_click(cx.listener(move |this, included: &bool, _, cx| {
                            this.choose(row, *included, cx);
                        })),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .child(format::short_id(&commit.title.id).to_owned()),
                )
                .child(div().flex_1().min_w_0().truncate().child(subject))
                .when(commit.published, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(theme.warning)
                            .child(t!("fixes.pushed")),
                    )
                })
        });
        v_flex()
            .id("move-commits")
            .test_support()
            .max_h(rems(13.))
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .overflow_y_scrollbar()
            .children(rows)
            .into_any_element()
    }

    /// Local branches that match what was typed.
    fn suggestions(&self, cx: &App) -> Vec<String> {
        let typed = self.name.read(cx).value().trim().to_lowercase();
        let state = self.preview.repo.read(cx);
        let Some(refs) = state.refs.value.as_ref() else {
            return vec![];
        };
        let mut found: Vec<_> = refs
            .of_kind(RefKind::LocalBranch)
            .filter(|info| !info.is_head && info.name.to_lowercase().contains(&typed))
            .collect();
        if found.len() == 1 && found[0].name.to_lowercase() == typed {
            return vec![];
        }
        found.sort_by_key(|info| std::cmp::Reverse(info.time));
        found
            .into_iter()
            .take(SUGGESTED)
            .map(|info| info.name.clone())
            .collect()
    }

    /// The commits that go, as far as they were chosen here or in the history.
    fn chosen(&self) -> Vec<String> {
        match self.oldest {
            // All that are checked, so that none seems to come along by surprise
            Some(row) if self.given.is_empty() => {
                let checked = self.commits.get(..=row).unwrap_or_default();
                checked.iter().map(|commit| commit.title.id.clone()).collect()
            }
            _ => self.given.clone(),
        }
    }

    fn render_target(&self, cx: &mut Context<Self>) -> AnyElement {
        let kind = |id: &'static str, label: String, existing: bool| {
            Button::new(id)
                .small()
                .label(label)
                .selected(self.existing == existing)
                .on_click(cx.listener(move |this, _, _, cx| this.aim(existing, cx)))
        };
        let (new, old) = (
            kind("move-new", t!("fixes.move.new_branch"), false),
            kind("move-existing", t!("fixes.move.existing_branch"), true),
        );
        let suggestions = if self.existing {
            self.suggestions(cx)
        } else {
            vec![]
        };
        v_flex()
            .gap_2()
            .child(h_flex().gap_2().child(new).child(old))
            .child(
                Input::new(&self.name)
                    .id("move-name")
                    .aria_label(t!("fixes.move.name")),
            )
            .when(!suggestions.is_empty(), |this| {
                this.child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .children(suggestions.into_iter().enumerate().map(|(ix, name)| {
                            let chosen = name.clone();
                            Button::new(("move-branch", ix))
                                .xsmall()
                                .outline()
                                .label(name)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.name.update(cx, |input, cx| {
                                        input.set_value(chosen.clone(), window, cx);
                                    });
                                    replan(this, Duration::ZERO, cx);
                                }))
                        })),
                )
            })
            .child(
                Checkbox::new("move-switch")
                    .label(t!("fixes.move.switch"))
                    .checked(self.switch)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.switch = *checked;
                        replan(this, Duration::ZERO, cx);
                    })),
            )
            .into_any_element()
    }

    fn tell(plan: &MovePlan) -> Told {
        let (branch, target) = (plan.branch().unwrap_or_default(), plan.request.target.name());
        let mut told = Told {
            warnings: vec![],
            effects: vec![],
        };
        if let Some(base) = &plan.base {
            told.effects.push(t!(
                "fixes.move.effect",
                count = plan.commits.len(),
                target = target,
                branch = branch,
                base = subject_of(&base.subject)
            ));
        }
        if plan.along() > 0 {
            told.effects.push(t!("fixes.move.along", count = plan.along()));
        }
        if plan.copies() {
            told.effects.push(t!("fixes.move.copies", target = target));
            if plan.signed > 0 {
                told.effects
                    .push(t!("app.split.effect_signed", count = plan.signed));
            }
        }
        if !plan.present.is_empty() {
            told.effects.push(t!(
                "fixes.move.present",
                target = target,
                names = subjects(&plan.present)
            ));
        }
        told.effects.push(if plan.request.switch {
            t!("fixes.move.changes_along")
        } else {
            t!("fixes.move.changes_stay")
        });
        if plan.published() > 0 {
            told.warnings.push(t!(
                "fixes.move.published",
                count = plan.published(),
                branch = branch
            ));
        }
        told
    }
}

impl Fix for MoveView {
    type Request = MoveRequest;
    type Plan = MovePlan;

    fn preview(&mut self) -> &mut Preview<MovePlan> {
        &mut self.preview
    }

    fn request(&self, cx: &App) -> Option<MoveRequest> {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return None;
        }
        Some(MoveRequest {
            commits: self.chosen(),
            target: if self.existing {
                MoveTarget::Existing(name)
            } else {
                MoveTarget::New(name)
            },
            switch: self.switch,
        })
    }

    fn look(repo: &Repository, request: &MoveRequest) -> Result<MovePlan> {
        repo.move_plan(request)
    }
}

impl Render for MoveView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let told = match &self.preview.plan {
            None => None,
            Some(Err(error)) => Some(warning(describe_error(error), cx).into_any_element()),
            Some(Ok(plan)) => blocked(&plan.blockers, cx).or_else(|| Some(render_told(Self::tell(plan), cx))),
        };
        let published = self
            .preview
            .known()
            .is_some_and(|plan| plan.blockers.is_empty() && plan.published() > 0);
        // On a new branch the files are the same, whatever is uncommitted
        let switching_helps = !self.switch
            && !self.existing
            && self
                .preview
                .known()
                .is_some_and(|plan| matches!(plan.blockers[..], [FixBlocker::InTheWay(_)]));
        // Before there is a name to plan with, what is checked says how many go
        let count = self
            .preview
            .known()
            .map_or_else(|| self.chosen().len(), |plan| plan.commits.len());
        v_flex()
            .id("move-view")
            .test_support()
            .gap_3()
            .text_sm()
            .child(t!("fixes.move.intro"))
            .child(self.render_commits(cx))
            .child(self.render_target(cx))
            .children(told)
            .when(switching_helps, |this| this.child(t!("fixes.move.or_switch")))
            .when(published, |this| {
                this.child(
                    Checkbox::new("move-accept")
                        .label(t!("fixes.move.accept"))
                        .checked(self.accepted)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.accepted = *checked;
                            cx.notify();
                        })),
                )
            })
            .child(caption(t!("fixes.undo"), cx))
            .child(render_buttons(
                t!("fixes.move.confirm", count = count),
                self.ready(),
                self.preview.running,
                None,
                cx,
                Self::apply,
            ))
    }
}
