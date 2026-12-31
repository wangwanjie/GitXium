//! Message editor and commit button, with the checks that run before a commit.

use std::{
    collections::HashSet,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gitxium_core::{
    ErrorCode, GitError,
    ai::DraftInput,
    candidate::{CandidateId, CommitScope, Committed, StagedLines},
    commit::CommitOptions,
    fixes::IdentityNotice,
    identity::IdentityInfo,
    runner::Cancel,
    safety::{Finding, FindingKind},
    signing::SigningKey,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{InputEvent, Textarea, TextareaState},
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{
    actions::{OpenSettings, perform, registry, scene::Scene},
    ai,
    closing::{Stop, Work},
    commands, dialogs, format,
    icons::IconName,
    settings::{AppSettings, KnownIdentity, settings},
    state::{Op, RepoEvent, RepoState},
    views::common,
    windows,
};

mod message_menu;
mod options;

use message_menu::MessageHelp;
use options::OneTime;

/// Names listed in a hint before the rest is only counted.
const MAX_NAMES: usize = 3;

/// The content that was checked. Committing refuses anything else.
#[derive(Debug, Clone)]
struct Checked {
    scope: CommitScope,
    id: CandidateId,
    /// How many files it changes.
    files: usize,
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

/// What was written into a commit box, for the window its tab moves to.
#[derive(Default)]
pub struct CommitDraft {
    message: String,
    amend: bool,
    sign_off: bool,
    once: OneTime,
    proposal: Option<Proposal>,
    draft_input: Option<DraftInput>,
    saved: Option<usize>,
}

impl CommitDraft {
    pub fn is_written(&self) -> bool {
        !self.message.trim().is_empty() || self.proposal.is_some()
    }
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
    /// Adds a `Signed-off-by` line.
    sign_off: bool,
    /// What the settings said when they were last looked at.
    seen: Seen,
    once: OneTime,
    /// Keys that can sign, once somebody was about to look at them.
    keys: Option<Vec<SigningKey>>,
    reading_keys: bool,
    /// The commit is uploaded as soon as it is made.
    then_push: bool,
    help: MessageHelp,
    /// Position among the earlier messages, and what was written before looking through them.
    browsing: Option<(usize, String)>,
    /// The earlier message in the editor, to tell it from what the user types.
    shown_message: Option<String>,
    reading_help: Option<Task<()>>,
    /// Who the commit will be made as; `None` until it is read.
    author: Option<IdentityInfo>,
    /// That is someone else than usual here.
    unusual: Option<IdentityNotice>,
    /// What the last commit from here achieved, shown until the next message is begun.
    saved: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

/// The settings a form for commits starts from.
#[derive(PartialEq)]
struct Seen {
    sign_off: bool,
    /// The author chosen last, here or for all repositories.
    identity: Option<KnownIdentity>,
}

impl Seen {
    fn now(cx: &App) -> Self {
        let settings = settings(cx);
        Self {
            sign_off: settings.sign_off,
            identity: settings.identities.first().cloned(),
        }
    }
}

impl CommitBox {
    pub fn new(repo: Entity<RepoState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder(placeholder(cx))
        });
        let subscriptions = vec![
            cx.subscribe(&message, |this, message, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = message.read(cx).value();
                    if !text.is_empty() {
                        this.saved = None;
                    }
                    if this.shown_message.as_deref() != Some(text.as_ref()) {
                        // Typed on: this is a message of its own from now on
                        this.browsing = None;
                    }
                    cx.notify();
                }
            }),
            cx.observe(&repo, |_, _, cx| cx.notify()),
            cx.observe_global::<AppSettings>(|this, cx| {
                let now = Seen::now(cx);
                if now.sign_off != this.seen.sign_off {
                    // Only a new choice in the settings goes over the one made for this message
                    this.sign_off = now.sign_off;
                    cx.notify();
                }
                if now.identity != this.seen.identity {
                    this.read_author(cx);
                }
                this.seen = now;
            }),
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| match event {
                RepoEvent::Status => this.compare_with_index(cx),
                RepoEvent::Refs => this.read_help(cx),
                RepoEvent::Finished(done) => match done.op.name {
                    "identity.set" | "identity.clear" | "signing.set" | "commit" | "commit.author" => {
                        this.read_author(cx);
                    }
                    "undo" | "redo" => {
                        this.saved = None;
                        this.read_author(cx);
                    }
                    _ => {}
                },
                _ => {}
            }),
        ];
        let mut this = Self {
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
            sign_off: settings(cx).sign_off,
            seen: Seen::now(cx),
            once: OneTime::default(),
            keys: None,
            reading_keys: false,
            then_push: false,
            help: MessageHelp::default(),
            browsing: None,
            shown_message: None,
            reading_help: None,
            author: None,
            unusual: None,
            saved: None,
            _subscriptions: subscriptions,
        };
        this.read_author(cx);
        this.read_help(cx);
        this
    }

    fn read_author(&mut self, cx: &mut Context<Self>) {
        let repo = self.repo.read(cx).repo.clone();
        // The notice is a courtesy, so a failure to read the past is no reason to say anything
        let author =
            cx.background_spawn(
                async move { (repo.identity_info().ok(), repo.identity_notice().ok().flatten()) },
            );
        cx.spawn(async move |this, cx| {
            let (author, unusual) = author.await;
            let _ = this.update(cx, |this, cx| {
                this.author = author;
                this.unusual = unusual;
                cx.notify();
            });
        })
        .detach();
    }

    pub fn has_message(&self, cx: &App) -> bool {
        !self.message.read(cx).value().trim().is_empty()
    }

    /// What would be interrupted or lost if this went away now.
    pub fn at_stake(this: &Entity<Self>, cx: &App) -> Vec<Work> {
        let view = this.read(cx);
        let mut all = Vec::new();
        if view.busy {
            all.push(Work::running(format::action("commit", cx), None));
        }
        if view.drafting.is_some() {
            let owner = this.downgrade();
            let stop: Stop = Rc::new(move |cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.stop_draft();
                    cx.notify();
                });
            });
            all.push(Work::running(t!("app.closing.drafting"), Some(stop)));
        }
        if view.has_message(cx) || view.proposal.is_some() {
            all.push(Work::unsaved(t!("app.closing.message")));
        }
        all
    }

    /// A version is being saved or a message written. Both answer to the window they began in.
    pub fn is_working(&self) -> bool {
        self.busy || self.drafting.is_some()
    }

    pub fn pack(&self, cx: &App) -> CommitDraft {
        let proposal = self.proposal.as_ref().map(|proposal| Proposal {
            text: proposal.text.clone(),
            outdated: proposal.outdated,
        });
        CommitDraft {
            message: self.message.read(cx).value().to_string(),
            amend: self.amend,
            sign_off: self.sign_off,
            once: self.once.clone(),
            proposal,
            draft_input: self.draft_input.clone(),
            saved: self.saved,
        }
    }

    pub fn unpack(&mut self, draft: CommitDraft, window: &mut Window, cx: &mut Context<Self>) {
        self.message
            .update(cx, |message, cx| message.set_value(draft.message, window, cx));
        self.amend = draft.amend;
        self.sign_off = draft.sign_off;
        self.once = draft.once;
        self.proposal = draft.proposal;
        self.draft_input = draft.draft_input;
        self.saved = draft.saved;
        cx.notify();
    }

    pub fn set_scope(&mut self, scope: CommitScope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            self.compare_with_index(cx);
            cx.notify();
        }
    }

    /// Goes on with only these staged lines. They are committed once there is a message, like everything else.
    pub fn commit_lines(&mut self, part: StagedLines, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy {
            self.set_scope(CommitScope::Lines(part), cx);
            self.focus(window, cx);
        }
    }

    /// Finds out how the chosen files differ from what is staged, which simple mode would otherwise hide.
    fn compare_with_index(&mut self, cx: &App) {
        self.whole_files.clear();
        self.left_out = 0;
        if let (CommitScope::Lines(part), Some(status)) = (&self.scope, self.repo.read(cx).status())
            && !status.staged.iter().any(|file| file.path == part.path)
        {
            self.scope = CommitScope::Index;
        }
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
            CommitScope::Lines(_) => 1,
        }
    }

    fn can_commit(&self, cx: &App) -> bool {
        let state = self.repo.read(cx);
        let Some(status) = state.status() else {
            return false;
        };
        let has_content = self.file_count(cx) > 0 || self.amend;
        !self.busy && status.conflicts.is_empty() && self.has_message(cx) && has_content
    }

    /// Commits, and uploads the result right away.
    pub fn commit_and_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start(true, window, cx);
    }

    /// Checks exactly what would be committed first, then commits that or shows what was found.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start(false, window, cx);
    }

    fn start(&mut self, then_push: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_commit(cx) {
            if !self.busy {
                self.focus(window, cx);
                // The message is there, so nothing else on the page says why the key did nothing
                if self.has_message(cx) && self.file_count(cx) == 0 && !settings(cx).simple {
                    windows::refuse(t!("app.reason.nothing_staged"), window, cx);
                }
            }
            return;
        }
        // The commit would end up wherever the other operation leads to
        if let Some(running) = self.repo.read(cx).changing() {
            let name = format::operation(&running.op, cx);
            windows::refuse(t!("app.reason.changing", name = name), window, cx);
            return;
        }
        self.busy = true;
        self.then_push = then_push;
        cx.notify();
        let state = self.repo.clone();
        let held = state.update(cx, |state, cx| {
            state.hold(Op::quiet("app.commit.checking"), Cancel::new(), cx)
        });
        let repo = state.read(cx).repo.clone();
        let (scope, checks) = (self.scope.clone(), settings(cx).checks);
        cx.spawn_in(window, async move |this, cx| {
            let checked = cx
                .background_spawn(async move {
                    let candidate = repo.candidate(&scope, &Cancel::new())?;
                    let findings = candidate.check_with(checks);
                    let files = candidate.info.files.len();
                    let id = candidate.info.id;
                    Ok::<_, GitError>((Checked { scope, id, files }, findings))
                })
                .await;
            // Even when this view is gone by now. Nothing can get in between, as the commit starts right below
            state.update(cx, |state, cx| state.release(held, cx));
            let _ = this.update_in(cx, |this, window, cx| match checked {
                Ok((checked, Ok(findings))) if findings.is_empty() => this.commit_now(checked, window, cx),
                Ok((checked, Ok(findings))) => {
                    this.busy = false;
                    cx.notify();
                    this.show_findings(checked, findings, cx);
                }
                // The checks are advice, so committing stays possible, but never without saying so
                Ok((checked, Err(error))) => {
                    this.busy = false;
                    cx.notify();
                    this.show_unchecked(checked, &error, cx);
                }
                Err(error) => {
                    this.busy = false;
                    this.drop_stale_lines(&error);
                    cx.notify();
                    windows::present(&this.repo, cx, |window, cx| {
                        dialogs::show_error(error, window, cx)
                    });
                }
            });
        })
        .detach();
    }

    /// Lines that were staged differently in the meantime cannot be committed any more; they have to be selected again.
    fn drop_stale_lines(&mut self, error: &GitError) {
        if error.code == ErrorCode::StalePlan && matches!(self.scope, CommitScope::Lines(_)) {
            self.scope = CommitScope::Index;
        }
    }

    /// Says that only some lines will be committed, and offers to go back to all that is staged.
    fn render_part(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let CommitScope::Lines(part) = &self.scope else {
            return None;
        };
        let text = t!("commit.only_lines", count = part.lines.len(), name = part.path);
        let panel = h_flex()
            .id("commit-part")
            .test_support()
            .p_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .bg(common::selection(cx))
            .text_sm()
            .child(div().flex_1().min_w_0().child(text))
            .child(
                common::icon_button("commit-all", IconName::Close, t!("commit.all_staged"))
                    .xsmall()
                    .on_click(cx.listener(|this, _, _, cx| this.set_scope(CommitScope::Index, cx))),
            );
        Some(panel.into_any_element())
    }

    fn commit_now(&mut self, checked: Checked, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        let message = self.message.read(cx).value().to_string();
        let options = CommitOptions {
            amend: self.amend,
            sign_off: self.sign_off,
            skip_hooks: self.once.skip_hooks,
            author: self.once.author.clone(),
            sign: self.once.sign.clone(),
            ..CommitOptions::default()
        };
        // A commit that others have is replaced, so the upload has to replace it as well
        let replaces = self.amend
            && self
                .repo
                .read(cx)
                .status()
                .is_some_and(|status| status.upstream.is_some() && status.ahead == 0);
        let name = if self.amend { "commit.amend" } else { "commit" };
        // Answered with a form; the notice about failed operations leaves this error out
        let identity_missing = Arc::new(AtomicBool::new(false));
        let missing = identity_missing.clone();
        let content = checked.clone();
        let sent = message.clone();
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
                    // The next commit is about everything staged again
                    if matches!(this.scope, CommitScope::Lines(_)) {
                        this.scope = CommitScope::Index;
                    }
                    this.amend = false;
                    this.once = OneTime::default();
                    this.browsing = None;
                    this.stop_draft();
                    this.draft_input = None;
                    this.proposal = None;
                    this.saved = Some(checked.files);
                    // Hooks take their time, and someone may have begun the next message meanwhile
                    if this.message.read(cx).value() == sent.as_str() {
                        this.message
                            .update(cx, |message, cx| message.set_value("", window, cx));
                    }
                    report_differences(&done, window, cx);
                    if std::mem::take(&mut this.then_push) {
                        if replaces {
                            commands::force_push(&this.repo, window, cx);
                        } else {
                            commands::push_saved(&this.repo, done.id, cx);
                        }
                    }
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
        let then = move |window: &mut Window, cx: &mut App| {
            let checked = checked.clone();
            let _ = owner.update(cx, |this, cx| this.commit_now(checked, window, cx));
        };
        commands::ask_identity(&self.repo, then, window, cx);
    }

    /// Says where the version is now, what is still open and what can follow.
    fn render_saved(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.saved?;
        let state = self.repo.read(cx);
        let left = state.change_count();
        let status = state.status()?;
        // Without an upstream or with new commits, nobody else has this version yet
        let unpublished = status.upstream.is_none() || status.ahead > 0;
        let mut text = t!("app.saved.local", count = count);
        if left > 0 {
            text.push_str(&t!("app.saved.left", count = left));
        }
        if unpublished {
            text.push_str(&t!("app.saved.not_uploaded"));
        }
        let repo = self.repo.clone();
        let panel = v_flex()
            .id("saved")
            .test_support()
            .p_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .bg(cx.theme().muted)
            .text_sm()
            .child(text)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("saved-view")
                            .xsmall()
                            .label(t!("app.saved.view"))
                            .on_click(|_, window, cx| perform(&registry::SHOW_HISTORY, None, window, cx)),
                    )
                    .child(
                        Button::new("saved-undo")
                            .xsmall()
                            .label(t!("app.common.undo"))
                            .on_click(|_, window, cx| perform(&registry::UNDO, None, window, cx)),
                    )
                    .when(unpublished, |this| {
                        this.child(
                            Button::new("saved-publish")
                                .xsmall()
                                .label(t!("app.saved.publish"))
                                .on_click(move |_, window, cx| commands::sync(&repo, window, cx)),
                        )
                    }),
            );
        Some(panel.into_any_element())
    }

    /// Mentions that commits here used to be made under another address. Quiet, and for good once it is dismissed.
    fn render_unusual(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notice = self.unusual.as_ref()?;
        let text = t!(
            "fixes.notice.text",
            now = notice.now.email,
            usual = notice.usual.email
        );
        let repo = self.repo.clone();
        let email = notice.now.email.clone();
        let panel = h_flex()
            .id("unusual-author")
            .test_support()
            .aria_label(text.clone())
            .gap_2()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(div().flex_1().min_w_0().child(text))
            .child(
                Button::new("unusual-change")
                    .xsmall()
                    .link()
                    .label(t!("fixes.notice.change"))
                    .on_click(move |_, window, cx| commands::ask_identity(&repo, |_, _| {}, window, cx)),
            )
            .child(
                common::icon_button("unusual-dismiss", IconName::Close, t!("fixes.notice.dismiss"))
                    .xsmall()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.unusual = None;
                        cx.notify();
                        let (repo, email) = (this.repo.read(cx).repo.clone(), email.clone());
                        // At worst it is mentioned once more
                        cx.background_spawn(async move { drop(repo.accept_identity(&email)) })
                            .detach();
                    })),
            );
        Some(panel.into_any_element())
    }

    /// The author of the next commit, with the ways to change it.
    fn render_author(&self) -> Option<AnyElement> {
        let info = self.author.as_ref()?;
        let label = match (&info.name, &info.email) {
            (Some(name), Some(email)) => format!("{} <{}>", name.value, email.value),
            _ => t!("app.identity.missing"),
        };
        let details = commands::sources(info).join("\n");
        let own = info.is_own();
        let current = info
            .name
            .as_ref()
            .zip(info.email.as_ref())
            .map(|(name, email)| KnownIdentity {
                name: name.value.clone(),
                email: email.value.clone(),
            });
        let repo = self.repo.clone();
        let button = Button::new("author")
            .xsmall()
            .ghost()
            .icon(IconName::User)
            .label(label)
            .tooltip(details)
            .dropdown_menu(move |mut menu, _, cx| {
                for person in settings(cx).identities.clone() {
                    let (repo, chosen) = (repo.clone(), person.clone());
                    menu = menu.item(
                        PopupMenuItem::new(format!("{} <{}>", person.name, person.email))
                            .checked(current.as_ref() == Some(&person))
                            .on_click(move |_, window, cx| {
                                let nothing = Rc::new(|_: &mut Window, _: &mut App| {});
                                commands::set_identity(&repo, chosen.clone(), false, nothing, window, cx);
                            }),
                    );
                }
                if own {
                    let repo = repo.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t!("app.identity.use_global"))
                            .on_click(move |_, _, cx| commands::clear_identity(&repo, cx)),
                    );
                }
                let repo = repo.clone();
                menu.item(
                    PopupMenuItem::new(t!("app.identity.other"))
                        .on_click(move |_, window, cx| commands::ask_identity(&repo, |_, _| {}, window, cx)),
                )
            });
        Some(h_flex().min_w_0().child(button).into_any_element())
    }

    fn show_findings(&self, checked: Checked, findings: Vec<Finding>, cx: &mut Context<Self>) {
        let title = t!("app.safety.title", count = findings.len());
        self.ask_before_commit(checked, title, cx, move |cx| {
            render_findings(&findings, cx).into_any_element()
        });
    }

    fn show_unchecked(&self, checked: Checked, error: &GitError, cx: &mut Context<Self>) {
        let details: SharedString = format::error_details(error).into();
        self.ask_before_commit(checked, t!("app.safety.unchecked"), cx, move |cx| {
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
        title: impl Into<String>,
        cx: &mut Context<Self>,
        body: impl Fn(&App) -> AnyElement + 'static,
    ) {
        let owner = cx.entity().downgrade();
        let title: String = title.into();
        windows::present(&self.repo, cx, move |window, cx| {
            let title: SharedString = windows::question_title(title, window, cx).into();
            window.open_alert_dialog(cx, move |alert, window, cx| {
                let (owner, checked) = (owner.clone(), checked.clone());
                alert
                    .entrance(crate::motion::DIALOG)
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
                    Err(error) => {
                        windows::present(&this.repo, cx, |window, cx| {
                            dialogs::show_error(error, window, cx)
                        });
                    }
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
        let mut hints = self.once_hints();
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

pub fn finding_name(kind: FindingKind) -> String {
    match kind {
        FindingKind::Secret => t!("app.safety.secret"),
        FindingKind::LargeFile => t!("app.safety.large_file"),
        FindingKind::Unwanted => t!("app.safety.unwanted"),
        FindingKind::ConflictMarker => t!("app.safety.conflict_marker"),
        FindingKind::Unchecked => t!("app.safety.unchecked_files"),
        FindingKind::Whitespace => t!("commit.whitespace"),
        FindingKind::Todo => t!("commit.todo"),
    }
}

fn render_findings(findings: &[Finding], cx: &App) -> impl IntoElement {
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
                .child(div().child(finding_name(finding.kind)))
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

impl CommitBox {
    /// A last look at exactly what will be committed.
    fn render_review(&self, cx: &App) -> Button {
        let scene = Scene::of(Some(self.repo.read(cx)), cx);
        let command = &registry::REVIEW_STAGED;
        let reason = command.check(&scene, None).err();
        let hint = reason.clone().unwrap_or_else(|| command.label());
        common::icon_button("review-staged", command.icon, hint)
            .disabled(reason.is_some())
            .on_click(move |_, window, cx| perform(command, None, window, cx))
    }
}

impl Render for CommitBox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let simple = settings(cx).simple;
        let count = self.file_count(cx);
        let label = if simple {
            t!("app.simple.save")
        } else if self.amend {
            t!("app.commit.amend_button")
        } else if matches!(self.scope, CommitScope::Lines(_)) {
            t!("diff.commit_lines")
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
            .children(self.render_saved(cx))
            .children(self.render_proposal(cx))
            .children(self.render_part(cx))
            .child(
                div()
                    .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                        let keystroke = &event.keystroke;
                        let older = match keystroke.key.as_str() {
                            "up" => true,
                            "down" => false,
                            _ => return,
                        };
                        if keystroke.modifiers == gpui_kit::Modifiers::alt()
                            && this.browse_messages(older, window, cx)
                        {
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                    }))
                    .child(Textarea::new(&self.message).aria_label(if simple {
                        t!("app.simple.message_label")
                    } else {
                        t!("app.commit.message_label")
                    })),
            )
            .when(!simple, |this| this.child(self.render_conventions(cx)))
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
            .children(self.render_unusual(cx))
            .children(self.render_author())
            .children(hints.into_iter().map(|hint| {
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint)
            }))
            .child(
                h_flex()
                    .flex_wrap()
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
                    .when(!simple, |this| this.child(self.render_message_menu(cx)))
                    // Large text or a narrow list puts these two on a line of their own
                    .child(
                        h_flex()
                            .ml_auto()
                            .flex_wrap()
                            .justify_end()
                            .gap_2()
                            .when(!simple, |this| this.child(self.render_review(cx)))
                            .child(
                                Button::new("commit-push")
                                    .icon(IconName::ArrowUpToLine)
                                    .accessibility_label(t!("commit.and_push"))
                                    .tooltip(t!("commit.and_push"))
                                    .disabled(!self.can_commit(cx))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.commit_and_push(window, cx)),
                                    ),
                            )
                            .child(
                                Button::new("commit")
                                    .primary()
                                    .label(label)
                                    .loading(self.busy)
                                    .disabled(!self.can_commit(cx))
                                    .on_click(cx.listener(|this, _, window, cx| this.commit(window, cx))),
                            ),
                    ),
            )
    }
}
