//! The same areas through MCP, with what a session may and may not do.

use gitxium_core::testing::TestRepo;
use serde_json::{Value, json};

use crate::{Client, seeded};

/// A server that may also use the folders next to the repository.
fn wide(t: &TestRepo, more: &[&str]) -> Client {
    let parent = t.path().parent().unwrap().to_str().unwrap().to_owned();
    let mut args = vec!["--allow-dir", &parent];
    args.extend(more);
    Client::start(t.path(), &args)
}

#[test]
fn worktrees_stay_within_the_allowed_folders() {
    let t = seeded();
    let place = |name: &str| t.sibling(name).to_str().unwrap().to_owned();
    let mut client = wide(&t, &["--protect-branch", "release"]);
    let tool = "manage_worktrees";
    client.ok(tool, json!({ "action": "add", "path": place("one"), "branch": "side", "create_branch": true, "start": "main" }));
    client.fails(
        tool,
        json!({ "action": "add", "path": place("r"), "branch": "release", "create_branch": true, "start": "main" }),
        "not_permitted",
    );
    client.fails(
        tool,
        json!({ "action": "add", "branch": "x" }),
        "invalid_argument",
    );
    client.fails(
        tool,
        json!({ "action": "move", "path": place("one") }),
        "invalid_argument",
    );
    client.fails(
        tool,
        json!({ "action": "move", "path": place("one"), "to": "/outside" }),
        "invalid_argument",
    );
    let mut call = json!({ "action": "move", "path": place("one"), "to": place("two"), "dry_run": true });
    let plan = client.ok(tool, call.clone())["plan_id"].clone();
    assert!(t.sibling("one").exists());
    call["dry_run"] = json!(false);
    call["plan_id"] = plan;
    client.ok(tool, call);
    client.ok(
        tool,
        json!({ "action": "lock", "path": place("two"), "reason": "disk" }),
    );
    let list = client.ok("list_worktrees", json!({ "carry_to": place("x") }));
    assert_eq!(list["worktrees"][1]["lock_reason"], "disk");
    assert_eq!(list["carry"]["entries"], json!([]));
    client.ok(tool, json!({ "action": "unlock", "path": place("two") }));
    client.ok(tool, json!({ "action": "detach", "path": place("two") }));
    client.fails(tool, json!({ "action": "prune" }), "not_found");
    std::fs::remove_dir_all(t.sibling("two")).unwrap();
    client.ok(tool, json!({ "action": "prune" }));

    let mut narrow = Client::start(t.path(), &[]);
    narrow.fails(
        "list_worktrees",
        json!({ "carry_to": place("x") }),
        "invalid_argument",
    );
    narrow.fails(
        tool,
        json!({ "action": "repair", "path": place("x") }),
        "invalid_argument",
    );
}

#[test]
fn a_reading_session_looks_and_previews_only() {
    let t = seeded();
    t.commit("apps/x", "x", "x");
    let mut client = Client::start(t.path(), &["--policy", "read-only"]);
    for tool in [
        "list_worktrees",
        "list_submodules",
        "get_lfs",
        "get_storage",
        "get_flow",
        "get_bisect",
    ] {
        client.ok(tool, json!({}));
    }
    let actions = client.ok("list_custom_actions", json!({}));
    assert_eq!(actions["fingerprint"], Value::Null);
    for (tool, arguments) in [
        (
            "manage_storage",
            json!({ "action": "set_sparse", "folders": ["apps"] }),
        ),
        ("manage_flow", json!({ "action": "init" })),
        ("manage_lfs", json!({ "action": "track", "patterns": ["*.psd"] })),
    ] {
        client.fails(tool, arguments.clone(), "not_permitted");
        let mut dry = arguments;
        dry["dry_run"] = json!(true);
        assert!(client.ok(tool, dry)["plan_id"].is_string());
    }
    assert!(!t.path().join(".git/gitxium").exists());
}

