//! Putting mistakes in local commits right on the command line.

mod common;

use common::{fails, ok, run};
use gitxium_core::testing::TestRepo;

/// `first` is on the remote, `second` and `key` are not.
fn seeded() -> TestRepo {
    let t = TestRepo::new();
    t.commit("a.txt", "a\n", "first");
    t.add_origin();
    t.commit("b.txt", "b\n", "second");
    t.commit(".env", "KEY=1\n", "key");
    t
}

fn subjects(t: &TestRepo, branch: &str) -> String {
    t.git(&["log", "--reverse", "--format=%s", branch])
        .replace('\n', ",")
}

#[test]
fn commits_are_moved() {
    let t = seeded();
    let dir = t.path();
    let preview = ok(
        dir,
        &[
            "move-commits",
            "topic",
            "HEAD",
            "--create",
            "--switch",
            "--dry-run",
        ],
    );
    assert_eq!(preview["preview"]["commits"].as_array().unwrap().len(), 1);
    ok(dir, &["move-commits", "topic", "HEAD", "--create", "--switch"]);
    assert_eq!(subjects(&t, "main"), "first,second");
    assert_eq!(t.git(&["branch", "--show-current"]), "topic");
    ok(dir, &["undo"]);
    assert_eq!(subjects(&t, "main"), "first,second,key");
    fails(dir, &["move-commits", "missing"], "not_found", 4);
    t.git(&["branch", "other", "main~2"]);
    fails(dir, &["move-commits", "other", "--create"], "already_exists", 5);
    ok(dir, &["move-commits", "other"]);
    assert_eq!(subjects(&t, "main"), "first");
    assert_eq!(subjects(&t, "other"), "first,second,key");
}

#[test]
fn an_author_is_corrected() {
    let t = seeded();
    let dir = t.path();
    fails(dir, &["fix-author"], "nothing_to_commit", 8);
    t.git(&["config", "user.email", "me@work.example"]);
    let none = &["fix-author", "--from", "nobody@example.com"];
    fails(dir, none, "nothing_to_commit", 8);
    ok(dir, &["fix-author", "HEAD"]);
    let emails = || t.git(&["log", "--format=%ae"]).replace('\n', ",");
    assert_eq!(emails(), "me@work.example,test@example.com,test@example.com");
    ok(
        dir,
        &["fix-author", "--name", "Other", "--email", "o@example.com"],
    );
    assert_eq!(emails(), "o@example.com,o@example.com,test@example.com");
}

#[test]
fn a_file_is_taken_out() {
    let t = seeded();
    let dir = t.path();
    let output = run(dir, &["take-out", "--list"]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.lines().next().unwrap().contains(".env  (unwanted)"),
        "{text}"
    );
    let preview = ok(dir, &["take-out", ".env", "--dry-run"]);
    assert!(preview.to_string().contains("must be revoked"), "{preview}");
    ok(dir, &["take-out", ".env", "--delete", "--ignore"]);
    assert_eq!(subjects(&t, "main"), "first,second");
    assert!(!dir.join(".env").exists());
    assert_eq!(t.read(".gitignore"), "/.env\n");
    ok(dir, &["undo"]);
    assert_eq!(t.read(".env"), "KEY=1\n");
    fails(dir, &["take-out", "a.txt"], "not_found", 4);
}
