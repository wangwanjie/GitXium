//! Contract of the tools for single blocks, files, commits and tags.

use gitxium_core::{Repository, model::Actor, testing::TestRepo};
use serde_json::{Value, json};

use super::{
    Client,
    common::{fails, ok},
    seeded,
};

fn lines(first: &str, last: &str) -> String {
    format!("{first}\n{}{last}\n", "same\n".repeat(20))
}

fn with(mut call: Value, extra: Value) -> Value {
    for (name, value) in extra.as_object().unwrap() {
        call[name] = value.clone();
    }
    call
}

/// Previews a call and makes sure that nothing changed by that.
fn preview(t: &TestRepo, client: &mut Client, tool: &str, call: &Value) -> (Value, Value) {
    let before = state(t);
    let data = client.ok(tool, with(call.clone(), json!({ "dry_run": true })));
    assert_eq!(state(t), before, "{tool} {call}");
    (data["plan_id"].clone(), data["preview"].clone())
}

fn state(t: &TestRepo) -> (String, String, String, usize) {
    (
        t.git(&["for-each-ref", "--exclude=refs/gitxium"]),
        t.git(&["ls-files", "-s"]),
        t.git(&["diff"]) + &t.git(&["status", "--porcelain"]),
        t.repo.journal(200).unwrap().len(),
    )
}

/// The call is refused and leaves everything alone.
fn refused(t: &TestRepo, client: &mut Client, tool: &str, call: Value, code: &str) -> Value {
    let before = state(t);
    let error = client.fails(tool, call, code);
    assert_eq!(state(t), before);
    assert!(error["hint"].is_string() || code == "invalid_argument", "{error}");
    error
}

fn subjects(commits: &Value) -> Vec<&str> {
    let commits = commits.as_array().unwrap().iter();
    commits.filter_map(|commit| commit["subject"].as_str()).collect()
}

#[test]
fn blocks_and_lines_are_staged_exactly_as_listed() {
    let t = TestRepo::new();
    t.commit("f", &lines("a", "z"), "first");
    t.write("f", format!("top\n{}", lines("A", "Z")));
    let mut client = Client::start(t.path(), &[]);
    let listed = client.ok("get_blocks", json!({ "path": "f" }));
    assert_eq!(
        (&listed["total_blocks"], &listed["next_cursor"]),
        (&json!(2), &Value::Null)
    );
    assert_eq!(listed["blocks"][0]["lines"][0]["sign"], "-");
    let version = &listed["version"];

    let call = json!({ "path": "f", "version": version, "blocks": [1] });
    let (plan, shown) = preview(&t, &mut client, "stage_blocks", &call);
    assert_eq!(shown["summary"], "stage 1 block(s) of f");
    let go = with(call.clone(), json!({ "plan_id": plan, "request_id": "s1" }));
    let done = client.ok("stage_blocks", go.clone());
    assert_eq!(
        (&done["action"], &done["undoable"]),
        (&json!("stage.lines"), &json!(true))
    );
    assert_eq!(t.git(&["show", ":f"]) + "\n", lines("a", "Z"));
    let disk = t.read("f");
    assert_eq!(client.ok("stage_blocks", go)["replayed"], true);
    // What was block 1 is gone from the list, and its number must not hit anything else
    refused(&t, &mut client, "stage_blocks", call, "stale_plan");

    // One new line of the three changed ones
    let listed = client.ok("get_blocks", json!({ "path": "f" }));
    let call = json!({ "path": "f", "version": listed["version"], "lines": [[0, 1]] });
    assert_eq!(listed["blocks"][0]["lines"][1]["text"], "top");
    client.ok("stage_blocks", call);
    assert_eq!(
        t.git(&["show", ":f"]) + "\n",
        format!("a\ntop\n{}", &lines("a", "Z")[2..])
    );

    // And back again
    let staged = client.ok("get_blocks", json!({ "path": "f", "staged": true }));
    assert_eq!(staged["total_blocks"], 2);
    let call = json!({ "path": "f", "version": staged["version"], "blocks": [0, 1], "unstage": true });
    client.ok("stage_blocks", call);
    assert_eq!(t.git(&["diff", "--cached"]), "");
    assert_eq!(t.read("f"), disk, "the file on disk never changes");
    assert_eq!(t.repo.journal(1).unwrap()[0].actor, Actor::Agent);
}