#[test]
fn local_files_are_kept_apart_and_put_aside() {
    let t = seeded();
    t.commit("cfg", "url=prod\n\n\n\n\nlast=1\n", "x");
    t.git(&["checkout", "-qb", "side"]);
    t.commit("cfg", "url=prod\n\n\n\n\nlast=2\n", "y");
    t.git(&["checkout", "-q", "main"]);
    t.write("cfg", "url=mine\n\n\n\n\nlast=1\n");
    let mut client = Client::start(t.path(), &[]);
    let done = client.ok(
        "manage_local_files",
        json!({ "action": "keep", "paths": ["cfg"] }),
    );
    assert_eq!(done["local_files"], json!([{ "path": "cfg", "state": "kept" }]));
    let merge = json!({ "action": "merge", "revision": "side" });
    let error = client.fails("integrate_changes", merge.clone(), "local_files_in_the_way");
    assert!(error["hint"].as_str().unwrap().contains("set_local_aside"));
    // A plan names what happens to them, and one that does not cannot be used for it
    let mut dry = merge.clone();
    dry["dry_run"] = json!(true);
    let without = client.ok("integrate_changes", dry.clone());
    dry["set_local_aside"] = json!(true);
    let with = client.ok("integrate_changes", dry);
    let notes = |reply: &Value| reply["preview"]["notes"].to_string();
    assert!(!notes(&without).contains("cfg"), "{without}");
    assert!(
        notes(&with).contains("put aside") && notes(&with).contains("cfg"),
        "{with}"
    );
    let mut again = merge;
    again["set_local_aside"] = json!(true);
    again["plan_id"] = without["plan_id"].clone();
    client.fails("integrate_changes", again.clone(), "stale_plan");
    again["plan_id"] = with["plan_id"].clone();
    let done = client.ok("integrate_changes", again);
    assert_eq!(done["local_files"][0]["state"], "kept");
    assert_eq!(t.read("cfg"), "url=mine\n\n\n\n\nlast=2\n");
    let listed = client.ok("list_local_files", json!({}));
    assert_eq!(listed["local_files"][0]["path"], "cfg");
    client.fails(
        "manage_local_files",
        json!({ "action": "stop_tracking", "paths": ["none"] }),
        "not_found",
    );
    let done = client.ok(
        "manage_local_files",
        json!({ "action": "stop_tracking", "paths": ["a.txt"] }),
    );
    assert_eq!(
        (&done["untracked"], &done["rules"]),
        (&json!(1), &json!(["/a.txt"]))
    );
    assert!(t.path().join("a.txt").exists());

    let mut reader = Client::start(t.path(), &["--policy", "read-only"]);
    reader.ok("list_local_files", json!({}));
    let keep = json!({ "action": "track", "paths": ["cfg"] });
    reader.fails("manage_local_files", keep, "not_permitted");
}

#[test]
fn storage_and_flow_follow_plans_and_protected_branches() {
    let t = seeded();
    t.commit("apps/x", "x", "x");
    t.commit("docs/y", "y", "y");
    let mut client = Client::start(t.path(), &["--protect-branch", "main"]);
    client.fails(
        "manage_storage",
        json!({ "action": "set_sparse" }),
        "invalid_argument",
    );
    client.fails("manage_storage", json!({ "action": "unshallow" }), "not_found");
    client.ok(
        "manage_storage",
        json!({ "action": "set_sparse", "folders": ["apps"] }),
    );
    assert_eq!(client.ok("get_storage", json!({}))["sparse"]["enabled"], true);
    client.ok("manage_storage", json!({ "action": "disable_sparse" }));
    let done = client.ok("manage_storage", json!({ "action": "repack" }));
    assert_eq!(done["report"]["after"]["packs"], 1);

    client.fails(
        "manage_flow",
        json!({ "action": "start", "kind": "feature", "name": "x" }),
        "not_found",
    );
    client.ok(
        "manage_flow",
        json!({ "action": "init", "names": { "version_tag_prefix": "v" } }),
    );
    client.fails(
        "manage_flow",
        json!({ "action": "start", "name": "x" }),
        "invalid_argument",
    );
    client.ok(
        "manage_flow",
        json!({ "action": "start", "kind": "hotfix", "name": "1" }),
    );
    // A hotfix goes to the main branch as well
    client.fails("manage_flow", json!({ "action": "finish" }), "not_permitted");
    client.ok(
        "manage_flow",
        json!({ "action": "start", "kind": "feature", "name": "x" }),
    );
    t.commit("b.txt", "b", "b");
    let preview = client.ok("manage_flow", json!({ "action": "finish", "dry_run": true }));
    assert_eq!(preview["preview"]["details"]["finish"]["commits"], 1);
    t.commit("c.txt", "c", "c");
    let old = json!({ "action": "finish", "plan_id": preview["plan_id"] });
    client.fails("manage_flow", old, "stale_plan");
    client.ok("manage_flow", json!({ "action": "finish" }));
    assert!(!t.git(&["branch"]).contains("feature/x"));
}

