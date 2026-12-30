//! Reading versions of files and changing remarks through the built binary.

mod common;

use common::{fails, ok, run};
use gitxium_core::testing::TestRepo;
use serde_json::json;

fn seeded() -> TestRepo {
    let t = TestRepo::new();
    t.commit("a.txt", "one\ntwo\n", "first");
    t.commit("src/b.txt", "b\n", "second");
    t
}

#[test]
fn a_file_is_read_as_it_was() {
    let t = seeded();
    t.commit("a.txt", "new\n", "third");
    t.write("a.txt", "staged\n");
    t.git(&["add", "a.txt"]);
    t.write("a.txt", "on disk\n");
    let text = |args: &[&str]| ok(t.path(), args)["body"]["text"].clone();
    assert_eq!(text(&["file", "a.txt"]), "new\n");
    assert_eq!(text(&["file", "a.txt", "--revision", "HEAD~1"]), "one\ntwo\n");
    assert_eq!(text(&["file", "a.txt", "--staged"]), "staged\n");
    let plain = run(t.path(), &["file", "a.txt", "--revision", "HEAD~2"]);
    assert_eq!(plain.stdout, b"one\ntwo\n");
    fails(t.path(), &["file", "gone.txt"], "not_found", 4);
    fails(t.path(), &["file", "../a.txt"], "invalid_argument", 2);
    fails(
        t.path(),
        &["file", "a.txt", "--revision=--output=x"],
        "invalid_argument",
        2,
    );
}

#[test]
fn encodings_are_recognized_and_binary_files_are_not_printed() {
    let t = seeded();
    // "简体中文" in GB 18030
    let chinese = b"\xbc\xf2\xcc\xe5\xd6\xd0\xce\xc4\n";
    std::fs::write(t.path().join("gb.txt"), chinese).unwrap();
    std::fs::write(t.path().join("bin"), b"a\0b").unwrap();
    t.git(&["add", "-A"]);
    let content = ok(t.path(), &["file", "gb.txt", "--staged"]);
    assert_eq!(content["body"]["text"], "简体中文\n");
    assert_eq!(
        ok(t.path(), &["file", "bin", "--staged"])["body"]["kind"],
        "binary"
    );
}

#[test]
fn a_file_is_saved_outside_the_repository_only() {
    let t = seeded();
    let folder = tempfile::tempdir().unwrap();
    let target = folder.path().join("old.txt");
    let name = target.to_str().unwrap();
    let planned = ok(t.path(), &["--dry-run", "file", "a.txt", "-o", name]);
    assert_eq!(planned["replaces"], false);
    assert!(!target.exists());
    ok(t.path(), &["file", "a.txt", "-o", name]);
    assert_eq!(std::fs::read(&target).unwrap(), b"one\ntwo\n");
    fails(
        t.path(),
        &["file", "a.txt", "-o", "copy.txt"],
        "invalid_argument",
        2,
    );
}

#[test]
fn files_of_a_version_are_listed_and_paged() {
    let t = seeded();
    let all = ok(t.path(), &["files"]);
    assert_eq!(common::paths(&all["files"]), ["a.txt", "src/b.txt"]);
    assert_eq!(
        common::paths(&ok(t.path(), &["files", "HEAD~1"])["files"]),
        ["a.txt"]
    );
    assert_eq!(
        common::paths(&ok(t.path(), &["files", "--path", "src/"])["files"]),
        ["src/b.txt"]
    );
    let page = ok(t.path(), &["files", "--limit", "1"]);
    assert_eq!(
        (&page["files"]["total"], &page["files"]["omitted"]),
        (&json!(2), &json!(1))
    );
    let cursor = page["files"]["next_cursor"].as_str().unwrap();
    let rest = ok(t.path(), &["files", "--cursor", cursor]);
    assert_eq!(common::paths(&rest["files"]["items"]), ["src/b.txt"]);
    t.commit("c.txt", "c\n", "third");
    fails(t.path(), &["files", "--cursor", cursor], "stale_plan", 21);
}

#[test]
fn remarks_are_added_changed_and_removed() {
    let t = seeded();
    t.write("a.txt", "one\nTWO\n");
    let add = ["annotations", "add", "a.txt", "-L", "2,2", "--text", "Why?"];
    ok(t.path(), &[&["--dry-run"], &add[..]].concat());
    assert_eq!(ok(t.path(), &["annotations"])["annotations"], json!([]));
    let added = ok(t.path(), &add);
    assert_eq!(added["annotation"]["code"], json!(["+TWO"]));
    let old = [
        "annotations",
        "add",
        "a.txt",
        "-L",
        "2,2",
        "--old",
        "-t",
        "Was fine",
    ];
    assert_eq!(ok(t.path(), &old)["annotation"]["code"], json!(["-two"]));
    fails(
        t.path(),
        &["annotations", "add", "a.txt", "-L", "9,9", "-t", "x"],
        "not_found",
        4,
    );
    ok(t.path(), &["annotations", "edit", "1", "-t", "Because"]);
    let text = ok(t.path(), &["annotations"])["text"].clone();
    assert!(text.as_str().unwrap().contains("Because"));
    fails(t.path(), &["annotations", "remove", "7"], "not_found", 4);
    ok(t.path(), &["annotations", "remove", "1"]);
    assert_eq!(
        ok(t.path(), &["annotations", "remove", "--all"])["removed"],
        json!([2])
    );
    fails(t.path(), &["annotations", "remove"], "invalid_argument", 2);
}