#[test]
fn a_choice_of_blocks_has_to_be_complete_and_current() {
    let t = TestRepo::new();
    t.commit("f", &lines("a", "z"), "first");
    t.write("f", lines("A", "Z"));
    let mut client = Client::start(t.path(), &[]);
    let listed = client.ok("get_blocks", json!({ "path": "f" }));
    let version = listed["version"].clone();
    for wrong in [
        json!({}),
        json!({ "blocks": [2] }),
        json!({ "blocks": [0], "lines": [[0, 0]] }),
        json!({ "lines": [[0, 2]] }),
        json!({ "lines": [[0, 99]] }),
    ] {
        let call = with(json!({ "path": "f", "version": version }), wrong);
        refused(&t, &mut client, "stage_blocks", call, "invalid_argument");
    }
    client.fails("get_blocks", json!({ "path": "../f" }), "invalid_argument");
    client.fails("get_blocks", json!({ "path": "nothing" }), "not_found");

    let call = json!({ "path": "f", "version": version, "blocks": [1] });
    let (plan, _) = preview(&t, &mut client, "stage_blocks", &call);
    // A person edits the other block; the number would still fit
    t.write("f", lines("AA", "Z"));
    let error = refused(
        &t,
        &mut client,
        "stage_blocks",
        with(call.clone(), json!({ "plan_id": plan })),
        "stale_plan",
    );
    assert!(error["message"].as_str().unwrap().contains("blocks"), "{error}");
    refused(&t, &mut client, "stage_blocks", call.clone(), "stale_plan");

    // Shown with replacement characters, which must not end up in the index
    t.write("latin", [b"caf\xe9\n".as_slice(), b"x\n"].concat());
    let latin = client.ok("get_blocks", json!({ "path": "latin" }));
    assert_eq!(latin["lossy"], true);
    let latin = json!({ "path": "latin", "version": latin["version"], "blocks": [0], "dry_run": true });
    refused(&t, &mut client, "stage_blocks", latin, "invalid_argument");

    let mut reader = Client::start(t.path(), &["--policy", "read-only"]);
    reader.ok("get_blocks", json!({ "path": "f" }));
    refused(&t, &mut reader, "stage_blocks", call.clone(), "not_permitted");
    let mut narrow = Client::start(t.path(), &["--allow-tool", "stage_files"]);
    refused(&t, &mut narrow, "stage_blocks", call, "not_permitted");
}

#[test]
fn long_listings_come_in_pages_of_one_version() {
    let t = TestRepo::new();
    let text = |last: &str| (0..900).map(|n| format!("{n}\n")).collect::<String>() + last;
    t.commit("other", "1\n", "first");
    t.write("new", text(""));
    let mut client = Client::start(t.path(), &[]);
    let mut call = json!({ "path": "new" });
    let mut seen = vec![];
    loop {
        let page = client.ok("get_blocks", call.clone());
        for line in page["blocks"][0]["lines"].as_array().unwrap() {
            assert_eq!(line["line"], json!(seen.len()));
            seen.push(line["text"].as_str().unwrap().to_owned());
        }
        if page["next_cursor"].is_null() {
            break;
        }
        call["cursor"] = page["next_cursor"].clone();
    }
    assert_eq!(seen.len(), 900);
    assert_eq!(seen[899], "899");
    t.write("new", text("more\n"));
    client.fails("get_blocks", call, "stale_plan");
}

/// `topic` changes `f` and adds `t`, `main` goes on with `m`.
fn diverged() -> TestRepo {
    let t = TestRepo::new();
    t.commit("f", &lines("a", "z"), "base");
    t.git(&["switch", "-q", "-c", "topic"]);
    t.commit("f", &lines("A", "z"), "top");
    t.commit("f", &lines("A", "Z"), "bottom");
    t.commit("t", "topic\n", "add t");
    t.git(&["switch", "-q", "main"]);
    t.commit("m", "main\n", "add m");
    t
}

