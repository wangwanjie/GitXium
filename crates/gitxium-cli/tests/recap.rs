//! Work recaps and release notes from the command line.

mod common;

use std::path::{Path, PathBuf};

use common::{CONFIG, command, fails, ok, run};
use gitxium_core::testing::TestRepo;
use gitxium_i18n::{Language, translate_in};
use serde_json::{Value, json};

fn stdout(dir: &Path, args: &[&str]) -> String {
    let output = run(dir, args);
    assert!(output.status.success(), "{args:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn subjects(data: &Value) -> Vec<&str> {
    let repositories = data["repositories"].as_array().unwrap().iter();
    let days = repositories.flat_map(|repository| repository["days"].as_array().unwrap());
    let commits = days.flat_map(|day| day["commits"].as_array().unwrap());
    commits
        .map(|commit| commit["subject"].as_str().unwrap())
        .collect()
}

/// Two repositories with a commit of today each, both on the home page of a folder of their own.
fn listed() -> (TestRepo, TestRepo, tempfile::TempDir, PathBuf) {
    let (one, two) = (TestRepo::new(), TestRepo::new());
    one.commit("a.txt", "1\n", "feat(ui): Add <b>");
    two.commit("a.txt", "1\n", "Tidy up");
    two.git(&["config", "user.email", "work@example.com"]);
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    for (repo, group) in [(&one, "One"), (&two, "Two")] {
        ok(&root, &["group", "add", group]);
        let path = repo.path().to_str().unwrap();
        ok(&root, &["project", "add", path, "--group", group]);
        ok(&root, &["project", "describe", path, "--name", group]);
    }
    (one, two, dir, root)
}

#[test]
fn a_recap_covers_the_home_page() {
    let (one, two, _dir, root) = listed();
    let data = ok(&root, &["recap"]);
    // The second repository belongs to another address now
    assert_eq!(subjects(&data), ["feat(ui): Add <b>"]);
    assert_eq!(data["total"], 1);
    assert_eq!(data["repositories"][0]["name"], "One");
    assert_eq!(
        data["repositories"][0]["days"][0]["commits"][0]["section"],
        "features"
    );

    // An address the user added in the app
    let file = root.join(CONFIG).join("settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    settings["recap"] = json!({ "emails": ["test@example.com"] });
    std::fs::write(&file, settings.to_string()).unwrap();
    let data = ok(&root, &["recap", "week", "--by", "day"]);
    assert_eq!(subjects(&data).len(), 2);
    assert_eq!(subjects(&ok(&root, &["recap", "--group", "Two"])), ["Tidy up"]);
    fails(&root, &["recap", "--group", "Gone"], "not_found", 4);

    let text = stdout(&root, &["recap", "--no-unfinished"]);
    assert!(
        text.contains("## One\n\n### Features\n\n- ui: Add \\<b>\n"),
        "{text}"
    );
    let text = stdout(&root, &["recap", "--plain", "--no-unfinished"]);
    assert!(text.contains("\nOne\nFeatures\n- ui: Add <b>\n"), "{text}");
    let output = command(&root)
        .env("GITXIUM_LANG", "zh-Hans")
        .arg("recap")
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.starts_with("# 工作回顾 ") && text.contains("### 新功能"),
        "{text}"
    );

    two.write("new.txt", "text\n");
    let text = stdout(&root, &["recap"]);
    assert!(
        text.ends_with("## Unfinished\n\n- Two: uncommitted files: 1\n"),
        "{text}"
    );
    drop(one);
}

#[test]
fn periods_and_folders_are_chosen() {
    let (one, _two, _dir, root) = listed();
    let path = one.path().to_str().unwrap();
    assert!(subjects(&ok(&root, &["recap", "yesterday"])).is_empty());
    assert!(subjects(&ok(&root, &["recap", "last-week"])).is_empty());
    let since = ok(&root, &["recap", "--since", "7d", "--folder", path]);
    assert_eq!(subjects(&since).len(), 1);
    assert_eq!(since["repositories"].as_array().unwrap().len(), 1);
    fails(&root, &["recap", "--since", "someday"], "invalid_argument", 2);
    fails(
        &root,
        &["recap", "--since", "today", "--until", "yesterday"],
        "invalid_argument",
        2,
    );
    let gone = ok(&root, &["recap", "--folder", "gone", "--folder", path]);
    assert_eq!(gone["skipped"][0]["code"], "not_found");
    assert_eq!(subjects(&gone).len(), 1);
    let output = run(&root, &["recap", "--folder", "gone"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("skipped"));
}

#[test]
fn without_a_home_page_the_repository_around_counts() {
    let repo = TestRepo::new();
    repo.commit("sub/a.txt", "1\n", "Work");
    assert_eq!(subjects(&ok(&repo.path().join("sub"), &["recap"])), ["Work"]);
    let dir = tempfile::tempdir().unwrap();
    fails(dir.path(), &["recap"], "not_a_repository", 3);
}

#[test]
fn nobody_is_found_without_an_address() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n", "Work");
    repo.git(&["config", "--unset", "user.email"]);
    assert_eq!(ok(repo.path(), &["recap"])["no_identity"], true);
    let data = ok(repo.path(), &["recap", "--email", "Test@example.com"]);
    assert_eq!((subjects(&data).len(), &data["no_identity"]), (1, &json!(false)));
}

#[test]
fn release_notes_since_the_previous_tag() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n", "Begin");
    repo.git(&["tag", "v1.0"]);
    repo.commit("a.txt", "2\n", "fix: Crash");
    repo.git(&["tag", "v1.1"]);
    repo.commit("a.txt", "3\n", "feat: More");
    let commits = |data: &Value| data["commits"].as_array().unwrap().len();

    let latest = ok(repo.path(), &["release-notes"]);
    assert_eq!((&latest["from"]["name"], commits(&latest)), (&json!("v1.1"), 1));
    let tag = ok(repo.path(), &["release-notes", "v1.1"]);
    assert_eq!(tag["from"]["name"], "v1.0");
    assert!(tag["text"].as_str().unwrap().contains("### Fixes\n\n- Crash\n"));
    let more = ok(repo.path(), &["release-notes", "--from", "v1.0"]);
    assert_eq!(commits(&more), 2);
    let all = ok(repo.path(), &["release-notes", "v1.1", "--all"]);
    assert_eq!((commits(&all), &all["from"]), (2, &Value::Null));
    let first = ok(repo.path(), &["release-notes", "v1.0"]);
    assert_eq!((commits(&first), &first["from"]), (1, &Value::Null));
    let text = stdout(
        repo.path(),
        &["release-notes", "v1.1", "--ids", "--authors", "--plain"],
    );
    let id = &repo.git(&["rev-parse", "v1.1"])[..8];
    assert!(text.contains(&format!("- Crash (测试者, {id})")), "{text}");
    for args in [["release-notes", "v9"], ["release-notes", "--from=-x"]] {
        assert!(!run(repo.path(), &args).status.success());
    }
}

#[test]
fn every_word_of_a_report_is_translated() {
    for language in Language::ALL {
        gitxium_core::recap::text::Labels::read(|key| {
            let text = translate_in(language, key, &[]);
            assert_ne!(text, key, "{}", language.code());
            text
        });
    }
}
