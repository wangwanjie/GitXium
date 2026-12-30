//! Contract of the tools for remotes, tags, going back, dividing commits, stashes and patches.

use serde_json::{Value, json};

use super::{Client, seeded};

fn with_dry_run(call: &Value) -> Value {
    let mut call = call.clone();
    call["dry_run"] = json!(true);
    call.as_object_mut().unwrap().remove("plan_id");
    call
}

#[test]
fn remotes_and_upstreams() {
    let t = seeded();
    t.add_origin();
    t.git(&["push", "-q", "origin", "HEAD:main"]);
    t.git(&["fetch", "-q"]);
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "action": "add", "name": "up", "url": "https://u:pa55@example.com/x" });
    let done = client.ok("manage_remotes", call);
    assert!(!done.to_string().contains("pa55"));
    let refs = client.ok("list_refs", json!({}));
    assert!(!refs.to_string().contains("pa55"));
    client.fails(
        "manage_remotes",
        json!({ "action": "set_url", "name": "up" }),
        "invalid_argument",
    );
    client.ok("manage_remotes", json!({ "action": "remove", "name": "up" }));
    assert_eq!(t.git(&["remote"]).trim(), "origin");
    t.git(&["branch", "x"]);
    let follow = json!({ "action": "set_upstream", "name": "x", "upstream": "origin/main" });
    client.ok("manage_branches", follow);
    assert_eq!(t.git(&["config", "branch.x.merge"]).trim(), "refs/heads/main");
    client.ok("manage_branches", json!({ "action": "delete", "names": ["x"] }));
}

#[test]
fn tags_on_a_remote_need_confirmation_and_permission() {
    let t = seeded();
    t.add_origin();
    t.git(&["tag", "v1"]);
    t.git(&["push", "-q", "origin", "v1"]);
    let there = json!({ "names": ["v1"], "remote": "origin", "confirm": true });
    let mut local = Client::start(t.path(), &["--policy", "local-writes"]);
    local.fails("delete_tags", there.clone(), "not_permitted");
    let mut strict = Client::start(t.path(), &["--strict"]);
    strict.fails("delete_tags", there.clone(), "not_permitted");
    let mut client = Client::start(t.path(), &[]);
    let error = client.fails(
        "delete_tags",
        json!({ "names": ["v1"], "remote": "origin" }),
        "confirmation_required",
    );
    let scope = &error["preview"]["plan"]["scope"];
    assert!(scope.as_str().unwrap().contains("on the remote"), "{scope}");
    client.ok("delete_tags", there);
    assert_eq!(t.git(&["ls-remote", "--tags", "origin"]), "");
    client.ok("delete_tags", json!({ "names": ["v1"] }));
    assert_eq!(t.git(&["tag"]), "");
}

#[test]
fn going_back_respects_plans_and_protected_branches() {
    let t = seeded();
    t.commit("a.txt", "2\n", "second");
    let branch = t.git(&["branch", "--show-current"]).trim().to_owned();
    let head = t.git(&["rev-parse", "HEAD"]);
    let mut call = json!({ "revision": "HEAD~1", "mode": "hard" });
    let mut guarded = Client::start(t.path(), &["--protect-branch", &branch]);
    guarded.fails("reset_branch", call.clone(), "not_permitted");
    // This one moves no branch
    guarded.ok(
        "reset_branch",
        json!({ "revision": "HEAD~1", "mode": "files_only" }),
    );
    assert_eq!(t.git(&["rev-parse", "HEAD"]), head);
    guarded.ok("undo_operation", json!({ "action": "undo" }));
    let mut reader = Client::start(t.path(), &["--policy", "read-only"]);
    reader.fails("reset_branch", call.clone(), "not_permitted");

    let mut client = Client::start(t.path(), &[]);
    call["dry_run"] = json!(true);
    let preview = client.ok("reset_branch", call.clone());
    let impact = &preview["preview"]["impact"];
    assert_eq!(impact["refs"][0]["orphaned"], 1, "{impact}");
    call["dry_run"] = json!(false);
    call["plan_id"] = preview["plan_id"].clone();
    t.write("a.txt", "edited since\n");
    client.fails("reset_branch", call.clone(), "stale_plan");
    assert_eq!(t.git(&["rev-parse", "HEAD"]), head);
    let again = client.ok("reset_branch", with_dry_run(&call));
    assert_eq!(again["preview"]["impact"]["counts"]["uncommitted"], 1);
    call["plan_id"] = again["plan_id"].clone();
    client.ok("reset_branch", call);
    assert_ne!(t.git(&["rev-parse", "HEAD"]), head);
}

#[test]
fn commits_are_divided_and_added_to() {
    let t = seeded();
    t.write("a.txt", "1\n");
    t.write("b.txt", "1\n");
    t.git(&["add", "-A"]);
    t.git(&["commit", "-qm", "both"]);
    let mut client = Client::start(t.path(), &[]);
    let plan = client.ok("get_split_plan", json!({ "commit": "HEAD" }));
    assert_eq!(plan["possible"], true);
    let listed = client.ok("get_split_plan", json!({ "commit": "HEAD", "path": "a.txt" }));
    assert_eq!(listed["blocks"].as_array().unwrap().len(), 1);
    let part = |path: &str| json!({ "message": "one", "files": [{ "path": path }] });
    client.fails(
        "split_commit",
        json!({ "commit": "HEAD", "parts": [part("zzz")] }),
        "not_found",
    );
    let everything = json!({ "commit": "HEAD", "parts": [part("a.txt"), part("b.txt")] });
    client.fails("split_commit", everything, "invalid_argument");
    client.ok(
        "split_commit",
        json!({ "commit": "HEAD", "parts": [part("a.txt")] }),
    );
    assert_eq!(
        t.git(&["log", "-2", "--format=%s"]).lines().collect::<Vec<_>>(),
        ["both", "one"]
    );

    t.write("a.txt", "1b\n");
    client.ok("stage_files", json!({ "all": true }));
    client.ok("amend_earlier_commit", json!({ "commit": "HEAD~1" }));
    assert_eq!(t.git(&["show", "HEAD~1:a.txt"]), "1b");
}