#[test]
fn two_places_are_compared_in_both_senses() {
    let t = diverged();
    let mut client = Client::start(t.path(), &["--policy", "read-only"]);
    let names = |data: &Value| -> Vec<String> {
        let items = data["files"]["items"].as_array().unwrap().iter();
        items
            .map(|file| file["path"].as_str().unwrap().to_owned())
            .collect()
    };
    let call = json!({ "from": "main", "to": "topic" });
    let contents = client.ok("compare_versions", call.clone());
    assert_eq!(names(&contents), ["f", "m", "t"]);
    assert_eq!(
        (&contents["commits_only_in_from"], &contents["commits_only_in_to"]),
        (&json!(1), &json!(3))
    );
    let since = client.ok(
        "compare_versions",
        with(call.clone(), json!({ "since_split": true })),
    );
    assert_eq!(names(&since), ["f", "t"]);
    assert_eq!(since["base"], t.git(&["rev-parse", "main~"]).as_str());

    // With work that is not committed, and page by page
    t.write("m", "changed\n");
    t.write("untracked", "1\n");
    let call = json!({ "from": "topic", "to_local": "worktree", "patch": true, "max_lines": 5 });
    let first = client.ok("compare_versions", call.clone());
    assert_eq!(first["untracked_not_compared"], 1);
    assert_eq!(first["total_files"], 3);
    let next = with(call, json!({ "cursor": first["next_cursor"] }));
    client.ok("compare_versions", next.clone());
    t.write("m", "changes\n");
    client.fails("compare_versions", next, "stale_plan");
    let index = client.ok("compare_versions", json!({ "from": "HEAD", "to_local": "index" }));
    assert_eq!(index["files"]["total"], 0);

    for bad in [
        json!({ "from": "main" }),
        json!({ "from": "main", "to": "topic", "to_local": "index" }),
        json!({ "from": "--all", "to": "topic" }),
    ] {
        client.fails("compare_versions", bad, "invalid_argument");
    }
    t.git(&["checkout", "-q", "--", "m"]);
    t.git(&["switch", "-q", "--orphan", "alone"]);
    t.git(&["commit", "-q", "--allow-empty", "-m", "alone"]);
    let apart = json!({ "from": "main", "to": "alone", "since_split": true });
    let apart = client.ok("compare_versions", apart);
    assert!(apart["note"].as_str().unwrap().contains("no common ancestor"));
}

#[test]
fn one_file_comes_back_and_nothing_else_changes() {
    let t = seeded();
    t.commit("a.txt", "new\n", "second");
    t.write("a.txt", "draft\n");
    t.write("b.txt", "other\n");
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "path": "a.txt", "revision": "HEAD~" });
    let (plan, shown) = preview(&t, &mut client, "restore_file", &call);
    let file = &shown["impact"]["files"][0];
    assert_eq!(
        (&file["effect"], &file["uncommitted"]),
        (&json!("overwritten"), &json!(true))
    );
    // Another file is none of its business
    t.write("b.txt", "edited\n");
    let done = client.ok("restore_file", with(call.clone(), json!({ "plan_id": plan })));
    assert_eq!(done["action"], "restore_file");
    assert_eq!(t.read("a.txt"), "one\ntwo\nthree\n");
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "second");
    client.ok("undo_operation", json!({ "action": "undo" }));
    assert_eq!(t.read("a.txt"), "draft\n");

    // The version is the one that was shown, even when the name means another one now
    let (plan, _) = preview(&t, &mut client, "restore_file", &call);
    let go = with(call.clone(), json!({ "plan_id": plan }));
    t.write("a.txt", "more draft\n");
    refused(&t, &mut client, "restore_file", go, "stale_plan");
    let (plan, _) = preview(&t, &mut client, "restore_file", &call);
    t.git(&["commit", "-q", "--allow-empty", "-m", "third"]);
    let go = with(call.clone(), json!({ "plan_id": plan }));
    refused(&t, &mut client, "restore_file", go, "stale_plan");
    assert_eq!(t.read("a.txt"), "more draft\n");

    let staged = json!({ "path": "a.txt", "revision": "HEAD~2", "staged": true });
    client.ok("restore_file", staged);
    assert_eq!(t.git(&["show", ":a.txt"]), "one\ntwo\nthree");
    assert_eq!(t.read("a.txt"), "more draft\n");

    for (path, code) in [("missing", "not_found"), ("../a.txt", "invalid_argument")] {
        let call = json!({ "path": path, "revision": "HEAD" });
        refused(&t, &mut client, "restore_file", call, code);
    }
}

