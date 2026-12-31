use super::*;
use crate::{
    candidate::CommitScope,
    commit::{CommitOptions, ResetMode},
};
use crate::{integrate::MergeMode, remote::PullMode, runner::Cancel, testing::TestRepo};

const BASE: &str = "url=prod\nport=1\n\n\n\n\nlast=1\n";
const LOCAL: &str = "url=mine\nport=1\n\n\n\n\nlast=1\n";

fn names(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

fn listed(repo: &TestRepo) -> Vec<(String, LocalState)> {
    let files = repo.repo.local_files().unwrap();
    files.into_iter().map(|file| (file.path, file.state)).collect()
}

fn kept(state: LocalState) -> Vec<(String, LocalState)> {
    vec![("cfg".into(), state)]
}

/// `cfg` is kept with a local change; `side` has a new version of it with `theirs`.
fn kept_and_changed(theirs: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("cfg", BASE, "one");
    repo.git(&["checkout", "-qb", "side"]);
    repo.commit("cfg", theirs, "two");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("cfg", LOCAL);
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    repo
}

#[test]
fn kept_changes_leave_the_list_and_no_commit_takes_them() {
    let repo = TestRepo::new();
    repo.commit("cfg", BASE, "one");
    repo.commit("other", "1\n", "two");
    repo.write("cfg", LOCAL);
    repo.git(&["add", "cfg"]);
    repo.write("other", "2\n");
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    let status = repo.repo.status().unwrap();
    assert!(status.staged.is_empty());
    assert_eq!(status.unstaged.len(), 1);
    assert_eq!(listed(&repo), kept(LocalState::Kept));
    repo.repo.stage(&[]).unwrap();
    repo.git(&["commit", "-qm", "all"]);
    assert_eq!(repo.git(&["show", "HEAD:cfg"]), BASE.trim_end());
    assert_eq!(repo.read("cfg"), LOCAL);

    let diff = repo.repo.local_diff("cfg", DiffOptions::default()).unwrap();
    assert_eq!((diff.change.additions, diff.change.deletions), (Some(1), Some(1)));
    // Looking does not change anything
    assert_eq!(listed(&repo), kept(LocalState::Kept));

    repo.repo.track_again(&names(&["cfg"])).unwrap();
    assert_eq!(repo.repo.status().unwrap().unstaged[0].path, "cfg");
    assert!(listed(&repo).is_empty());
    repo.repo.undo().unwrap();
    assert_eq!(listed(&repo), kept(LocalState::Kept));
}

#[test]
fn undo_brings_back_flag_content_and_what_was_staged() {
    let repo = TestRepo::new();
    repo.commit("cfg", BASE, "one");
    repo.write("cfg", LOCAL);
    repo.git(&["add", "cfg"]);
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    repo.repo.undo().unwrap();
    assert_eq!(repo.repo.status().unwrap().staged.len(), 1);
    repo.repo.redo().unwrap();
    assert_eq!(listed(&repo), kept(LocalState::Kept));
    // Snapshots have the content although Git takes the file for unchanged
    let saved = repo.repo.checkpoint("before").unwrap();
    repo.write("cfg", "broken\n");
    repo.repo.restore_snapshot(&saved.id).unwrap();
    assert_eq!(repo.read("cfg"), LOCAL);
    assert_eq!(listed(&repo), kept(LocalState::Kept));
}

#[test]
fn only_files_that_others_have_can_be_kept() {
    let repo = TestRepo::new();
    let refused = |paths: &[&str]| repo.repo.keep_local(&names(paths)).unwrap_err().code;
    repo.write("new", "1");
    assert_eq!(refused(&["new"]), ErrorCode::NotFound);
    repo.git(&["add", "new"]);
    assert_eq!(refused(&["new"]), ErrorCode::NotFound);
    repo.git(&["commit", "-qm", "one"]);
    assert_eq!(refused(&["new", "none"]), ErrorCode::NotFound);
    assert_eq!(refused(&[]), ErrorCode::InvalidArgument);
    assert_eq!(refused(&["../x"]), ErrorCode::InvalidArgument);
    let track = repo.repo.track_again(&names(&["new"])).unwrap_err();
    assert_eq!(track.code, ErrorCode::NotFound);
    // Nothing was changed by any of them
    assert!(listed(&repo).is_empty());
}

#[test]
fn a_deletion_can_be_kept_too() {
    let repo = TestRepo::new();
    repo.commit("cfg", BASE, "one");
    repo.git(&["rm", "-q", "cfg"]);
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    assert!(repo.repo.status().unwrap().is_clean());
    assert_eq!(listed(&repo), kept(LocalState::Deleted));
}

#[test]
fn a_partial_checkout_uses_the_same_mark_and_is_refused() {
    let repo = TestRepo::new();
    repo.commit("a/x", "1", "one");
    repo.commit("b/y", "1", "two");
    let quiet = &mut |_| {};
    repo.repo
        .set_sparse_folders(&names(&["a"]), &Cancel::new(), quiet)
        .unwrap();
    assert!(repo.repo.local_files().unwrap().is_empty());
    repo.write("a/x", "2");
    let error = repo.repo.keep_local(&names(&["a/x"])).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);
}

