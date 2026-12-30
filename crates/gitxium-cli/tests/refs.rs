//! Remotes, tags, going back, dividing commits, stashes and patches on the command line.

mod common;

use std::io::Write as _;

use common::{command, fails, fake_key, ok};
use gitxium_core::testing::TestRepo;
use serde_json::{Value, json};

fn seeded() -> TestRepo {
    let t = TestRepo::new();
    t.commit("a.txt", "one\ntwo\nthree\n", "first");
    t
}

fn ok_with_input(t: &TestRepo, args: &[&str], input: &str) -> Value {
    let mut child = command(t.path())
        .arg("--json")
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["ok"], true, "{args:?}: {reply}");
    reply["data"].clone()
}

#[test]
fn remotes_are_managed_without_showing_logins() {
    let t = seeded();
    let dir = t.path();
    let secret = "https://me:pa55@example.com/x.git";
    let preview = ok(dir, &["remote", "add", "up", secret, "--dry-run"]);
    assert!(!preview.to_string().contains("pa55"), "{preview}");
    assert_eq!(ok(dir, &["remote"])["remotes"], json!([]));

    let done = ok(dir, &["remote", "add", "up", secret]);
    assert_eq!(done["undoable"], true);
    let listed = ok(dir, &["remote", "list"]);
    assert_eq!(listed["remotes"][0]["name"], "up");
    assert!(!(done.to_string() + &listed.to_string()).contains("pa55"));
    fails(
        dir,
        &["remote", "add", "up", "https://example.com/y"],
        "already_exists",
        5,
    );
    fails(
        dir,
        &["remote", "add", "x", "--upload-pack=evil"],
        "invalid_argument",
        2,
    );

    let plan = ok(
        dir,
        &["remote", "set-url", "up", "https://example.com/new", "--dry-run"],
    );
    let id = plan["plan_id"].as_str().unwrap();
    ok(
        dir,
        &["remote", "set-url", "up", "https://example.com/new", "--plan", id],
    );
    assert_eq!(
        t.git(&["remote", "get-url", "up"]).trim(),
        "https://example.com/new"
    );
    fails(dir, &["remote", "remove", "gone"], "not_found", 4);
    ok(dir, &["remote", "remove", "up"]);
    assert_eq!(t.git(&["remote"]), "");
    ok(dir, &["undo"]);
    assert_eq!(t.git(&["remote"]).trim(), "up");
}

#[test]
fn branches_follow_others_and_go_together() {
    let t = seeded();
    let dir = t.path();
    t.add_origin();
    t.git(&["push", "-q", "origin", "HEAD:main"]);
    t.git(&["fetch", "-q"]);
    t.git(&["branch", "x"]);
    ok(dir, &["branch", "upstream", "x", "origin/main"]);
    let upstream = || t.git(&["for-each-ref", "--format=%(upstream:short)", "refs/heads/x"]);
    assert_eq!(upstream().trim(), "origin/main");
    fails(
        dir,
        &["branch", "upstream", "x", "origin/none"],
        "no_upstream",
        13,
    );
    fails(
        dir,
        &["branch", "upstream", "nope", "origin/main"],
        "not_found",
        4,
    );
    ok(dir, &["branch", "upstream", "x", "--unset"]);
    assert_eq!(upstream().trim(), "");

    t.git(&["branch", "y"]);
    fails(dir, &["branch", "delete", "x", "nope"], "not_found", 4);
    ok(dir, &["branch", "delete", "x", "y"]);
    assert_eq!(t.git(&["branch", "--list", "x", "y"]), "");
    ok(dir, &["undo"]);
    assert_eq!(t.git(&["branch", "--list", "x", "y"]).lines().count(), 2);

    // Commits nobody else has
    t.git(&["switch", "-q", "x"]);
    t.commit("only", "1", "only here");
    t.git(&["switch", "-q", "-"]);
    fails(dir, &["branch", "delete", "x", "y"], "confirmation_required", 17);
    fails(
        dir,
        &["branch", "delete", "x", "y", "--force"],
        "confirmation_required",
        17,
    );
    ok(dir, &["branch", "delete", "x", "y", "--force", "--yes"]);
}

