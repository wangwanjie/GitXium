//! Speaks the real protocol to `gitxium mcp` over stdio.

mod branch_sync_mcp;
mod common;
mod edits;
mod fixes_mcp;
mod handover;
mod hosting_mcp;
mod lookup_mcp;
mod places_mcp;
mod plans;
mod projects_mcp;
mod reads;
mod recap_mcp;
mod refs_mcp;

use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Stdio},
};

use common::{command, fake_key};
use gitxium_core::testing::TestRepo;
use serde_json::{Value, json};

struct Client {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    next_id: u64,
    instructions: String,
    /// How the person at the client answers questions, and what they were shown.
    answer: Value,
    asked: Vec<String>,
}

impl Client {
    fn start(dir: &Path, args: &[&str]) -> Self {
        Self::start_with(dir, args, json!({}))
    }

    fn start_with(dir: &Path, args: &[&str], capabilities: Value) -> Self {
        Self::spawn(dir, args).greet(capabilities)
    }

    fn greet(self, capabilities: Value) -> Self {
        let mut client = self;
        let hello = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": capabilities,
                "clientInfo": { "name": "test", "version": "1" }
            }),
        );
        assert_eq!(hello["serverInfo"]["name"], "gitxium");
        client.instructions = hello["instructions"].as_str().unwrap_or_default().to_owned();
        client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        client
    }

    fn spawn(dir: &Path, args: &[&str]) -> Self {
        Self::spawn_in(command(dir), args)
    }

    fn spawn_in(mut command: std::process::Command, args: &[&str]) -> Self {
        let mut child = command
            .arg("mcp")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start server");
        let input = child.stdin.take().expect("stdin");
        let output = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            input,
            output,
            next_id: 0,
            instructions: String::new(),
            answer: Value::Null,
            asked: vec![],
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.input, "{message}").expect("write request");
        self.input.flush().expect("flush");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            assert_ne!(
                self.output.read_line(&mut line).expect("read reply"),
                0,
                "server closed"
            );
            let message: Value = serde_json::from_str(&line).expect("stdout carries only JSON-RPC");
            if message["method"] == "elicitation/create" {
                let text = message["params"]["message"].as_str().expect("question");
                self.asked.push(text.to_owned());
                let reply = json!({ "jsonrpc": "2.0", "id": message["id"], "result": self.answer });
                self.send(&reply);
                continue;
            }
            if message["id"] == id {
                assert!(message.get("error").is_none(), "{method}: {message}");
                return message["result"].clone();
            }
        }
    }

    /// Returns whether the tool failed, and its structured content.
    fn call(&mut self, name: &str, arguments: Value) -> (bool, Value) {
        let result = self.request("tools/call", json!({ "name": name, "arguments": arguments }));
        (
            result["isError"].as_bool().unwrap_or(false),
            result["structuredContent"].clone(),
        )
    }

    fn ok(&mut self, name: &str, arguments: Value) -> Value {
        let (failed, content) = self.call(name, arguments.clone());
        assert!(!failed, "{name} {arguments}: {content}");
        content["data"].clone()
    }

    fn fails(&mut self, name: &str, arguments: Value, code: &str) -> Value {
        let (failed, content) = self.call(name, arguments.clone());
        assert!(failed, "{name} {arguments}: {content}");
        assert_eq!(content["error"]["code"], code, "{name} {arguments}: {content}");
        content["error"].clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn seeded() -> TestRepo {
    let t = TestRepo::new();
    t.commit("a.txt", "one\ntwo\nthree\n", "first");
    t
}

#[test]
fn lists_annotated_tools_and_warns_about_untrusted_data() {
    let t = seeded();
    let mut client = Client::start(t.path(), &[]);
    assert!(client.instructions.contains("untrusted"));
    let tools = client.request("tools/list", json!({}));
    let tools = tools["tools"].as_array().unwrap();
    let mut names: Vec<&str> = tools.iter().filter_map(|tool| tool["name"].as_str()).collect();
    names.sort_unstable();
    let mut expected = [
        "get_capabilities",
        "repo_status",
        "get_history",
        "show_commit",
        "get_diff",
        "blame_file",
        "list_refs",
        "get_conflict",
        "get_journal",
        "stage_files",
        "commit_changes",
        "discard_changes",
        "save_checkpoint",
        "hand_over_task",
        "get_task_notes",
        "manage_branches",
        "sync_remote",
        "integrate_changes",
        "resolve_conflict",
        "stash_changes",
        "manage_worktrees",
        "undo_operation",
        "get_blocks",
        "compare_versions",
        "get_rewrite_plan",
        "stage_blocks",
        "restore_file",
        "replay_commits",
        "create_tag",
        "rewrite_commits",
        "take_from_branch",
        "list_projects",
        "manage_projects",
        "manage_groups",
        "scan_folder",
        "get_work_recap",
        "get_release_notes",
        "clone_repository",
        "create_repository",
        "update_projects",
        "list_worktrees",
        "list_submodules",
        "manage_submodules",
        "get_lfs",
        "manage_lfs",
        "get_storage",
        "manage_storage",
        "list_local_files",
        "manage_local_files",
        "get_flow",
        "manage_flow",
        "get_bisect",
        "manage_bisect",
        "list_custom_actions",
        "search_commits",
        "get_line_history",
        "find_containing_refs",
        "get_reflog",
        "get_missing_commits",
        "list_merged_branches",
        "check_changes",
        "get_annotations",
        "compare_files",
        "get_web_address",
        "read_file_version",
        "list_files",
        "archive_version",
        "list_pull_requests",
        "get_pull_request",
        "list_issues",
        "get_issue",
        "manage_pull_request",
        "manage_issue",
        "manage_remotes",
        "delete_tags",
        "reset_branch",
        "get_split_plan",
        "split_commit",
        "amend_earlier_commit",
        "move_commits",
        "correct_author",
        "remove_file_from_commits",
        "list_unpushed_files",
        "get_stash",
        "ignore_files",
        "list_ignored",
        "export_patch",
        "apply_patch",
        "export_file",
        "get_identity",
        "set_identity",
        "list_lost_commits",
        "rescue_commit",
        "get_snapshot_storage",
        "clean_snapshots",
    ];
    expected.sort_unstable();
    assert_eq!(names, expected);
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        let read_only = tool["annotations"]["readOnlyHint"].as_bool().expect(name);
        if !read_only {
            assert!(tool["annotations"]["destructiveHint"].is_boolean(), "{name}");
        }
        assert!(
            tool["description"].as_str().is_some_and(|text| text.len() > 40),
            "{name}"
        );
        assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
    }
}