#[test]
fn a_search_needs_its_folder_to_be_allowed() {
    let t = seeded();
    let good = t.git(&["rev-parse", "HEAD"]).trim().to_owned();
    for number in 1..=3 {
        t.commit("n.txt", &number.to_string(), &format!("n{number}"));
    }
    let start = json!({ "action": "start", "good": good });
    let mut narrow = Client::start(t.path(), &[]);
    narrow.fails("manage_bisect", start.clone(), "invalid_argument");
    let mut client = wide(&t, &[]);
    let done = client.ok("manage_bisect", start);
    let current = done["search"]["current"]["id"].clone();
    let mark = json!({ "action": "mark", "verdict": "bad", "commit": current });
    narrow.fails("manage_bisect", mark.clone(), "invalid_argument");
    client.fails(
        "manage_bisect",
        json!({ "action": "mark", "verdict": "bad" }),
        "invalid_argument",
    );
    client.fails(
        "manage_bisect",
        json!({ "action": "mark", "commit": current }),
        "invalid_argument",
    );
    client.ok("manage_bisect", mark.clone());
    client.ok("manage_bisect", json!({ "action": "undo_mark" }));
    client.ok("manage_bisect", mark);
    client.ok("manage_bisect", json!({ "action": "end" }));
    assert_eq!(client.ok("get_bisect", json!({}))["searches"], json!([]));
}

#[test]
fn submodules_and_large_files() {
    let (inner, t) = (seeded(), seeded());
    let add = ["-c", "protocol.file.allow=always", "submodule", "add", "-q"];
    t.git(&[&add[..], &[inner.path().to_str().unwrap(), "lib"]].concat());
    t.git(&["commit", "-qm", "module"]);
    t.git(&["submodule", "deinit", "-q", "-f", "lib"]);
    let mut client = Client::start(t.path(), &["--policy", "local-writes"]);
    let list = client.ok("list_submodules", json!({}));
    assert_eq!(list["submodules"][0]["state"], "not_initialized");
    client.fails(
        "manage_submodules",
        json!({ "action": "update", "paths": ["x"] }),
        "not_found",
    );
    let done = client.ok("manage_submodules", json!({ "action": "update" }));
    assert_eq!(done["submodules"][0]["state"], "up_to_date");
    assert_eq!(
        client.ok("list_submodules", json!({ "path": "lib" }))["commits"]["added_count"],
        0
    );

    let removal = json!({ "action": "remove", "path": "lib" });
    let preview = client.ok(
        "manage_submodules",
        json!({ "action": "remove", "path": "lib", "purge": true, "dry_run": true }),
    );
    assert_eq!(preview["preview"]["risk"], "danger");
    let purge = json!({ "action": "remove", "path": "lib", "purge": true });
    client.fails("manage_submodules", purge, "confirmation_required");
    let done = client.ok("manage_submodules", removal);
    assert_eq!(done["submodules"], json!([]));
    t.git(&["commit", "-qm", "without the module"]);
    client.fails(
        "manage_submodules",
        json!({ "action": "edit" }),
        "invalid_argument",
    );
    // Folders outside the allowed ones cannot be read this way either
    let outside = json!({ "action": "add", "url": inner.path().to_str().unwrap() });
    client.fails("manage_submodules", outside, "invalid_argument");

    client.fails("manage_lfs", json!({ "action": "track" }), "invalid_argument");
    client.fails("manage_lfs", json!({ "action": "lock" }), "invalid_argument");
    // Everybody sees a lock
    client.fails(
        "manage_lfs",
        json!({ "action": "lock", "path": "a.txt" }),
        "not_permitted",
    );
    assert_eq!(client.ok("get_lfs", json!({}))["files"]["total"], 0);
}
