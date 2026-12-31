//! What this version and this session offer, so that an agent does not have to find out by failing.

use std::path::Path;

use gitxium_core::Repository;
use rmcp::model::ProtocolVersion;
use serde_json::{Value, json};

use crate::{page::LIST_LIMIT, plan, policy::Policy, query, requests};

/// Grows with every addition to the JSON interface. Fields and codes are only added.
const INTERFACE: u32 = 6;

fn base(ttl: u64) -> Value {
    json!({
        "server": { "name": "gitxium", "version": env!("CARGO_PKG_VERSION") },
        "interface_version": INTERFACE,
        "mcp_protocol_versions": ProtocolVersion::KNOWN_VERSIONS,
        "features": {
            "dry_run": true,
            "plans": true,
            "request_ids": true,
            "resumable_reads": true,
            "undo": true,
            "task_notes": true,
            "blocks_and_lines": true,
            "compare_versions": true,
            "missing_commits": true,
            "rewrite_commits": true,
            "projects": true,
            "recap": true,
            "hosting": true,
            "secret_check": ["commit"],
        },
        "limits": {
            "list_items": LIST_LIMIT,
            "diff_lines": query::PAGE_LINES,
            "diff_lines_max": query::PAGE_LINES_MAX,
            "diff_bytes": query::PAGE_BYTES,
            "plan_seconds": ttl,
            "stored_requests": requests::KEPT,
        },
    })
}

fn worktree(repo: &Repository) -> Value {
    json!({
        "name": repo.name(),
        "root": repo.root(),
        "git_dir": repo.git_dir(),
        "is_linked": repo.git_dir() != repo.common_dir(),
    })
}

pub fn command_line(directory: &Path) -> Value {
    let mut data = base(plan::TTL);
    data["current_worktree"] = Repository::open(directory).map_or(Value::Null, |repo| worktree(&repo));
    data["approval"] = json!({ "how": "--yes", "proves_consent": false });
    data
}

/// `repo` is absent when the server has no repository of its own.
pub fn session(
    policy: &Policy,
    ttl: u64,
    allowed: &[std::path::PathBuf],
    repo: Option<&Repository>,
    can_ask: bool,
) -> Value {
    let mut data = base(ttl);
    data["policy"] = policy.describe();
    data["allowed_folders"] = json!(allowed);
    data["current_worktree"] = repo.map_or(Value::Null, |repo| {
        let mut place = worktree(repo);
        place["read_only"] = json!(policy.is_read_only(repo));
        place
    });
    // `confirm` is the word of the agent; only the channel through the client reaches a person
    data["approval"] = json!({
        "how": if policy.strict { "client_elicitation" } else { "confirm" },
        "proves_consent": policy.strict && can_ask,
        "client_can_ask": can_ask,
        "needed_for": ["push", "remote.branch.delete", "worktree.remove with force", "branch.delete of commits no other branch has", "rebase.interactive of published commits"],
    });
    data
}
