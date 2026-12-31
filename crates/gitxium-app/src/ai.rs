//! Seam to the AI provider in core, so the views do not depend on how it is configured.

#[cfg(not(test))]
use gitxium_core::ai::SystemKeyStore;
use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    ai::{self, AiSettings, Assistant, DraftInput, Provider, Question},
    model::{ConflictFile, DiffSource},
    runner::Cancel,
};
use gitxium_i18n::{current_language, t};

use crate::format;

#[cfg(not(test))]
static KEYS: SystemKeyStore = SystemKeyStore;
#[cfg(test)]
static KEYS: NoKeys = NoKeys;

/// Tests must not touch the keychain of whoever runs them.
#[cfg(test)]
struct NoKeys;

#[cfg(test)]
impl ai::KeyStore for NoKeys {
    fn get(&self, _: &str) -> Result<Option<String>> {
        Ok(None)
    }

    fn set(&self, _: &str, _: &str) -> Result<()> {
        Ok(())
    }

    fn delete(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

/// Collects what is sent for a commit message, without sending it. Blocks; run in the background.
pub fn draft_input(settings: &AiSettings, repo: &Repository) -> Result<DraftInput> {
    Assistant::new(settings, &KEYS).draft_input(repo)
}

/// Writes a commit message in the interface language. Blocks; run in the background.
pub fn draft_message(settings: &AiSettings, input: &DraftInput, cancel: &Cancel) -> Result<String> {
    Assistant::new(settings, &KEYS).commit_message(input, current_language().code(), cancel)
}

/// Collects what explaining changes would send, without sending it. Blocks; run in the background.
pub fn changes_question(
    settings: &AiSettings,
    repo: &Repository,
    source: &DiffSource,
    paths: &[String],
) -> Result<Question> {
    Assistant::new(settings, &KEYS).changes_question(repo, source, paths)
}

pub fn error_question(settings: &AiSettings, error: &GitError) -> Result<Question> {
    Assistant::new(settings, &KEYS).error_question(error)
}

pub fn conflict_question(settings: &AiSettings, file: &ConflictFile) -> Result<Question> {
    Assistant::new(settings, &KEYS).conflict_question(file)
}

/// What a summary of a recap would send.
pub fn recap_question(settings: &AiSettings, repositories: Vec<String>, report: &str) -> Result<Question> {
    Assistant::new(settings, &KEYS).recap_question(repositories, report)
}

/// Sends exactly the question that was shown. Blocks; run in the background.
pub fn explain(settings: &AiSettings, question: &Question, cancel: &Cancel) -> Result<String> {
    Assistant::new(settings, &KEYS).ask(question, current_language().code(), cancel)
}

/// Stores a key in the system keychain; it never reaches the settings file.
pub fn store_key(settings: &AiSettings, key: &str) -> Result<()> {
    ai::set_api_key(settings, &KEYS, key)
}

/// What went wrong while a model was asked. A program that fails is not Git here, as it is everywhere else.
pub fn error_title(error: &GitError) -> String {
    match error.code {
        ErrorCode::CommandFailed => t!("app.ai.failed"),
        _ => format::error_title(error),
    }
}

pub fn error_hint(error: &GitError) -> Option<String> {
    (error.code == ErrorCode::CommandFailed).then(|| t!("app.ai.failed_hint"))
}

pub fn is_ready(settings: &AiSettings) -> bool {
    settings.enabled && settings.provider.is_some()
}

pub fn provider_name(provider: Provider) -> String {
    match provider {
        Provider::ClaudeCode => t!("app.ai.claude"),
        Provider::Codex => t!("app.ai.codex"),
        Provider::Anthropic => t!("app.ai.anthropic"),
        Provider::OpenAiCompatible => t!("app.ai.openai"),
    }
}
