//! Contract of the tools for switching with changes and following a replaced remote branch.

use gitxium_core::testing::TestRepo;
use serde_json::json;

use super::Client;

#[test]
fn changes_come_along_or_wait() {
    let t = TestRepo::new();
    t.commit("a.txt", "one\n", "first");
    t.git(&["switch", "-qc", "topic"]);
    t.commit("a.txt", "two\n", "second");
    t.git(&["switch", "-q", "main"]);
    t.write("a.txt", "mine\n");
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "action": "switch", "name": "topic" });
    client.fails("manage_branches", call, "dirty_worktree");
    let bring = json!({ "action": "switch", "name": "topic", "changes": "bring" });
    let done = client.ok("manage_branches", bring);
    assert_eq!(done["conflicts"], json!(["a.txt"]));
    client.ok("undo_operation", json!({ "action": "undo" }));
    let leave = json!({ "action": "switch", "name": "topic", "changes": "leave" });
    client.ok("manage_branches", leave);
    client.fails("stash_changes", json!({ "action": "put_back" }), "not_found");
    let back = client.ok("manage_branches", json!({ "action": "switch", "name": "main" }));
    assert!(back["waiting"]["id"].is_string(), "{back}");
    client.ok("stash_changes", json!({ "action": "put_back" }));
    assert_eq!(t.read("a.txt"), "mine\n");
}

#[test]
fn a_replaced_remote_branch_is_previewed_and_followed() {
    let t = TestRepo::new();
    t.commit("a.txt", "one\n", "first");
    t.commit("a.txt", "two\n", "old");
    t.add_origin();
    let new = t.git(&["commit-tree", "-p", "HEAD~1", "-m", "new", "HEAD~1^{tree}"]);
    t.git(&["push", "-qf", "origin", &format!("{new}:refs/heads/main")]);
    let mut client = Client::start(t.path(), &[]);
    let preview = client.ok("sync_remote", json!({ "action": "take_new", "dry_run": true }));
    let details = &preview["preview"]["details"];
    assert_eq!(details["own"]["count"], 0);
    assert_eq!(details["dropped"]["commits"][0]["subject"], "old");
    let plan = preview["plan_id"].as_str().unwrap();
    client.ok("sync_remote", json!({ "action": "take_new", "plan_id": plan }));
    assert_eq!(t.git(&["log", "--format=%s"]), "new\nfirst");
    client.fails("sync_remote", json!({ "action": "take_new" }), "not_found");
}