#[test]
fn reads_stages_and_commits_as_an_agent() {
    let t = seeded();
    t.write("a.txt", "one\nTWO\nthree\n");
    let mut client = Client::start(t.path(), &[]);
    let status = client.ok("repo_status", json!({}));
    assert_eq!(status["branch"], "main");
    assert_eq!(status["unstaged"]["total"], 1);
    let diff = client.ok("get_diff", json!({}));
    assert!(diff["files"][0]["patch"].as_str().unwrap().contains("+TWO"));
    assert_eq!(diff["next_cursor"], Value::Null);

    let preview = client.ok(
        "commit_changes",
        json!({ "message": "second", "paths": ["a.txt"], "dry_run": true }),
    );
    assert_eq!(preview["would_stage_first"][0]["path"], "a.txt");
    assert_eq!(t.git(&["diff", "--cached", "--name-only"]), "");
    let done = client.ok(
        "commit_changes",
        json!({ "message": "second", "paths": ["a.txt"] }),
    );
    assert!(done["commit"].is_string());

    let history = client.ok("get_history", json!({ "limit": 1 }));
    assert_eq!(history["commits"][0]["subject"], "second");
    assert_eq!(history["has_more"], true);
    assert_eq!(
        client.ok("show_commit", json!({ "revision": "HEAD" }))["subject"],
        "second"
    );
    let blame = client.ok(
        "blame_file",
        json!({ "path": "a.txt", "start_line": 2, "end_line": 2 }),
    );
    assert_eq!(blame["lines"][0]["text"], "TWO");
    assert_eq!(client.ok("list_refs", json!({}))["refs"]["total"], 1);
    let journal = client.ok("get_journal", json!({}));
    assert_eq!(journal["entries"][0]["actor"], "agent");
    client.ok("undo_operation", json!({ "action": "undo" }));
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "first");
}

#[test]
fn a_commit_never_takes_or_drops_other_staged_files_silently() {
    let t = seeded();
    t.write("human.txt", "staged by a person\n");
    t.git(&["add", "human.txt"]);
    t.write("human.txt", "edited again\n");
    t.write("agent.txt", "agent\n");
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "message": "Agent work", "paths": ["agent.txt"] });
    for dry_run in [true, false] {
        let mut call = call.clone();
        call["dry_run"] = json!(dry_run);
        let error = client.fails("commit_changes", call, "confirmation_required");
        assert!(
            error["message"].as_str().unwrap().contains("human.txt"),
            "{error}"
        );
    }
    assert_eq!(t.git(&["log", "--format=%s"]), "first");

    let mut only = call.clone();
    only["only_paths"] = json!(true);
    let mut dry = only.clone();
    dry["dry_run"] = json!(true);
    let preview = &client.ok("commit_changes", dry)["preview"];
    assert_eq!(preview["files"][0]["path"], "agent.txt");
    assert_eq!(preview["candidate"]["left_out"][0]["path"], "human.txt");
    let done = client.ok("commit_changes", only);
    assert_eq!(done["left_staged"][0]["path"], "human.txt");
    assert_eq!(t.git(&["show", "--format=", "--name-only", "HEAD"]), "agent.txt");
    assert_eq!(t.git(&["show", ":human.txt"]), "staged by a person");
    assert_eq!(t.read("human.txt"), "edited again\n");
    client.fails(
        "commit_changes",
        json!({ "message": "x", "paths": ["typo.txt"], "only_paths": true }),
        "not_found",
    );
}