#[test]
fn several_commits_are_copied_in_order_and_taken_back() {
    let t = diverged();
    let ids: Vec<String> = ["topic", "topic~", "topic~2"]
        .iter()
        .map(|name| t.git(&["rev-parse", name]))
        .collect();
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "action": "cherry_pick", "commits": [ids[0], ids[2]] });
    let (plan, shown) = preview(&t, &mut client, "replay_commits", &call);
    assert_eq!(subjects(&shown["commits"]), ["top", "add t"]);
    let gaps = shown["plan"]["not_covered"].to_string();
    assert!(gaps.contains("Conflicts") && gaps.contains("secrets"), "{gaps}");
    let go = with(call.clone(), json!({ "plan_id": plan, "request_id": "pick" }));
    let done = client.ok("replay_commits", go.clone());
    assert_eq!(done["action"], "cherry_pick");
    assert_eq!(t.git(&["log", "-3", "--format=%s"]), "add t\ntop\nadd m");
    assert_eq!(client.ok("replay_commits", go.clone())["replayed"], true);
    assert_eq!(t.git(&["rev-list", "--count", "HEAD"]), "4");
    let again = with(go, json!({ "request_id": "other" }));
    refused(&t, &mut client, "replay_commits", again, "stale_plan");

    let call = json!({ "action": "revert", "commits": ["HEAD", "HEAD~"] });
    let (plan, _) = preview(&t, &mut client, "replay_commits", &call);
    client.ok("replay_commits", with(call, json!({ "plan_id": plan })));
    assert_eq!(t.git(&["diff", "HEAD~4", "HEAD"]), "");
    client.ok("undo_operation", json!({ "action": "undo" }));
    assert_eq!(t.git(&["rev-list", "--count", "HEAD"]), "4");

    for (commits, code) in [
        (json!([]), "invalid_argument"),
        (json!(["HEAD~2"]), "invalid_argument"),
        (json!(["--all"]), "invalid_argument"),
        (json!(["nothing"]), "not_found"),
    ] {
        let call = json!({ "action": "cherry_pick", "commits": commits });
        refused(&t, &mut client, "replay_commits", call, code);
    }
    // The draft of a person is not touched, nor is a branch that is off limits
    t.write("f", "draft\n");
    let call = json!({ "action": "cherry_pick", "commits": [ids[1]] });
    refused(&t, &mut client, "replay_commits", call.clone(), "dirty_worktree");
    t.git(&["checkout", "-q", "--", "f"]);
    let mut guarded = Client::start(t.path(), &["--protect-branch", "main"]);
    refused(&t, &mut guarded, "replay_commits", call, "not_permitted");
}

#[test]
fn a_conflict_while_copying_is_resolved_with_the_other_tools() {
    let t = diverged();
    t.commit("f", &lines("mine", "z"), "clash");
    let head = t.git(&["rev-parse", "HEAD"]);
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "action": "cherry_pick", "commits": ["topic~2", "topic"], "request_id": "x" });
    let error = client.fails("replay_commits", call.clone(), "conflict");
    assert_eq!(error["changed"], true);
    assert_eq!(client.fails("replay_commits", call, "conflict")["replayed"], true);
    assert_eq!(client.ok("repo_status", json!({}))["ongoing"], "cherry_pick");
    client.ok("resolve_conflict", json!({ "path": "f", "resolution": "theirs" }));
    client.ok("integrate_changes", json!({ "action": "continue" }));
    assert_eq!(t.git(&["log", "-2", "--format=%s"]), "add t\ntop");

    t.git(&["reset", "-q", "--hard", &head]);
    let call = json!({ "action": "cherry_pick", "commits": ["topic~2"] });
    client.fails("replay_commits", call, "conflict");
    client.ok("integrate_changes", json!({ "action": "abort" }));
    assert_eq!(t.git(&["rev-parse", "main"]), head);
    assert_eq!(t.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_merge_commit_needs_the_side_to_compare_with() {
    let t = diverged();
    t.git(&["merge", "-q", "--no-edit", "topic"]);
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "action": "revert", "commits": ["HEAD"] });
    let error = refused(
        &t,
        &mut client,
        "replay_commits",
        call.clone(),
        "invalid_argument",
    );
    assert!(error["message"].as_str().unwrap().contains("mainline"));
    let both = json!({ "action": "revert", "commits": ["HEAD", "topic"], "mainline": 1 });
    refused(&t, &mut client, "replay_commits", both, "invalid_argument");
    let third = with(call.clone(), json!({ "mainline": 3 }));
    refused(&t, &mut client, "replay_commits", third, "invalid_argument");
    client.ok("replay_commits", with(call, json!({ "mainline": 1 })));
    assert_eq!(t.git(&["ls-files"]), "f\nm");
}

