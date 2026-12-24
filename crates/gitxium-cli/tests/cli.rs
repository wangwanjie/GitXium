//! End-to-end tests of every command.

mod accept;
mod common;

use common::{command, fails, fake_key, json, ok, paths, run};
use gitxium_core::testing::TestRepo;
use serde_json::Value;

/// A repository with one commit of `a.txt`.
fn seeded() -> TestRepo {
    let t = TestRepo::new();
    t.commit("a.txt", "one\ntwo\nthree\n", "first");
    t
}

/// Two branches that changed the same line.
fn diverged() -> TestRepo {
    let t = seeded();
    t.git(&["switch", "-q", "-c", "other"]);
    t.commit("a.txt", "theirs\ntwo\nthree\n", "their change");
    t.git(&["switch", "-q", "main"]);
    t.commit("a.txt", "ours\ntwo\nthree\n", "our change");
    t
}

#[test]
fn status_reports_every_group() {
    let t = seeded();
    t.write("a.txt", "one\n2\nthree\n");
    t.write("新 文件.txt", "x\n");
    t.write("staged.txt", "s\n");
    t.git(&["add", "staged.txt"]);
    let data = ok(t.path(), &["status"]);
    assert_eq!(data["branch"], "main");
    assert_eq!(paths(&data["staged"]), ["staged.txt"]);
    let mut unstaged = paths(&data["unstaged"]);
    unstaged.sort_unstable();
    assert_eq!(unstaged, ["a.txt", "新 文件.txt"]);

    let text = run(t.path(), &["status"]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("On branch main") && text.contains("staged.txt"),
        "{text}"
    );
}

#[test]
fn log_pages_and_handles_an_empty_repository() {
    let empty = TestRepo::new();
    assert_eq!(ok(empty.path(), &["log"])["commits"], serde_json::json!([]));

    let t = seeded();
    t.commit("a.txt", "4\n", "second");
    t.commit("b.txt", "b\n", "third");
    let page = ok(t.path(), &["log", "-n", "2"]);
    assert_eq!(page["commits"][0]["subject"], "third");
    assert_eq!(page["commits"][1]["subject"], "second");
    assert_eq!(page["has_more"], true);
    let rest = ok(t.path(), &["log", "-n", "2", "--skip", "2"]);
    assert_eq!(rest["commits"][0]["subject"], "first");
    assert_eq!(rest["has_more"], false);
    let only_b = ok(t.path(), &["log", "--path", "b.txt"]);
    assert_eq!(only_b["commits"].as_array().unwrap().len(), 1);
    fails(t.path(), &["log", "--", "--exec=x"], "invalid_argument", 2);
}

#[test]
fn show_and_diff() {
    let t = seeded();
    let data = ok(t.path(), &["show", "HEAD", "--patch"]);
    assert_eq!(data["subject"], "first");
    assert_eq!(paths(&data["files"]), ["a.txt"]);
    assert_eq!(data["diff"][0]["hunks"][0]["lines"][0]["text"], "one");

    t.write("a.txt", "one\nTWO\nthree\n");
    let data = ok(t.path(), &["diff"]);
    assert_eq!(data["files"][0]["change"]["path"], "a.txt");
    let stat = ok(t.path(), &["diff", "--stat", "--worktree"]);
    assert_eq!(stat["files"][0]["additions"], 1);
    assert_eq!(
        ok(t.path(), &["diff", "--staged"])["files"],
        serde_json::json!([])
    );
    let text = run(t.path(), &["diff"]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("-two\n+TWO\n"), "{text}");
    let commit = ok(t.path(), &["diff", "--commit", "HEAD", "--stat"]);
    assert_eq!(paths(&commit["files"]), ["a.txt"]);
    let range = ok(t.path(), &["diff", "--range", "HEAD..HEAD", "--stat"]);
    assert_eq!(range["files"], serde_json::json!([]));
    fails(t.path(), &["diff", "--range", "nonsense"], "invalid_argument", 2);
    fails(
        t.path(),
        &["diff", "--staged", "--worktree"],
        "invalid_argument",
        2,
    );
}

