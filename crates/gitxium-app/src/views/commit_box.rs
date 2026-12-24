//! Message editor and commit button, with the checks that run before a commit.

use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gitxium_core::{
    ErrorCode, GitError,
    ai::DraftInput,
    candidate::{CandidateId, CommitScope, Committed},
    commit::CommitOptions,
    runner::Cancel,
    safety::{Finding, FindingKind},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Task, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{InputEvent, Textarea, TextareaState},
        notification::Notification,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{
    actions::OpenSettings,
    ai,
    dialogs::{self, Field, Prompt, prompt},
    format,
    icons::IconName,
    settings::settings,
    state::{Op, RepoEvent, RepoState},
};

/// Names listed in a hint before the rest is only counted.
const MAX_NAMES: usize = 3;

/// The content that was checked. Committing refuses anything else.
#[derive(Debug, Clone)]
struct Checked {
    scope: CommitScope,
    id: CandidateId,
}

/// A message being written by the model.
struct Drafting {
    cancel: Cancel,
    _task: Task<()>,
}

/// A finished draft that did not go into the editor, because the user has written something there.
struct Proposal {
    text: SharedString,
    /// The selected content changed while the draft was written.
    outdated: bool,
}

pub struct CommitBox {
    repo: Entity<RepoState>,
    message: Entity<TextareaState>,
    amend: bool,
    /// Checks or commit are running, so a second press must not start another commit.
    busy: bool,
    scope: CommitScope,
    /// Files of the scope that were staged in part, and staged files outside of it.
    whole_files: Vec<String>,
    left_out: usize,
    drafting: Option<Drafting>,
    /// What the current or last draft was written from, shown until the next commit.
    draft_input: Option<DraftInput>,
    proposal: Option<Proposal>,
    _subscriptions: Vec<Subscription>,
}

impl CommitBox {
    pub fn new(repo: Entity<RepoState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder(placeholder(cx))
        });
        let subscriptions = vec![
            cx.subscribe(&message, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.observe(&repo, |_, _, cx| cx.notify()),
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
                if matches!(event, RepoEvent::Status) {
                    this.compare_with_index(cx);
                }
            }),
        ];
        Self {
            repo,
            message,
            amend: false,
            busy: false,
            scope: CommitScope::Index,
            whole_files: Vec::new(),
            left_out: 0,
            drafting: None,
            draft_input: None,
            proposal: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_scope(&mut self, scope: CommitScope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            self.compare_with_index(cx);
            cx.notify();
        }
    }

    /// Finds out how the chosen files differ from what is staged, which simple mode would otherwise hide.
    fn compare_with_index(&mut self, cx: &App) {
        self.whole_files.clear();
        self.left_out = 0;
        let CommitScope::Paths(paths) = &self.scope else {
            return;
        };
        let Some(status) = self.repo.read(cx).status() else {
            return;
        };
        let chosen: HashSet<&str> = paths.iter().map(String::as_str).collect();
        let unstaged: HashSet<&str> = status.unstaged.iter().map(|file| file.path.as_str()).collect();
        for file in &status.staged {
            if !chosen.contains(file.path.as_str()) {
                self.left_out += 1;
            } else if unstaged.contains(file.path.as_str()) {
                self.whole_files.push(file.path.clone());
            }
        }
    }

    pub fn relabel(&self, window: &mut Window, cx: &mut App) {
        let text = placeholder(cx);
        self.message
            .update(cx, |message, cx| message.set_placeholder(text, window, cx));
    }

    /// An input method still offers candidates, so the text is not what the user will have written.
    pub fn is_composing(&self, window: &mut Window, cx: &mut App) -> bool {
        use gpui_kit::EntityInputHandler as _;
        self.message
            .update(cx, |message, cx| message.marked_text_range(window, cx).is_some())
    }

    /// Text an input method still offers candidates for.
    #[cfg(test)]
    pub fn compose(&self, text: &str, window: &mut Window, cx: &mut App) {
        use gpui_kit::EntityInputHandler as _;
        self.message.update(cx, |message, cx| {
            message.replace_and_mark_text_in_range(None, text, None, window, cx);
        });
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.message.update(cx, |message, cx| message.focus(window, cx));
    }

    #[cfg(test)]
    pub fn message(&self, cx: &App) -> String {
        self.message.read(cx).value().to_string()
    }

    fn file_count(&self, cx: &App) -> usize {
        match &self.scope {
            CommitScope::Index => self
                .repo
                .read(cx)
                .status()
                .map_or(0, |status| status.staged.len()),
            CommitScope::Paths(paths) | CommitScope::IndexAndPaths(paths) => paths.len(),
        }
    }

    fn can_commit(&self, cx: &App) -> bool {
        let state = self.repo.read(cx);
        let Some(status) = state.status() else {
            return false;
        };
        let has_message = !self.message.read(cx).value().trim().is_empty();
        let has_content = self.file_count(cx) > 0 || self.amend;
        !self.busy && status.conflicts.is_empty() && has_message && has_content
    }

    /// Checks exactly what would be committed first, then commits that or shows what was found.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_commit(cx) {
            if !self.busy {
                self.focus(window, cx);
            }
            return;
        }
        self.busy = true;
        cx.notify();
        let repo = self.repo.read(cx).repo.clone();
        let scope = self.scope.clone();
        cx.spawn_in(window, async move |this, cx| {
            let checked = cx
                .background_spawn(async move {
                    let candidate = repo.candidate(&scope, &Cancel::new())?;
                    let findings = candidate.check();
                    let id = candidate.info.id;
                    Ok::<_, GitError>((Checked { scope, id }, findings))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match checked {
                Ok((checked, Ok(findings))) if findings.is_empty() => this.commit_now(checked, window, cx),
                Ok((checked, Ok(findings))) => {
                    this.busy = false;
                    cx.notify();
                    this.show_findings(checked, findings, window, cx);
                }
                // The checks are advice, so committing stays possible, but never without saying so
                Ok((checked, Err(error))) => {
                    this.busy = false;
                    cx.notify();
                    this.show_unchecked(checked, &error, window, cx);
                }
                Err(error) => {
                    this.busy = false;
                    cx.notify();
                    dialogs::show_error(error, window, cx);
                }
            });
        })
        .detach();
    }

    fn commit_now(&mut self, checked: Checked, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        let message = self.message.read(cx).value().to_string();
        let options = CommitOptions {
            amend: self.amend,
            ..CommitOptions::default()
        };
        let name = if self.amend { "commit.amend" } else { "commit" };
        // Answered with a form; the notice about failed operations leaves this error out
        let identity_missing = Arc::new(AtomicBool::new(false));
        let missing = identity_missing.clone();
        let content = checked.clone();
        let work = self.repo.update(cx, |state, cx| {
            state.run(Op::new(name), cx, move |repo, _, _| {
                repo.commit_candidate(&content.scope, &content.id, &message, &options)
                    .inspect_err(|error| {
                        missing.store(error.code == ErrorCode::IdentityMissing, Ordering::SeqCst);
                    })
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if let Some(done) = outcome {
                    this.amend = false;
                    this.stop_draft();
                    this.draft_input = None;
                    this.proposal = None;
                    this.message
                        .update(cx, |message, cx| message.set_value("", window, cx));
                    report_differences(&done, window, cx);
                } else if identity_missing.load(Ordering::SeqCst) {
                    this.ask_identity(checked, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_identity(&mut self, checked: Checked, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let repo = self.repo.clone();
        prompt(
            Prompt {
                title: t!("app.identity.title"),
                note: Some(t!("app.identity.note")),
                fields: vec![
                    Field::new(t!("app.identity.name")),
                    Field::new(t!("app.identity.email")).placeholder("name@example.com"),
                ],
                toggles: vec![(t!("app.identity.global"), true)],
                submit: t!("app.identity.submit"),
            },
            window,
            cx,
            move |answers, window, cx| {
                let (name, email, global) = (
                    answers.text(0).to_owned(),
                    answers.text(1).to_owned(),
                    answers.toggle(0),
                );
                let work = repo.update(cx, |state, cx| {
                    state.run(Op::quiet("identity.set"), cx, move |repo, _, _| {
                        repo.set_identity(&name, &email, global)
                    })
                });
                let (owner, checked) = (owner.clone(), checked.clone());
                window
                    .spawn(cx, async move |cx| {
                        if work.await.is_some() {
                            let _ =
                                owner.update_in(cx, |this, window, cx| this.commit_now(checked, window, cx));
                        }
                    })
                    .detach();
            },
        );
    }

    fn show_findings(
        &self,
        checked: Checked,
        findings: Vec<Finding>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = t!("app.safety.title", count = findings.len());
        self.ask_before_commit(checked, title, window, cx, move |cx| {
            render_findings(&findings, cx).into_any_element()
        });
    }

    fn show_unchecked(
        &self,
        checked: Checked,
        error: &GitError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let details: SharedString = format::error_details(error).into();
        self.ask_before_commit(checked, t!("app.safety.unchecked"), window, cx, move |cx| {
            v_flex()
                .gap_3()
                .child(div().text_sm().child(t!("app.safety.unchecked_note")))
                .child(dialogs::git_output(details.clone(), cx))
                .into_any_element()
        });
    }

    fn ask_before_commit(
        &self,
        checked: Checked,
        title: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        body: impl Fn(&App) -> AnyElement + 'static,
    ) {
        let owner = cx.entity().downgrade();
        let title = title.into();
        window.open_alert_dialog(cx, move |alert, window, cx| {
            let (owner, checked) = (owner.clone(), checked.clone());
            alert
                .confirm()
                .width(rems(34.).to_pixels(window.rem_size()))
                .icon(
                    Icon::new(IconName::ShieldAlert)
                        .size_8()
                        .text_color(cx.theme().warning),
                )
                .title(title.clone())
                .child(body(cx))
                .ok_text(t!("app.safety.commit_anyway"))
                .ok_variant(ButtonVariant::Danger)
                .cancel_text(t!("app.safety.go_back"))
                .on_ok(move |_, window, cx| {
                    let checked = checked.clone();
                    let _ = owner.update(cx, |this, cx| this.commit_now(checked, window, cx));
                    true
                })
        });
    }

    fn stop_draft(&mut self) {
        if let Some(drafting) = self.drafting.take() {
            drafting.cancel.cancel();
        }
    }

    /// Has the model write a message for exactly what would be committed. Reads only.
    fn draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drafting.is_some() {
            self.stop_draft();
            cx.notify();
            return;
        }
        let ai_settings = settings(cx).ai.clone();
        if !ai::is_ready(&ai_settings) {
            // Nothing is sent anywhere until the user has chosen a service
            window.push_notification(Notification::info(t!("app.ai.off_note")), cx);
            window.dispatch_action(Box::new(OpenSettings), cx);
            return;
        }
        self.proposal = None;
        self.draft_input = None;
        let cancel = Cancel::new();
        let (repo, stop, scope) = (
            self.repo.read(cx).repo.clone(),
            cancel.clone(),
            self.scope.clone(),
        );
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let input = {
                    let (repo, scope, stop) = (repo.clone(), scope.clone(), stop.clone());
                    let settings = ai_settings.clone();
                    cx.background_spawn(async move {
                        let candidate = repo.candidate(&scope, &stop)?;
                        let input = ai::draft_input(&settings, candidate.repository())?;
                        Ok::<_, GitError>((candidate.info.id, input))
                    })
                };
                let (id, input) = input.await?;
                let shown = input.clone();
                let _ = this.update(cx, |this, cx| {
                    this.draft_input = Some(shown);
                    cx.notify();
                });
                let (repo, scope) = (repo.clone(), scope.clone());
                cx.background_spawn(async move {
                    let text = ai::draft_message(&ai_settings, &input, &stop)?;
                    // A failure here must not lose the text
                    let same = repo
                        .candidate(&scope, &stop)
                        .is_ok_and(|candidate| candidate.info.id == id);
                    Ok::<_, GitError>((text, same))
                })
                .await
            }
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.drafting = None;
                match result {
                    Ok((text, same)) => this.receive_draft(text, same && this.scope == scope, window, cx),
                    Err(error) if error.code == ErrorCode::Cancelled => {}
                    Err(error) => dialogs::show_error(error, window, cx),
                }
                cx.notify();
            });
        });
        self.drafting = Some(Drafting { cancel, _task: task });
        cx.notify();
    }

    /// Fills an empty editor; anything the user has written is never replaced without asking.
    fn receive_draft(&mut self, text: String, current: bool, window: &mut Window, cx: &mut Context<Self>) {
        if current && self.message.read(cx).value().trim().is_empty() {
            self.message
                .update(cx, |message, cx| message.set_value(text, window, cx));
        } else {
            self.proposal = Some(Proposal {
                text: text.into(),
                outdated: !current,
            });
        }
    }

    fn use_proposal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(proposal) = self.proposal.take() {
            self.message.update(cx, |message, cx| {
                message.set_value(proposal.text.to_string(), window, cx);
            });
            cx.notify();
        }
    }

    fn render_proposal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let proposal = self.proposal.as_ref()?;
        let panel = v_flex()
            .p_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .bg(cx.theme().muted)
            .text_sm()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("app.ai.draft_ready")),
            )
            .child(
                div()
                    .max_h(rems(10.))
                    .overflow_y_scrollbar()
                    .child(proposal.text.clone()),
            )
            .when(proposal.outdated, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(t!("app.ai.draft_outdated")),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("drop-draft")
                            .small()
                            .label(t!("app.ai.drop_draft"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.proposal = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("use-draft")
                            .small()
                            .primary()
                            .label(t!("app.ai.use_draft"))
                            .on_click(cx.listener(|this, _, window, cx| this.use_proposal(window, cx))),
                    ),
            );
        Some(panel.into_any_element())
    }

    /// What is worth knowing about the commit before it is made, and what a draft was written from.
    fn hints(&self, cx: &App) -> Vec<String> {
        let mut hints = vec![];
        if !self.whole_files.is_empty() {
            hints.push(t!(
                "app.commit.whole_files",
                names = short_list(&self.whole_files)
            ));
        }
        if self.left_out > 0 {
            hints.push(t!("app.commit.left_staged", count = self.left_out));
        }
        if let (Some(input), Some(provider)) = (&self.draft_input, settings(cx).ai.provider) {
            hints.push(t!(
                "app.ai.sending",
                service = ai::provider_name(provider),
                count = input.sent.len()
            ));
            if !input.withheld.is_empty() {
                hints.push(t!("app.ai.withheld", names = short_list(&input.withheld)));
            }
            if input.truncated {
                hints.push(t!("app.ai.truncated"));
            }
        }
        hints
    }
}

