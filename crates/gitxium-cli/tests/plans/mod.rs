//! Contract of plans, policies, approvals and repeated requests.

use std::path::Path;

use gitxium_core::testing::TestRepo;
use serde_json::{Value, json};

use super::{Client, seeded};
use crate::common::{fails, ok, run};

fn with(mut call: Value, extra: Value) -> Value {
    for (name, value) in extra.as_object().unwrap() {
        call[name] = value.clone();
    }
    call
}

/// Everything a refused call must leave alone.
fn untouched(t: &TestRepo) -> (String, String, String, String) {
    (
        t.git(&["for-each-ref", "--exclude=refs/gitxium"]),
        t.git(&["ls-files", "-s"]),
        t.git(&["status", "--porcelain"]),
        t.git(&["symbolic-ref", "-q", "HEAD"]),
    )
}

fn plan_of(client: &mut Client, tool: &str, call: &Value) -> String {
    let data = client.ok(tool, with(call.clone(), json!({ "dry_run": true })));
    assert_eq!(data["plan_id"], data["preview"]["plan"]["plan_id"]);
    data["plan_id"].as_str().unwrap().to_owned()
}

/// Runs a script inside the bare remote at one step of receiving a push.
#[cfg(unix)]
fn remote_hook(origin: &Path, name: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = origin.join("hooks").join(name);
    std::fs::create_dir_all(origin.join("hooks")).unwrap();
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn remote_tip(t: &TestRepo) -> String {
    let line = t.git(&["ls-remote", "origin", "refs/heads/main"]);
    line.split('\t').next().unwrap_or_default().to_owned()
}

fn pushes(t: &TestRepo) -> usize {
    let entries = t.repo.journal(100).unwrap();
    entries.iter().filter(|entry| entry.action == "push").count()
}

#[test]
fn capabilities_describe_the_session() {
    let t = seeded();
    let mut client = Client::start(
        t.path(),
        &["--policy", "local-writes", "--protect-branch", "main"],
    );
    let data = client.ok("get_capabilities", json!({}));
    assert_eq!(data["policy"]["level"], "local-writes");
    assert_eq!(data["policy"]["protected_branches"][0], "main");
    assert_eq!(data["features"]["plans"], true);
    assert_eq!(data["limits"]["list_items"], 200);
    assert_eq!(data["approval"]["proves_consent"], false);
    let root = t.path().to_str().unwrap();
    assert!(
        data["current_worktree"]["root"]
            .as_str()
            .unwrap()
            .ends_with("仓库 repo"),
        "{root}"
    );
    let nowhere = tempfile::tempdir().unwrap();
    let mut empty = Client::start(nowhere.path(), &[]);
    let data = empty.ok("get_capabilities", json!({}));
    assert_eq!(data["current_worktree"], Value::Null);
    assert_eq!(data["policy"]["level"], "remote-writes");
    assert_eq!(ok(nowhere.path(), &["capabilities"])["features"]["plans"], true);
}

/// T03: a person stages A, the agent previews only B, B changes, then the agent carries on.
#[test]
fn a_person_and_an_agent_share_a_worktree() {
    let t = seeded();
    t.commit("b.txt", "b\n", "second");
    t.write("a.txt", "staged by a person\n");
    t.git(&["add", "a.txt"]);
    t.write("b.txt", "agent\n");
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "message": "Only b", "paths": ["b.txt"], "only_paths": true });
    let before = untouched(&t);
    let objects = t.git(&["count-objects", "-v"]);
    let data = client.ok("commit_changes", with(call.clone(), json!({ "dry_run": true })));
    assert_eq!(untouched(&t), before);
    assert_eq!(t.git(&["count-objects", "-v"]), objects);
    assert!(
        !t.path().join(".git/gitxium").exists(),
        "a preview stores nothing"
    );
    let plan = &data["preview"]["plan"];
    assert_eq!(plan["targets"][0], "branch main");
    assert!(
        plan["scope"]
            .as_str()
            .unwrap()
            .contains("1 other staged file(s) left alone")
    );
    for field in ["repository", "risk", "expires_at", "undo", "not_covered", "state"] {
        assert!(!plan[field].is_null(), "{field}");
    }

    t.write("b.txt", "AGENT\n");
    let old = with(
        call.clone(),
        json!({ "plan_id": plan["plan_id"], "request_id": "t03" }),
    );
    let before = untouched(&t);
    let error = client.fails("commit_changes", old, "stale_plan");
    assert!(error["message"].as_str().unwrap().contains("content"), "{error}");
    assert!(error["hint"].is_string());
    assert_eq!(untouched(&t), before);

    let plan = plan_of(&mut client, "commit_changes", &call);
    let new = with(call, json!({ "plan_id": plan, "request_id": "t03" }));
    let done = client.ok("commit_changes", new.clone());
    assert_eq!(t.git(&["show", "--format=", "--name-only", "HEAD"]), "b.txt");
    assert_eq!(t.git(&["show", ":a.txt"]), "staged by a person");
    assert_eq!(done["undoable"], true);
    assert_eq!(done["changed"], true);
    assert_eq!(done["journal_id"], t.repo.journal(1).unwrap()[0].id.as_str());
    assert!(done["operation_id"].is_string() && done["next_step"].is_string());
    // The same call after a lost reply
    let again = client.ok("commit_changes", new);
    assert_eq!(again["commit"], done["commit"]);
    assert_eq!(again["replayed"], true);
    assert_eq!(t.git(&["rev-list", "--count", "HEAD"]), "3");
}

