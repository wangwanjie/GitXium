//! Commits under the wrong name: who they should be by, and which ones.

use std::collections::HashSet;

use gitxium_core::{
    commit::Author,
    fixes::{AuthorPlan, AuthorRequest, AuthorScope},
};
use gpui_kit::{
    Focusable as _,
    component::{
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        radio::{Radio, RadioGroup},
        scroll::ScrollableElement as _,
    },
};

use super::*;
use crate::views::rebase_plan::caption;

pub struct AuthorView {
    preview: Preview<AuthorPlan>,
    /// Chosen in the history; empty when the dialog is about everything that was not pushed.
    given: Vec<String>,
    all: bool,
    name: Entity<InputState>,
    email: Entity<InputState>,
    /// Addresses that stay, in lower case.
    spared: HashSet<String>,
    /// The first plan has been looked at for people whose commits were only taken over.
    sorted: bool,
    _subscriptions: Vec<Subscription>,
}

/// Opens the dialog for these commits, or for all that were not pushed yet. `author` is who commits are made as now.
pub fn open(
    repo: &Entity<RepoState>,
    author: (String, String),
    given: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| {
        let mut subscriptions = vec![];
        let mut input = |value: String, cx: &mut Context<AuthorView>| {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
            subscriptions.push(cx.subscribe_in(
                &input,
                window,
                |this: &mut AuthorView, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => replan(this, TYPING, cx),
                    InputEvent::PressEnter { .. } => this.apply(window, cx),
                    _ => {}
                },
            ));
            input
        };
        let (name, email) = (input(author.0, cx), input(author.1, cx));
        AuthorView {
            preview: Preview::new(repo, cx),
            all: given.is_empty(),
            given,
            name,
            email,
            spared: HashSet::new(),
            sorted: false,
            _subscriptions: subscriptions,
        }
    });
    let focus = view.read(cx).name.focus_handle(cx);
    show(view, t!("fixes.author.title"), Some(focus), window, cx);
}

impl AuthorView {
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
                "commit.author",
                move |repo| repo.correct_author(&plan),
                window,
                cx,
            );
        }
    }

    /// Everyone the commits are by, to leave some of them alone. Only worth a question when there are several.
    fn render_people(&self, plan: &AuthorPlan, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut people: Vec<(String, String, usize)> = vec![];
        for (author, count) in plan.authors() {
            let email = author.email.to_lowercase();
            match people.iter_mut().find(|(known, ..)| *known == email) {
                Some((.., total)) => *total += count,
                None => people.push((email, format!("{} <{}>", author.name, author.email), count)),
            }
        }
        if people.len() < 2 {
            return None;
        }
        let rows = people.into_iter().enumerate().map(|(ix, (email, label, count))| {
            Checkbox::new(("author-from", ix))
                .label(t!("fixes.author.person", name = label, count = count))
                .checked(!self.spared.contains(&email))
                .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                    if *checked {
                        this.spared.remove(&email);
                    } else {
                        this.spared.insert(email.clone());
                    }
                    replan(this, Duration::ZERO, cx);
                }))
        });
        Some(
            v_flex()
                .gap_1()
                .child(t!("fixes.author.from"))
                .children(rows)
                .into_any_element(),
        )
    }

    fn render_commits(plan: &AuthorPlan, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let changed: Vec<_> = plan.commits.iter().filter(|commit| commit.changes).collect();
        let more = changed.len().saturating_sub(MAX_LISTED);
        v_flex()
            .max_h(rems(12.))
            .overflow_y_scrollbar()
            .text_color(theme.muted_foreground)
            .children(changed.into_iter().rev().take(MAX_LISTED).map(|commit| {
                div().truncate().child(format!(
                    "{} {} · {}",
                    format::short_id(&commit.title.id),
                    subject_of(&commit.title.subject),
                    commit.author.email
                ))
            }))
            .when(more > 0, |this| this.child(t!("app.publish.more", count = more)))
            .into_any_element()
    }
}

impl Fix for AuthorView {
    type Request = AuthorRequest;
    type Plan = AuthorPlan;

    fn preview(&mut self) -> &mut Preview<AuthorPlan> {
        &mut self.preview
    }