fn short_list(names: &[String]) -> String {
    let mut text = names
        .iter()
        .take(MAX_NAMES)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > MAX_NAMES {
        text.push_str(", ");
        text.push_str(&t!("app.publish.more", count = names.len() - MAX_NAMES));
    }
    text
}

/// The commit exists; says where it differs from what was checked.
fn report_differences(done: &Committed, window: &mut Window, cx: &mut App) {
    let mut texts = vec![];
    if !done.changed_by_hooks.is_empty() {
        texts.push(t!(
            "app.commit.hook_changed",
            names = short_list(&done.changed_by_hooks)
        ));
    }
    if done.index_error.is_some() {
        texts.push(t!("app.commit.index_stale"));
    }
    for text in texts {
        window.push_notification(Notification::warning(text).autohide(false), cx);
    }
}

fn placeholder(cx: &App) -> SharedString {
    if settings(cx).simple {
        t!("app.simple.message_hint").into()
    } else {
        t!("app.commit.message_hint").into()
    }
}

fn render_findings(findings: &[Finding], cx: &App) -> impl IntoElement {
    let kind = |kind: FindingKind| match kind {
        FindingKind::Secret => t!("app.safety.secret"),
        FindingKind::LargeFile => t!("app.safety.large_file"),
        FindingKind::Unwanted => t!("app.safety.unwanted"),
        FindingKind::ConflictMarker => t!("app.safety.conflict_marker"),
    };
    div()
        .max_h(rems(18.))
        .overflow_y_scrollbar()
        .child(v_flex().gap_3().children(findings.iter().take(50).map(|finding| {
            let place = match finding.line {
                Some(line) => format!("{}:{line}", finding.path),
                None => finding.path.clone(),
            };
            v_flex()
                .gap_1()
                .text_sm()
                .child(div().child(kind(finding.kind)))
                .child(
                    div()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(place),
                )
                .when(!finding.excerpt.is_empty(), |this| {
                    this.child(
                        div()
                            .text_xs()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(finding.excerpt.clone()),
                    )
                })
        })))
}