#[test]
fn a_plan_fits_only_the_call_it_was_made_for() {
    let t = seeded();
    t.write("a.txt", "changed\n");
    let mut client = Client::start(t.path(), &["--plan-ttl", "1"]);
    let call = json!({ "message": "one", "paths": ["a.txt"] });
    let plan = plan_of(&mut client, "commit_changes", &call);
    let before = untouched(&t);
    let other = json!({ "message": "two", "paths": ["a.txt"], "plan_id": plan });
    client.fails("commit_changes", other, "invalid_argument");
    client.fails(
        "discard_changes",
        json!({ "paths": ["a.txt"], "plan_id": plan }),
        "invalid_argument",
    );
    client.fails(
        "commit_changes",
        with(call.clone(), json!({ "plan_id": "made up" })),
        "invalid_argument",
    );
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let late = with(call.clone(), json!({ "plan_id": plan }));
    let error = client.fails("commit_changes", late, "stale_plan");
    assert!(error["message"].as_str().unwrap().contains("expired"));
    assert_eq!(untouched(&t), before);
    // Without a plan everything works as before
    client.ok("commit_changes", call);
}

#[test]
fn worktrees_with_the_same_name_are_not_mixed_up() {
    let t = seeded();
    let parent = t.path().parent().unwrap().to_str().unwrap().to_owned();
    let mut trees = vec![];
    for name in ["one", "two"] {
        let path = t.sibling(name).join("work");
        let path = path.to_str().unwrap().to_owned();
        t.git(&["worktree", "add", "-q", "--detach", &path]);
        std::fs::write(Path::new(&path).join("a.txt"), "same change\n").unwrap();
        trees.push(path);
    }
    let mut client = Client::start(t.path(), &["--allow-dir", &parent]);
    let call = |tree: &str| json!({ "repository": tree, "message": "m", "paths": ["a.txt"] });
    let plan = plan_of(&mut client, "commit_changes", &call(&trees[0]));
    client.fails(
        "commit_changes",
        with(call(&trees[1]), json!({ "plan_id": plan })),
        "invalid_argument",
    );
    let extra = json!({ "plan_id": plan, "request_id": "r" });
    client.ok("commit_changes", with(call(&trees[0]), extra));
    client.fails(
        "commit_changes",
        with(call(&trees[1]), json!({ "request_id": "r" })),
        "invalid_argument",
    );
    assert_eq!(t.git(&["-C", &trees[1], "rev-list", "--count", "HEAD"]), "1");
}

#[test]
fn a_branch_switched_after_the_preview_voids_it() {
    let t = seeded();
    t.git(&["branch", "topic"]);
    t.git(&["switch", "-q", "-c", "other"]);
    t.commit("c.txt", "c\n", "other work");
    t.git(&["switch", "-q", "main"]);
    t.write("a.txt", "changed\n");
    let mut client = Client::start(t.path(), &[]);
    let calls = [
        ("commit_changes", json!({ "message": "m", "paths": ["a.txt"] })),
        ("discard_changes", json!({ "paths": ["a.txt"] })),
        (
            "integrate_changes",
            json!({ "action": "merge", "revision": "other" }),
        ),
        (
            "integrate_changes",
            json!({ "action": "rebase", "revision": "other" }),
        ),
        ("stash_changes", json!({ "action": "push" })),
    ];
    let plans: Vec<_> = calls
        .iter()
        .map(|(tool, call)| plan_of(&mut client, tool, call))
        .collect();
    // The same commit, so only the name differs
    t.git(&["switch", "-q", "topic"]);
    let before = untouched(&t);
    for ((tool, call), plan) in calls.iter().zip(plans) {
        let error = client.fails(tool, with(call.clone(), json!({ "plan_id": plan })), "stale_plan");
        assert!(
            error["message"].as_str().unwrap().contains("branch"),
            "{tool}: {error}"
        );
    }
    assert_eq!(untouched(&t), before);
    assert!(t.repo.journal(10).unwrap().is_empty());
}