#[test]
fn tags_are_deleted_here_or_on_the_remote() {
    let t = seeded();
    let dir = t.path();
    t.add_origin();
    ok(dir, &["tag", "v1"]);
    ok(dir, &["tag", "v2"]);
    t.git(&["push", "-q", "origin", "v1", "v2"]);
    ok(dir, &["tag-delete", "v1", "v2"]);
    assert_eq!(t.git(&["tag"]), "");
    ok(dir, &["undo"]);
    assert_eq!(t.git(&["tag"]).lines().count(), 2);
    fails(dir, &["tag-delete", "v3"], "not_found", 4);

    let error = fails(
        dir,
        &["tag-delete", "v1", "--remote", "origin"],
        "confirmation_required",
        17,
    );
    assert_eq!(error["preview"]["risk"], "danger");
    assert_eq!(error["preview"]["undoable"], false);
    fails(
        dir,
        &["tag-delete", "v9", "--remote", "origin", "--yes"],
        "not_found",
        4,
    );
    let plan = ok(dir, &["tag-delete", "v1", "--remote", "origin", "--dry-run"]);
    // Somebody moves it in the meantime
    t.commit("b", "b", "second");
    t.git(&["push", "-q", "-f", "origin", "HEAD:refs/tags/v1"]);
    let id = plan["plan_id"].as_str().unwrap();
    fails(
        dir,
        &["tag-delete", "v1", "--remote", "origin", "--yes", "--plan", id],
        "stale_plan",
        21,
    );
    ok(dir, &["tag-delete", "v1", "--remote", "origin", "--yes"]);
    let there = t.git(&["ls-remote", "--tags", "origin"]);
    assert!(!there.contains("v1") && there.contains("v2"), "{there}");
}

#[test]
fn goes_back_and_undoes_that() {
    let t = seeded();
    let dir = t.path();
    let first = t.git(&["rev-parse", "HEAD"]).trim().to_owned();
    t.commit("a.txt", "changed\n", "second");
    let second = t.git(&["rev-parse", "HEAD"]);
    t.write("a.txt", "mine\n");

    let preview = ok(dir, &["reset", &first, "--hard", "--dry-run"]);
    assert_eq!(preview["preview"]["impact"]["counts"]["uncommitted"], 1);
    ok(dir, &["reset", &first, "--hard"]);
    assert_eq!(t.read("a.txt"), "one\ntwo\nthree\n");
    ok(dir, &["undo"]);
    assert_eq!(
        (t.read("a.txt").as_str(), t.git(&["rev-parse", "HEAD"])),
        ("mine\n", second.clone())
    );

    ok(dir, &["reset", &first, "--soft"]);
    assert_eq!(t.git(&["diff", "--cached", "--name-only"]).trim(), "a.txt");
    ok(dir, &["undo"]);
    ok(dir, &["reset", &first]);
    assert_eq!(t.git(&["diff", "--cached", "--name-only"]), "");
    assert_eq!(t.read("a.txt"), "mine\n");
    ok(dir, &["undo"]);
    ok(dir, &["restore-version", &first]);
    assert_eq!(t.git(&["rev-parse", "HEAD"]), second);
    assert_eq!(t.read("a.txt"), "one\ntwo\nthree\n");
    fails(dir, &["reset", "nowhere"], "not_found", 4);
    fails(dir, &["restore-version", "--", "--hard"], "invalid_argument", 2);
}

#[test]
fn a_commit_is_divided_and_staged_work_joins_an_older_one() {
    let t = seeded();
    let dir = t.path();
    let middle = "same\n".repeat(20);
    t.commit("a.txt", &format!("a\n{middle}z\n"), "base");
    t.write("a.txt", format!("A\n{middle}Z\n"));
    t.write("b.txt", "b\n");
    t.git(&["add", "-A"]);
    t.git(&["commit", "-qm", "both"]);
    let both = t.git(&["rev-parse", "HEAD"]).trim().to_owned();
    t.commit("c.txt", "c\n", "later");

    let plan = ok(dir, &["split", &both]);
    assert_eq!(
        (&plan["possible"], &plan["files"][0]["blocks"]),
        (&json!(true), &json!(2))
    );
    let blocks = ok(dir, &["split", &both, "--path", "a.txt"]);
    assert_eq!(blocks["blocks"][1]["block"], 1);
    let parts = json!([
        { "message": "top", "files": [{ "path": "a.txt", "blocks": [0] }] },
        { "message": "bottom", "files": [{ "path": "a.txt" }] },
    ])
    .to_string();
    let args = ["split", both.as_str(), "--parts", "-", "-m", "rest"];
    let preview = ok_with_input(&t, &[&args[..], &["--dry-run"]].concat(), &parts);
    assert_eq!(preview["preview"]["commits"].as_array().unwrap().len(), 3);
    let done = ok_with_input(&t, &args, &parts);
    assert_eq!(done["same_files"], true);
    let log = t.git(&["log", "--format=%s", "-4"]);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        ["later", "rest", "bottom", "top"]
    );

    fails(dir, &["amend-into", "HEAD~1"], "invalid_argument", 2);
    t.write("b.txt", "b2\n");
    ok(dir, &["stage", "b.txt"]);
    ok(dir, &["amend-into", "HEAD~1"]);
    assert_eq!(t.git(&["show", "HEAD~1:b.txt"]), "b2");
    assert_eq!(t.git(&["log", "-1", "--format=%s"]).trim(), "later");
    t.write("b.txt", fake_key());
    ok(dir, &["stage", "b.txt"]);
    fails(dir, &["amend-into", "HEAD~1"], "secret_detected", 18);
}