#[test]
fn an_operation_that_meets_them_names_the_file_and_changes_nothing() {
    let repo = kept_and_changed(&BASE.replace("last=1", "last=2"));
    for error in [
        repo.repo.merge("side", MergeMode::Auto).unwrap_err(),
        repo.repo.switch("side").unwrap_err(),
        repo.repo.rebase("side").unwrap_err(),
        repo.repo.reset("side", ResetMode::Hard).unwrap_err(),
        repo.repo.cherry_pick(&["side".into()]).unwrap_err(),
    ] {
        assert_eq!(error.code, ErrorCode::LocalFilesInTheWay, "{error}");
        assert_eq!(Repository::local_files_in_the_way(&error), ["cfg"]);
    }
    assert_eq!(repo.read("cfg"), LOCAL);
    assert_eq!(listed(&repo), kept(LocalState::Kept));
    // An ordinary change in the way is told as before
    repo.repo.track_again(&names(&["cfg"])).unwrap();
    let error = repo.repo.merge("side", MergeMode::Auto).unwrap_err();
    assert_eq!(error.code, ErrorCode::DirtyWorktree);
    assert!(Repository::local_files_in_the_way(&error).is_empty());
}

#[test]
fn set_aside_both_the_local_and_the_new_lines_survive() {
    let theirs = BASE.replace("last=1", "last=2");
    let repo = kept_and_changed(&theirs);
    let aside = repo.repo.setting_local_files_aside(&names(&["cfg"]));
    aside.merge("side", MergeMode::Auto).unwrap();
    assert_eq!(repo.read("cfg"), LOCAL.replace("last=1", "last=2"));
    assert_eq!(repo.git(&["show", "HEAD:cfg"]), theirs.trim_end());
    assert_eq!(listed(&repo), kept(LocalState::Kept));
    assert!(repo.repo.status().unwrap().is_clean());
    // One step takes back the merge, the flag and the content
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("cfg"), LOCAL);
    assert_eq!(listed(&repo), kept(LocalState::Kept));
    assert!(repo.repo.status().unwrap().is_clean());

    // The same for a switch there and back
    aside.switch("side").unwrap();
    assert_eq!(repo.read("cfg"), LOCAL.replace("last=1", "last=2"));
    aside.switch("main").unwrap();
    assert_eq!(repo.read("cfg"), LOCAL);
    assert_eq!(listed(&repo), kept(LocalState::Kept));
}

#[test]
fn overlapping_lines_are_reported_and_the_local_ones_stay() {
    let repo = kept_and_changed(&BASE.replace("url=prod", "url=other"));
    repo.repo
        .setting_local_files_aside(&[])
        .merge("side", MergeMode::Auto)
        .unwrap();
    assert_eq!(repo.read("cfg"), LOCAL);
    assert_eq!(listed(&repo), kept(LocalState::Overlaps));
    assert!(repo.repo.status().unwrap().is_clean());
    let diff = repo.repo.local_diff("cfg", DiffOptions::default()).unwrap();
    assert!(
        diff.hunks[0]
            .lines
            .iter()
            .any(|line| line.text.contains("url=other"))
    );
    // Confirming, or editing the file, settles it
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    assert_eq!(listed(&repo), kept(LocalState::Kept));
}