#[test]
fn blame_with_a_line_range() {
    let t = seeded();
    let data = ok(t.path(), &["blame", "a.txt", "-L", "2,3"]);
    assert_eq!(data["lines"].as_array().unwrap().len(), 2);
    assert_eq!(data["lines"][0]["text"], "two");
    assert_eq!(data["lines"][0]["summary"], "first");
    fails(t.path(), &["blame", "../outside"], "invalid_argument", 2);
}

#[test]
fn stage_unstage_and_discard() {
    let t = seeded();
    t.write("a.txt", "changed\n");
    t.write("new.txt", "n\n");
    // Naming nothing is a usage error rather than "everything"
    fails(t.path(), &["stage"], "invalid_argument", 2);
    fails(t.path(), &["discard"], "invalid_argument", 2);

    let preview = ok(t.path(), &["--dry-run", "stage", "a.txt"]);
    assert_eq!(paths(&preview["preview"]["files"]), ["a.txt"]);
    assert_eq!(ok(t.path(), &["status"])["staged"], serde_json::json!([]));

    ok(t.path(), &["stage", "--all"]);
    assert_eq!(ok(t.path(), &["status"])["staged"].as_array().unwrap().len(), 2);
    ok(t.path(), &["unstage", "new.txt"]);
    assert_eq!(paths(&ok(t.path(), &["status"])["staged"]), ["a.txt"]);
    ok(t.path(), &["unstage", "--all"]);

    let preview = ok(t.path(), &["--dry-run", "discard", "--all"]);
    assert_eq!(preview["preview"]["files"].as_array().unwrap().len(), 2);
    assert_eq!(t.read("a.txt"), "changed\n");
    ok(t.path(), &["discard", "--all"]);
    assert_eq!(t.read("a.txt"), "one\ntwo\nthree\n");
    assert!(!t.path().join("new.txt").exists());
    ok(t.path(), &["undo"]);
    assert_eq!(t.read("a.txt"), "changed\n");
    assert_eq!(t.read("new.txt"), "n\n");
}

#[test]
fn commit_checks_secrets_first() {
    let t = seeded();
    fails(t.path(), &["commit", "-m", " "], "invalid_argument", 2);
    fails(t.path(), &["commit", "-m", "nothing"], "nothing_to_commit", 8);

    t.write("config.txt", format!("key = {}\n", fake_key()));
    t.git(&["add", "config.txt"]);
    let check = ok(t.path(), &["check"]);
    assert_eq!(check["blocks_commit"], true);
    assert_eq!(check["findings"][0]["kind"], "secret");
    assert!(!check.to_string().contains(&fake_key()), "{check}");
    let error = fails(t.path(), &["commit", "-m", "leak"], "secret_detected", 18);
    assert!(!error.to_string().contains(&fake_key()), "{error}");
    assert_eq!(t.git(&["log", "--format=%s"]), "first");
    let done = ok(t.path(), &["commit", "-m", "forced", "--allow-secrets"]);
    assert!(done["commit"].as_str().is_some_and(|id| id.len() >= 40));

    t.write("a.txt", "4\n");
    ok(t.path(), &["stage", "a.txt"]);
    let preview = ok(t.path(), &["--dry-run", "commit", "-m", "x"]);
    assert_eq!(paths(&preview["preview"]["files"]), ["a.txt"]);
    ok(t.path(), &["commit", "-m", "subject", "-m", "body"]);
    assert_eq!(t.git(&["log", "-1", "--format=%B"]).trim(), "subject\n\nbody");
    ok(t.path(), &["commit", "--amend", "-m", "amended"]);
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "amended");
    assert_eq!(ok(t.path(), &["check"])["blocks_commit"], false);
}