#[test]
fn stashes_are_made_in_part_looked_into_and_taken_apart() {
    let t = seeded();
    let dir = t.path();
    t.commit("b.txt", "b\n", "b");
    t.write("a.txt", "one\nTWO\nthree\n");
    t.write("b.txt", "B\n");
    t.write("new", "n\n");
    ok(dir, &["stash", "push", "-m", "part", "a.txt", "new"]);
    assert_eq!(
        (t.read("a.txt").as_str(), t.read("b.txt").as_str()),
        ("one\ntwo\nthree\n", "B\n")
    );
    let shown = ok(dir, &["stash", "show", "--patch"]);
    let mut files = common::paths(&shown["files"]);
    files.sort_unstable();
    assert_eq!(files, ["a.txt", "new"]);
    assert_eq!(shown["diff"].as_array().unwrap().len(), 2);
    let id = shown["stash"]["id"].as_str().unwrap().to_owned();

    ok(dir, &["stash", "take-file", &id, "new"]);
    assert_eq!(t.read("new"), "n\n");
    fails(dir, &["stash", "take-file", "0", "b.txt"], "not_found", 4);
    fails(dir, &["stash", "show", "7"], "not_found", 4);
    std::fs::remove_file(dir.join("new")).unwrap();
    t.git(&["checkout", "b.txt"]);
    ok(dir, &["stash", "branch", "0", "from-stash"]);
    assert_eq!(t.git(&["branch", "--show-current"]).trim(), "from-stash");
    assert_eq!(t.git(&["stash", "list"]), "");
    assert_eq!(t.read("a.txt"), "one\nTWO\nthree\n");

    // Blocks: stash one, discard the other
    t.git(&["checkout", "."]);
    let middle = "same\n".repeat(20);
    t.commit("f", &format!("a\n{middle}z\n"), "f");
    t.write("f", format!("A\n{middle}Z\n"));
    let version = |t: &TestRepo| {
        ok(t.path(), &["blocks", "f"])["version"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let old = version(&t);
    ok(dir, &["stash", "push", "f", "--version", &old, "--blocks", "0"]);
    assert_eq!(t.read("f"), format!("a\n{middle}Z\n"));
    fails(
        dir,
        &["discard", "f", "--version", &old, "--blocks", "0"],
        "stale_plan",
        21,
    );
    ok(dir, &["discard", "f", "--version", &version(&t), "--blocks", "0"]);
    assert_eq!(t.read("f"), format!("a\n{middle}z\n"));

    t.write("f", "staged\n");
    ok(dir, &["stage", "f"]);
    ok(dir, &["discard", "f", "--staged"]);
    assert_eq!(t.read("f"), format!("a\n{middle}z\n"));
}

#[test]
fn patches_go_out_and_come_back() {
    let t = seeded();
    let dir = t.path();
    t.commit("a.txt", "one\n2\nthree\n", "two becomes 2");
    let file = t.sibling("out.patch");
    let file = file.to_str().unwrap();
    ok(dir, &["patch", "export", file, "--commit", "HEAD", "--dry-run"]);
    assert!(!std::path::Path::new(file).exists());
    ok(dir, &["patch", "export", file, "--commit", "HEAD"]);
    fails(
        dir,
        &["patch", "export", file, "--commit", "HEAD"],
        "already_exists",
        5,
    );
    ok(dir, &["patch", "export", file, "--commit", "HEAD", "--replace"]);
    // Nothing is written among the user's files
    fails(
        dir,
        &["patch", "export", "in.patch", "--commit", "HEAD"],
        "invalid_argument",
        2,
    );

    assert_eq!(ok(dir, &["patch", "check", file])["fits"], false);
    fails(dir, &["patch", "apply", file], "conflict", 7);
    ok(dir, &["patch", "apply", file, "--reverse"]);
    assert_eq!(t.read("a.txt"), "one\ntwo\nthree\n");
    ok(dir, &["undo"]);
    ok(dir, &["reset", "HEAD~1", "--hard"]);
    let checked = ok(dir, &["patch", "check", file]);
    assert_eq!(
        (&checked["fits"], &checked["commits"][0]["subject"]),
        (&json!(true), &json!("two becomes 2"))
    );
    ok(dir, &["patch", "apply", file, "--commits"]);
    assert_eq!(t.git(&["log", "-1", "--format=%s"]).trim(), "two becomes 2");
    fails(
        dir,
        &["patch", "check", dir.join("a.txt").to_str().unwrap()],
        "invalid_argument",
        2,
    );

    t.write("a.txt", "x\n");
    assert!(
        ok(dir, &["patch", "export", "-"])["patch"]
            .as_str()
            .unwrap()
            .contains("+x")
    );
    let folder = t.sibling("series");
    std::fs::create_dir(&folder).unwrap();
    let series = folder.to_str().unwrap();
    let done = ok(
        dir,
        &[
            "patch", "export", series, "--series", "--commit", "HEAD", "--commit", "HEAD~1",
        ],
    );
    assert_eq!(done["files"].as_array().unwrap().len(), 2);

    let old = t.sibling("old.txt");
    ok(
        dir,
        &["export-file", "a.txt", old.to_str().unwrap(), "--from", "HEAD~1"],
    );
    assert_eq!(std::fs::read_to_string(old).unwrap(), "one\ntwo\nthree\n");
}

#[test]
fn chores_around_the_repository() {
    let t = seeded();
    let dir = t.path();
    t.write("logs/x.log", "1");
    t.write("logs/y.log", "2");
    let preview = ok(dir, &["ignore", "logs/x.log", "--ending", "--dry-run"]);
    assert!(
        preview["preview"]["notes"][0]
            .as_str()
            .unwrap()
            .starts_with("2 new")
    );
    ok(dir, &["ignore", "logs/x.log", "--ending"]);
    assert_eq!(t.read(".gitignore").trim(), "*.log");
    assert!(
        !ok(dir, &["ignore", "--list"])["files"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    fails(dir, &["ignore", "README", "--ending"], "invalid_argument", 2);

    ok(dir, &["identity", "set", "Ada", "ada@example.com"]);
    assert_eq!(ok(dir, &["identity"])["name"]["value"], "Ada");
    fails(dir, &["identity", "set", "", "x"], "invalid_argument", 2);
    ok(dir, &["identity", "clear"]);
    assert_eq!(ok(dir, &["identity"])["name"], Value::Null);
    ok(dir, &["undo"]);
    assert_eq!(ok(dir, &["identity"])["name"]["value"], "Ada");

    let lost = t.commit("lost", "1", "lost work");
    let lost = lost.trim();
    ok(dir, &["reset", "HEAD~1", "--hard"]);
    let found = ok(dir, &["rescue"]);
    let found = found["candidates"].as_array().unwrap();
    assert!(found.iter().any(|candidate| candidate["id"] == lost));
    ok(dir, &["rescue", "branch", "saved", lost]);
    assert_eq!(t.git(&["rev-parse", "saved"]).trim(), lost);

    let before = ok(dir, &["snapshots"])["operations"].as_u64().unwrap();
    assert!(before > 2);
    fails(
        dir,
        &["snapshots", "clean", "--keep", "1"],
        "confirmation_required",
        17,
    );
    ok(dir, &["snapshots", "clean", "--keep", "1", "--yes"]);
    assert!(ok(dir, &["snapshots"])["operations"].as_u64().unwrap() < before);
    fails(
        dir,
        &["snapshots", "clean", "--keep", "500", "--yes"],
        "nothing_to_commit",
        8,
    );
}