#[test]
fn a_change_that_arrives_from_others_is_no_longer_kept_apart() {
    let repo = kept_and_changed(LOCAL);
    repo.repo
        .setting_local_files_aside(&[])
        .merge("side", MergeMode::Auto)
        .unwrap();
    assert!(listed(&repo).is_empty());
    assert!(repo.repo.status().unwrap().is_clean());
}

#[test]
fn files_that_are_not_text_keep_the_local_content() {
    let repo = TestRepo::new();
    repo.commit("cfg", "a\0b", "one");
    repo.git(&["checkout", "-qb", "side"]);
    repo.commit("cfg", "a\0c", "two");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("cfg", "a\0mine");
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    repo.repo.setting_local_files_aside(&[]).switch("side").unwrap();
    assert_eq!(repo.read("cfg"), "a\0mine");
    assert_eq!(listed(&repo), kept(LocalState::Overlaps));
}

#[test]
fn a_pull_with_a_rebase_passes_through() {
    let repo = TestRepo::new();
    repo.commit("cfg", BASE, "one");
    repo.commit("mine", "1\n", "two");
    let origin = repo.add_origin();
    let other = repo.sibling("other");
    repo.git(&["clone", "-q", &origin.to_string_lossy(), &other.to_string_lossy()]);
    let there = other.to_string_lossy().into_owned();
    fs::write(other.join("cfg"), BASE.replace("last=1", "last=3")).unwrap();
    let who = ["-c", "user.name=x", "-c", "user.email=x@example.com"];
    let commit = [&["-C", &there][..], &who, &["commit", "-qam", "new"]].concat();
    repo.git(&commit);
    repo.git(&["-C", &there, "push", "-q"]);
    repo.commit("mine", "2\n", "three");
    repo.write("cfg", LOCAL);
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    let pull = |repo: &Repository| repo.pull(PullMode::Rebase, &Cancel::new(), &mut |_| {});
    let error = pull(&repo.repo).unwrap_err();
    assert_eq!(error.code, ErrorCode::LocalFilesInTheWay, "{error}");
    pull(
        &repo
            .repo
            .setting_local_files_aside(&Repository::local_files_in_the_way(&error)),
    )
    .unwrap();
    assert_eq!(repo.read("cfg"), LOCAL.replace("last=1", "last=3"));
    assert_eq!(listed(&repo), kept(LocalState::Kept));
}

#[test]
fn content_waits_for_a_conflict_in_the_same_file() {
    let repo = kept_and_changed(&BASE.replace("last=1", "last=2"));
    repo.git(&["update-index", "--no-skip-worktree", "cfg"]);
    repo.write("cfg", BASE.replace("last=1", "last=0"));
    repo.git(&["commit", "-qam", "three"]);
    let mine = LOCAL.replace("last=1", "last=0");
    repo.write("cfg", &mine);
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    let error = repo
        .repo
        .setting_local_files_aside(&[])
        .merge("side", MergeMode::Auto)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(listed(&repo), kept(LocalState::WaitingForConflict));
    let waiting = repo.repo.local_diff("cfg", DiffOptions::default()).unwrap();
    assert!(waiting.hunks[0].lines.iter().any(|line| line.text == "url=mine"));
    let early = repo.repo.put_back_local(&names(&["cfg"])).unwrap_err();
    assert_eq!(early.code, ErrorCode::Conflict);
    // Taking back the merge brings the content back as well
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("cfg"), mine);
    assert_eq!(listed(&repo), kept(LocalState::Kept));
    repo.repo.redo().unwrap();
    assert_eq!(listed(&repo), kept(LocalState::WaitingForConflict));
    // Resolving does it as part of the next step
    repo.write("cfg", BASE.replace("last=1", "last=9"));
    repo.repo.stage(&names(&["cfg"])).unwrap();
    assert_eq!(repo.read("cfg"), LOCAL.replace("last=1", "last=9"));
    assert_eq!(listed(&repo), kept(LocalState::Kept));
    repo.git(&["commit", "-qm", "merged"]);
    assert_eq!(
        repo.git(&["show", "HEAD:cfg"]),
        BASE.replace("last=1", "last=9").trim_end()
    );
}

