//! One path for every change, shared by the command line and the MCP server: earlier result, policy, preview, plan,
//! confirmation, approval, execution, and what can be said about the outcome.

use std::{sync::Arc, time::Duration};

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    fingerprint::{Execution, Fingerprint, Watch, digest},
    journal::Outcome,
    model::Risk,
    publish::PushEffect,
    remote::Progress,
    runner::Cancel,
    sync::{PendingPush, PushOutcome, is_settled},
};
use serde_json::{Value, json};

use crate::{
    ops::{Bound, Operation, Preview},
    output,
    plan::{self, Plan, Token},
    policy::Policy,
    requests::{self, Claim, Last, RemoteCheck},
};

/// How long to wait for the remote after a push broke off.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

/// An error plus, when confirmation is missing, what the operation would have done.
#[derive(Debug)]
pub struct Failure {
    pub error: GitError,
    pub preview: Option<Box<Preview>>,
    /// More fields for the error object.
    pub details: Box<Value>,
}

impl From<GitError> for Failure {
    fn from(error: GitError) -> Self {
        Self {
            error,
            preview: None,
            details: Box::default(),
        }
    }
}

pub type Answer = std::result::Result<Value, Failure>;

#[derive(Debug, Clone, Copy, Default)]
pub struct Gate {
    pub dry_run: bool,
    /// The caller accepted a `Danger` operation. That is the word of the caller, not proof that a person agreed.
    pub confirmed: bool,
}

/// Asks a person through a channel the agent cannot answer itself.
pub type Approve<'a> = dyn Fn(&Operation, &Preview, &Plan) -> Result<()> + 'a;

pub struct Call<'a> {
    /// Name of the MCP tool; empty on the command line.
    pub tool: &'a str,
    /// Every argument that decides what happens, in a stable form.
    pub params: String,
    pub gate: Gate,
    pub plan: Option<String>,
    pub request: Option<String>,
    pub policy: &'a Policy,
    pub plan_ttl: u64,
    pub approve: Option<&'a Approve<'a>>,
}

/// An operation that was looked at, with everything its execution is bound to.
struct Prepared {
    watched: Vec<Watch>,
    /// Compared again right before writing.
    local: Fingerprint,
    /// `local` plus what the preview found out.
    state: Fingerprint,
    preview: Preview,
}

fn prepare(repo: &Repository, call: &Call, operation: &Operation, cancel: &Cancel) -> Result<Prepared> {
    let watched = operation.watched();
    // Taken first: a change while the preview is worked out then makes the plan stale instead of slipping in
    let local = repo.fingerprint(&watched)?;
    let mut preview = operation.preview(repo, cancel)?;
    let goes_back = matches!(operation, Operation::Undo | Operation::Restore { .. });
    if goes_back && call.policy.is_read_only(repo) {
        // Describing it takes a snapshot in GitXium's own folder, which is a write too
        preview.notes.push(
            "The files and branches it changes are not listed, because this session writes nothing.".into(),
        );
    } else {
        operation.describe_effect(repo, &mut preview)?;
    }
    let mut state = local.clone();
    let mut add = |name: &str, value: String| state.0.insert(name.to_owned(), value);
    if repo.sets_local_files_aside() {
        let kept: Vec<String> = repo.local_files()?.into_iter().map(|file| file.path).collect();
        if !kept.is_empty() {
            preview.notes.push(format!(
                "Changes kept on this computer only are put aside while it runs and go back afterwards: {}",
                kept.join(", ")
            ));
        }
        // Agreeing to the operation alone is not agreeing to this
        add("local_files_aside", digest(kept.join("\0")));
    }
    // Covers choices made from the state, such as what a commit takes along
    add("operation", digest(format!("{operation:?}")));
    let restores = goes_back || matches!(operation, Operation::RestoreFile { .. } | Operation::Step(_));
    if restores && let Some(impact) = &preview.impact {
        add("effect", impact.state.clone());
    }
    if let Some(candidate) = &preview.candidate {
        add("content", candidate.id.tree.clone());
    }
    if let Some(push) = &preview.push {
        let sent: Vec<_> = push
            .updates
            .iter()
            .map(|update| (&update.source, &update.destination, &update.object))
            .collect();
        add(
            "refs_to_send",
            digest(format!(
                "{} {:?} {} {} {sent:?}",
                push.remote, push.urls, push.sets_upstream, push.force
            )),
        );
        let previous: Vec<_> = push.updates.iter().map(|update| &update.previous).collect();
        add("remote_refs", remote_state(&preview, &format!("{previous:?}")));
    }
    if matches!(operation, Operation::BranchDeleteRemote { .. }) {
        add(
            "remote_refs",
            remote_state(&preview, &format!("{:?}", preview.remote_branch)),
        );
    }
    let hash = plan::call_hash(repo, &call.params);
    preview.plan = Some(Plan::new(repo, &hash, operation, &preview, &state, call.plan_ttl));
    Ok(Prepared {
        watched,
        local,
        state,
        preview,
    })
}