#[test]
fn a_tag_is_new_and_stays_local() {
    let t = seeded();
    let first = t.git(&["rev-parse", "HEAD"]);
    t.add_origin();
    t.commit("a.txt", "2\n", "second");
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "name": "v1", "target": "HEAD~", "message": "One\n\n# not a comment" });
    let (plan, shown) = preview(&t, &mut client, "create_tag", &call);
    assert_eq!(subjects(&shown["commits"]), ["first"]);
    client.ok("create_tag", with(call.clone(), json!({ "plan_id": plan })));
    assert_eq!(t.git(&["rev-parse", "v1^{commit}"]), first);
    assert!(
        t.git(&["tag", "-l", "--format=%(contents)", "v1"])
            .contains("# not a comment")
    );
    assert_eq!(t.git(&["ls-remote", "--tags", "origin"]), "");
    client.fails(
        "create_tag",
        with(call, json!({ "dry_run": true })),
        "already_exists",
    );
    // A plain "origin/main" has to go on meaning the remote branch
    client.fails("create_tag", json!({ "name": "origin/main" }), "already_exists");
    client.ok("undo_operation", json!({ "action": "undo" }));
    assert_eq!(t.git(&["tag"]), "");

    // Somebody else takes the name, or HEAD moves on
    let call = json!({ "name": "v2" });
    let (plan, _) = preview(&t, &mut client, "create_tag", &call);
    t.git(&["tag", "v2", &first]);
    let go = with(call.clone(), json!({ "plan_id": plan }));
    refused(&t, &mut client, "create_tag", go, "stale_plan");
    t.git(&["tag", "-d", "v2"]);
    let (plan, _) = preview(&t, &mut client, "create_tag", &call);
    t.commit("a.txt", "3\n", "third");
    refused(
        &t,
        &mut client,
        "create_tag",
        with(call, json!({ "plan_id": plan })),
        "stale_plan",
    );
    // The name of a branch would mean the tag from then on
    let shadow = json!({ "name": "main", "target": "HEAD~" });
    refused(&t, &mut client, "create_tag", shadow, "already_exists");
    for name in ["", "-d", "a..b", "a b"] {
        let call = json!({ "name": name, "dry_run": true });
        refused(&t, &mut client, "create_tag", call, "invalid_argument");
    }
}

/// `base` is on the remote; three commits follow.
fn attempts() -> (TestRepo, Vec<String>) {
    let t = TestRepo::new();
    t.commit("base", "1\n", "base");
    t.add_origin();
    let ids = [
        ("a", "1\n", "add a"),
        ("b", "1\n", "add b"),
        ("a", "2\n", "fix a"),
    ]
    .map(|(path, text, message)| t.commit(path, text, message));
    (t, ids.to_vec())
}

fn step(action: &str, commit: &str) -> Value {
    json!({ "action": action, "commit": commit })
}