#[test]
fn content_waits_while_the_file_does_not_exist() {
    let repo = TestRepo::new();
    repo.commit("other", "1", "zero");
    repo.git(&["branch", "early"]);
    repo.commit("cfg", BASE, "one");
    repo.write("cfg", LOCAL);
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    let error = repo.repo.switch("early").unwrap_err();
    assert_eq!(error.code, ErrorCode::LocalFilesInTheWay);
    let aside = repo.repo.setting_local_files_aside(&[]);
    aside.switch("early").unwrap();
    assert!(!repo.path().join("cfg").exists());
    assert_eq!(listed(&repo), kept(LocalState::WaitingForFile));
    // An ordinary switch back is enough
    repo.repo.switch("main").unwrap();
    assert_eq!(repo.read("cfg"), LOCAL);
    assert_eq!(listed(&repo), kept(LocalState::Kept));

    aside.switch("early").unwrap();
    repo.repo.put_back_local(&names(&["cfg"])).unwrap();
    assert_eq!(repo.read("cfg"), LOCAL);
    assert!(listed(&repo).is_empty());
    let again = repo.repo.put_back_local(&names(&["cfg"])).unwrap_err();
    assert_eq!(again.code, ErrorCode::NotFound);
}

#[test]
fn a_file_others_stopped_tracking_stays_here() {
    let repo = TestRepo::new();
    repo.commit("cfg", BASE, "one");
    repo.git(&["checkout", "-qb", "side"]);
    repo.git(&["rm", "-q", "cfg"]);
    repo.commit(".gitignore", "cfg\n", "two");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("cfg", LOCAL);
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    repo.repo
        .setting_local_files_aside(&[])
        .merge("side", MergeMode::Auto)
        .unwrap();
    assert_eq!(repo.read("cfg"), LOCAL);
    assert!(listed(&repo).is_empty());
    assert!(repo.repo.status().unwrap().is_clean());
}

#[test]
fn a_failed_operation_puts_everything_back() {
    let repo = kept_and_changed(&BASE.replace("last=1", "last=2"));
    repo.write("untracked", "1");
    repo.git(&["checkout", "-q", "--detach"]);
    let error = repo
        .repo
        .setting_local_files_aside(&[])
        .merge("side", MergeMode::FastForwardOnly);
    assert!(error.is_ok());
    let error = repo
        .repo
        .setting_local_files_aside(&[])
        .merge("no-such-branch", MergeMode::Auto);
    assert!(error.is_err());
    assert_eq!(listed(&repo), kept(LocalState::Kept));
}