fn remote_state(preview: &Preview, refs: &str) -> String {
    match preview.remote_error {
        Some(_) => "unknown".into(),
        None => digest(refs),
    }
}

/// Works out what a call would do and a plan for it, without changing anything.
pub fn preview(
    repo: &Repository,
    call: &Call,
    build: impl FnOnce() -> Result<Operation>,
    cancel: &Cancel,
) -> Result<Preview> {
    let operation = build()?;
    operation.validate()?;
    Ok(prepare(repo, call, &operation, cancel)?.preview)
}

pub fn preview_reply(preview: &Preview) -> Value {
    let plan_id = preview.plan.as_ref().map(|plan| &plan.plan_id);
    json!({ "dry_run": true, "plan_id": plan_id, "preview": preview })
}

/// `build` works out the operation. It runs after the lookup of earlier results, because a request that was carried
/// out often cannot be worked out again.
pub fn execute(
    repo: &Repository,
    call: &Call,
    build: impl FnOnce() -> Result<Operation>,
    cancel: &Cancel,
    on_progress: &mut (dyn FnMut(Progress) + Send),
) -> Answer {
    if call.gate.dry_run {
        return Ok(preview_reply(&preview(repo, call, build, cancel)?));
    }
    call.policy.check_session(repo, call.tool)?;
    let mut claim = match &call.request {
        Some(id) => Some(requests::claim(repo, id, &call.params)?),
        None => None,
    };
    if let Some(claim) = &mut claim
        && let Some(answer) = replay(repo, claim)
    {
        return answer;
    }
    let token = match &call.plan {
        Some(plan) => {
            let token = Token::parse(plan)?;
            token.check_call(&plan::call_hash(repo, &call.params))?;
            Some(token)
        }
        None => None,
    };
    // A plan was only made because everything worked then
    let since_plan = |error| if token.is_some() { outdated(error) } else { error };
    let operation = build().map_err(since_plan)?;
    operation.validate()?;
    call.policy.check_operation(&operation)?;
    let danger = operation.risk() == Risk::Danger;
    let prepared = if danger || token.is_some() || !call.policy.protected.is_empty() {
        Some(prepare(repo, call, &operation, cancel).map_err(since_plan)?)
    } else {
        None
    };
    if let (Some(token), Some(prepared)) = (&token, &prepared) {
        let hash = plan::call_hash(repo, &call.params);
        if let Err(stale) = token.check_state(&hash, &prepared.state) {
            // Not knowing the remote is something other than a remote that moved
            return Err(prepared.preview.remote_error.clone().unwrap_or(stale).into());
        }
    }
    if let Some(prepared) = &prepared {
        call.policy
            .check_branches(repo, &operation, &prepared.preview, &prepared.state)?;
        if danger && !call.gate.confirmed {
            return Err(unconfirmed(call, &operation, prepared));
        }
        if let Some(error) = &prepared.preview.remote_error {
            let mut error = error.clone();
            let hint = error.hint.take().unwrap_or_default();
            return Err(error
                .with_hint(format!("{hint} Nothing was sent.").trim_start().to_owned())
                .into());
        }
        if call.policy.needs_approval(&operation) {
            ask_person(call, &operation, prepared)?;
        }
        if let Some(push) = &prepared.preview.push {
            settle_earlier_pushes(repo, &push.remote)?;
        }
    }
    carry_out(repo, call, &operation, prepared, claim, cancel, on_progress)
}

