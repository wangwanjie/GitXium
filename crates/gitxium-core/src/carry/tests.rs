use super::*;
use crate::testing::TestRepo;

/// `main` and `other` with different versions of `a`; `b` is the same on both, and only `other` has `new`.
fn two() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("a", "1\n2\n3\n4\n5\n6\n7\n", "Start");
    repo.commit("b", "b\n", "B");
    repo.git(&["switch", "-qc", "other"]);
    repo.commit("a", "1\n2\n3\n4\n5\n6\nseven\n", "Seven");
    repo.commit("new", "theirs\n", "New");
    repo.git(&["switch", "-q", "main"]);
    repo
}

fn state(repo: &TestRepo) -> String {
    [
        repo.git(&["symbolic-ref", "--short", "HEAD"]),
        repo.git(&["status", "--porcelain", "-uall"]),
        repo.git(&["diff"]),
        repo.git(&["diff", "--cached"]),
        repo.git(&["stash", "list"]),
    ]
    .join("\n--\n")
}

#[test]
fn tells_which_files_are_in_the_way() {
    let repo = two();
    repo.write("b", "changed\n");
    repo.write("unrelated", "x\n");
    // Nothing is in the way, so Git takes these along by itself
    assert!(repo.repo.inspect_switch("other").unwrap().files.is_empty());
    repo.repo.switch("other").unwrap();
    repo.git(&["switch", "-q", "main"]);

    repo.write("a", "one\n2\n3\n4\n5\n6\n7\n");
    repo.write("new", "mine\n");
    let before = state(&repo);
    let obstacle = repo.repo.inspect_switch("other").unwrap();
    assert_eq!(obstacle.files, ["a", "new"]);
    assert_eq!((obstacle.from.as_deref(), obstacle.changed), (Some("main"), 4));
    assert!(obstacle.misplaced.is_empty());
    assert_eq!(state(&repo), before);

    let error = repo.repo.inspect_switch("nowhere").unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
}