#[cfg(unix)]
#[test]
fn permissions_and_unusual_names_survive() {
    use std::os::unix::fs::PermissionsExt as _;
    let name = "config dir/配置 [1].cfg";
    let repo = TestRepo::new();
    repo.commit(name, BASE, "one");
    repo.git(&["checkout", "-qb", "side"]);
    repo.commit(name, &BASE.replace("last=1", "last=2"), "two");
    repo.git(&["checkout", "-q", "main"]);
    repo.write(name, LOCAL);
    let full = repo.path().join(name);
    fs::set_permissions(&full, fs::Permissions::from_mode(0o600)).unwrap();
    repo.repo.keep_local(&names(&[name])).unwrap();
    let error = repo.repo.merge("side", MergeMode::Auto).unwrap_err();
    let named = Repository::local_files_in_the_way(&error);
    assert_eq!(named, [name]);
    repo.repo
        .setting_local_files_aside(&named)
        .merge("side", MergeMode::Auto)
        .unwrap();
    assert_eq!(repo.read(name), LOCAL.replace("last=1", "last=2"));
    assert_eq!(fs::metadata(&full).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn reads_the_names_from_what_git_says() {
    let text = "error: Your local changes to the following files would be overwritten by merge:\n\ta b\n\tc\nPlease commit\n\tnot this";
    assert_eq!(refused_files(text), BTreeSet::from(["a b".into(), "c".into()]));
    let text = "error: Entry 'x/y' not uptodate. Cannot merge.\nfatal: Could not reset index file";
    assert_eq!(refused_files(text), BTreeSet::from(["x/y".into()]));
    assert!(refused_files("fatal: something else\n\tz").is_empty());
}

#[test]
fn everyday_operations_leave_them_alone() {
    let repo = kept_and_changed(&BASE.replace("last=1", "last=2"));
    repo.commit("other", "1\n", "other");
    let check = |step: &str| {
        assert_eq!(repo.read("cfg"), LOCAL, "{step}");
        assert_eq!(listed(&repo), kept(LocalState::Kept), "{step}");
        assert_eq!(repo.git(&["show", "HEAD:cfg"]), BASE.trim_end(), "{step}");
    };
    // The way simple mode saves: chosen files, assembled in an index of its own
    repo.write("other", "2\n");
    let scope = CommitScope::Paths(names(&["other"]));
    let found = repo.repo.candidate(&scope, &Cancel::new()).unwrap();
    repo.repo
        .commit_candidate(&scope, &found.info.id, "two", &CommitOptions::default())
        .unwrap();
    check("commit");
    repo.write("other", "3\n");
    repo.write("new", "1\n");
    repo.repo.discard(&[]).unwrap();
    check("discard");
    repo.write("other", "4\n");
    repo.git(&["stash", "-q"]);
    repo.git(&["stash", "pop", "-q"]);
    check("stash");
    for mode in [ResetMode::Soft, ResetMode::Mixed, ResetMode::Hard] {
        repo.repo.reset("HEAD~1", mode).unwrap();
        check("reset");
        repo.repo.undo().unwrap();
        check("undo of a reset");
    }
}

#[test]
fn looking_costs_no_process_and_an_operation_only_what_it_needs() {
    let repo = TestRepo::new();
    repo.commit("cfg", BASE, "one");
    let count = |work: &dyn Fn()| crate::runner::trace::during(repo.path(), work).1.len();
    assert_eq!(count(&|| drop(repo.repo.local_files().unwrap())), 0);
    let plain = count(&|| repo.repo.create_branch("a", None, false).unwrap());
    repo.write("cfg", LOCAL);
    repo.repo.keep_local(&names(&["cfg"])).unwrap();
    assert_eq!(count(&|| drop(repo.repo.local_files().unwrap())), 0);
    let kept = count(&|| repo.repo.create_branch("b", None, false).unwrap());
    assert!(kept <= plain + 1, "{kept} instead of {plain}");
}

#[test]
fn the_sync_button_passes_through_too() {
    let repo = kept_and_changed(&BASE.replace("last=1", "last=2"));
    repo.add_origin();
    repo.git(&["push", "-q", "origin", "side:main"]);
    repo.git(&["fetch", "-q"]);
    let plan = repo.repo.sync_plan(None).unwrap();
    let run = |repo: &Repository| repo.sync_integrate(&plan, PullMode::FastForward);
    let error = run(&repo.repo).unwrap_err();
    assert_eq!(error.code, ErrorCode::LocalFilesInTheWay, "{error}");
    run(&repo.repo.setting_local_files_aside(&names(&["cfg"]))).unwrap();
    assert_eq!(repo.read("cfg"), LOCAL.replace("last=1", "last=2"));
    assert_eq!(listed(&repo), kept(LocalState::Kept));
}

#[test]
fn content_that_cannot_be_hidden_goes_on_waiting() {
    let repo = kept_and_changed(&BASE.replace("last=1", "last=2"));
    let aside = repo.repo.setting_local_files_aside(&[]);
    let held = repo.repo.git_dir().join("index.lock");
    // As left by a program that crashed, so that nobody waits for it
    let result = around(&aside, "merge", Some(&[]), || {
        repo.git(&["merge", "-q", "side"]);
        let lock = fs::File::create(&held)?;
        lock.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))?;
        Ok(())
    });
    result.unwrap();
    assert_eq!(repo.read("cfg"), BASE.replace("last=1", "last=2"));
    fs::remove_file(&held).unwrap();
    assert!(
        repo.repo.status().unwrap().unstaged.is_empty(),
        "nothing a commit could take"
    );
    assert!(listed(&repo)[0].1.is_waiting());

    // The next operation brings it back
    repo.repo.create_branch("later", None, false).unwrap();
    assert_eq!(repo.read("cfg"), LOCAL.replace("last=1", "last=2"));
    assert_eq!(listed(&repo), kept(LocalState::Kept));
}