#[test]
fn a_rewrite_does_what_the_preview_says() {
    let (t, ids) = attempts();
    let tree = t.git(&["rev-parse", "HEAD^{tree}"]);
    let mut client = Client::start(t.path(), &[]);
    let listed = client.ok("get_rewrite_plan", json!({ "base": "HEAD~3" }));
    assert_eq!(
        (&listed["can_rewrite"], &listed["published"]),
        (&json!(true), &json!(0))
    );
    let known: Vec<_> = listed["commits"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| commit["id"].as_str().unwrap())
        .collect();
    assert_eq!(known, ids);

    let reworded = with(step("reword", &ids[1]), json!({ "message": "Add b\n\nWhy." }));
    let steps = json!([step("pick", &ids[0]), step("fixup", &ids[2]), reworded]);
    let call = json!({ "base": "HEAD~3", "steps": steps });
    let (plan, shown) = preview(&t, &mut client, "rewrite_commits", &call);
    let result = shown["resulting_commits"].as_array().unwrap();
    assert_eq!(result.len(), 2);
    assert_eq!(result[0]["commits"], json!([ids[0], ids[2]]));
    assert_eq!(result[1]["message"], "Add b\n\nWhy.");
    assert_eq!(
        (&shown["risk"], &shown["undoable"]),
        (&json!("caution"), &json!(true))
    );

    let done = client.ok("rewrite_commits", with(call.clone(), json!({ "plan_id": plan })));
    assert_eq!(subjects(&done["commits"]), ["add a", "Add b"]);
    assert_eq!(done["same_files"], true);
    assert_eq!(t.git(&["rev-parse", "HEAD^{tree}"]), tree);
    client.ok("undo_operation", json!({ "action": "undo" }));
    assert_eq!(t.git(&["rev-parse", "HEAD"]), ids[2]);

    // Another plan, and then the branch moves on
    let (plan, _) = preview(&t, &mut client, "rewrite_commits", &call);
    t.commit("c", "1\n", "add c");
    let go = with(call.clone(), json!({ "plan_id": plan }));
    refused(&t, &mut client, "rewrite_commits", go, "stale_plan");
    // The same words now mean a later base, which has the first commit no more
    let error = refused(&t, &mut client, "rewrite_commits", call, "invalid_argument");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("not one of the commits")
    );
}

#[test]
fn unsafe_rewrites_are_refused() {
    let (t, ids) = attempts();
    let mut client = Client::start(t.path(), &[]);
    let picks = |ids: &[String]| ids.iter().map(|id| step("pick", id)).collect::<Vec<_>>();
    let base = t.git(&["rev-parse", "HEAD~3"]);
    let bad = |steps: Value| json!({ "base": base, "steps": steps });
    let no_message = json!([
        step("reword", &ids[0]),
        step("pick", &ids[1]),
        step("pick", &ids[2])
    ]);
    for steps in [
        json!([]),
        json!(picks(&ids[..2])),
        json!([picks(&ids), picks(&ids[..1])].concat()),
        json!([
            step("fixup", &ids[0]),
            step("pick", &ids[1]),
            step("pick", &ids[2])
        ]),
        json!([step("pick", "HEAD"), step("pick", &ids[0]), step("pick", &ids[1])]),
        no_message,
    ] {
        refused(&t, &mut client, "rewrite_commits", bad(steps), "invalid_argument");
    }
    let mut turned = picks(&ids);
    turned.reverse();
    let call = bad(json!(turned));
    t.write("a", "draft\n");
    let listed = client.ok("get_rewrite_plan", json!({ "base": base }));
    assert_eq!(listed["can_rewrite"], false);
    refused(&t, &mut client, "rewrite_commits", call.clone(), "dirty_worktree");
    t.git(&["checkout", "-q", "--", "a"]);
    let mut guarded = Client::start(t.path(), &["--protect-branch", "main"]);
    refused(&t, &mut guarded, "rewrite_commits", call.clone(), "not_permitted");
    // The fix before what it fixes
    client.fails("rewrite_commits", call, "conflict");
    client.ok("integrate_changes", json!({ "action": "abort" }));
    assert_eq!(t.git(&["rev-parse", "main"]), ids[2]);
}

