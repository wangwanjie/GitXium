//! Asks the person in front of the client to approve one dangerous operation.
//!
//! The question goes through MCP elicitation, which the client shows and answers. Nothing in a tool's arguments can
//! answer it, so an agent cannot approve its own work as long as the client keeps the two apart. An approval counts
//! once, for exactly the plan that was shown.

use std::{
    collections::HashMap,
    fmt::Write as _,
    hash::{BuildHasher, Hasher, RandomState},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use gitxium_core::{
    ErrorCode, GitError, Result,
    fingerprint::{Fingerprint, digest},
    handover::plain,
    hosting::WritePreview,
};
use rmcp::{
    RoleServer,
    model::{
        ElicitRequest, ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationSchema, InputRequest,
        InputRequiredResult, InputResponses, ProtocolVersion,
    },
    service::RequestContext,
};

use crate::{
    hosting,
    ops::{Operation, Preview},
    plan::{Plan, now},
};

const ANSWER: &str = "approve";
const LIST: usize = 10;
/// Characters of a text to publish that are shown.
const CONTENT: usize = 4_000;

/// A question the client answers by repeating the call, as protocol 2026-07-28 and later do it.
#[derive(Debug, Clone)]
struct Asked {
    plan: String,
    expires: u64,
}

/// Questions without an answer yet, by a key that is only known to the client.
#[derive(Debug, Default)]
pub struct Pending(Mutex<HashMap<String, Asked>>);

/// What came along with a repeated call, outside of the tool's arguments.
#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub responses: Option<InputResponses>,
    pub state: Option<String>,
}

/// Asks through one call of a tool.
pub struct Channel {
    pub context: RequestContext<RoleServer>,
    pub runtime: tokio::runtime::Handle,
    pub pending: Arc<Pending>,
    pub reply: Mutex<Reply>,
    /// Set when the call has to end with a question instead of a result.
    pub question: Mutex<Option<InputRequiredResult>>,
}

pub fn can_ask(context: &RequestContext<RoleServer>) -> bool {
    context
        .client_capabilities()
        .and_then(|capabilities| capabilities.elicitation)
        .is_some_and(|elicitation| elicitation.supports_form())
}

fn denied(message: &str, hint: &str) -> GitError {
    GitError::new(ErrorCode::NotPermitted, message).with_hint(hint)
}

/// The same operation on the same state, whenever it was previewed.
fn identity(operation: &Operation, state: &Fingerprint) -> String {
    digest(format!("{operation:?} {:?}", state.0))
}

/// Hard to guess, because the standard library seeds every hasher from the operating system.
fn secret() -> String {
    let number = || RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", number(), number())
}

/// Text from the repository goes on one line and cannot pose as part of the question.
fn quoted(text: &str) -> String {
    let clean: String = text
        .chars()
        .map(|letter| if letter.is_control() { ' ' } else { letter })
        .take(100)
        .collect();
    format!("{clean:?}")
}

fn question(preview: &Preview, plan: &Plan) -> String {
    let mut text = format!(
        "An agent asks to run {}: {}\nRepository: {}\n",
        preview.action,
        quoted(&preview.summary),
        quoted(&plan.repository.worktree)
    );
    if let Some(push) = &preview.push {
        for url in push.urls.iter().take(LIST) {
            let _ = writeln!(text, "To: {}", quoted(url));
        }
    }
    for target in plan.targets.iter().take(LIST) {
        let _ = writeln!(text, "Changes: {}", quoted(target));
    }
    if plan.targets.len() > LIST {
        let _ = writeln!(text, "… and {} more", plan.targets.len() - LIST);
    }
    for commit in preview.commits.iter().take(LIST) {
        let _ = writeln!(text, "Commit: {}", quoted(&commit.subject));
    }
    let total = preview
        .push
        .as_ref()
        .map_or(preview.commits.len(), |push| push.commit_count);
    if total > LIST {
        let _ = writeln!(text, "… {total} commits in total");
    }
    // A rewrite: what replaces these commits, and what is lost
    for commit in preview.resulting_commits.iter().take(LIST) {
        let subject = commit.message.lines().next().unwrap_or_default();
        let _ = writeln!(text, "Becomes: {}", quoted(subject));
    }
    if preview.resulting_commits.len() > LIST {
        let _ = writeln!(text, "… {} new commits in total", preview.resulting_commits.len());
    }
    if !preview.resulting_commits.is_empty() || preview.action == "rebase.interactive" {
        for note in preview.notes.iter().take(LIST) {
            let _ = writeln!(text, "Note: {}", quoted(note));
        }
    }
    if preview.push.as_ref().is_some_and(|push| push.force) {
        text.push_str("Force push: commits on the remote can be replaced.\n");
    }
    for limit in &plan.undo.limits {
        let _ = writeln!(text, "Undo: {limit}");
    }
    text
}

