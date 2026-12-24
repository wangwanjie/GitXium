//! Seam to the AI provider in core, so the views do not depend on how it is configured.

use gitxium_core::{
    Repository, Result,
    ai::{self, AiSettings, Assistant, Provider, SystemKeyStore},
    runner::Cancel,
};
use gitxium_i18n::{current_language, t};

/// Writes a commit message for the staged changes in the interface language. Blocks; run in the background.
pub fn draft_message(settings: &AiSettings, repo: &Repository, cancel: &Cancel) -> Result<String> {
    Assistant::new(settings, &SystemKeyStore).commit_message(repo, current_language().code(), cancel)
}

/// Stores a key in the system keychain; it never reaches the settings file.
pub fn store_key(settings: &AiSettings, key: &str) -> Result<()> {
    ai::set_api_key(settings, &SystemKeyStore, key)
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
