//! Message editor and commit button, with the checks that run before a commit.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use gitxium_core::{
    ErrorCode, GitError, Repository,
    commit::CommitOptions,
    runner::Cancel,
    safety::{Finding, FindingKind},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Task, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, WindowExt as _,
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
    state::{Op, RepoState},
};

/// What goes into the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Whatever is staged.
    Index,
    /// Exactly these paths, for simple mode where the index is hidden.
    Paths(Vec<String>),
}

pub struct CommitBox {
    repo: Entity<RepoState>,
    message: Entity<TextareaState>,
    amend: bool,
    /// Checks or commit are running, so a second press must not start another commit.
    busy: bool,
    scope: Scope,
    drafting: Option<(Cancel, Task<()>)>,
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
        ];
        Self {
            repo,
            message,
            amend: false,
            busy: false,
            scope: Scope::Index,
            drafting: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            cx.notify();
        }
    }

    pub fn relabel(&self, window: &mut Window, cx: &mut App) {
        let text = placeholder(cx);
        self.message
            .update(cx, |message, cx| message.set_placeholder(text, window, cx));
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.message.update(cx, |message, cx| message.focus(window, cx));
    }

    fn file_count(&self, cx: &App) -> usize {
        match &self.scope {
            Scope::Index => self
                .repo
                .read(cx)
                .status()
                .map_or(0, |status| status.staged.len()),
            Scope::Paths(paths) => paths.len(),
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

    /// Checks the staged content first, then commits or shows what was found.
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
                    prepare_index(&repo, &scope)?;
                    Ok::<_, GitError>(repo.check_staged())
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match checked {
                Ok(Ok(findings)) if findings.is_empty() => this.commit_now(window, cx),
                Ok(Ok(findings)) => {
                    this.busy = false;
                    cx.notify();
                    this.show_findings(findings, window, cx);
                }
                // The checks are advice, so committing stays possible, but never without saying so
                Ok(Err(error)) => {
                    this.busy = false;
                    cx.notify();
                    this.show_unchecked(&error, window, cx);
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

    fn commit_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let work = self.repo.update(cx, |state, cx| {
            state.run(Op::new(name), cx, move |repo, _, _| {
                repo.commit(&message, &options).map(drop).inspect_err(|error| {
                    missing.store(error.code == ErrorCode::IdentityMissing, Ordering::SeqCst);
                })
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if outcome.is_some() {
                    this.amend = false;
                    this.message
                        .update(cx, |message, cx| message.set_value("", window, cx));
                } else if identity_missing.load(Ordering::SeqCst) {
                    this.ask_identity(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                let owner = owner.clone();
                window
                    .spawn(cx, async move |cx| {
                        if work.await.is_some() {
                            let _ = owner.update_in(cx, |this, window, cx| this.commit_now(window, cx));
                        }
                    })
                    .detach();
            },
        );
    }

    fn show_findings(&self, findings: Vec<Finding>, window: &mut Window, cx: &mut Context<Self>) {
        let title = t!("app.safety.title", count = findings.len());
        self.ask_before_commit(title, window, cx, move |cx| {
            render_findings(&findings, cx).into_any_element()
        });
    }

    fn show_unchecked(&self, error: &GitError, window: &mut Window, cx: &mut Context<Self>) {
        let details: SharedString = format::error_details(error).into();
        self.ask_before_commit(t!("app.safety.unchecked"), window, cx, move |cx| {
            v_flex()
                .gap_3()
                .child(div().text_sm().child(t!("app.safety.unchecked_note")))
                .child(dialogs::git_output(details.clone(), cx))
                .into_any_element()
        });
    }

    fn ask_before_commit(
        &self,
        title: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        body: impl Fn(&App) -> AnyElement + 'static,
    ) {
        let owner = cx.entity().downgrade();
        let title = title.into();
        window.open_alert_dialog(cx, move |alert, window, cx| {
            let owner = owner.clone();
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
                    let _ = owner.update(cx, |this, cx| this.commit_now(window, cx));
                    true
                })
        });
    }

    fn draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((cancel, _)) = self.drafting.take() {
            cancel.cancel();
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
        let cancel = Cancel::new();
        let (repo, stop, scope) = (
            self.repo.read(cx).repo.clone(),
            cancel.clone(),
            self.scope.clone(),
        );
        let task = cx.spawn_in(window, async move |this, cx| {
            let draft = cx
                .background_spawn(async move {
                    prepare_index(&repo, &scope)?;
                    ai::draft_message(&ai_settings, &repo, &stop)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.drafting = None;
                match draft {
                    Ok(text) => {
                        this.message
                            .update(cx, |message, cx| message.set_value(text, window, cx));
                    }
                    Err(error) if error.code == ErrorCode::Cancelled => {}
                    Err(error) => dialogs::show_error(error, window, cx),
                }
                cx.notify();
            });
        });
        self.drafting = Some((cancel, task));
        cx.notify();
    }
}

/// Makes the index match the chosen files, so simple mode commits exactly what is ticked.
fn prepare_index(repo: &Repository, scope: &Scope) -> gitxium_core::Result<()> {
    let Scope::Paths(paths) = scope else {
        return Ok(());
    };
    let status = repo.status()?;
    let extra: Vec<String> = status
        .staged
        .iter()
        .filter(|file| !paths.contains(&file.path))
        .flat_map(|file| file.old_path.iter().chain([&file.path]).cloned())
        .collect();
    if !extra.is_empty() {
        repo.unstage(&extra)?;
    }
    let missing: Vec<String> = status
        .unstaged
        .iter()
        .filter(|file| paths.contains(&file.path))
        .flat_map(|file| file.old_path.iter().chain([&file.path]).cloned())
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    repo.stage(&missing)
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
        v_flex()
            .flex_none()
            .p_3()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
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