#[test]
fn other_writes_notice_changes_as_well() {
    let t = seeded();
    t.git(&["branch", "gone"]);
    t.write("a.txt", "first\n");
    let mut client = Client::start(t.path(), &[]);
    let mut stale = |tool: &str, call: Value, change: &dyn Fn()| {
        let plan = plan_of(&mut client, tool, &call);
        change();
        client.fails(tool, with(call, json!({ "plan_id": plan })), "stale_plan");
    };
    // The same number of bytes
    stale("discard_changes", json!({ "all": true }), &|| {
        t.write("a.txt", "secon\n")
    });
    assert_eq!(t.read("a.txt"), "secon\n");
    t.git(&["checkout", "-q", "a.txt"]);
    let delete = json!({ "action": "delete", "name": "gone" });
    stale("manage_branches", delete, &|| {
        t.commit("n.txt", "n\n", "new");
        t.git(&["branch", "-f", "gone", "HEAD"]);
    });
    let switch = json!({ "action": "switch", "name": "gone" });
    stale("manage_branches", switch, &|| {
        t.commit("n.txt", "m\n", "newer");
        t.git(&["branch", "-f", "gone", "HEAD"]);
    });
    t.write("a.txt", "x\n");
    t.repo.stage(&[]).unwrap();
    stale("undo_operation", json!({ "action": "undo" }), &|| {
        t.repo.unstage(&[]).unwrap();
    });
    assert_eq!(t.git(&["branch", "--list", "gone"]).trim(), "gone");
    let call = json!({ "action": "delete", "name": "gone" });
    let plan = plan_of(&mut client, "manage_branches", &call);
    client.ok("manage_branches", with(call, json!({ "plan_id": plan })));
}

#[test]
fn a_remote_that_moved_voids_a_push_and_a_remote_deletion() {
    let t = seeded();
    let origin = t.add_origin();
    t.git(&["push", "-q", "origin", "main:shared"]);
    t.commit("a.txt", "mine\n", "mine");
    let mut client = Client::start(t.path(), &[]);
    let push = json!({ "action": "push" });
    let error = client.fails("sync_remote", push.clone(), "confirmation_required");
    assert_eq!(error["preview"]["remote_queries"][0], "git ls-remote origin");
    let plan = error["preview"]["plan"]["plan_id"].clone();
    let delete = json!({ "action": "delete_remote", "name": "shared", "remote": "origin" });
    let deletion = plan_of(&mut client, "manage_branches", &delete);
    // Somebody else pushes to both
    let other = t.sibling("colleague");
    t.git(&["clone", "-q", origin.to_str().unwrap(), other.to_str().unwrap()]);
    let there = |args: &[&str]| {
        let mut all = vec![
            "-C",
            other.to_str().unwrap(),
            "-c",
            "user.name=o",
            "-c",
            "user.email=o@o",
        ];
        all.extend(args);
        t.git(&all)
    };
    there(&["commit", "-q", "--allow-empty", "-m", "theirs"]);
    there(&["push", "-q", "origin", "main", "main:shared"]);
    let tip = remote_tip(&t);

    let confirmed = json!({ "plan_id": plan, "confirm": true });
    let error = client.fails("sync_remote", with(push.clone(), confirmed), "stale_plan");
    assert!(
        error["message"].as_str().unwrap().contains("remote_refs"),
        "{error}"
    );
    let confirmed = json!({ "plan_id": deletion, "confirm": true });
    client.fails("manage_branches", with(delete, confirmed), "stale_plan");
    assert_eq!(remote_tip(&t), tip);
    assert!(!t.git(&["ls-remote", "origin", "refs/heads/shared"]).is_empty());
    assert_eq!(pushes(&t), 0);
    // An up to date plan still meets the protection of the remote itself
    let error = client.fails(
        "sync_remote",
        with(push, json!({ "confirm": true, "request_id": "p" })),
        "non_fast_forward",
    );
    assert_eq!(error["outcome"], "not_sent");
    assert_eq!(remote_tip(&t), tip);
}

#[test]
fn a_planned_remote_deletion_works() {
    let t = seeded();
    t.add_origin();
    t.git(&["push", "-q", "origin", "main:shared"]);
    let mut client = Client::start(t.path(), &[]);
    let delete = json!({ "action": "delete_remote", "name": "shared", "remote": "origin" });
    let plan = plan_of(&mut client, "manage_branches", &delete);
    let call = with(delete, json!({ "plan_id": plan, "confirm": true }));
    let done = client.ok("manage_branches", call);
    assert_eq!(done["undoable"], false);
    assert!(t.git(&["ls-remote", "origin", "refs/heads/shared"]).is_empty());
}