#[test]
fn a_rewrite_keeps_merges() {
    let t = TestRepo::new();
    t.commit("a", "1\n", "Base");
    t.git(&["switch", "-qc", "side"]);
    let side = t.commit("s", "1\n", "Side");
    t.git(&["switch", "-q", "main"]);
    let first = t.commit("b", "1\n", "Frist");
    t.git(&["merge", "-q", "--no-ff", "-m", "Join", "side"]);
    let last = t.commit("c", "1\n", "Last");
    let tree = t.git(&["rev-parse", "HEAD^{tree}"]);
    let mut client = Client::start(t.path(), &[]);
    let listed = client.ok("get_rewrite_plan", json!({ "base": "HEAD~3" }));
    assert_eq!(listed["can_rewrite"], true, "{listed}");
    let commits = listed["commits"]["items"].as_array().unwrap().clone();
    let steps = |action: &str, on: &str| -> Vec<Value> {
        let commits = commits.iter().map(|commit| commit["id"].as_str().unwrap());
        commits
            .map(|id| match id == on {
                true if action == "reword" => with(step(action, id), json!({ "message": "First" })),
                true => step(action, id),
                false => step("pick", id),
            })
            .collect()
    };
    let merge = commits.iter().find(|commit| commit["merge"] == true).unwrap();
    let merge = merge["id"].as_str().unwrap();
    for (action, on) in [("drop", merge), ("fixup", last.as_str())] {
        let call = json!({ "base": "HEAD~3", "steps": steps(action, on) });
        refused(&t, &mut client, "rewrite_commits", call, "invalid_argument");
    }
    let call = json!({ "base": "HEAD~3", "steps": steps("reword", &first) });
    client.ok("rewrite_commits", call);
    assert_eq!(
        t.git(&["log", "--first-parent", "--format=%s"]),
        "Last\nJoin\nFirst\nBase"
    );
    assert_eq!(t.git(&["rev-parse", "HEAD~1^2"]), side);
    assert_eq!(t.git(&["rev-parse", "HEAD^{tree}"]), tree);
}

#[test]
fn rewriting_published_commits_needs_consent() {
    let (t, ids) = attempts();
    t.git(&["push", "-q", "origin", "main"]);
    let steps = json!([step("pick", &ids[1]), step("drop", &ids[2])]);
    let call = json!({ "base": ids[0], "steps": steps });
    let mut client = Client::start(t.path(), &[]);
    let error = refused(
        &t,
        &mut client,
        "rewrite_commits",
        call.clone(),
        "confirmation_required",
    );
    let notes = error["preview"]["notes"].to_string();
    assert!(
        notes.contains("2 of these commits are on a remote") && notes.contains("go away"),
        "{notes}"
    );

    let confirmed = with(call, json!({ "confirm": true }));
    let mut strict = Client::start(t.path(), &["--strict"]);
    refused(
        &t,
        &mut strict,
        "rewrite_commits",
        confirmed.clone(),
        "not_permitted",
    );
    let mut strict = Client::start_with(t.path(), &["--strict"], json!({ "elicitation": {} }));
    strict.answer = json!({ "action": "decline" });
    refused(
        &t,
        &mut strict,
        "rewrite_commits",
        confirmed.clone(),
        "not_permitted",
    );
    let question = strict.asked[0].clone();
    assert!(
        question.contains("Commit: \"fix a\"") && question.contains("Becomes: \"add b\""),
        "{question}"
    );
    assert!(question.contains("go away"), "{question}");
    strict.answer = json!({ "action": "accept", "content": { "approve": true } });
    let remote = t.git(&["ls-remote", "origin"]);
    let done = strict.ok("rewrite_commits", confirmed);
    assert_eq!(done["undoable"], true);
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "add b");
    assert_eq!(t.git(&["ls-remote", "origin"]), remote);
}

