//! Snapshots share a commit for the tips of remote branches and tags. It must keep everything a snapshot needs, and
//! nothing that no snapshot needs any more.

use super::{
    super::{Record, read},
    *,
};

/// Commits without any other ref, on remote branches `one` to `count`.
fn remote_branches(repo: &TestRepo, count: usize) -> Vec<String> {
    (1..=count)
        .map(|ix| {
            let id = repo.git(&[
                "commit-tree",
                "-p",
                "HEAD",
                "-m",
                &format!("remote {ix}"),
                "HEAD^{tree}",
            ]);
            repo.git(&["update-ref", &format!("refs/remotes/origin/r{ix}"), &id]);
            id
        })
        .collect()
}

fn latest(repo: &TestRepo) -> Record {
    read(&repo.repo).unwrap().pop().unwrap()
}

fn parents(repo: &TestRepo, commit: &str) -> Vec<String> {
    let text = repo.git(&["log", "-1", "--format=%P", commit]);
    text.split_whitespace().map(str::to_owned).collect()
}

fn collect_garbage(repo: &TestRepo) {
    repo.git(&["reflog", "expire", "--expire=now", "--all"]);
    repo.git(&["gc", "--quiet", "--prune=now"]);
}

fn exists(repo: &TestRepo, object: &str) -> bool {
    let output = repo.repo.git().args(["cat-file", "-e", object]).output();
    output.unwrap().code == 0
}

#[test]
fn local_work_passes_the_shared_tips_on() {
    let repo = busy();
    let remote = remote_branches(&repo, 6);
    repo.repo.create_branch("one", None, false).unwrap();
    let first = latest(&repo);
    let [tips, again] = &first.tips[..] else {
        panic!("{:?}", first.tips);
    };
    assert_eq!(tips, again, "the second snapshot takes over from the first");
    for id in &remote {
        assert!(parents(&repo, tips).contains(id));
    }
    // Moving, adding and removing local branches does not touch the remote ones
    repo.repo.stage(&[]).unwrap();
    commit(&repo.repo, "local");
    repo.repo.delete_branch("one", true).unwrap();
    repo.repo.undo().unwrap();
    let last = latest(&repo);
    assert_eq!(last.tips, [tips.clone(), tips.clone()]);
    for snapshot in [&last.before, last.after.as_ref().unwrap()] {
        let own = parents(&repo, snapshot);
        assert!(
            own.contains(tips) && !own.iter().any(|id| remote.contains(id)),
            "{own:?}"
        );
    }
}

#[test]
fn few_tips_are_not_shared() {
    let repo = busy();
    repo.repo.create_branch("one", None, false).unwrap();
    assert!(latest(&repo).tips.is_empty());
}

#[test]
fn a_new_remote_branch_is_saved_beside_the_shared_tips() {
    let repo = busy();
    remote_branches(&repo, 6);
    repo.repo.checkpoint("start").unwrap();
    let id = repo.git(&["commit-tree", "-m", "new", "HEAD^{tree}"]);
    repo.git(&["update-ref", "refs/remotes/origin/new", &id]);
    repo.repo.checkpoint("with the new one").unwrap();
    let saved = latest(&repo);
    assert!(parents(&repo, &saved.before).contains(&id));
    repo.git(&["update-ref", "-d", "refs/remotes/origin/new"]);
    collect_garbage(&repo);
    repo.repo.restore_snapshot(&saved.entry.id).unwrap();
    assert_eq!(repo.git(&["rev-parse", "refs/remotes/origin/new"]), id);
    repo.git(&["fsck", "--strict", "--connectivity-only"]);
}

#[test]
fn deleted_branches_come_back_after_garbage_collection() {
    let repo = busy();
    let remote = remote_branches(&repo, 6);
    let lonely = repo.git(&["commit-tree", "-m", "only here", "HEAD^{tree}"]);
    repo.git(&["branch", "lonely", &lonely]);
    let before = fingerprint(&repo.repo);
    repo.repo.delete_branch("lonely", true).unwrap();
    collect_garbage(&repo);
    repo.repo.undo().unwrap();
    assert_same(&fingerprint(&repo.repo), &before, "lonely branch");
    // Now one of those that are shared
    let start = repo.repo.checkpoint("all there").unwrap();
    repo.git(&["update-ref", "-d", "refs/remotes/origin/r3"]);
    collect_garbage(&repo);
    assert!(exists(&repo, &remote[2]));
    repo.repo.restore_snapshot(&start.id).unwrap();
    assert_same(&fingerprint(&repo.repo), &before, "remote branch");
}

#[test]
fn what_no_snapshot_needs_is_let_go() {
    let repo = busy();
    let remote = remote_branches(&repo, 6);
    repo.repo.checkpoint("all there").unwrap();
    let old = latest(&repo).before;
    let shared = parents(&repo, &old);
    repo.git(&["update-ref", "-d", "refs/remotes/origin/r3"]);
    repo.repo.checkpoint("one is gone").unwrap();
    // The newer snapshot has tips of its own, although only one of them went away
    repo.repo.prune_journal(1).unwrap();
    collect_garbage(&repo);
    assert!(!exists(&repo, &remote[2]));
    assert!(!exists(&repo, &old) && !shared.iter().all(|id| exists(&repo, id)));
    assert!(exists(&repo, &remote[1]));
    repo.git(&["fsck", "--strict", "--connectivity-only"]);
}

/// The commit for the tips is one of ours. Counted as one of the user's, cleaning up would warn about a loss.
#[test]
fn cleaning_does_not_count_shared_tips_as_lost_work() {
    let repo = busy();
    remote_branches(&repo, 6);
    repo.repo.create_branch("one", None, false).unwrap();
    assert!(!latest(&repo).tips.is_empty());
    let plan = repo.repo.inspect_cleaning(0, &Cancel::new()).unwrap();
    assert_eq!((plan.operations.len(), plan.lost_commits), (1, 0));
    repo.repo.clean_snapshots(&plan).unwrap();
}