#[test]
fn policies_limit_what_a_session_writes() {
    let t = seeded();
    t.add_origin();
    t.commit("a.txt", "2\n", "second");
    t.write("a.txt", "3\n");
    let commit = json!({ "message": "m", "paths": ["a.txt"], "request_id": "r" });
    let push = json!({ "action": "push", "confirm": true });
    let before = (untouched(&t), remote_tip(&t));
    let refused = |client: &mut Client, tool: &str, call: &Value| {
        let error = client.fails(tool, call.clone(), "not_permitted");
        assert!(error["hint"].as_str().unwrap().len() > 20);
    };

    let mut client = Client::start(t.path(), &["--policy", "read-only"]);
    refused(&mut client, "commit_changes", &commit);
    refused(&mut client, "sync_remote", &push);
    refused(&mut client, "sync_remote", &json!({ "action": "fetch" }));
    refused(&mut client, "save_checkpoint", &json!({ "name": "x" }));
    let preview = json!({ "message": "m", "paths": ["a.txt"], "dry_run": true });
    client.ok("commit_changes", preview);
    client.ok("get_journal", json!({}));
    assert!(
        !t.path().join(".git/gitxium").exists(),
        "nothing at all is written"
    );
    // Claiming more in the arguments changes nothing
    refused(
        &mut client,
        "commit_changes",
        &with(commit.clone(), json!({ "policy": "remote-writes" })),
    );

    // Outside of the allowed folders nothing is written either
    let outside = seeded();
    outside.write("a.txt", "3\n");
    let mut client = Client::start(t.path(), &[]);
    let elsewhere = json!({ "repository": outside.path().to_str().unwrap() });
    client.fails(
        "commit_changes",
        with(commit.clone(), elsewhere),
        "invalid_argument",
    );
    assert_eq!(outside.git(&["rev-list", "--count", "HEAD"]), "1");
    assert!(!outside.path().join(".git/gitxium").exists());

    let mut client = Client::start(t.path(), &["--policy", "local-writes"]);
    refused(&mut client, "sync_remote", &push);
    client.ok("sync_remote", json!({ "action": "push", "dry_run": true }));
    assert_eq!((untouched(&t), remote_tip(&t)), before);

    let mut client = Client::start(t.path(), &["--allow-tool", "sync_remote"]);
    refused(&mut client, "commit_changes", &commit);
    client.ok("sync_remote", json!({ "action": "fetch" }));

    let root = t.path().to_str().unwrap();
    let mut client = Client::start(t.path(), &["--read-only-dir", root]);
    refused(&mut client, "stage_files", &json!({ "all": true }));

    let mut client = Client::start(t.path(), &["--protect-branch", "main"]);
    refused(&mut client, "commit_changes", &commit);
    refused(&mut client, "sync_remote", &push);
    refused(
        &mut client,
        "manage_branches",
        &json!({ "action": "rename", "name": "Main", "new_name": "x" }),
    );
    let topic = json!({ "action": "create", "name": "topic", "switch": true });
    client.ok("manage_branches", topic);
    client.ok("commit_changes", commit);
    let undone = client.ok("undo_operation", json!({ "action": "undo" }));
    assert_eq!(undone["entry"]["target"], "commit");
    assert_eq!(remote_tip(&t), before.1);

    for bad in [["--allow-tool", "typo"], ["--read-only-dir", "missing"]] {
        let output = run(t.path(), &["mcp", bad[0], bad[1]]);
        assert!(!output.status.success(), "{bad:?}");
    }
}

#[test]
fn undo_does_not_move_a_protected_branch() {
    let t = seeded();
    t.write("a.txt", "2\n");
    t.repo.stage(&[]).unwrap();
    t.repo
        .commit("on main", &gitxium_core::commit::CommitOptions::default())
        .unwrap();
    let checkpoint = t.repo.checkpoint("before").unwrap();
    // Outside of GitXium, so the commit still is the latest operation
    t.git(&["switch", "-q", "-c", "topic"]);
    let mut client = Client::start(t.path(), &["--protect-branch", "MAIN"]);
    client.fails("undo_operation", json!({ "action": "undo" }), "not_permitted");
    let restore = json!({ "action": "restore", "id": checkpoint.id });
    client.ok("undo_operation", restore);
    assert_eq!(t.git(&["log", "-1", "--format=%s", "main"]), "on main");
}

#[test]
fn strict_mode_needs_a_person() {
    let t = seeded();
    t.add_origin();
    t.commit("a.txt", "2\n", "second\u{1b}[2J");
    let tip = remote_tip(&t);
    let push = json!({ "action": "push", "confirm": true });

    // No way to ask: refused, whatever the agent claims
    let mut client = Client::start(t.path(), &["--strict"]);
    let data = client.ok("get_capabilities", json!({}));
    assert_eq!(data["approval"]["client_can_ask"], false);
    let error = client.fails("sync_remote", push.clone(), "not_permitted");
    assert!(error["preview"]["push"].is_object());
    client.fails(
        "sync_remote",
        with(push.clone(), json!({ "approve": true, "approved_by": "user" })),
        "not_permitted",
    );
    // Local work that can be undone is not held up
    t.write("a.txt", "3\n");
    client.ok("stage_files", json!({ "all": true }));

    let mut client = Client::start_with(t.path(), &["--strict"], json!({ "elicitation": {} }));
    client.fails(
        "sync_remote",
        json!({ "action": "push" }),
        "confirmation_required",
    );
    assert!(client.asked.is_empty());
    for answer in [
        json!({ "action": "decline" }),
        json!({ "action": "cancel" }),
        json!({ "action": "accept" }),
        json!({ "action": "accept", "content": { "approve": false } }),
    ] {
        client.answer = answer;
        client.fails("sync_remote", push.clone(), "not_permitted");
    }
    assert_eq!(remote_tip(&t), tip);
    assert_eq!(pushes(&t), 0);
    assert!(client.asked[0].contains("refs/heads/main"), "{}", client.asked[0]);
    assert!(client.asked[0].contains("second"));
    assert!(!client.asked[0].contains('\u{1b}'));
    client.answer = json!({ "action": "accept", "content": { "approve": true } });
    client.ok("sync_remote", push);
    assert_eq!(remote_tip(&t), t.git(&["rev-parse", "HEAD"]));
}

