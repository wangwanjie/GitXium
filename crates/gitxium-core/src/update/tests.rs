use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::testing::{
    Answer, TestServer,
    updates::{self, LIST, PACKAGE},
};

const TARGET: Option<&str> = Some("linux-x64-deb");

fn version(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn find(server: &TestServer) -> Result<Option<Release>> {
    check(
        &updates::source(server),
        &version("0.1.0"),
        TARGET,
        &Cancel::new(),
    )
}

fn get(server: &TestServer, release: &Release, folder: &Path) -> Result<PathBuf> {
    download(&updates::source(server), release, folder, &|_| {}, &Cancel::new())
}

fn count(server: &TestServer, part: &str) -> usize {
    let asked = server.asked();
    asked.iter().filter(|asked| asked.path.contains(part)).count()
}

#[test]
fn the_key_of_the_project_can_be_read() {
    assert!(PublicKey::decode(KEY.trim()).is_ok());
}

#[test]
fn finds_and_fetches_the_package_for_this_installation_once() {
    let server = TestServer::start(updates::answer);
    let folder = tempfile::tempdir().unwrap();
    let release = find(&server).unwrap().unwrap();
    assert_eq!(release.version, version("9.0.0"));
    assert_eq!(release.page, format!("{}/tag/v9.0.0", server.url));
    let notes = release.notes.iter().map(|note| note.version.to_string());
    assert_eq!(notes.collect::<Vec<_>>(), ["9.0.0", "8.5.0"]);
    assert_eq!(downloaded(&release, folder.path()), None);
    let received = AtomicU64::new(0);
    let progress = |bytes| received.store(bytes, Ordering::Relaxed);
    let source = updates::source(&server);
    let file = download(&source, &release, folder.path(), &progress, &Cancel::new()).unwrap();
    assert_eq!(file, folder.path().join("GitXium_9.0.0_linux_x64.deb"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), PACKAGE);
    assert_eq!(received.into_inner(), PACKAGE.len() as u64);
    assert_eq!(get(&server, &release, folder.path()).unwrap(), file);
    assert_eq!(count(&server, ".deb"), 1);
    // Changed after it arrived
    let package = release.package.clone().unwrap();
    package.check(&file).unwrap();
    std::fs::write(&file, "something else").unwrap();
    assert_eq!(package.check(&file).unwrap_err().code, ErrorCode::InvalidArgument);
    get(&server, &release, folder.path()).unwrap();
    assert_eq!(count(&server, ".deb"), 2);
}

#[test]
fn the_same_and_older_versions_are_no_update() {
    let server = TestServer::start(updates::answer);
    for current in ["9.0.0", "9.0.1", "10.0.0-beta.1"] {
        let found = check(
            &updates::source(&server),
            &version(current),
            TARGET,
            &Cancel::new(),
        );
        assert_eq!(found.unwrap(), None, "{current}");
    }
    let before = check(
        &updates::source(&server),
        &version("9.0.0-rc.1"),
        TARGET,
        &Cancel::new(),
    );
    assert!(before.unwrap().is_some());
}

#[test]
fn an_installation_without_a_package_still_learns_of_the_version() {
    let server = TestServer::start(updates::answer);
    let source = updates::source(&server);
    let release = check(&source, &version("0.1.0"), None, &Cancel::new())
        .unwrap()
        .unwrap();
    assert_eq!(release.package, None);
    let folder = tempfile::tempdir().unwrap();
    assert_eq!(
        get(&server, &release, folder.path()).unwrap_err().code,
        ErrorCode::NotFound
    );
}

#[test]
fn a_changed_list_or_another_key_is_refused() {
    let changed = TestServer::start(|asked| match asked.path.as_str() {
        "/latest/download/update.json" => Answer::new(200, LIST.replace("9.0.0", "9.0.1")),
        _ => updates::answer(asked),
    });
    assert_eq!(find(&changed).unwrap_err().code, ErrorCode::InvalidArgument);

    let honest = TestServer::start(updates::answer);
    let project = Source::new(&honest.url, KEY);
    let error = check(&project, &version("0.1.0"), TARGET, &Cancel::new()).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);

    let unsigned = TestServer::start(|asked| {
        if asked.path.ends_with(".minisig") {
            return Answer::new(200, "nothing of the kind");
        }
        updates::answer(asked)
    });
    assert_eq!(find(&unsigned).unwrap_err().code, ErrorCode::InvalidArgument);
}