/// Another task's work can be used in a worktree of one's own, but never accepted for the user.
#[test]
fn an_agent_takes_parts_into_its_own_worktree_only() {
    let t = diverged();
    let mut home = Client::start(t.path(), &[]);
    let whole = json!({ "branch": "topic", "paths": ["t"] });
    refused(&t, &mut home, "take_from_branch", whole.clone(), "not_permitted");
    let dry = with(whole.clone(), json!({ "dry_run": true }));
    refused(&t, &mut home, "take_from_branch", dry, "not_permitted");

    let folder = t.sibling("own");
    let head = t.git(&["rev-parse", "HEAD"]);
    t.repo.add_task_worktree(&folder, "own", &head).unwrap();
    let own = Repository::open(&folder).unwrap();
    let main_folder = state(&t);
    let mut client = Client::start(&folder, &[]);
    let read = |path: &str| std::fs::read_to_string(folder.join(path)).unwrap();
    client.ok("take_from_branch", whole.clone());
    assert_eq!(read("t"), "topic\n");

    let listed = client.ok("get_blocks", json!({ "path": "f", "branch": "topic" }));
    let part = json!({ "branch": "topic", "paths": ["f"], "version": listed["version"], "blocks": [1] });
    let data = client.ok("take_from_branch", with(part.clone(), json!({ "dry_run": true })));
    assert_eq!(data["preview"]["taken"][0]["path"], "f");
    assert_eq!(read("f"), lines("a", "z"));
    client.ok(
        "take_from_branch",
        with(part.clone(), json!({ "plan_id": data["plan_id"] })),
    );
    assert_eq!(read("f"), lines("a", "Z"));
    client.fails("take_from_branch", part.clone(), "conflict");
    client.ok("undo_operation", json!({ "action": "undo" }));

    // The other agent went on in the meantime
    let data = client.ok("take_from_branch", with(part.clone(), json!({ "dry_run": true })));
    t.git(&["branch", "-q", "-f", "topic", "topic~2"]);
    let go = with(part, json!({ "plan_id": data["plan_id"] }));
    client.fails("take_from_branch", go, "stale_plan");
    for (call, code) in [
        (json!({ "branch": "topic", "paths": ["m"] }), "not_found"),
        (json!({ "branch": "nothing", "paths": ["f"] }), "not_found"),
        (json!({ "branch": "../x", "paths": ["f"] }), "invalid_argument"),
        (json!({ "branch": "topic", "paths": [] }), "invalid_argument"),
    ] {
        client.fails("take_from_branch", call, code);
    }

    // Nothing was committed, answered or done in the main folder
    let after = state(&t);
    assert_eq!(
        (&after.1, &after.2, after.3),
        (&main_folder.1, &main_folder.2, main_folder.3)
    );
    assert_eq!(own.journal(1).unwrap()[0].actor, Actor::Agent);
    assert!(own.own_notes().unwrap().notes.is_empty());
}

#[test]
fn the_command_line_offers_the_same() {
    let t = diverged();
    t.write("f", lines("1", "2"));
    let listed = ok(t.path(), &["blocks", "f"]);
    let version = listed["version"].as_str().unwrap();
    ok(t.path(), &["stage", "f", "--version", version, "--blocks", "1"]);
    assert_eq!(t.git(&["show", ":f"]) + "\n", lines("a", "2"));
    fails(
        t.path(),
        &["stage", "f", "--version", version, "--blocks", "1"],
        "stale_plan",
        21,
    );
    let staged = ok(t.path(), &["blocks", "f", "--staged"]);
    let version = staged["version"].as_str().unwrap();
    ok(
        t.path(),
        &["unstage", "f", "--version", version, "--lines", "0:3-4"],
    );
    assert_eq!(t.git(&["diff", "--cached"]), "");
    ok(t.path(), &["restore-file", "f", "--from", "topic"]);
    assert_eq!(t.read("f"), lines("A", "Z"));
    t.git(&["checkout", "-q", "--", "f"]);

    let compared = ok(t.path(), &["compare", "main", "topic", "--since-split"]);
    assert_eq!(compared["files"]["total"], 2);
    ok(t.path(), &["cherry-pick", "topic", "topic~2"]);
    ok(t.path(), &["tag", "v1", "-m", "One"]);
    let base = t.git(&["rev-parse", "HEAD~2"]);
    let plan = ok(t.path(), &["rewrite", &base]);
    let ids: Vec<_> = plan["commits"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| commit["id"].as_str().unwrap().to_owned())
        .collect();
    let file = t.sibling("steps.json");
    let write = |last: &str| {
        let steps = json!([step("pick", &ids[0]), step(last, &ids[1])]);
        std::fs::write(&file, steps.to_string()).unwrap();
    };
    write("drop");
    let args = ["rewrite", &base, "--steps", &file.to_string_lossy()].map(str::to_owned);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let data = ok(t.path(), &[&args[..], &["--dry-run"]].concat());
    let id = data["plan_id"].as_str().unwrap();
    // The file is part of what was previewed
    write("fixup");
    fails(
        t.path(),
        &[&args[..], &["--plan", id]].concat(),
        "invalid_argument",
        2,
    );
    write("drop");
    ok(t.path(), &[&args[..], &["--plan", id]].concat());
    assert_eq!(t.git(&["log", "-2", "--format=%s"]), "top\nadd m");
    ok(t.path(), &["revert", "HEAD"]);
    assert_eq!(t.read("f"), lines("a", "z"));
}