/// Newer clients answer by repeating the call.
#[test]
fn strict_mode_asks_newer_clients_through_the_result() {
    let t = seeded();
    t.add_origin();
    t.commit("a.txt", "2\n", "second");
    let mut client = Client::spawn(t.path(), &["--strict"]);
    let call = |answer: Value| {
        with(
            json!({
                "name": "sync_remote",
                "arguments": { "action": "push", "confirm": true },
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
                    "io.modelcontextprotocol/clientCapabilities": { "elicitation": { "form": {} } },
                }
            }),
            answer,
        )
    };
    let yes = json!({ "approve": { "action": "accept", "content": { "approve": true } } });
    let ask = |client: &mut Client| {
        let result = client.request("tools/call", call(json!({})));
        assert_eq!(result["resultType"], "input_required", "{result}");
        let question = &result["inputRequests"]["approve"]["params"]["message"];
        assert!(question.as_str().unwrap().contains("refs/heads/main"));
        result["requestState"].clone()
    };
    let refused = |client: &mut Client, answer: Value, code: &str| {
        let result = client.request("tools/call", call(answer));
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["structuredContent"]["error"]["code"], code, "{result}");
    };
    refused(
        &mut client,
        json!({ "inputResponses": yes, "requestState": "invented" }),
        "not_permitted",
    );
    let state = ask(&mut client);
    let no = json!({ "approve": { "action": "decline" } });
    refused(
        &mut client,
        json!({ "inputResponses": no, "requestState": state }),
        "not_permitted",
    );
    // An answer counts once, even when it was a refusal
    refused(
        &mut client,
        json!({ "inputResponses": yes, "requestState": state }),
        "not_permitted",
    );
    let state = ask(&mut client);
    t.commit("a.txt", "3\n", "not shown to anybody");
    refused(
        &mut client,
        json!({ "inputResponses": yes, "requestState": state }),
        "stale_plan",
    );
    assert_eq!(pushes(&t), 0);
    let state = ask(&mut client);
    let result = client.request(
        "tools/call",
        call(json!({ "inputResponses": yes, "requestState": state })),
    );
    assert_eq!(result["structuredContent"]["ok"], true, "{result}");
    assert_eq!(remote_tip(&t), t.git(&["rev-parse", "HEAD"]));
}

#[test]
fn of_two_commits_from_the_same_state_only_one_is_made() {
    let t = seeded();
    t.write("b.txt", "b\n");
    t.write("c.txt", "c\n");
    let mut clients: Vec<_> = ["b.txt", "c.txt"]
        .into_iter()
        .map(|path| {
            let mut client = Client::start(t.path(), &[]);
            let call = json!({ "message": path, "paths": [path], "only_paths": true });
            let plan = plan_of(&mut client, "commit_changes", &call);
            (client, with(call, json!({ "plan_id": plan })))
        })
        .collect();
    let results: Vec<(bool, Value)> = std::thread::scope(|scope| {
        let running: Vec<_> = clients
            .iter_mut()
            .map(|(client, call)| scope.spawn(|| client.call("commit_changes", call.clone())))
            .collect();
        running.into_iter().map(|thread| thread.join().unwrap()).collect()
    });
    let failed: Vec<_> = results.iter().filter(|(failed, _)| *failed).collect();
    assert_eq!(failed.len(), 1, "{results:?}");
    assert_eq!(failed[0].1["error"]["code"], "stale_plan");
    assert_eq!(t.git(&["rev-list", "--count", "HEAD"]), "2");
}

#[test]
fn a_request_id_stands_for_one_request() {
    let t = seeded();
    t.write("a.txt", "2\n");
    let call = json!({ "message": "secret plans", "paths": ["a.txt"], "request_id": "r1" });
    let first = Client::start(t.path(), &[]).ok("commit_changes", call.clone());
    // Another server process
    let mut client = Client::start(t.path(), &[]);
    let again = client.ok("commit_changes", call.clone());
    assert_eq!(
        (&again["commit"], &again["replayed"]),
        (&first["commit"], &json!(true))
    );
    let other = with(call, json!({ "message": "different" }));
    let before = untouched(&t);
    client.fails("commit_changes", other, "invalid_argument");
    assert_eq!(untouched(&t), before);
    let stored: String = std::fs::read_dir(t.path().join(".git/gitxium/requests"))
        .unwrap()
        .flatten()
        .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
        .collect();
    assert!(
        !stored.contains("secret plans") && !stored.contains("r1\""),
        "{stored}"
    );

    // A refusal before anything happened does not use the ID up
    let push = json!({ "action": "push", "request_id": "r2" });
    t.add_origin();
    client.fails("sync_remote", push.clone(), "confirmation_required");
    client.ok("sync_remote", with(push, json!({ "confirm": true })));

    // A merge that stopped is not started a second time
    t.git(&["switch", "-q", "-c", "other", "HEAD~1"]);
    t.commit("a.txt", "theirs\n", "theirs");
    t.git(&["switch", "-q", "main"]);
    let merge = json!({ "action": "merge", "revision": "other", "request_id": "r3" });
    let error = client.fails("integrate_changes", merge.clone(), "conflict");
    assert_eq!(error["undoable"], true);
    let entries = t.repo.journal(100).unwrap().len();
    let error = client.fails("integrate_changes", merge, "conflict");
    assert_eq!(error["replayed"], true);
    assert_eq!(t.repo.journal(100).unwrap().len(), entries);
}