/// The same arguments were fine when the plan was made, so an error about them means that something else changed.
fn outdated(error: GitError) -> GitError {
    match error.code {
        ErrorCode::ConfirmationRequired => GitError::stale("other staged files"),
        ErrorCode::InvalidArgument
        | ErrorCode::DirtyWorktree
        | ErrorCode::NothingToCommit
        | ErrorCode::NonFastForward
        | ErrorCode::Conflict
        | ErrorCode::NotFound
        | ErrorCode::AlreadyExists => GitError {
            code: ErrorCode::StalePlan,
            message: format!("no longer possible as previewed: {}", error.message),
            hint: Some("Nothing was changed. Look at the current state, then preview it again.".into()),
            ..error
        },
        _ => error,
    }
}

fn unconfirmed(call: &Call, operation: &Operation, prepared: &Prepared) -> Failure {
    let hint = if call.policy.needs_approval(operation) {
        "Repeat the call with confirmation and plan_id. The server then asks a person to approve it."
    } else {
        "Show the preview to the user, then repeat the call with confirmation. Add plan_id to make sure that nothing else is done."
    };
    let error = GitError::new(
        ErrorCode::ConfirmationRequired,
        format!(
            "{} needs explicit confirmation: {}",
            operation.action(),
            prepared.preview.summary
        ),
    )
    .with_hint(hint);
    Failure {
        error,
        preview: Some(Box::new(prepared.preview.clone())),
        details: Box::default(),
    }
}

fn ask_person(call: &Call, operation: &Operation, prepared: &Prepared) -> std::result::Result<(), Failure> {
    let approved = match (call.approve, &prepared.preview.plan) {
        (Some(approve), Some(plan)) => approve(operation, &prepared.preview, plan),
        _ => Err(GitError::new(
            ErrorCode::NotPermitted,
            "this needs the approval of a person, and there is no way to ask one",
        )
        .with_hint("Ask the user to do it in GitXium or on the command line.")),
    };
    approved.map_err(|error| Failure {
        error,
        preview: Some(Box::new(prepared.preview.clone())),
        details: Box::default(),
    })
}

/// Core records every push before sending it, for the desktop app as well. While one to the same remote is open,
/// nothing more is sent there until the remote has said what became of it.
fn settle_earlier_pushes(repo: &Repository, remote: &str) -> std::result::Result<(), Failure> {
    if !repo
        .pending_pushes()
        .iter()
        .any(|pending| pending.remote == remote)
    {
        return Ok(());
    }
    match limited(|cancel| repo.verify_pushes(Some(remote), cancel, &mut |_| {})) {
        Ok(_) => Ok(()),
        Err(error) => Err(Failure {
            error: GitError::new(
                ErrorCode::OutcomeUnknown,
                format!(
                    "an earlier push to {remote} has an unknown result, and the remote cannot be asked: {}",
                    first_line(&error)
                ),
            )
            .with_hint("Nothing was sent. Try again once the remote can be reached."),
            preview: None,
            details: Box::new(json!({ "outcome": "not_sent" })),
        }),
    }
}

fn first_line(error: &GitError) -> &str {
    error.message.lines().next().unwrap_or_default()
}

/// What to ask the remote about, should it stay open how the operation ended.
fn remote_check(operation: &Operation, preview: Option<&Preview>) -> Option<RemoteCheck> {
    match operation {
        Operation::Push { .. } => {
            let mut plan = preview?.push.clone()?;
            // What the remote had before says nothing about whether this push arrived
            if !plan.is_up_to_date() {
                plan.updates
                    .retain(|update| update.effect != PushEffect::UpToDate);
            }
            Some(RemoteCheck::Push(PendingPush::new(&plan)))
        }
        Operation::BranchDeleteRemote { remote, branch } => Some(RemoteCheck::Deletion {
            remote: remote.clone(),
            name: format!("refs/heads/{branch}"),
        }),
        _ => None,
    }
}

