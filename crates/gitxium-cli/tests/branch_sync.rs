//! Switching with changes, branches merged by content, and a replaced remote branch, on the command line.

mod common;

use common::{fails, ok};
use gitxium_core::testing::TestRepo;
use serde_json::json;

fn two() -> TestRepo {
    let t = TestRepo::new();
    t.commit("a.txt", "1\n2\n3\n4\n5\n", "first");
    t.git(&["switch", "-qc", "topic"]);
    t.commit("a.txt", "1\n2\n3\n4\nfive\n", "five");
    t.git(&["switch", "-q", "main"]);
    t.write("a.txt", "one\n2\n3\n4\n5\n");
    t
}

#[test]
fn switching_takes_care_of_changes() {
    let t = two();
    let dir = t.path();
    let error = fails(dir, &["switch", "topic"], "dirty_worktree", 6);
    assert!(error["hint"].as_str().unwrap().contains("--bring"), "{error}");
    let preview = ok(dir, &["--dry-run", "switch", "topic", "--bring"]);
    assert_eq!(preview["preview"]["details"]["files"], json!(["a.txt"]));
    let done = ok(dir, &["switch", "topic", "--bring"]);
    assert_eq!((&done["conflicts"], &done["stash"]), (&json!([]), &json!(null)));
    assert_eq!(t.read("a.txt"), "one\n2\n3\n4\nfive\n");
    ok(dir, &["undo"]);
    assert_eq!(t.read("a.txt"), "one\n2\n3\n4\n5\n");

    fails(dir, &["stash", "put-back"], "not_found", 4);
    let left = ok(dir, &["switch", "topic", "--leave"]);
    assert_eq!(left["waiting"], json!(null));
    let back = ok(dir, &["switch", "main"]);
    assert_eq!(back["waiting"]["id"], left["stash"]);
    ok(dir, &["stash", "put-back"]);
    assert_eq!(t.read("a.txt"), "one\n2\n3\n4\n5\n");
    assert_eq!(t.git(&["stash", "list"]), "");
}

#[test]
fn squashed_branches_say_how_they_were_merged() {
    let t = two();
    t.git(&["checkout", "-q", "--", "a.txt"]);
    t.commit("b.txt", "1\n", "meanwhile");
    t.git(&["merge", "-q", "--squash", "topic"]);
    t.git(&["commit", "-qm", "Five (#3)"]);
    let plan = ok(t.path(), &["merged-branches"]);
    let branch = &plan["branches"][0];
    assert_eq!(
        (&branch["name"], &branch["merged"]),
        (&json!("topic"), &json!(false))
    );
    assert_eq!(branch["absorbed"]["type"], "squashed");
    assert_eq!(branch["absorbed"]["subject"], "Five (#3)");
    assert_eq!(branch["lonely_commits"], 1);
}

#[test]
fn a_replaced_remote_branch_is_followed() {
    let t = TestRepo::new();
    t.commit("a.txt", "1\n", "first");
    t.commit("a.txt", "2\n", "old");
    t.add_origin();
    fails(t.path(), &["branch", "take-new"], "not_found", 4);
    t.commit("mine.txt", "1\n", "mine");
    // As if someone else had done it and it was fetched
    let new = t.git(&["commit-tree", "-p", "HEAD~2", "-m", "new", "HEAD~1^{tree}"]);
    t.git(&["push", "-qf", "origin", &format!("{new}:refs/heads/main")]);
    let preview = ok(t.path(), &["--dry-run", "branch", "take-new"]);
    assert_eq!(preview["preview"]["commits"][0]["subject"], "mine");
    assert_eq!(preview["preview"]["details"]["replaced"], 1);
    assert_eq!(preview["preview"]["details"]["dropped"]["count"], 0);
    let pull = ok(t.path(), &["--dry-run", "pull", "--merge"]);
    assert!(
        pull["preview"]["notes"].to_string().contains("was replaced"),
        "{pull}"
    );
    let done = ok(t.path(), &["branch", "take-new"]);
    assert_eq!(done["commits"], 1);
    assert_eq!(t.git(&["log", "--format=%s"]), "mine\nnew\nfirst");
}