/// T09: the commit is made, the connection breaks while pushing, the same request is made again.
#[cfg(unix)]
#[test]
fn a_push_that_arrived_before_the_connection_broke_is_recognized() {
    let t = seeded();
    let origin = t.add_origin();
    t.write("a.txt", "2\n");
    let mut client = Client::start(t.path(), &[]);
    let commit = json!({ "message": "m", "paths": ["a.txt"], "request_id": "c" });
    let id = client.ok("commit_changes", commit.clone())["commit"].clone();
    // Dies after the ref moved and before it could report that
    remote_hook(
        &origin,
        "reference-transaction",
        "[ \"$1\" = committed ] && kill -9 $PPID\nexit 0",
    );
    let push = json!({ "action": "push", "confirm": true, "request_id": "p" });
    let done = client.ok("sync_remote", push.clone());
    assert_eq!(done["verified"], "remote", "{done}");
    assert_eq!(remote_tip(&t), id.as_str().unwrap());
    let again = client.ok("sync_remote", push);
    assert_eq!(again["replayed"], true);
    assert_eq!(client.ok("commit_changes", commit)["commit"], id);
    assert_eq!(pushes(&t), 1);
    assert_eq!(t.git(&["rev-list", "--count", "HEAD"]), "2");
}

#[cfg(unix)]
#[test]
fn a_push_with_an_unknown_result_is_never_sent_again() {
    let t = seeded();
    let origin = t.add_origin();
    t.commit("a.txt", "2\n", "second");
    let head = t.git(&["rev-parse", "HEAD"]);
    let before = remote_tip(&t);
    let away = t.sibling("away.git");
    // The connection breaks after the update, and the remote cannot be reached any more
    remote_hook(
        &origin,
        "reference-transaction",
        &format!(
            "[ \"$1\" = committed ] || exit 0\nmv '{}' '{}'\nkill -9 $PPID",
            origin.display(),
            away.display()
        ),
    );
    let mut client = Client::start(t.path(), &[]);
    let push = json!({ "action": "push", "confirm": true, "request_id": "p" });
    let error = client.fails("sync_remote", push.clone(), "outcome_unknown");
    assert_eq!(error["outcome"], "unknown");
    assert_eq!(error["remote_checked"], false);
    assert!(error["journal_id"].is_string());
    // Still unreachable, now from another process
    let mut client = Client::start(t.path(), &[]);
    client.fails("sync_remote", push.clone(), "outcome_unknown");
    // The desktop app reads the same record
    assert_eq!(t.repo.pending_pushes()[0].updates[0].object, head);
    let status = client.ok("repo_status", json!({}));
    assert_eq!(status["pending_pushes"][0]["remote"], "origin");
    std::fs::remove_file(away.join("hooks/reference-transaction")).unwrap();
    std::fs::rename(&away, &origin).unwrap();
    let done = client.ok("sync_remote", push);
    assert_eq!(done["verified"], "remote");
    assert_eq!(remote_tip(&t), head);
    assert_ne!(head, before);
    assert_eq!(pushes(&t), 1);
    assert!(t.repo.pending_pushes().is_empty());

    // Broken off before anything moved: the remote was asked, and still nothing is sent again
    t.commit("a.txt", "3\n", "third");
    remote_hook(&origin, "pre-receive", "kill -9 $PPID");
    let push = json!({ "action": "push", "confirm": true, "request_id": "q" });
    let error = client.fails("sync_remote", push.clone(), "outcome_unknown");
    assert_eq!(error["remote_checked"], true, "{error}");
    assert_eq!(error["remote_state"]["refs"][0]["found"], head);
    std::fs::remove_file(origin.join("hooks/pre-receive")).unwrap();
    assert_eq!(t.repo.pending_pushes().len(), 1);
    let error = client.fails("sync_remote", push.clone(), "network");
    assert_eq!(error["outcome"], "not_sent");
    assert!(t.repo.pending_pushes().is_empty());
    client.fails("sync_remote", push, "network");
    assert_eq!(remote_tip(&t), head);
    assert_eq!(pushes(&t), 2);
    // A person or the agent decides to send it as a new request
    client.ok(
        "sync_remote",
        json!({ "action": "push", "confirm": true, "request_id": "q2" }),
    );
    assert_eq!(remote_tip(&t), t.git(&["rev-parse", "HEAD"]));
}