/// Everything about a change on a platform. The text is shown as it would be published, because that is what the
/// person agrees to; marks in front of its lines keep it apart from the question.
pub fn publishing_question(preview: &WritePreview) -> String {
    let mut text = format!(
        "An agent asks to run {} on {}\nProject: {}\nAs: {}\nOn: {}\n",
        preview.action,
        quoted(&preview.host),
        quoted(&preview.project),
        quoted(&preview.login),
        quoted(&preview.target)
    );
    if let Some(verdict) = preview.verdict {
        let _ = writeln!(text, "Verdict: {verdict:?}");
    }
    let content = plain(&preview.content);
    for line in content.chars().take(CONTENT).collect::<String>().lines() {
        let _ = writeln!(text, "| {line}");
    }
    let length = content.chars().count();
    if length > CONTENT {
        let _ = writeln!(text, "… {length} characters in total");
    }
    for comment in preview.lines.iter().take(LIST) {
        let _ = writeln!(
            text,
            "Comment on {}:{}: {}",
            quoted(&comment.path),
            comment.line,
            quoted(&comment.body)
        );
    }
    if preview.lines.len() > LIST {
        let _ = writeln!(text, "… {} comments in total", preview.lines.len());
    }
    for caution in &preview.cautions {
        let _ = writeln!(text, "Note: {}", quoted(&hosting::caution_text(caution)));
    }
    text
}

fn request(message: String) -> Result<ElicitRequestParams> {
    let requested_schema = ElicitationSchema::builder()
        .required_bool(ANSWER)
        .build()
        .map_err(|error| GitError::new(ErrorCode::CommandFailed, error.to_string()))?;
    Ok(ElicitRequestParams::FormElicitationParams {
        meta: None,
        message,
        requested_schema,
    })
}

fn judge(answer: &ElicitResult) -> Result<()> {
    let yes = answer
        .content
        .as_ref()
        .is_some_and(|content| content[ANSWER] == true);
    if answer.action == ElicitationAction::Accept && yes {
        return Ok(());
    }
    Err(denied(
        "the person who was asked did not approve this",
        "Do not ask again for the same thing. Find out what the user wants instead.",
    ))
}

impl Pending {
    fn add(&self, plan: String, expires: u64) -> String {
        let key = secret();
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.retain(|_, asked| asked.expires > now());
        waiting.insert(key.clone(), Asked { plan, expires });
        key
    }

    fn take(&self, key: &str) -> Option<Asked> {
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.remove(key).filter(|asked| asked.expires > now())
    }
}

impl Channel {
    /// Returns only when a person approved exactly this plan.
    pub fn approve(&self, operation: &Operation, preview: &Preview, plan: &Plan) -> Result<()> {
        self.ask(
            identity(operation, &plan.state),
            question(preview, plan),
            plan.expires_in_seconds,
        )
    }

    /// Returns only when a person agreed to `question`. `identity` stands for exactly what it describes.
    pub fn ask(&self, identity: String, question: String, seconds: u64) -> Result<()> {
        if !can_ask(&self.context) {
            return Err(denied(
                "this needs the approval of a person, and the client offers no way to ask one",
                "Ask the user to do it in GitXium or on the command line. `confirm` does not replace an approval.",
            ));
        }
        let newer = self
            .context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28);
        if newer {
            return self.answered(identity, question, seconds);
        }
        let ask = self
            .context
            .peer
            .create_elicitation_with_timeout(request(question)?, Some(Duration::from_secs(seconds)));
        let stopped = self.context.ct.cancelled();
        let answer = self.runtime.block_on(async {
            tokio::select! {
                answer = ask => Some(answer),
                () = stopped => None,
            }
        });
        match answer {
            Some(Ok(answer)) => judge(&answer),
            Some(Err(error)) => Err(denied(
                &format!("nobody could be asked for approval: {error}"),
                "Nothing was changed. Ask the user to do it in GitXium or on the command line.",
            )),
            None => Err(GitError::new(
                ErrorCode::Cancelled,
                "cancelled while waiting for approval",
            )),
        }
    }

    /// Newer clients get the question as a result and repeat the call with the answer.
    fn answered(&self, identity: String, question: String, seconds: u64) -> Result<()> {
        let reply = std::mem::take(&mut *self.reply.lock().unwrap_or_else(PoisonError::into_inner));
        if let (Some(mut responses), Some(key)) = (reply.responses, reply.state) {
            let Some(asked) = self.pending.take(&key) else {
                return Err(denied(
                    "this approval is unknown, used or expired",
                    "Make the call again to ask once more.",
                ));
            };
            if asked.plan != identity {
                return Err(GitError::stale("what was shown to the person who approved"));
            }
            let answer = responses
                .remove(ANSWER)
                .and_then(|answer| serde_json::from_value::<ElicitResult>(answer).ok());
            return match answer {
                Some(answer) => judge(&answer),
                None => Err(denied("the approval has no answer", "Make the call again.")),
            };
        }
        let key = self.pending.add(identity, now() + seconds);
        let ask = InputRequest::Elicitation(ElicitRequest::new(request(question)?));
        let requests = [(ANSWER.to_owned(), ask)].into_iter().collect();
        *self.question.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(InputRequiredResult::new(Some(requests), Some(key)));
        Err(denied("waiting for approval", "The client asks the user."))
    }
}