#[test]
fn changes_come_along() {
    let repo = two();
    repo.write("a", "one\n2\n3\n4\n5\n6\n7\n");
    repo.write("b", "staged\n");
    repo.git(&["add", "b"]);
    repo.write("unrelated", "x\n");
    let before = state(&repo);
    let done = repo.repo.switch_with("other", Carry::Bring).unwrap();
    assert_eq!(done, Carried::default());
    assert_eq!(repo.read("a"), "one\n2\n3\n4\n5\n6\nseven\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), " M a\nM  b\n?? unrelated");
    assert_eq!(repo.git(&["stash", "list"]), "");
    // One undo for all of it
    assert_eq!(repo.repo.journal(1).unwrap()[0].action, "switch.bring");
    repo.repo.undo().unwrap();
    assert_eq!(state(&repo), before);
}

#[test]
fn conflicts_keep_both_versions_and_the_stash() {
    let repo = two();
    repo.write("a", "1\n2\n3\n4\n5\n6\nSIEBEN\n");
    repo.write("new", "mine\n");
    repo.write("b", "changed\n");
    let before = state(&repo);
    let done = repo.repo.switch_with("other", Carry::Bring).unwrap();
    assert_eq!(done.conflicts, ["a", "new"]);
    let status = repo.repo.status().unwrap();
    assert_eq!(status.conflicts.len(), 2);
    for (path, ours) in [("a", "SIEBEN"), ("new", "mine")] {
        let text = repo.read(path);
        assert!(text.contains(ours) && text.contains("<<<<<<<"), "{text}");
        // The page for conflicts can work with it
        repo.repo.conflict(path).unwrap();
    }
    assert_eq!(repo.read("b"), "changed\n");
    let stash = done.stash.unwrap();
    assert_eq!(repo.git(&["show", &format!("{stash}:new")]), "mine");
    repo.repo.undo().unwrap();
    assert_eq!(state(&repo), before);
}

#[test]
fn a_new_file_that_is_the_same_there_is_no_conflict() {
    let repo = two();
    repo.write("new", "theirs\n");
    let done = repo.repo.switch_with("other", Carry::Bring).unwrap();
    assert_eq!(done, Carried::default());
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_file_in_the_place_of_a_folder_cannot_come_along() {
    let repo = two();
    repo.git(&["switch", "-q", "other"]);
    repo.commit("folder/inside", "x\n", "Folder");
    repo.commit("file", "x\n", "File");
    repo.git(&["switch", "-q", "main"]);
    repo.write("folder", "mine\n");
    repo.write("file/inside", "mine\n");
    let before = state(&repo);
    let obstacle = repo.repo.inspect_switch("other").unwrap();
    assert_eq!(obstacle.misplaced, ["file/inside", "folder"]);
    let error = repo.repo.switch_with("other", Carry::Bring).unwrap_err();
    assert_eq!(error.code, ErrorCode::DirtyWorktree);
    assert_eq!(state(&repo), before);
    // They can wait, though
    let id = repo
        .repo
        .switch_with("other", Carry::Leave)
        .unwrap()
        .stash
        .unwrap();
    assert_eq!(repo.read("file"), "x\n");
    repo.repo.switch("main").unwrap();
    repo.repo.put_back(&id).unwrap();
    assert_eq!(state(&repo), before);
}

#[test]
fn changes_wait_on_their_branch() {
    let repo = two();
    repo.git(&["branch", "-m", "main", "fix/深-1"]);
    repo.write("a", "one\n");
    repo.write("new", "mine\n");
    repo.write("b", "staged\n");
    repo.git(&["add", "b"]);
    let before = state(&repo);
    let id = repo
        .repo
        .switch_with("other", Carry::Leave)
        .unwrap()
        .stash
        .unwrap();
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(repo.read("new"), "theirs\n");
    let stashes = repo.repo.stashes().unwrap();
    assert_eq!(left_on(&stashes[0].message), Some("fix/深-1"));
    let waiting: Vec<_> = waiting_on(&stashes, "fix/深-1").map(|stash| &stash.id).collect();
    assert_eq!(waiting, [&id]);
    assert_eq!(waiting_on(&stashes, "other").count(), 0);
    // Not on another branch
    let error = repo.repo.put_back(&id).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);

    repo.repo.undo().unwrap();
    assert_eq!(state(&repo), before);
    repo.repo.redo().unwrap();
    repo.repo.switch("fix/深-1").unwrap();
    assert_eq!(repo.repo.put_back(&id).unwrap(), Carried::default());
    assert_eq!(state(&repo), before);
}

#[test]
fn a_repository_inside_stays_where_it_is() {
    let repo = two();
    repo.write("a", "one\n");
    repo.write("new", "mine\n");
    std::fs::create_dir(repo.path().join("inner")).unwrap();
    repo.git(&["init", "-q", "inner"]);
    repo.write("inner/file", "x\n");
    let id = repo
        .repo
        .switch_with("other", Carry::Leave)
        .unwrap()
        .stash
        .unwrap();
    assert_eq!(repo.read("inner/file"), "x\n");
    assert_eq!(repo.read("new"), "theirs\n");
    repo.repo.switch("main").unwrap();
    repo.repo.put_back(&id).unwrap();
    assert_eq!(
        (repo.read("a"), repo.read("new")),
        ("one\n".into(), "mine\n".into())
    );
}

#[test]
fn remote_branches_work_the_same_way() {
    let repo = two();
    repo.add_origin();
    repo.git(&["push", "-q", "origin", "other"]);
    repo.git(&["branch", "-q", "-D", "other"]);
    repo.write("a", "one\n2\n3\n4\n5\n6\n7\n");
    let obstacle = repo.repo.inspect_switch("origin/other").unwrap();
    assert_eq!(obstacle.files, ["a"]);
    repo.repo.switch_with("origin/other", Carry::Bring).unwrap();
    assert_eq!(repo.git(&["rev-parse", "--abbrev-ref", "@{u}"]), "origin/other");
    assert_eq!(repo.read("a"), "one\n2\n3\n4\n5\n6\nseven\n");
}

#[test]
fn a_failure_halfway_leaves_everything_as_it_was() {
    let repo = two();
    repo.write("a", "one\n");
    repo.write("new", "mine\n");
    let before = state(&repo);
    // Git refuses to switch while someone else works on that branch
    let place = repo.sibling("elsewhere");
    repo.git(&["worktree", "add", "-q", &place.to_string_lossy(), "other"]);
    for carry in [Carry::Bring, Carry::Leave] {
        assert!(repo.repo.switch_with("other", carry).is_err());
        assert_eq!(state(&repo), before, "{carry:?}");
    }
}

#[test]
fn nothing_happens_without_a_reason() {
    let repo = two();
    repo.write("a", "one\n");
    let before = state(&repo);
    assert_eq!(
        repo.repo.switch_with("main", Carry::Leave).unwrap(),
        Carried::default()
    );
    assert_eq!(state(&repo), before);
    repo.git(&["checkout", "-q", "--", "a"]);
    // The changes are gone since someone looked
    assert_eq!(
        repo.repo.switch_with("other", Carry::Leave).unwrap(),
        Carried::default()
    );
    assert_eq!(repo.git(&["branch", "--show-current"]), "other");

    repo.git(&["checkout", "-q", "--detach"]);
    repo.write("a", "one\n");
    let error = repo.repo.switch_with("main", Carry::Leave).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert!(repo.repo.switch_with("main", Carry::Bring).is_ok());
}

#[test]
fn unfinished_operations_come_first() {
    let repo = two();
    repo.commit("a", "x\n", "Ours");
    let merge = crate::runner::Git::at(repo.path())
        .writes()
        .args(["merge", "other"])
        .output();
    assert_ne!(merge.unwrap().code, 0);
    let error = repo.repo.switch_with("other", Carry::Bring).unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
}

#[test]
fn only_its_own_label_counts() {
    // Older versions of Git leave out the part before the last slash
    assert_eq!(left_on("On b: left on a/b (GitXium)"), Some("a/b"));
    for other in [
        "WIP on main: 1234567 left on main (GitXium)",
        "On main: left on",
        "On main: left on the table (GitXium)",
        "On main: left on  (GitXium)",
        "left on main (GitXium)",
    ] {
        assert_eq!(left_on(other), None, "{other}");
    }
}