#[test]
fn a_push_without_a_connection_sends_nothing_and_can_be_repeated() {
    let t = seeded();
    let origin = t.add_origin();
    t.commit("a.txt", "2\n", "second");
    let away = t.sibling("away.git");
    let push = json!({ "action": "push", "confirm": true, "request_id": "p" });
    let mut client = Client::start(t.path(), &[]);
    std::fs::rename(&origin, &away).unwrap();
    let (failed, content) = client.call("sync_remote", push.clone());
    assert!(failed);
    assert_ne!(content["error"]["code"], "outcome_unknown");
    assert!(
        content["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("Nothing was sent")
    );
    assert_eq!(pushes(&t), 0);
    std::fs::rename(&away, &origin).unwrap();
    client.ok("sync_remote", push);
    assert_eq!(remote_tip(&t), t.git(&["rev-parse", "HEAD"]));
}

/// The server dies in the middle of a commit.
#[cfg(unix)]
#[test]
fn a_commit_interrupted_by_a_crash_is_not_made_twice() {
    let t = seeded();
    t.write("a.txt", "2\n");
    let marker = t.sibling("started");
    let done = t.sibling("done");
    remote_hook(
        &t.path().join(".git"),
        "pre-commit",
        &format!("touch '{}'\nsleep 1", marker.display()),
    );
    remote_hook(
        &t.path().join(".git"),
        "post-commit",
        &format!("touch '{}'", done.display()),
    );
    let call = json!({ "message": "m", "paths": ["a.txt"], "request_id": "c" });
    let wait = |path: &Path| {
        for _ in 0..600 {
            if path.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("{} did not appear", path.display());
    };
    let mut client = Client::start(t.path(), &[]);
    client.send(&json!({
        "jsonrpc": "2.0", "id": 99, "method": "tools/call",
        "params": { "name": "commit_changes", "arguments": call }
    }));
    wait(&marker);
    drop(client);
    // Git itself goes on
    wait(&done);
    let mut client = Client::start(t.path(), &[]);
    let error = client.fails("commit_changes", call, "outcome_unknown");
    assert!(error["hint"].as_str().unwrap().contains("journal entry"));
    assert_eq!(error["replayed"], true);
    assert_eq!(t.git(&["rev-list", "--count", "HEAD"]), "2");
}

/// The same contract on the command line, across processes.
#[test]
fn the_command_line_carries_out_plans_and_repeats_requests() {
    let t = seeded();
    t.write("a.txt", "staged by a person\n");
    t.git(&["add", "a.txt"]);
    t.write("b.txt", "1\n");
    let dry = ok(t.path(), &["commit", "-m", "b", "b.txt", "--dry-run"]);
    let plan = dry["plan_id"].as_str().unwrap().to_owned();
    t.write("b.txt", "2\n");
    let commit = |plan: &str| {
        vec![
            "commit".to_owned(),
            "-m".into(),
            "b".into(),
            "b.txt".into(),
            "--plan".into(),
            plan.to_owned(),
            "--request-id".into(),
            "x".into(),
        ]
    };
    let args = commit(&plan);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    fails(t.path(), &args, "stale_plan", 21);
    let dry = ok(t.path(), &["commit", "-m", "b", "b.txt", "--dry-run"]);
    let args = commit(dry["plan_id"].as_str().unwrap());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = ok(t.path(), &args);
    assert_eq!(ok(t.path(), &args)["commit"], done["commit"]);
    assert_eq!(t.git(&["rev-list", "--count", "HEAD"]), "2");
    assert_eq!(t.git(&["show", ":a.txt"]), "staged by a person");
    fails(
        t.path(),
        &["commit", "-m", "other", "--request-id", "x"],
        "invalid_argument",
        2,
    );
    let text = run(t.path(), &["unstage", "a.txt", "--dry-run"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("plan: gxp1."));
}

#[test]
fn a_push_that_arrived_in_part_says_so() {
    let t = seeded();
    t.add_origin();
    t.git(&["push", "-q", "origin", "HEAD:refs/tags/v1", "HEAD:refs/tags/v0"]);
    t.git(&["tag", "v0"]);
    t.commit("a.txt", "2\n", "second");
    t.git(&["tag", "v1"]);
    t.git(&["tag", "v2"]);
    let mut client = Client::start(t.path(), &[]);
    let push = json!({ "action": "push", "tags_only": true, "confirm": true, "request_id": "p" });
    let error = client.fails("sync_remote", push.clone(), "already_exists");
    assert_eq!(error["outcome"], "partly_sent", "{error}");
    let refs = error["remote_state"]["refs"].as_array().unwrap();
    // The one the remote had all along is not counted
    assert_eq!(refs.len(), 2, "{error}");
    let error = client.fails("sync_remote", push, "already_exists");
    assert_eq!(error["replayed"], true);
    assert_eq!(pushes(&t), 1);
}

#[cfg(unix)]
#[test]
fn a_push_that_broke_between_two_addresses_is_not_called_unsent() {
    let t = seeded();
    let origin = t.add_origin();
    let second = t.sibling("second.git");
    let place = |path: &std::path::Path| path.to_string_lossy().into_owned();
    t.git(&["clone", "-q", "--bare", &place(&origin), &place(&second)]);
    for path in [&origin, &second] {
        t.git(&["remote", "set-url", "--add", "--push", "origin", &place(path)]);
    }
    t.commit("a.txt", "2\n", "second");
    remote_hook(&second, "pre-receive", "kill -9 $PPID");
    let mut client = Client::start(t.path(), &[]);
    let push = json!({ "action": "push", "confirm": true, "request_id": "p" });
    client.fails("sync_remote", push.clone(), "outcome_unknown");
    let error = client.fails("sync_remote", push, "network");
    assert_eq!(error["outcome"], "partly_sent", "{error}");
}

#[cfg(unix)]
#[test]
fn the_next_push_first_asks_about_an_open_one() {
    let t = seeded();
    let origin = t.add_origin();
    t.commit("a.txt", "2\n", "second");
    remote_hook(&origin, "pre-receive", "kill -9 $PPID");
    let mut client = Client::start(t.path(), &[]);
    let push = json!({ "action": "push", "confirm": true });
    let error = client.fails("sync_remote", push, "outcome_unknown");
    let hint = error["hint"].as_str().unwrap();
    assert!(hint.contains("first asks"), "{hint}");
    // Whoever left the question open, nothing is sent until the remote has answered
    let origin_away = t.sibling("away.git");
    let push = json!({ "action": "push", "confirm": true });
    let preview = client.ok("sync_remote", json!({ "action": "push", "dry_run": true }));
    let notes = preview["preview"]["notes"].to_string();
    assert!(notes.contains("unknown result"), "{notes}");
    std::fs::rename(&origin, &origin_away).unwrap();
    let (failed, _) = client.call("sync_remote", push.clone());
    assert!(failed);
    assert_eq!(t.repo.pending_pushes().len(), 1);
    std::fs::rename(&origin_away, &origin).unwrap();
    std::fs::remove_file(origin.join("hooks/pre-receive")).unwrap();
    client.ok("sync_remote", push);
    assert!(t.repo.pending_pushes().is_empty());
    assert_eq!(remote_tip(&t), t.git(&["rev-parse", "HEAD"]));
}

/// The description of what goes away comes from core, as in the desktop app.
#[test]
fn previews_include_the_complete_effect() {
    let t = seeded();
    t.git(&["switch", "-q", "-c", "gone"]);
    t.commit("n.txt", "n\n", "only here");
    t.git(&["switch", "-q", "main"]);
    t.write("a.txt", "x\n");
    t.write("new.txt", "new\n");
    let mut client = Client::start(t.path(), &[]);
    let mut impact = |tool: &str, call: Value| {
        let data = client.ok(tool, with(call, json!({ "dry_run": true })));
        data["preview"]["impact"].clone()
    };
    let discard = impact("discard_changes", json!({ "all": true }));
    assert_eq!(discard["counts"]["overwritten"], 1);
    assert_eq!(discard["counts"]["untracked"], 1);
    let delete = json!({ "action": "delete", "name": "gone", "force": true });
    let delete = impact("manage_branches", delete);
    assert_eq!(delete["refs"][0]["orphaned"], 1);
    t.repo.stage(&["a.txt".into()]).unwrap();
    let undo = impact("undo_operation", json!({ "action": "undo" }));
    assert_eq!(undo["reverts"][0]["action"], "stage");

    let checkpoint = t.repo.checkpoint("here").unwrap();
    t.write("a.txt", "later\n");
    let restore = json!({ "action": "restore", "id": checkpoint.id });
    let plan = plan_of(&mut client, "undo_operation", &restore);
    // Not something the restore would bring back, but it would overwrite it
    t.write("a.txt", "much later\n");
    let old = with(restore.clone(), json!({ "plan_id": plan }));
    client.fails("undo_operation", old, "stale_plan");
    assert_eq!(t.read("a.txt"), "much later\n");
    let plan = plan_of(&mut client, "undo_operation", &restore);
    let done = client.ok("undo_operation", with(restore, json!({ "plan_id": plan })));
    assert_eq!(done["entry"]["action"], "restore");
    assert_eq!(t.read("a.txt"), "x\n");
    // A session that may only read does not even write to GitXium's own folder
    let mut reader = Client::start(t.path(), &["--policy", "read-only"]);
    let undo = json!({ "action": "undo", "dry_run": true });
    let preview = reader.ok("undo_operation", undo)["preview"].clone();
    assert!(preview["impact"].is_null() && preview["notes"].to_string().contains("not listed"));
}