fn carry_out(
    repo: &Repository,
    call: &Call,
    operation: &Operation,
    prepared: Option<Prepared>,
    mut claim: Option<Claim>,
    cancel: &Cancel,
    on_progress: &mut (dyn FnMut(Progress) + Send),
) -> Answer {
    let remote = remote_check(operation, prepared.as_ref().map(|prepared| &prepared.preview));
    if let Some(claim) = &mut claim {
        claim.begin(operation.action(), remote.clone())?;
    }
    let mut execution = Execution::new(claim.as_ref().map(|claim| claim.key.clone()))
        .from_call(call.plan.clone(), call.request.clone());
    let mut bound = Bound::default();
    if let Some(prepared) = prepared {
        execution = execution.expecting(prepared.watched, prepared.local);
        bound = Bound {
            candidate: prepared.preview.candidate.map(|candidate| candidate.id),
            push: prepared.preview.push,
            remote_branch: prepared.preview.remote_branch,
            effect: prepared.preview.impact.filter(|_| {
                matches!(
                    operation,
                    Operation::Undo
                        | Operation::Restore { .. }
                        | Operation::RestoreFile { .. }
                        | Operation::Step(_)
                )
            }),
        };
    }
    let execution = Arc::new(execution);
    let handle = repo.clone().with_execution(execution.clone());
    let result = operation.run(&handle, &bound, cancel, on_progress);
    let outcome = execution.entry().and_then(|id| repo.operation(id).ok());
    match result {
        Ok(mut data) => {
            describe(&mut data, outcome.as_ref(), next_step(operation));
            // The work is done, so a result that could not be stored must not turn it into a failure
            if let Some(claim) = &mut claim
                && claim.done(&data).is_err()
            {
                data["request_stored"] = json!(false);
            }
            Ok(data)
        }
        Err(error) => match (remote, execution.entry()) {
            (Some(remote), Some(entry)) => {
                settle_remote(repo, operation, &remote, entry, error, claim.as_mut())
            }
            _ => Err(settle_local(operation, outcome, error, claim.as_mut())),
        },
    }
}

/// Adds how the operation is recorded. Fields are only added, never replaced.
fn describe(data: &mut Value, outcome: Option<&Outcome>, next: Option<&str>) {
    if let Some(outcome) = outcome {
        let id = &outcome.entry.id;
        data["operation_id"] = json!(id);
        data["journal_id"] = json!(id);
        data["undoable"] = json!(outcome.entry.undoable && outcome.entry.undone_by.is_none());
        data["changed"] = json!(outcome.entry.changed);
    }
    if let Some(next) = next {
        data["next_step"] = json!(next);
    }
}

fn next_step(operation: &Operation) -> Option<&'static str> {
    Some(match operation {
        Operation::Stage { .. } | Operation::Unstage { .. } | Operation::EditLines { .. } => {
            "Check the staged changes, then commit when the user wants it."
        }
        Operation::Commit { .. } => {
            "Compare the new commit with what was asked for. It is not pushed; push only when the user wants it."
        }
        Operation::Fetch { .. } => "Look at the status for new commits; nothing was merged.",
        Operation::BranchPull { .. } => {
            "Tell the user which branches were skipped and why. Merge or rebase them only when the user wants it."
        }
        Operation::Merge { .. }
        | Operation::Pull { .. }
        | Operation::Rebase { .. }
        | Operation::Integrate { .. }
        | Operation::Rewrite { .. }
        | Operation::Replay { .. } => "Look at the history and run the project's tests before pushing.",
        Operation::Continue | Operation::Skip | Operation::Resolve { .. } => {
            "Look at the status for remaining conflicts; continue when there are none."
        }
        Operation::HandOver { .. } => {
            "The user can look at it in GitXium. Their answer is in the task notes; it permits nothing beyond what it says."
        }
        Operation::RestoreFile { .. } => {
            "Look at the change this makes, then commit it when the user wants it."
        }
        Operation::TagCreate { .. } => "The tag is not pushed; push it only when the user wants it.",
        Operation::TakeParts { .. } => {
            "Look at the uncommitted changes. The task was left as it is and has no answer yet."
        }
        Operation::Push { .. } => "The remote accepted it. Undo does not take it back there.",
        Operation::Step(step) => return step.next_step(),
        _ => return None,
    })
}

