//! Worktrees, submodules, large files, partial checkouts, Git Flow, bisecting and shared actions on the command line.

mod common;

use std::path::Path;

use common::{fails, ok};
use gitxium_core::testing::TestRepo;
use serde_json::Value;

fn seeded() -> TestRepo {
    let t = TestRepo::new();
    t.commit("a.txt", "one\n", "first");
    t
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// Previews a change, checks that nothing happened, and carries out exactly that.
fn planned(dir: &Path, args: &[&str], unchanged: impl Fn() -> String) -> Value {
    let before = unchanged();
    let mut dry = args.to_vec();
    dry.push("--dry-run");
    let preview = ok(dir, &dry);
    assert_eq!(unchanged(), before, "{args:?}");
    let plan = preview["plan_id"].as_str().unwrap().to_owned();
    let mut real = args.to_vec();
    real.extend(["--plan", &plan]);
    ok(dir, &real)
}

#[test]
fn worktrees_are_moved_locked_detached_and_repaired() {
    let t = seeded();
    let (one, two, three) = (t.sibling("one"), t.sibling("two"), t.sibling("three"));
    ok(t.path(), &["worktree", "add", text(&one), "side", "-b"]);
    let list = || t.git(&["worktree", "list", "--porcelain"]);

    planned(t.path(), &["worktree", "move", text(&one), text(&two)], list);
    assert!(two.join("a.txt").exists() && !one.exists());
    fails(
        t.path(),
        &["worktree", "move", text(&two), text(t.path())],
        "already_exists",
        5,
    );
    fails(
        t.path(),
        &["worktree", "move", text(&one), text(&three)],
        "not_found",
        4,
    );

    planned(
        t.path(),
        &["worktree", "lock", text(&two), "--reason", "on a disk"],
        list,
    );
    let overview = ok(t.path(), &["worktree", "overview"]);
    assert_eq!(overview["worktrees"][1]["lock_reason"], "on a disk");
    fails(
        t.path(),
        &["worktree", "move", text(&two), text(&three)],
        "locked",
        15,
    );
    let preview = ok(t.path(), &["worktree", "remove", text(&two), "--dry-run"]);
    assert_eq!(
        preview["preview"]["details"]["removal"]["blocker"]["type"],
        "locked"
    );
    ok(t.path(), &["worktree", "unlock", text(&two)]);

    ok(t.path(), &["worktree", "detach", text(&two)]);
    assert_eq!(ok(t.path(), &["worktree"])["worktrees"][1]["branch"], Value::Null);
    fails(
        t.path(),
        &["worktree", "detach", text(&two)],
        "invalid_argument",
        2,
    );

    std::fs::rename(&two, &three).unwrap();
    ok(t.path(), &["worktree", "repair", text(&three)]);
    assert_eq!(
        ok(t.path(), &["worktree", "overview"])["stale"],
        serde_json::json!([])
    );
    fails(t.path(), &["worktree", "prune"], "not_found", 4);
    std::fs::remove_dir_all(&three).unwrap();
    let done = planned(t.path(), &["worktree", "prune"], list);
    assert_eq!(done["forgotten"].as_array().unwrap().len(), 1);
    assert_eq!(done["undoable"], true);
    assert_eq!(
        ok(t.path(), &["worktree"])["worktrees"].as_array().unwrap().len(),
        1
    );
}

#[test]
fn a_new_worktree_starts_anywhere_and_takes_ignored_folders_along() {
    let t = seeded();
    let first = t.git(&["rev-parse", "HEAD"]);
    t.commit(".gitignore", "deps/\n", "ignore");
    t.write("deps/lib.txt", "lib");
    let choice = ok(t.path(), &["worktree", "carry"]);
    assert_eq!(choice["entries"], serde_json::json!(["deps/"]));
    let (old, new) = (t.sibling("old"), t.sibling("new"));
    ok(
        t.path(),
        &["worktree", "add", text(&old), first.trim(), "--detach"],
    );
    assert!(!old.join(".gitignore").exists());
    let done = ok(
        t.path(),
        &[
            "worktree",
            "add",
            text(&new),
            "next",
            "-b",
            "--start",
            "main",
            "--carry",
            "deps/",
        ],
    );
    // Not every file system can share content
    let carried = !done["carried"]["done"].as_array().unwrap().is_empty();
    assert_eq!(carried, choice["unsupported"].is_null());
    assert_eq!(new.join("deps/lib.txt").exists(), carried);
    let other = t.sibling("other");
    fails(
        t.path(),
        &["worktree", "add", text(&other), "x", "-b", "--carry", "a.txt"],
        "invalid_argument",
        2,
    );
}

#[test]
fn submodules_are_set_up_and_brought_to_the_recorded_commit() {
    let (inner, t) = (seeded(), seeded());
    fails(t.path(), &["submodule", "update"], "not_found", 4);
    let allow = ["-c", "protocol.file.allow=always", "submodule", "add", "-q"];
    t.git(&[&allow[..], &[text(inner.path()), "lib"]].concat());
    t.git(&["commit", "-qm", "module"]);
    let folder = t.path().join("lib");
    let next = {
        std::fs::write(folder.join("a.txt"), "two\n").unwrap();
        let name = ["-c", "user.name=T", "-c", "user.email=t@example.com"];
        t.git(&[&["-C", "lib"][..], &name, &["commit", "-qam", "inside"]].concat());
        t.git(&["-C", "lib", "rev-parse", "HEAD"])
    };
    assert_eq!(ok(t.path(), &["submodules"])[0]["state"], "moved");
    assert_eq!(ok(t.path(), &["submodule"])[0]["state"], "moved");
    let commits = ok(t.path(), &["submodule", "commits", "lib"]);
    assert_eq!(commits["to"], next.trim());
    assert_eq!(commits["commits"]["added"][0]["subject"], "inside");

    let head = || t.git(&["-C", "lib", "rev-parse", "HEAD"]);
    let done = planned(t.path(), &["submodule", "update", "lib/"], head);
    assert_eq!(done["submodules"][0]["state"], "up_to_date");
    t.git(&["submodule", "deinit", "-q", "-f", "lib"]);
    ok(t.path(), &["submodule", "init"]);
    ok(t.path(), &["submodule", "sync", "lib"]);
    fails(t.path(), &["submodule", "init", "nowhere"], "not_found", 4);
    fails(t.path(), &["submodule", "init", "../x"], "invalid_argument", 2);
}

#[test]
fn submodules_are_added_changed_and_removed() {
    let (inner, t) = (seeded(), seeded());
    inner.git(&["branch", "next"]);
    let list = || t.git(&["ls-files"]);
    let done = planned(
        t.path(),
        &["submodule", "add", text(inner.path()), "libs/lib", "-b", "next"],
        list,
    );
    assert_eq!(done["submodules"][0]["state"], "up_to_date");
    assert_eq!(done["submodules"][0]["branch"], "next");
    fails(
        t.path(),
        &["submodule", "add", text(inner.path()), "libs/lib"],
        "already_exists",
        5,
    );
    let option = ["submodule", "add", "--", "--upload-pack=x", "y"];
    fails(t.path(), &option, "invalid_argument", 2);
    t.git(&["commit", "-qm", "module"]);

    let edited = ok(t.path(), &["submodule", "edit", "libs/lib", "--default-branch"]);
    assert!(edited["submodules"][0]["branch"].is_null());
    t.git(&["commit", "-qm", "follow the default branch"]);
    let newer = inner.commit("a.txt", "newer\n", "newer");
    ok(t.path(), &["submodule", "fetch"]);
    assert_eq!(ok(t.path(), &["submodules"])[0]["behind"], 1);
    let latest = ok(t.path(), &["submodule", "update", "--latest"]);
    assert_eq!(latest["submodules"][0]["checked_out"], newer.trim());

    std::fs::write(t.path().join("libs/lib/new.txt"), "mine").unwrap();
    fails(
        t.path(),
        &["submodule", "remove", "libs/lib"],
        "dirty_worktree",
        6,
    );
    let discard = ["submodule", "deinit", "libs/lib", "--discard"];
    fails(t.path(), &discard, "confirmation_required", 17);
    std::fs::remove_file(t.path().join("libs/lib/new.txt")).unwrap();
    let purge = ["submodule", "remove", "libs/lib", "--purge"];
    fails(t.path(), &purge, "confirmation_required", 17);
    let done = planned(t.path(), &["submodule", "remove", "libs/lib"], list);
    assert_eq!(done["submodules"], serde_json::json!([]));
    ok(t.path(), &["undo"]);
    assert_eq!(ok(t.path(), &["submodules"]).as_array().unwrap().len(), 1);
}

#[test]
fn lfs_is_described_with_and_without_the_program() {
    let t = seeded();
    let overview = ok(t.path(), &["lfs"]);
    assert_eq!(overview["files"], serde_json::json!([]));
    let preview = ok(t.path(), &["lfs", "track", "*.psd", "--dry-run"]);
    assert_eq!(preview["preview"]["action"], "lfs.track");
    assert!(!t.path().join(".gitattributes").exists());
    if overview["program"].is_null() {
        for args in [
            &["lfs", "track", "*.psd"][..],
            &["lfs", "locks"],
            &["lfs", "pull"],
        ] {
            let (_, reply) = common::json(t.path(), args);
            assert!(reply["error"]["hint"].is_string(), "{reply}");
        }
        return;
    }
    ok(t.path(), &["lfs", "track", "*.psd", "--lockable"]);
    let rule = &ok(t.path(), &["lfs"])["rules"][0];
    assert_eq!(
        (&rule["pattern"], &rule["lockable"]),
        (&"*.psd".into(), &true.into())
    );
    ok(t.path(), &["lfs", "untrack", "*.psd"]);
    assert_eq!(ok(t.path(), &["lfs"])["rules"], serde_json::json!([]));
    fails(t.path(), &["lfs", "lock", "../x"], "invalid_argument", 2);
}

#[test]
fn changes_stay_on_this_computer() {
    let t = seeded();
    t.git(&["checkout", "-qb", "side"]);
    t.commit("a.txt", "two\n", "second");
    t.git(&["checkout", "-q", "main"]);
    t.write("a.txt", "mine\n");
    let status = || t.git(&["status", "--porcelain"]);
    planned(t.path(), &["local", "keep", "a.txt"], status);
    assert_eq!(status(), "");
    assert_eq!(ok(t.path(), &["local"])["local_files"][0]["state"], "kept");
    fails(t.path(), &["merge", "side"], "local_files_in_the_way", 26);
    let done = ok(t.path(), &["merge", "side", "--set-local-aside"]);
    assert_eq!(done["local_files"][0]["state"], "overlaps");
    assert_eq!(t.read("a.txt"), "mine\n");
    ok(t.path(), &["undo"]);
    assert_eq!(
        ok(t.path(), &["local", "list"])["local_files"][0]["state"],
        "kept"
    );
    ok(t.path(), &["local", "track", "a.txt"]);
    assert_eq!(status(), " M a.txt");
    fails(t.path(), &["local", "track", "a.txt"], "not_found", 4);
    fails(t.path(), &["local", "keep", "../x"], "invalid_argument", 2);
}

#[test]
fn files_that_should_not_be_tracked_leave_the_next_version() {
    let t = seeded();
    t.commit(".env", "A=1\n", "secrets");
    let found = ok(t.path(), &["untrack"]);
    assert_eq!(found["should_not_be_tracked"][0]["path"], ".env");
    let status = || t.git(&["status", "--porcelain"]);
    let dry = ok(t.path(), &["untrack", ".env", "--dry-run"]);
    let notes = dry["preview"]["notes"].to_string();
    assert!(notes.contains("loses their copy") && notes.contains("have to be changed"));
    let done = planned(t.path(), &["untrack", ".env"], status);
    assert_eq!(done["rules"], serde_json::json!(["/.env"]));
    assert!(t.path().join(".env").exists());
    assert_eq!(status(), "D  .env\nA  .gitignore");
    fails(t.path(), &["untrack", "none"], "not_found", 4);
}

#[test]
fn only_some_folders_are_checked_out() {
    let t = seeded();
    t.commit("apps/web/x", "x", "x");
    t.commit("docs/y", "y", "y");
    let folders = ok(t.path(), &["sparse"]);
    assert_eq!(folders["folders"], serde_json::json!(["apps", "docs"]));
    let within = ok(t.path(), &["sparse", "show", "--within", "apps"]);
    assert_eq!(within["folders"], serde_json::json!(["apps/web"]));
    fails(t.path(), &["sparse", "disable"], "invalid_argument", 2);
    let there = || t.path().join("docs/y").exists().to_string();
    planned(t.path(), &["sparse", "set", "apps/web"], there);
    assert_eq!(there(), "false");
    assert_eq!(
        ok(t.path(), &["sparse"])["sparse"]["folders"],
        serde_json::json!(["apps/web"])
    );
    planned(t.path(), &["sparse", "disable"], there);
    assert_eq!(there(), "true");
    fails(t.path(), &["sparse", "set", "../x"], "invalid_argument", 2);
}

#[test]
fn missing_history_is_completed_and_objects_are_tidied_up() {
    let t = seeded();
    t.commit("a.txt", "two\n", "second");
    let origin = t.add_origin();
    t.git(&["push", "-q", "origin", "main"]);
    fails(t.path(), &["unshallow"], "invalid_argument", 2);
    let part = t.sibling("part");
    let url = format!("file://{}", origin.display());
    t.git(&["clone", "-q", "--depth", "1", &url, text(&part)]);
    assert_eq!(ok(&part, &["maintenance"])["shallow"], true);
    ok(&part, &["unshallow"]);
    assert_eq!(ok(&part, &["maintenance"])["shallow"], false);
    assert_eq!(ok(&part, &["log"])["commits"].as_array().unwrap().len(), 2);

    let store = || ok(t.path(), &["maintenance"])["objects"]["packs"].to_string();
    let done = planned(t.path(), &["maintenance", "repack"], store);
    assert_eq!(done["report"]["after"]["packs"], 1);
    for task in ["gc", "commit-graph", "pack-refs"] {
        ok(t.path(), &["maintenance", task]);
    }
    ok(t.path(), &["undo", "--dry-run"]);
}

#[test]
fn flow_starts_finishes_and_aborts() {
    let t = seeded();
    fails(t.path(), &["flow", "start", "feature", "x"], "not_found", 4);
    let branches = || t.git(&["for-each-ref"]);
    planned(t.path(), &["flow", "init", "--version-tag", "v"], branches);
    assert_eq!(ok(t.path(), &["flow"])["config"]["version_tag"], "v");
    ok(t.path(), &["flow", "start", "release", "1.0"]);
    t.commit("b.txt", "b", "work");
    let preview = ok(t.path(), &["flow", "finish", "--dry-run"]);
    let plan = &preview["preview"]["details"]["finish"];
    assert_eq!(plan["targets"], serde_json::json!(["main", "develop"]));
    assert_eq!(plan["tag"], "v1.0");
    ok(t.path(), &["flow", "finish", "-m", "Version 1"]);
    assert!(t.git(&["tag"]).contains("v1.0"));
    assert!(!t.git(&["branch"]).contains("release"));

    ok(t.path(), &["flow", "start", "feature", "clash"]);
    fails(
        t.path(),
        &["flow", "finish", "-m", "no tag"],
        "invalid_argument",
        2,
    );
    t.commit("a.txt", "mine\n", "mine");
    t.git(&["switch", "-q", "develop"]);
    t.commit("a.txt", "theirs\n", "theirs");
    fails(t.path(), &["flow", "finish"], "invalid_argument", 2);
    fails(t.path(), &["flow", "abort"], "not_found", 4);
    let before = branches();
    fails(t.path(), &["flow", "finish", "feature/clash"], "conflict", 7);
    assert_eq!(ok(t.path(), &["flow"])["pending"]["conflicts"], 1);
    fails(t.path(), &["flow", "continue"], "conflict", 7);
    ok(t.path(), &["flow", "abort"]);
    assert_eq!(t.git(&["for-each-ref", "refs/heads"]), {
        let lines: Vec<_> = before
            .lines()
            .filter(|line| line.contains("refs/heads"))
            .collect();
        lines.join("\n")
    });
    fails(t.path(), &["flow", "finish", "feature/clash"], "conflict", 7);
    ok(t.path(), &["resolve", "a.txt", "--ours"]);
    ok(t.path(), &["flow", "continue"]);
    assert_eq!(ok(t.path(), &["flow"])["pending"], Value::Null);
}

#[test]
fn bisect_finds_the_first_bad_commit() {
    let t = seeded();
    let good = t.git(&["rev-parse", "HEAD"]).trim().to_owned();
    let mut commits = vec![];
    for number in 1..=4 {
        commits.push(t.commit("n.txt", &number.to_string(), &format!("n{number}")));
    }
    fails(t.path(), &["bisect", "good"], "not_found", 4);
    fails(
        t.path(),
        &["bisect", "start", "HEAD", &good],
        "invalid_argument",
        2,
    );
    fails(
        t.path(),
        &["bisect", "start", "--", "--all"],
        "invalid_argument",
        2,
    );
    let folders = || t.git(&["worktree", "list"]);
    let done = planned(t.path(), &["bisect", "start", &good], folders);
    let folder = done["search"]["path"].as_str().unwrap().to_owned();
    fails(t.path(), &["bisect", "bad", "--commit", &good], "stale_plan", 21);
    let mut marks = 0;
    // Broken since n3
    let found = loop {
        let search = ok(t.path(), &["bisect"])["searches"][0].clone();
        if !search["outcome"].is_null() {
            break search["outcome"]["commit"]["subject"].clone();
        }
        let number = std::fs::read_to_string(Path::new(&folder).join("n.txt")).unwrap_or_default();
        let broken = number.trim().parse::<u32>().unwrap_or(0) >= 3;
        ok(t.path(), &["bisect", if broken { "bad" } else { "good" }]);
        if marks == 0 {
            ok(t.path(), &["bisect", "undo-mark"]);
        }
        marks += 1;
        assert!(marks < 10);
    };
    assert_eq!(found, "n3");
    fails(t.path(), &["bisect", "good"], "invalid_argument", 2);
    std::fs::write(Path::new(&folder).join("n.txt"), "edited").unwrap();
    fails(t.path(), &["bisect", "end"], "dirty_worktree", 6);
    ok(t.path(), &["bisect", "end", "--force"]);
    assert!(!Path::new(&folder).exists());
    ok(t.path(), &["undo"]);
    assert!(Path::new(&folder).exists());
}

#[test]
fn shared_actions_only_run_as_agreed() {
    let t = seeded();
    assert_eq!(ok(t.path(), &["action"])["actions"], serde_json::json!([]));
    let define = |args: &str| {
        t.write(
            ".gitxium/actions.json",
            format!(
                r#"{{"version": 1, "actions": [
                {{"id": "tag", "name": "Mark it", "program": "git", "args": {args}, "place": "commit"}}]}}"#
            ),
        );
    };
    define(r#"["tag", "marked", "{commit}"]"#);
    let listed = ok(t.path(), &["action"]);
    let agreed = listed["fingerprint"].as_str().unwrap();
    let run = ["action", "run", "tag", "--commit", "HEAD"];
    let with = |more: &[&'static str], print: &str| {
        let mut args: Vec<String> = run.iter().chain(more).map(|arg| (*arg).to_owned()).collect();
        args.extend(["--fingerprint".into(), print.into()]);
        args
    };
    let call = |args: &[String]| common::json(t.path(), &args.iter().map(String::as_str).collect::<Vec<_>>());
    let preview = ok(t.path(), &[&run[..], &["--dry-run"]].concat());
    assert_eq!(preview["preview"]["details"]["fingerprint"], agreed);
    fails(
        t.path(),
        &[&run[..], &["--yes"]].concat(),
        "confirmation_required",
        17,
    );
    fails(
        t.path(),
        &["action", "run", "tag", "--dry-run"],
        "invalid_argument",
        2,
    );
    fails(t.path(), &["action", "run", "none", "--dry-run"], "not_found", 4);
    let (_, unconfirmed) = call(&with(&[], agreed));
    assert_eq!(unconfirmed["error"]["code"], "confirmation_required");
    assert_eq!(t.git(&["tag"]), "");
    define(r#"["tag", "other", "{commit}"]"#);
    let (_, stale) = call(&with(&["--yes"], agreed));
    assert_eq!(stale["error"]["code"], "stale_plan");
    define(r#"["tag", "marked", "{commit}"]"#);
    let (code, done) = call(&with(&["--yes"], agreed));
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["data"]["report"]["code"], 0);
    assert_eq!(t.git(&["tag"]).trim(), "marked");
}