#[test]
fn a_dry_run_checks_the_content_that_would_be_committed() {
    let t = seeded();
    t.write("config.txt", format!("key = {}\n", fake_key()));
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "message": "leak", "paths": ["config.txt"], "dry_run": true });
    let preview = &client.ok("commit_changes", call)["preview"];
    assert_eq!(preview["findings"][0]["kind"], "secret");
    assert_eq!(t.git(&["diff", "--cached", "--name-only"]), "");
}

#[test]
fn large_diffs_are_paged_within_bounds() {
    let t = seeded();
    let big: String = (0..900).map(|line| format!("line {line}\n")).collect();
    t.write("big.txt", &big);
    t.write("minified.js", "x".repeat(200_000));
    let mut client = Client::start(t.path(), &[]);
    let mut cursor = Value::Null;
    let mut seen = 0;
    let mut pages = 0;
    loop {
        let page = client.ok("get_diff", json!({ "cursor": cursor, "max_lines": 300 }));
        assert!(page.to_string().len() < 60_000, "page too large");
        for file in page["files"].as_array().unwrap() {
            let patch = file["patch"].as_str().unwrap();
            assert!(patch.lines().count() <= 300);
            seen += patch.lines().filter(|line| line.starts_with("+line ")).count();
        }
        pages += 1;
        cursor = page["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
        assert!(pages < 20, "cursor does not advance");
    }
    assert_eq!(seen, 900);
    assert!(pages >= 3);
    client.fails("get_diff", json!({ "cursor": "junk" }), "invalid_argument");
}

#[test]
fn refuses_to_commit_secrets() {
    let t = seeded();
    t.write("config.txt", format!("key = {}\n", fake_key()));
    let mut client = Client::start(t.path(), &[]);
    let error = client.fails(
        "commit_changes",
        json!({ "message": "leak", "paths": ["config.txt"] }),
        "secret_detected",
    );
    assert!(!error.to_string().contains(&fake_key()));
    assert_eq!(t.git(&["log", "--format=%s"]), "first");
}

#[test]
fn dangerous_operations_need_confirmation() {
    let t = seeded();
    t.add_origin();
    t.commit("a.txt", "4\n", "second");
    let mut client = Client::start(t.path(), &[]);
    let error = client.fails(
        "sync_remote",
        json!({ "action": "push" }),
        "confirmation_required",
    );
    assert_eq!(error["preview"]["commits"][0]["subject"], "second");
    assert_eq!(t.git(&["rev-list", "--count", "origin/main..main"]), "1");
    client.ok("sync_remote", json!({ "action": "push", "confirm": true }));
    assert_eq!(t.git(&["rev-list", "--count", "origin/main..main"]), "0");
    client.ok("sync_remote", json!({ "action": "fetch" }));
    client.ok("sync_remote", json!({ "action": "pull" }));
}

#[test]
fn branches_stashes_checkpoints_worktrees_and_discards() {
    let t = seeded();
    let parent = t.path().parent().unwrap().to_str().unwrap().to_owned();
    let mut client = Client::start(t.path(), &["--allow-dir", &parent]);
    client.ok("manage_branches", json!({ "action": "create", "name": "topic" }));
    client.ok("manage_branches", json!({ "action": "switch", "name": "topic" }));
    client.ok("manage_branches", json!({ "action": "switch", "name": "main" }));
    client.ok(
        "manage_branches",
        json!({ "action": "rename", "name": "topic", "new_name": "feature" }),
    );
    client.ok(
        "manage_branches",
        json!({ "action": "delete", "name": "feature" }),
    );
    client.fails(
        "manage_branches",
        json!({ "action": "rename", "name": "main" }),
        "invalid_argument",
    );

    t.write("a.txt", "wip\n");
    let checkpoint = client.ok("save_checkpoint", json!({ "name": "wip" }));
    client.ok("stash_changes", json!({ "action": "push" }));
    client.ok("stash_changes", json!({ "action": "pop" }));
    client.ok("stage_files", json!({ "paths": ["a.txt"] }));
    client.ok("stage_files", json!({ "all": true, "unstage": true }));
    client.fails("stage_files", json!({}), "invalid_argument");
    client.fails("discard_changes", json!({}), "invalid_argument");
    client.ok("discard_changes", json!({ "all": true }));
    assert_eq!(t.read("a.txt"), "one\ntwo\nthree\n");
    client.ok(
        "undo_operation",
        json!({ "action": "restore", "id": checkpoint["entry"]["id"] }),
    );
    assert_eq!(t.read("a.txt"), "wip\n");

    let tree = t.sibling("agent tree");
    let tree = tree.to_str().unwrap();
    client.ok(
        "manage_worktrees",
        json!({ "action": "add", "path": tree, "branch": "agent", "create_branch": true }),
    );
    let status = client.ok("repo_status", json!({ "repository": tree }));
    assert_eq!(status["branch"], "agent");
    client.ok("manage_worktrees", json!({ "action": "remove", "path": tree }));
}

#[test]
fn merge_conflicts_can_be_resolved() {
    let t = seeded();
    t.git(&["switch", "-q", "-c", "other"]);
    t.commit("a.txt", "theirs\ntwo\nthree\n", "their change");
    t.git(&["switch", "-q", "main"]);
    t.commit("a.txt", "ours\ntwo\nthree\n", "our change");
    let mut client = Client::start(t.path(), &[]);
    client.fails(
        "integrate_changes",
        json!({ "action": "merge", "revision": "other" }),
        "conflict",
    );
    let conflict = client.ok("get_conflict", json!({ "path": "a.txt" }));
    assert_eq!(conflict["parts"][0]["theirs"], "theirs\n");
    client.ok(
        "resolve_conflict",
        json!({ "path": "a.txt", "resolution": "content", "content": "both\n" }),
    );
    client.ok("integrate_changes", json!({ "action": "continue" }));
    assert_eq!(t.read("a.txt"), "both\n");
}

#[test]
fn stays_inside_the_allowed_directories() {
    let t = seeded();
    let outside = seeded();
    let mut client = Client::start(t.path(), &[]);
    let path = outside.path().to_str().unwrap();
    client.fails("repo_status", json!({ "repository": path }), "invalid_argument");
    client.fails(
        "repo_status",
        json!({ "repository": "../.." }),
        "invalid_argument",
    );
    client.fails("blame_file", json!({ "path": "../secret" }), "invalid_argument");
    client.fails(
        "manage_worktrees",
        json!({ "action": "add", "path": "../elsewhere", "branch": "b", "create_branch": true }),
        "invalid_argument",
    );
    // Allowing only a folder inside a repository does not expose the whole repository
    std::fs::create_dir(t.path().join("sub")).unwrap();
    let mut narrow = Client::start(t.path(), &["--allow-dir", "sub"]);
    narrow.fails("repo_status", json!({}), "invalid_argument");

    let nowhere = tempfile::tempdir().unwrap();
    let mut empty = Client::start(nowhere.path(), &[]);
    empty.fails("repo_status", json!({}), "not_a_repository");
}

#[test]
fn many_branches_are_handled_without_leaving_the_folder_or_touching_protected_ones() {
    let t = seeded();
    let origin = t.add_origin();
    let old = t.git(&["rev-parse", "HEAD"]);
    t.commit("a.txt", "new\n", "second");
    for name in ["side", "elsewhere", "done"] {
        t.git(&["branch", name]);
    }
    t.git(&["push", "-q", "-u", "origin", "side", "elsewhere", "done"]);
    for name in ["side", "elsewhere"] {
        t.git(&["update-ref", &format!("refs/heads/{name}"), &old]);
    }
    let path = t.sibling("elsewhere");
    t.git(&["worktree", "add", "-q", &path.to_string_lossy(), "elsewhere"]);
    let mut client = Client::start(t.path(), &["--protect-branch", "main"]);
    let error = client.fails(
        "sync_remote",
        json!({ "action": "pull_branches" }),
        "not_permitted",
    );
    assert!(error["message"].as_str().unwrap().contains("main"), "{error}");
    let call = json!({ "action": "pull_branches", "branches": ["side", "elsewhere"] });
    let done = client.ok("sync_remote", call);
    assert_eq!(done["branches"][0]["result"], "updated");
    assert_eq!(done["branches"][1]["reason"], "other_worktree");
    assert_eq!(t.git(&["rev-parse", "elsewhere"]), old);

    t.git(&["-C", &origin.to_string_lossy(), "branch", "-D", "done"]);
    client.ok("sync_remote", json!({ "action": "fetch" }));
    let done = client.ok("manage_branches", json!({ "action": "delete_gone" }));
    assert_eq!(done["gone"]["delete"][0]["name"], "done");
    client.fails(
        "manage_branches",
        json!({ "action": "delete" }),
        "invalid_argument",
    );
}