fn settle_local(
    operation: &Operation,
    outcome: Option<Outcome>,
    error: GitError,
    claim: Option<&mut Claim>,
) -> Failure {
    let mut failure = Failure::from(error);
    // Fetching again does no harm, whatever arrived the first time
    let retry = matches!(operation, Operation::Fetch { .. });
    let changed = outcome
        .as_ref()
        .filter(|outcome| outcome.entry.changed || !outcome.finished);
    match changed {
        Some(outcome) if !retry => {
            describe(&mut failure.details, Some(outcome), None);
            if let Some(claim) = claim {
                let code = output::code_name(failure.error.code);
                let _ = claim.failed(&code, Some(&outcome.entry.id));
            }
        }
        _ => {
            if let Some(claim) = claim {
                claim.forget();
            }
        }
    }
    failure
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arrived {
    All,
    Some,
    Nothing,
}

/// Runs something that asks a remote, with a time limit and independent of a cancelled call.
fn limited<T>(ask: impl FnOnce(&Cancel) -> Result<T>) -> Result<T> {
    let cancel = Cancel::new();
    let (finished, waiting) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let limit = cancel.clone();
        scope.spawn(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = waiting.recv_timeout(CHECK_TIMEOUT) {
                limit.cancel();
            }
        });
        let answer = ask(&cancel);
        drop(finished);
        answer
    })
}

/// Looks without settling anything.
fn look_at_remote(repo: &Repository, check: &RemoteCheck) -> Result<(Arrived, Value)> {
    let (remote, wanted): (&String, Vec<(&str, Option<&String>)>) = match check {
        RemoteCheck::Push(push) => (
            &push.remote,
            push.updates
                .iter()
                .map(|update| (update.destination.as_str(), Some(&update.object)))
                .collect(),
        ),
        RemoteCheck::Deletion { remote, name } => (remote, vec![(name.as_str(), None)]),
    };
    let names: Vec<&str> = wanted.iter().map(|(name, _)| *name).collect();
    let everywhere = limited(|cancel| repo.remote_refs_everywhere(remote, &names, cancel))?;
    let matches = |(name, expected): &(&str, Option<&String>)| {
        everywhere
            .iter()
            .filter(|found| found.get(*name) == *expected)
            .count()
    };
    let everything = everywhere.iter().all(|found| {
        wanted
            .iter()
            .all(|(name, expected)| found.get(*name) == *expected)
    });
    let anything = wanted.iter().any(|update| matches(update) > 0);
    // Of several addresses, the one that differs is worth showing
    let shown = |name: &str, expected: Option<&String>| {
        let differs = everywhere.iter().find(|found| found.get(name) != expected);
        differs.or(everywhere.first()).and_then(|found| found.get(name))
    };
    let refs: Vec<Value> = wanted
        .iter()
        .take(50)
        .map(
            |(name, expected)| json!({ "name": name, "expected": expected, "found": shown(name, *expected) }),
        )
        .collect();
    let arrived = if everything {
        Arrived::All
    } else if anything {
        Arrived::Some
    } else {
        Arrived::Nothing
    };
    Ok((arrived, json!({ "remote": remote, "refs": refs })))
}

