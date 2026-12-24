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
};
use serde_json::{Value, json};

use crate::{
    ops::{Bound, Operation, Preview},
    output,
    plan::{self, Plan, Token},
    policy::Policy,
    requests::{self, Claim, Last, RemoteCheck, RemoteRef},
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
    let mut state = local.clone();
    let mut add = |name: &str, value: String| state.0.insert(name.to_owned(), value);
    // Covers choices made from the state, such as what a commit takes along
    add("operation", digest(format!("{operation:?}")));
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
    let operation = build().map_err(|error| match (&token, error.code) {
        // The plan was made when there was nothing to decide
        (Some(_), ErrorCode::ConfirmationRequired) => GitError::stale("other staged files"),
        _ => error,
    })?;
    operation.validate()?;
    call.policy.check_operation(&operation)?;
    let danger = operation.risk() == Risk::Danger;
    let prepared = if danger || token.is_some() || !call.policy.protected.is_empty() {
        Some(prepare(repo, call, &operation, cancel)?)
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
    }
    carry_out(repo, &operation, prepared, claim, cancel, on_progress)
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

/// Where to look on the remote to find out whether the operation took effect.
fn remote_check(operation: &Operation, preview: Option<&Preview>) -> Option<RemoteCheck> {
    match operation {
        Operation::Push { .. } => {
            let plan = preview?.push.as_ref()?;
            // What the remote had before says nothing about whether this push arrived
            let all = plan.is_up_to_date();
            Some(RemoteCheck {
                remote: plan.remote.clone(),
                refs: plan
                    .updates
                    .iter()
                    .filter(|update| all || update.effect != PushEffect::UpToDate)
                    .map(|update| RemoteRef {
                        name: update.destination.clone(),
                        expected: Some(update.object.clone()),
                    })
                    .collect(),
            })
        }
        Operation::BranchDeleteRemote { remote, branch } => Some(RemoteCheck {
            remote: remote.clone(),
            refs: vec![RemoteRef {
                name: format!("refs/heads/{branch}"),
                expected: None,
            }],
        }),
        _ => None,
    }
}

fn carry_out(
    repo: &Repository,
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
    let mut execution = Execution::new(claim.as_ref().map(|claim| claim.key.clone()));
    let mut bound = Bound::default();
    if let Some(prepared) = prepared {
        execution = execution.expecting(prepared.watched, prepared.local);
        bound = Bound {
            candidate: prepared.preview.candidate.map(|candidate| candidate.id),
            push: prepared.preview.push,
            remote_branch: prepared.preview.remote_branch,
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
        data["changed"] = json!(outcome.changed);
    }
    if let Some(next) = next {
        data["next_step"] = json!(next);
    }
}

fn next_step(operation: &Operation) -> Option<&'static str> {
    Some(match operation {
        Operation::Stage { .. } | Operation::Unstage { .. } => {
            "Check the staged changes, then commit when the user wants it."
        }
        Operation::Commit { .. } => {
            "Compare the new commit with what was asked for. It is not pushed; push only when the user wants it."
        }
        Operation::Fetch { .. } => "Look at the status for new commits; nothing was merged.",
        Operation::Merge { .. } | Operation::Pull { .. } | Operation::Rebase { .. } => {
            "Look at the history and run the project's tests before pushing."
        }
        Operation::Continue | Operation::Skip | Operation::Resolve { .. } => {
            "Look at the status for remaining conflicts; continue when there are none."
        }
        Operation::Push { .. } => "The remote accepted it. Undo does not take it back there.",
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
        .filter(|outcome| outcome.changed || !outcome.finished);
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

/// Asks the remote, with a time limit and independent of a cancelled call.
fn look_at_remote(repo: &Repository, check: &RemoteCheck) -> Result<(Arrived, Value)> {
    let cancel = Cancel::new();
    let names: Vec<&str> = check.refs.iter().map(|part| part.name.as_str()).collect();
    let (finished, waiting) = std::sync::mpsc::channel::<()>();
    let found = std::thread::scope(|scope| {
        let limit = cancel.clone();
        scope.spawn(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = waiting.recv_timeout(CHECK_TIMEOUT) {
                limit.cancel();
            }
        });
        let found = repo.remote_refs(&check.remote, &names, &cancel);
        drop(finished);
        found
    })?;
    let arrived = check
        .refs
        .iter()
        .filter(|part| found.get(&part.name) == part.expected.as_ref())
        .count();
    let refs: Vec<Value> = check
        .refs
        .iter()
        .take(50)
        .map(|part| json!({ "name": part.name, "expected": part.expected, "found": found.get(&part.name) }))
        .collect();
    let arrived = if arrived == check.refs.len() {
        Arrived::All
    } else if arrived > 0 {
        Arrived::Some
    } else {
        Arrived::Nothing
    };
    Ok((arrived, json!({ "remote": check.remote, "refs": refs })))
}

/// Git reported a refusal by the other side, so the connection worked to the end.
fn refused(error: &GitError) -> bool {
    matches!(error.code, ErrorCode::StalePlan)
        || error.message.contains("[rejected]")
        || error.message.contains("[remote rejected]")
}

/// Signs that the connection broke while something was under way.
fn broke_off(error: &GitError) -> bool {
    if error.code == ErrorCode::AuthFailed {
        return false;
    }
    let text = error.message.to_ascii_lowercase();
    matches!(
        error.code,
        ErrorCode::Network | ErrorCode::Cancelled | ErrorCode::Io
    ) || [
        "hung up",
        "early eof",
        "unexpected disconnect",
        "rpc failed",
        "connection",
        "broken pipe",
        "timed out",
        "timeout",
        "signal",
        "fatal:",
    ]
    .iter()
    .any(|sign| text.contains(sign))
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
    let looked = look_at_remote(repo, check);
    let mut details = json!({ "operation_id": entry, "journal_id": entry, "undoable": false });
    let checked = looked.is_ok();
    let arrived = looked.map(|(arrived, found)| {
        details["remote_state"] = found;
        arrived
    });
    details["remote_checked"] = json!(checked);
    match arrived {
        Ok(Arrived::All) => {
            let mut data = confirmed(operation.action(), entry, details);
            data["target"] = json!(operation.target());
            if let Some(claim) = claim {
                let _ = claim.done(&data);
            }
            return Ok(data);
        }
        Ok(Arrived::Some) => {
            details["outcome"] = json!("partly_sent");
            if let Some(claim) = claim {
                let _ = claim.failed(&output::code_name(error.code), Some(entry));
            }
            return Err(Failure {
                details: Box::new(details),
                ..error.into()
            });
        }
        // A single refused ref certainly did not move, even when nobody can be asked any more
        Ok(Arrived::Nothing) if refused(&error) || !broke_off(&error) => {}
        Err(_) if refused(&error) && check.refs.len() == 1 => {}
        _ => {
            let has_id = claim.is_some();
            if let Some(claim) = claim {
                let _ = claim.unknown(Some(entry));
            }
            return Err(unknown(details, checked, Some(&error), has_id));
        }
    }
    details["outcome"] = json!("not_sent");
    if let Some(claim) = claim {
        claim.forget();
    }
    Err(Failure {
        details: Box::new(details),
        ..error.into()
    })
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
            ErrorCode::ResultUnknown,
            format!("the result is unknown: {what}{cause}"),
        )
        .with_hint(if has_id {
            "Do not send it again yet. Repeating the call with the same request_id only checks the remote. \
Once the remote clearly lacks the change, preview it again and use a new request_id."
        } else {
            // Without an ID a repeated call is a new one
            "Do not repeat the call yet, that would send it again. Preview it: the preview asks the remote what it has. \
Use a request_id next time, so that a repeated call only checks."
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
    let checked = looked.is_ok();
    details["remote_checked"] = json!(checked);
    if let Ok((arrived, found)) = looked {
        details["remote_state"] = found;
        if arrived == Arrived::All {
            let mut data = confirmed(action, entry, details);
            let _ = claim.done(&data);
            data["replayed"] = json!(true);
            return Ok(data);
        }
    }
    let _ = claim.unknown(Some(entry));
    Err(unknown(details, checked, None, true))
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
    if outcome.finished && !outcome.changed {
        claim.forget();
        return None;
    }
    let mut details = json!({ "replayed": true, "outcome": "unknown" });
    describe(&mut details, Some(outcome), None);
    let _ = claim.unknown(Some(&id));
    Some(Err(Failure {
        error: GitError::new(
            ErrorCode::ResultUnknown,
            "the operation was interrupted; it may be complete, partial or not have happened",
        )
        .with_hint(format!(
            "Look at the status and the history. Restoring journal entry {id} brings back the state from before."
        )),
        preview: None,
        details: Box::new(details),
    }))
}