impl Render for CommitBox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let simple = settings(cx).simple;
        let count = self.file_count(cx);
        let label = if simple {
            t!("app.simple.save")
        } else if self.amend {
            t!("app.commit.amend_button")
        } else {
            t!("app.commit.button", count = count)
        };
        let drafting = self.drafting.is_some();
        let has_head = self
            .repo
            .read(cx)
            .status()
            .is_some_and(|status| status.head.is_some());
        let ai_settings = &settings(cx).ai;
        let service = ai_settings
            .provider
            .filter(|_| ai::is_ready(ai_settings))
            .map(ai::provider_name);
        let hints = self.hints(cx);
        v_flex()
            .flex_none()
            .p_3()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .children(self.render_proposal(cx))
            .child(Textarea::new(&self.message).aria_label(if simple {
                t!("app.simple.message_label")
            } else {
                t!("app.commit.message_label")
            }))
            .when(!simple && has_head, |this| {
                this.child(
                    Checkbox::new("amend")
                        .label(t!("app.commit.amend"))
                        .checked(self.amend)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.amend = *checked;
                            cx.notify();
                        })),
                )
            })
            .children(hints.into_iter().map(|hint| {
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint)
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("ai-draft")
                            .icon(Icon::new(if drafting {
                                IconName::Close
                            } else {
                                IconName::Sparkles
                            }))
                            .label(if drafting {
                                t!("app.commit.ai_stop")
                            } else {
                                t!("app.commit.ai_draft")
                            })
                            .when_some(service, |this, service| {
                                this.tooltip(t!("app.ai.button_hint", service = service))
                            })
                            .disabled(count == 0 && !drafting)
                            .on_click(cx.listener(|this, _, window, cx| this.draft(window, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("commit")
                            .primary()
                            .label(label)
                            .loading(self.busy)
                            .disabled(!self.can_commit(cx))
                            .on_click(cx.listener(|this, _, window, cx| this.commit(window, cx))),
                    ),
            )
    }
}