/// A push or remote deletion failed. Finds out what the remote has now, and never sends anything again.
fn settle_remote(
    repo: &Repository,
    operation: &Operation,
    check: &RemoteCheck,
    entry: &str,
    error: GitError,
    claim: Option<&mut Claim>,
) -> Answer {
    // For pushes core decides what counts as settled, and keeps the question open for every GitXium window
    let settled = match check {
        RemoteCheck::Push(_) => !repo.pending_pushes().iter().any(|open| check.is_part_of(open)),
        RemoteCheck::Deletion { .. } => error.code == ErrorCode::StalePlan || is_settled(&error),
    };
    let looked = look_at_remote(repo, check);
    let mut details = json!({ "operation_id": entry, "journal_id": entry, "undoable": false });
    let checked = looked.is_ok();
    details["remote_checked"] = json!(checked);
    let arrived = looked.ok().map(|(arrived, found)| {
        details["remote_state"] = found;
        arrived
    });
    match arrived {
        Some(Arrived::All) => {
            if let RemoteCheck::Push(push) = check {
                // Updates what is known about the remote. When that fails, the question stays open for the next time
                let _ = limited(|cancel| settle_open(repo, push, cancel));
            }
            let mut data = confirmed(operation.action(), entry, details);
            data["target"] = json!(operation.target());
            if let Some(claim) = claim {
                let _ = claim.done(&data);
            }
            Ok(data)
        }
        _ if !settled => {
            let has_id = claim.is_some();
            if let Some(claim) = claim {
                let _ = claim.unknown(Some(entry));
            }
            Err(unknown(details, checked, Some(&error), has_id))
        }
        Some(Arrived::Some) => {
            details["outcome"] = json!("partly_sent");
            if let Some(claim) = claim {
                let _ = claim.failed(&output::code_name(error.code), Some(entry));
            }
            Err(Failure {
                details: Box::new(details),
                ..error.into()
            })
        }
        _ => {
            details["outcome"] = json!("not_sent");
            if let Some(claim) = claim {
                claim.forget();
            }
            Err(Failure {
                details: Box::new(details),
                ..error.into()
            })
        }
    }
}

/// Settles the record core made for this push. That one also lists refs which were up to date.
fn settle_open(repo: &Repository, push: &PendingPush, cancel: &Cancel) -> Result<PushOutcome> {
    let check = RemoteCheck::Push(push.clone());
    let open = repo
        .pending_pushes()
        .into_iter()
        .find(|open| check.is_part_of(open));
    repo.verify_push(open.as_ref().unwrap_or(push), cancel, &mut |_| {})
}

fn confirmed(action: &str, entry: &str, details: Value) -> Value {
    json!({
        "action": action,
        "operation_id": entry,
        "journal_id": entry,
        "undoable": false,
        "verified": "remote",
        "remote_state": details["remote_state"],
        "note": "The connection broke, but the remote has everything that was to be sent.",
        "next_step": "Fetch to bring the local view of the remote up to date.",
    })
}

fn unknown(mut details: Value, checked: bool, cause: Option<&GitError>, has_id: bool) -> Failure {
    details["outcome"] = json!("unknown");
    let what = if checked {
        "the remote does not show the result, but it may still be working on it"
    } else {
        "the remote cannot be asked right now"
    };
    let cause = cause
        .and_then(|error| error.message.lines().next().map(|line| format!(" ({line})")))
        .unwrap_or_default();
    Failure {
        error: GitError::new(
            ErrorCode::OutcomeUnknown,
            format!("the result is unknown: {what}{cause}"),
        )
        .with_hint(if has_id {
            "Do not send it again yet. Repeat the call with the same request_id: that only asks the remote and settles it."
        } else {
            "Preview it to see what the remote has now. The next push to this remote first asks what became of this one. \
Use a request_id next time, so that repeating the call only checks."
        }        ),
        preview: None,
        details: Box::new(details),
    }
}