    fn request(&self, cx: &App) -> Option<AuthorRequest> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let author = Author {
            name: text(&self.name),
            email: text(&self.email),
        };
        if author.name.is_empty() || author.email.is_empty() {
            return None;
        }
        let from = match self.preview.known() {
            Some(plan) if !self.spared.is_empty() => {
                let emails = plan
                    .commits
                    .iter()
                    .map(|commit| commit.author.email.to_lowercase());
                let emails: HashSet<String> = emails.filter(|email| !self.spared.contains(email)).collect();
                // An empty list would mean everyone
                if emails.is_empty() {
                    vec![String::new()]
                } else {
                    emails.into_iter().collect()
                }
            }
            _ => vec![],
        };
        Some(AuthorRequest {
            scope: if self.all {
                AuthorScope::Unpushed
            } else {
                AuthorScope::Commits(self.given.clone())
            },
            from,
            author,
        })
    }

    fn look(repo: &Repository, request: &AuthorRequest) -> Result<AuthorPlan> {
        repo.author_plan(request)
    }

    /// Commits of others that were only taken over keep their author unless the user says otherwise.
    fn planned(&mut self, cx: &mut Context<Self>) {
        if self.sorted || !self.all {
            return;
        }
        let Some(plan) = self.preview.known() else {
            return;
        };
        let by = |foreign: bool| -> HashSet<String> {
            let commits = plan.commits.iter().filter(|commit| commit.foreign == foreign);
            commits.map(|commit| commit.author.email.to_lowercase()).collect()
        };
        let own = by(false);
        let spared: HashSet<String> = by(true).difference(&own).cloned().collect();
        self.sorted = true;
        if !spared.is_empty() {
            self.spared = spared;
            replan(self, Duration::ZERO, cx);
        }
    }
}

impl Render for AuthorView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let known = self.preview.known();
        let people = known.and_then(|plan| self.render_people(plan, cx));
        let told = match &self.preview.plan {
            None => None,
            Some(Err(error)) => Some(warning(describe_error(error), cx).into_any_element()),
            Some(Ok(plan)) => blocked(&plan.blockers, cx).or_else(|| {
                let mut effects = vec![t!(
                    "fixes.author.effect",
                    count = plan.changed(),
                    author = format!("{} <{}>", plan.request.author.name, plan.request.author.email)
                )];
                effects.extend(describe_rewriting(
                    t!("fixes.new_ids", count = plan.rewritten),
                    plan.signed,
                    &plan.kept_by,
                ));
                let told = Told {
                    warnings: vec![],
                    effects,
                };
                Some(
                    v_flex()
                        .gap_2()
                        .child(Self::render_commits(plan, cx))
                        .child(render_told(told, cx))
                        .into_any_element(),
                )
            }),
        };
        let count = known.map_or(0, AuthorPlan::changed);
        let field = |id: &'static str, label: String, input: &Entity<InputState>| {
            v_flex()
                .flex_1()
                .gap_1()
                .child(label.clone())
                .child(Input::new(input).id(id).aria_label(label))
        };
        v_flex()
            .id("author-view")
            .test_support()
            .gap_3()
            .text_sm()
            .child(
                h_flex()
                    .gap_3()
                    .child(field("author-name", t!("app.identity.name"), &self.name))
                    .child(field("author-email", t!("app.identity.email"), &self.email)),
            )
            .when(!self.given.is_empty(), |this| {
                this.child(
                    RadioGroup::vertical("author-scope")
                        .selected_index(Some(usize::from(self.all)))
                        .child(
                            Radio::new("author-given")
                                .label(t!("fixes.author.given", count = self.given.len())),
                        )
                        .child(Radio::new("author-all").label(t!("fixes.author.all")))
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            this.all = *ix == 1;
                            replan(this, Duration::ZERO, cx);
                        })),
                )
            })
            .children(people)
            .children(told)
            .child(caption(t!("fixes.author.keeps"), cx))
            .child(render_buttons(
                t!("fixes.author.confirm", count = count),
                self.ready(),
                self.preview.running,
                None,
                cx,
                Self::apply,
            ))
    }
}