#[test]
fn a_damaged_package_is_not_kept() {
    for body in [
        "a newer GitXiuM\n",
        "a newer",
        "a newer GitXium\nand something more",
    ] {
        let server = TestServer::start(move |asked| {
            if asked.path.ends_with(".deb") {
                return Answer::new(200, body);
            }
            updates::answer(asked)
        });
        let folder = tempfile::tempdir().unwrap();
        let release = find(&server).unwrap().unwrap();
        let error = get(&server, &release, folder.path()).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{body}");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    }
}

#[test]
fn says_what_is_wrong_with_the_connection() {
    let nothing = TestServer::start(|_| Answer::new(404, ""));
    assert_eq!(find(&nothing).unwrap_err().code, ErrorCode::NotFound);
    let broken = TestServer::start(|_| Answer::new(503, ""));
    assert_eq!(find(&broken).unwrap_err().code, ErrorCode::Network);
    let silent = TestServer::start(|_| Answer {
        hang_up: true,
        ..Answer::new(200, "")
    });
    assert_eq!(find(&silent).unwrap_err().code, ErrorCode::Network);
    let plain = Source::new("http://example.com", KEY);
    let error = check(&plain, &version("0.1.0"), TARGET, &Cancel::new()).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    let cancel = Cancel::new();
    cancel.cancel();
    let source = updates::source(&nothing);
    let error = check(&source, &version("0.1.0"), TARGET, &cancel).unwrap_err();
    assert!(matches!(error.code, ErrorCode::Cancelled | ErrorCode::NotFound));
}

#[test]
fn names_that_lead_elsewhere_are_refused() {
    let package = |name: &str, size| Package {
        target: "x".into(),
        name: name.into(),
        size,
        sha256: "0".repeat(64),
    };
    assert!(package("GitXium_9.0.0-rc.1+2_x64.deb", 1).is_plausible());
    for name in ["", "..", "../x", "a/b", "a\\b", ".hidden", "C:x"] {
        assert!(!package(name, 1).is_plausible(), "{name}");
    }
    assert!(!package("x", 0).is_plausible() && !package("x", MAX_PACKAGE + 1).is_plausible());
}

#[test]
fn only_the_package_in_use_is_kept() {
    let folder = tempfile::tempdir().unwrap();
    let keep = folder.path().join("keep");
    std::fs::write(&keep, "").unwrap();
    std::fs::write(folder.path().join("old"), "").unwrap();
    std::fs::create_dir(folder.path().join("mount")).unwrap();
    prune(folder.path(), Some(&keep));
    let left: Vec<_> = std::fs::read_dir(folder.path()).unwrap().flatten().collect();
    assert_eq!(left.len(), 1);
    assert!(keep.exists());
    prune(&folder.path().join("missing"), None);
}

#[test]
fn notes_cover_what_is_new_to_this_version_only() {
    let list = |notes: &str| format!(r#"{{"version": "3.0.0", "packages": []{notes}}}"#);
    let read = |list: String, current: &str| read(list.as_bytes(), "https://x", &version(current), None);
    let notes = list(
        r#", "notes": [
            {"version": "1.0.0", "text": "one"},
            {"version": "3.0.0", "date": "2026-12-25", "text": "three"},
            {"version": "2.0.0", "text": "two"},
            {"version": "4.0.0", "text": "not out yet"}
        ]"#,
    );
    let release = read(notes.clone(), "1.0.0").unwrap().unwrap();
    let texts: Vec<_> = release.notes.iter().map(|note| note.text.as_str()).collect();
    assert_eq!(texts, ["three", "two"]);
    assert_eq!(release.notes[0].date.as_deref(), Some("2026-12-25"));
    assert_eq!(read(notes, "2.5.0").unwrap().unwrap().notes.len(), 1);
    // Lists of older releases have none
    assert!(read(list(""), "1.0.0").unwrap().unwrap().notes.is_empty());
}

#[test]
fn a_version_is_found_in_the_changelog() {
    let log = "# Log\n\n## [Unreleased]\n\n## [1.10.0] - 2026-01-02\n\nText\n\n### Fixed\n\n- a\n\n## [1.1.0]\n\nOld\n";
    let note = note_in(log, &version("1.10.0")).unwrap();
    assert_eq!(note.date.as_deref(), Some("2026-01-02"));
    assert_eq!(note.text, "Text\n\n### Fixed\n\n- a");
    let old = note_in(log, &version("1.1.0")).unwrap();
    assert_eq!((old.date, old.text.as_str()), (None, "Old"));
    assert_eq!(note_in(log, &version("1.0.0")), None);
}