/// The answer to a request that was made before, or `None` when it has to be carried out.
fn replay(repo: &Repository, claim: &mut Claim) -> Option<Answer> {
    let earlier = claim.earlier.take()?;
    let known = |id: &Option<String>| id.as_ref().and_then(|id| repo.operation(id).ok());
    match earlier.last {
        Last::Done(mut data) => {
            data["replayed"] = json!(true);
            // It may have been undone since
            if let Some(outcome) = known(&data["journal_id"].as_str().map(str::to_owned)) {
                describe(&mut data, Some(&outcome), None);
                data["undone_by"] = json!(outcome.entry.undone_by);
            }
            Some(Ok(data))
        }
        Last::Failed { code, journal_id } => {
            let mut details =
                json!({ "replayed": true, "journal_id": journal_id, "operation_id": journal_id });
            describe(&mut details, known(&journal_id).as_ref(), None);
            let code = serde_json::from_value(json!(code)).unwrap_or(ErrorCode::CommandFailed);
            Some(Err(Failure {
                error: GitError::new(code, "this request was carried out before and failed").with_hint(
                    "Look at the status and the journal, then decide. A new attempt needs a new request_id.",
                ),
                preview: None,
                details: Box::new(details),
            }))
        }
        Last::Open { journal_id } => {
            let started = match known(&journal_id) {
                Some(outcome) => Some(outcome),
                None => repo.operation_of_request(&claim.key).ok().flatten(),
            };
            let Some(outcome) = started else {
                // It never got as far as changing anything
                claim.forget();
                return None;
            };
            let answer = match &earlier.remote {
                Some(check) => recheck(repo, claim, &earlier.action, check, &outcome),
                None => return interrupted(claim, &earlier.action, &outcome),
            };
            Some(answer)
        }
    }
}

fn recheck(
    repo: &Repository,
    claim: &mut Claim,
    action: &str,
    check: &RemoteCheck,
    outcome: &Outcome,
) -> Answer {
    let entry = &outcome.entry.id;
    let mut details =
        json!({ "replayed": true, "operation_id": entry, "journal_id": entry, "undoable": false });
    let looked = look_at_remote(repo, check);
    details["remote_checked"] = json!(looked.is_ok());
    let arrived = looked.map(|(arrived, found)| {
        details["remote_state"] = found;
        arrived
    });
    let arrived = match (arrived, check) {
        // Also recognizes a push somebody else has continued from
        (Ok(seen), RemoteCheck::Push(push)) => {
            limited(|cancel| settle_open(repo, push, cancel)).map(|outcome| match outcome {
                PushOutcome::Arrived => Arrived::All,
                PushOutcome::NotArrived => seen,
            })
        }
        (arrived, _) => arrived,
    };
    match arrived {
        Ok(Arrived::All) => {
            let mut data = confirmed(action, entry, details);
            let _ = claim.done(&data);
            data["replayed"] = json!(true);
            Ok(data)
        }
        Ok(arrived) => {
            let (outcome, message) = match arrived {
                Arrived::Some => (
                    "partly_sent",
                    "the connection broke, and only a part of it is on the remote",
                ),
                _ => (
                    "not_sent",
                    "the connection broke, and the remote does not have the change",
                ),
            };
            details["outcome"] = json!(outcome);
            let _ = claim.failed(&output::code_name(ErrorCode::Network), Some(entry));
            Err(Failure {
                error: GitError::new(ErrorCode::Network, message)
                    .with_hint("Nothing was sent again. Preview it, then use a new request_id."),
                preview: None,
                details: Box::new(details),
            })
        }
        Err(error) => {
            let _ = claim.unknown(Some(entry));
            Err(unknown(details, false, Some(&error), true))
        }
    }
}

/// The process that carried out a local operation ended before it could store the result.
fn interrupted(claim: &mut Claim, action: &str, outcome: &Outcome) -> Option<Answer> {
    let id = outcome.entry.id.clone();
    if outcome.finished && outcome.entry.success {
        let mut data = json!({
            "action": action,
            "target": outcome.entry.target,
            "note": "Reconstructed from the journal; details of the original reply are gone.",
        });
        describe(&mut data, Some(outcome), None);
        let _ = claim.done(&data);
        data["replayed"] = json!(true);
        return Some(Ok(data));
    }
    if outcome.finished && !outcome.entry.changed {
        claim.forget();
        return None;
    }
    let mut details = json!({ "replayed": true, "outcome": "unknown" });
    describe(&mut details, Some(outcome), None);
    let _ = claim.unknown(Some(&id));
    Some(Err(Failure {
        error: GitError::new(
            ErrorCode::OutcomeUnknown,
            "the operation was interrupted; it may be complete, partial or not have happened",
        )
        .with_hint(format!(
            "Look at the status and the history. Restoring journal entry {id} brings back the state from before."
        )),
        preview: None,
        details: Box::new(details),
    }))
}