#[test]
fn stashes_by_id_file_and_path() {
    let t = seeded();
    t.commit("b.txt", "b\n", "b");
    let mut client = Client::start(t.path(), &[]);
    t.write("a.txt", "A\n");
    t.write("b.txt", "B\n");
    client.ok("stash_changes", json!({ "action": "push", "paths": ["a.txt"] }));
    let first = client.ok("get_stash", json!({}));
    assert_eq!(first["files"]["items"][0]["path"], "a.txt", "{first}");
    let id = first["stash"]["id"].clone();
    client.ok("stash_changes", json!({ "action": "push", "message": "other" }));
    // The position has shifted, the ID has not
    let patch = client.ok("get_stash", json!({ "id": id, "path": "a.txt" }));
    assert!(patch.to_string().contains("+A"), "{patch}");
    let take = json!({ "action": "take_file", "id": id, "path": "a.txt" });
    client.ok("stash_changes", take);
    assert_eq!(t.read("a.txt"), "A\n");
    client.ok("stash_changes", json!({ "action": "drop", "id": id }));
    assert!(t.git(&["stash", "list"]).contains("other"));
    client.fails("stash_changes", json!({ "action": "pop", "id": id }), "not_found");
    client.ok("discard_changes", json!({ "all": true, "staged": true }));
    client.ok("stash_changes", json!({ "action": "branch", "name": "again" }));
    assert_eq!(t.read("b.txt"), "B\n");
}

#[test]
fn patches_stay_within_the_allowed_folders() {
    let t = seeded();
    t.write("a.txt", "x\n");
    let outside = t.sibling("out.patch");
    let mut reader = Client::start(t.path(), &["--policy", "read-only"]);
    let patch = reader.ok("export_patch", json!({}))["patch"].clone();
    assert!(patch.as_str().unwrap().contains("+x"));
    let save = json!({ "output": outside });
    let mut client = Client::start(t.path(), &[]);
    client.fails("export_patch", save.clone(), "invalid_argument");
    let parent = t.path().parent().unwrap().to_str().unwrap();
    let mut wide = Client::start(t.path(), &["--allow-dir", parent]);
    wide.ok("export_patch", save.clone());
    wide.fails("export_patch", save.clone(), "already_exists");
    let mut wide_reader = Client::start(t.path(), &["--allow-dir", parent, "--policy", "read-only"]);
    wide_reader.fails("export_patch", save, "not_permitted");
    let old = json!({ "path": "a.txt", "revision": "HEAD", "output": t.sibling("old.txt") });
    wide.ok("export_file", old);

    client.fails("apply_patch", json!({ "file": outside }), "invalid_argument");
    client.ok("discard_changes", json!({ "all": true }));
    let preview = client.ok("apply_patch", json!({ "patch": patch, "dry_run": true }));
    assert_eq!(preview["preview"]["taken"][0]["problem"], json!(null));
    client.ok("apply_patch", json!({ "patch": patch }));
    assert_eq!(t.read("a.txt"), "x\n");
    client.fails("apply_patch", json!({ "patch": patch }), "conflict");
    client.ok("apply_patch", json!({ "patch": patch, "reverse": true }));
    assert_eq!(t.read("a.txt"), "one\ntwo\nthree\n");
}

#[test]
fn chores() {
    let t = seeded();
    t.write("x.log", "1");
    let mut client = Client::start(t.path(), &[]);
    client.ok("ignore_files", json!({ "path": "x.log" }));
    assert_eq!(client.ok("list_ignored", json!({}))["files"][0]["path"], "x.log");
    client.ok("set_identity", json!({ "name": "Ada", "email": "a@example.com" }));
    assert_eq!(
        client.ok("get_identity", json!({}))["email"]["value"],
        "a@example.com"
    );
    client.fails("set_identity", json!({ "name": "Ada" }), "invalid_argument");
    client.ok(
        "commit_changes",
        json!({ "message": "rules", "paths": [".gitignore"] }),
    );
    let lost = t.git(&["rev-parse", "HEAD"]).trim().to_owned();
    client.ok("reset_branch", json!({ "revision": "HEAD~1", "mode": "hard" }));
    let found = client.ok("list_lost_commits", json!({}));
    let found = found["candidates"]["items"].as_array().unwrap();
    assert!(found.iter().any(|item| item["id"] == lost), "{found:?}");
    client.ok("rescue_commit", json!({ "commit": lost, "name": "saved" }));
    let storage = client.ok("get_snapshot_storage", json!({}));
    assert!(storage["operations"].as_u64().unwrap() > 3);
    client.fails("clean_snapshots", json!({ "keep": 1 }), "confirmation_required");
    client.ok("clean_snapshots", json!({ "keep": 1, "confirm": true }));
}