#[test]
fn branches_and_switching() {
    let t = seeded();
    ok(t.path(), &["branch", "create", "topic"]);
    ok(t.path(), &["switch", "topic"]);
    assert_eq!(t.git(&["branch", "--show-current"]), "topic");
    ok(t.path(), &["switch", "main"]);
    ok(t.path(), &["switch", "--detach", "HEAD"]);
    assert_eq!(ok(t.path(), &["status"])["branch"], Value::Null);
    ok(t.path(), &["switch", "main"]);
    ok(t.path(), &["branch", "rename", "topic", "feature"]);
    let refs = ok(t.path(), &["branch"]);
    let names: Vec<&str> = refs["refs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|info| info["name"].as_str())
        .collect();
    assert!(names.contains(&"feature") && names.contains(&"main"), "{names:?}");
    ok(t.path(), &["branch", "create", "work", "HEAD", "--switch"]);
    assert_eq!(t.git(&["branch", "--show-current"]), "work");
    let preview = ok(t.path(), &["--dry-run", "branch", "delete", "feature"]);
    assert_eq!(preview["preview"]["risk"], "caution");
    ok(t.path(), &["branch", "delete", "feature"]);
    assert_eq!(t.git(&["branch", "--list", "feature"]), "");
    fails(
        t.path(),
        &["--dry-run", "branch", "delete", "ghost"],
        "not_found",
        4,
    );
    fails(t.path(), &["switch", "--", "-f"], "invalid_argument", 2);
}

#[test]
fn push_needs_confirmation_and_remote_branch_deletion_too() {
    let t = seeded();
    let origin = t.add_origin();
    let remote_head = || {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&origin)
            .args(["log", "-1", "--format=%s", "main"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    t.commit("a.txt", "4\n", "second");

    let error = fails(t.path(), &["push"], "confirmation_required", 17);
    assert_eq!(error["preview"]["risk"], "danger");
    assert_eq!(error["preview"]["commits"][0]["subject"], "second");
    assert_eq!(remote_head(), "first");
    let preview = ok(t.path(), &["--dry-run", "--yes", "push"]);
    assert_eq!(preview["preview"]["action"], "push");
    assert_eq!(remote_head(), "first");
    ok(t.path(), &["push", "--yes"]);
    assert_eq!(remote_head(), "second");

    t.git(&["push", "-q", "origin", "main:side"]);
    fails(
        t.path(),
        &["branch", "delete-remote", "origin", "side"],
        "confirmation_required",
        17,
    );
    ok(t.path(), &["branch", "delete-remote", "origin", "side", "--yes"]);
    assert_eq!(t.git(&["ls-remote", "origin", "refs/heads/side"]), "");
}

#[test]
fn commits_only_the_named_paths() {
    let t = seeded();
    t.write("other.txt", "other\n");
    t.git(&["add", "other.txt"]);
    t.write("a.txt", "mine\n");
    ok(t.path(), &["commit", "-m", "Mine", "a.txt"]);
    assert_eq!(t.git(&["show", "--format=", "--name-only", "HEAD"]), "a.txt");
    assert_eq!(t.git(&["status", "--porcelain"]), "A  other.txt");
    t.write("a.txt", "again\n");
    ok(t.path(), &["commit", "-m", "Both", "--include", "a.txt"]);
    assert_eq!(
        t.git(&["show", "--format=", "--name-only", "HEAD"]),
        "a.txt\nother.txt"
    );
    fails(t.path(), &["commit", "-m", "Typo", "nope.txt"], "not_found", 4);
}

#[test]
fn a_tag_is_pushed_without_the_branch() {
    let t = seeded();
    t.add_origin();
    let published = t.git(&["rev-parse", "HEAD"]);
    t.commit("a.txt", "draft\n", "Draft");
    t.git(&["tag", "v1"]);
    t.git(&["tag", "v2"]);
    let error = fails(t.path(), &["push", "--tag", "v1"], "confirmation_required", 17);
    let plan = &error["preview"]["push"];
    assert_eq!(plan["updates"].as_array().unwrap().len(), 1);
    assert_eq!(plan["updates"][0]["destination"], "refs/tags/v1");
    assert_eq!(plan["updates"][0]["effect"], "create");
    assert_eq!(
        (&plan["remote"], &plan["checked"]),
        (&"origin".into(), &true.into())
    );
    ok(t.path(), &["push", "--tag", "v1", "--yes"]);
    let remote = t.git(&["ls-remote", "origin"]);
    assert!(
        remote.contains("refs/tags/v1") && !remote.contains("refs/tags/v2"),
        "{remote}"
    );
    assert!(
        remote.contains(&format!("{published}\trefs/heads/main")),
        "{remote}"
    );
    ok(t.path(), &["push", "--tags-only", "--yes"]);
    let remote = t.git(&["ls-remote", "origin"]);
    assert!(remote.contains("refs/tags/v2"), "{remote}");
    assert!(
        remote.contains(&format!("{published}\trefs/heads/main")),
        "{remote}"
    );
    fails(
        t.path(),
        &["push", "--tag", "v1", "--force"],
        "invalid_argument",
        2,
    );
}

#[test]
fn fetch_and_pull_from_another_clone() {
    let t = seeded();
    let origin = t.add_origin();
    let other = t.sibling("other");
    let git = |dir: &std::path::Path, args: &[&str]| {
        let status = std::process::Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=o",
                "-c",
                "user.email=o@e",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    git(
        t.path(),
        &["clone", "-q", origin.to_str().unwrap(), other.to_str().unwrap()],
    );
    std::fs::write(other.join("b.txt"), "b\n").unwrap();
    git(&other, &["add", "b.txt"]);
    git(&other, &["commit", "-q", "-m", "from elsewhere"]);
    git(&other, &["push", "-q"]);

    ok(t.path(), &["fetch"]);
    assert_eq!(ok(t.path(), &["status"])["behind"], 1);
    ok(t.path(), &["pull"]);
    assert_eq!(t.read("b.txt"), "b\n");
    ok(t.path(), &["fetch", "origin"]);

    // Options: a merge commit in any case, and uncommitted changes come back
    std::fs::write(other.join("b.txt"), "b2\n").unwrap();
    git(&other, &["commit", "-q", "-am", "again"]);
    git(&other, &["push", "-q"]);
    std::fs::write(t.path().join("draft.txt"), "draft\n").unwrap();
    ok(t.path(), &["stage", "draft.txt"]);
    ok(t.path(), &["fetch", "--no-prune", "--tags"]);
    ok(t.path(), &["pull", "--no-ff", "--autostash"]);
    assert_eq!(t.read("b.txt"), "b2\n");
    assert_eq!(t.read("draft.txt"), "draft\n");
    assert_eq!(t.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
    fails(
        t.path(),
        &["fetch", "--", "--upload-pack=x"],
        "invalid_argument",
        2,
    );
}

#[test]
fn lists_submodules_large_files_and_finished_branches() {
    let t = TestRepo::new();
    t.commit("a.txt", "a\n", "one");
    t.git(&["branch", "done"]);
    assert_eq!(ok(t.path(), &["submodules"]).as_array().unwrap().len(), 0);
    assert_eq!(ok(t.path(), &["lfs"])["files"].as_array().unwrap().len(), 0);
    let plan = ok(t.path(), &["merged-branches"]);
    assert_eq!(plan["main"], "main");
    assert_eq!(plan["branches"][0]["name"], "done");
    assert!(plan["branches"][0]["protection"].is_null());
}

#[test]
fn merge_conflicts_are_listed_shown_and_resolved() {
    let t = diverged();
    let preview = ok(t.path(), &["--dry-run", "merge", "other"]);
    assert_eq!(paths(&preview["preview"]["files"]), ["a.txt"]);
    fails(t.path(), &["merge", "other"], "conflict", 7);

    let list = ok(t.path(), &["conflicts"]);
    assert_eq!(list["ongoing"], "merge");
    assert_eq!(paths(&list["files"]), ["a.txt"]);
    let file = ok(t.path(), &["conflicts", "a.txt"]);
    assert_eq!(file["parts"][0]["ours"], "ours\n");
    assert_eq!(file["parts"][0]["theirs"], "theirs\n");

    ok(t.path(), &["merge", "--abort"]);
    assert_eq!(t.read("a.txt"), "ours\ntwo\nthree\n");

    fails(t.path(), &["merge", "other"], "conflict", 7);
    fails(t.path(), &["resolve", "a.txt"], "invalid_argument", 2);
    let merged = t.sibling("merged.txt");
    std::fs::write(&merged, "both\ntwo\nthree\n").unwrap();
    ok(
        t.path(),
        &["resolve", "a.txt", "--content-file", merged.to_str().unwrap()],
    );
    ok(t.path(), &["merge", "--continue"]);
    assert_eq!(t.read("a.txt"), "both\ntwo\nthree\n");
    assert_eq!(ok(t.path(), &["status"])["ongoing"], Value::Null);
}

#[test]
fn previews_name_the_files_that_will_conflict() {
    let t = diverged();
    for command in ["merge", "rebase"] {
        let preview = ok(t.path(), &["--dry-run", command, "other"]);
        assert_eq!(
            preview["preview"]["conflicts"],
            serde_json::json!(["a.txt"]),
            "{command}"
        );
    }
    let preview = ok(t.path(), &["--dry-run", "merge", "--ff-only", "HEAD"]);
    assert_eq!(preview["preview"]["conflicts"], serde_json::json!([]));
}

#[test]
fn a_commit_can_have_another_author() {
    let t = TestRepo::new();
    t.write("a.txt", "1");
    t.git(&["add", "-A"]);
    fails(
        t.path(),
        &["commit", "-m", "x", "--author", "nobody"],
        "invalid_argument",
        2,
    );
    ok(
        t.path(),
        &["commit", "-m", "x", "--author", "Some One <one@example.com>"],
    );
    assert_eq!(
        t.git(&["log", "-1", "--format=%an <%ae>"]),
        "Some One <one@example.com>"
    );
}

#[test]
fn rebase_continue_skip_and_abort() {
    let t = diverged();
    fails(t.path(), &["rebase", "other"], "conflict", 7);
    ok(t.path(), &["rebase", "--abort"]);
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "our change");

    fails(t.path(), &["rebase", "other"], "conflict", 7);
    ok(t.path(), &["rebase", "--skip"]);
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "their change");

    let t = diverged();
    fails(t.path(), &["rebase", "other"], "conflict", 7);
    ok(t.path(), &["resolve", "a.txt", "--theirs"]);
    ok(t.path(), &["rebase", "--continue"]);
    assert_eq!(ok(t.path(), &["status"])["ongoing"], Value::Null);
}

#[test]
fn stash_round_trip() {
    let t = seeded();
    t.write("a.txt", "wip\n");
    ok(t.path(), &["stash", "push", "-m", "work in progress"]);
    assert_eq!(t.read("a.txt"), "one\ntwo\nthree\n");
    let list = ok(t.path(), &["stash"]);
    assert!(
        list["stashes"][0]["message"]
            .as_str()
            .unwrap()
            .contains("work in progress")
    );
    ok(t.path(), &["stash", "apply"]);
    assert_eq!(t.read("a.txt"), "wip\n");
    t.git(&["checkout", "--", "a.txt"]);
    ok(t.path(), &["stash", "pop"]);
    assert_eq!(ok(t.path(), &["stash", "list"])["stashes"], serde_json::json!([]));
    ok(t.path(), &["stash", "push"]);
    ok(t.path(), &["stash", "drop", "0"]);
    assert_eq!(ok(t.path(), &["stash", "list"])["stashes"], serde_json::json!([]));
    ok(t.path(), &["undo"]);
    let restored = ok(t.path(), &["stash", "list"]);
    assert_eq!(restored["stashes"].as_array().unwrap().len(), 1);
}

#[test]
fn worktrees_add_list_and_remove() {
    let t = seeded();
    let path = t.sibling("second tree");
    let path_text = path.to_str().unwrap();
    ok(t.path(), &["worktree", "add", path_text, "side", "-b"]);
    assert!(path.join("a.txt").is_file());
    assert_eq!(
        ok(t.path(), &["worktree"])["worktrees"].as_array().unwrap().len(),
        2
    );
    std::fs::write(path.join("a.txt"), "dirty\n").unwrap();
    fails(t.path(), &["worktree", "remove", path_text], "dirty_worktree", 6);
    fails(
        t.path(),
        &["worktree", "remove", "--force", path_text],
        "confirmation_required",
        17,
    );
    ok(t.path(), &["worktree", "remove", "--force", "--yes", path_text]);
    assert!(!path.exists());
}

#[test]
fn checkpoint_journal_undo_and_redo() {
    let t = seeded();
    t.write("a.txt", "keep me\n");
    let checkpoint = ok(t.path(), &["checkpoint", "before"]);
    let id = checkpoint["entry"]["id"].as_str().unwrap().to_owned();
    t.write("a.txt", "broken\n");
    ok(t.path(), &["journal", "--restore", &id]);
    assert_eq!(t.read("a.txt"), "keep me\n");

    ok(t.path(), &["stage", "a.txt"]);
    ok(t.path(), &["commit", "-m", "second"]);
    let journal = ok(t.path(), &["journal", "-n", "1"]);
    assert_eq!(journal["entries"][0]["action"], "commit");
    assert_eq!(journal["entries"][0]["actor"], "cli");
    let preview = ok(t.path(), &["--dry-run", "undo"]);
    assert!(preview["preview"]["summary"].as_str().unwrap().contains("commit"));
    ok(t.path(), &["undo"]);
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "first");
    ok(t.path(), &["redo"]);
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "second");
}

#[test]
fn undo_says_that_a_push_stays_on_the_remote() {
    let t = seeded();
    t.add_origin();
    t.write("a.txt", "4\n");
    ok(t.path(), &["stage", "a.txt"]);
    ok(t.path(), &["commit", "-m", "second"]);
    ok(t.path(), &["push", "--yes"]);
    let preview = ok(t.path(), &["--dry-run", "undo"]);
    assert!(
        preview["preview"]["notes"][0]
            .as_str()
            .unwrap()
            .contains("remote")
    );
    assert!(ok(t.path(), &["undo"])["note"].as_str().is_some());
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "first");
}

#[test]
fn open_launches_the_app() {
    let t = seeded();
    let planned = ok(t.path(), &["--dry-run", "open"]);
    assert!(
        planned["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("repo"))
    );
    // Any program that accepts a path argument stands in for the app
    let stand_in = if cfg!(windows) { "where" } else { "true" };
    let output = command(t.path())
        .env("GITXIUM_APP", stand_in)
        .args(["--json", "open"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = command(t.path())
        .env("GITXIUM_APP", "/no/such/app")
        .args(["--json", "open"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    fails(t.path(), &["open", "missing-folder"], "not_found", 4);
}

#[test]
fn errors_use_the_envelope_and_stable_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    fails(dir.path(), &["status"], "not_a_repository", 3);
    let (code, value) = json(dir.path(), &["no-such-command"]);
    assert_eq!(
        (code, &value["error"]["code"]),
        (2, &Value::from("invalid_argument"))
    );

    let t = seeded();
    // -C selects the repository from anywhere
    let data = ok(dir.path(), &["-C", t.path().to_str().unwrap(), "status"]);
    assert_eq!(data["branch"], "main");

    let output = run(dir.path(), &["status"]);
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("error[not_a_repository]"));
    assert!(run(dir.path(), &["--version"]).status.success());
}
