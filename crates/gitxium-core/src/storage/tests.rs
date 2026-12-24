use super::*;
use crate::{error::ErrorCode, testing::TestRepo};

fn refs(repo: &TestRepo) -> usize {
    repo.git(&["for-each-ref", "refs/gitxium"]).lines().count()
}

fn plan(repo: &TestRepo, keep: usize) -> CleaningPlan {
    repo.repo.inspect_cleaning(keep, &Cancel::new()).unwrap()
}

/// Text that does not compress, so that sizes are meaningful.
fn noise(seed: u64) -> String {
    let mut state = seed;
    (0..4000)
        .map(|_| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            char::from(b'!' + u8::try_from((state >> 33) % 90).unwrap())
        })
        .collect()
}

/// Four operations with a checkpoint between them. The second one threw away text that only its snapshot has.
fn used_repo() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("a", "a\n", "one");
    repo.write("a", noise(1));
    repo.repo.create_branch("b1", None, false).unwrap();
    repo.repo.discard(&["a".into()]).unwrap();
    repo.write("a", noise(2));
    repo.repo.checkpoint("重要").unwrap();
    repo.git(&["checkout", "-q", "--", "a"]);
    repo.repo.create_branch("b2", None, false).unwrap();
    repo.repo.create_branch("b3", None, false).unwrap();
    repo
}

#[test]
fn reports_counts_policy_and_size() {
    let repo = TestRepo::new();
    let empty = repo.repo.snapshot_storage(&Cancel::new()).unwrap();
    assert_eq!((empty.operations, empty.checkpoints, empty.size), (0, 0, Some(0)));
    assert!(empty.oldest.is_none() && !repo.path().join(".git/gitxium").exists());
    let repo = used_repo();
    let before = refs(&repo);
    let storage = repo.repo.snapshot_storage(&Cancel::new()).unwrap();
    assert_eq!((storage.operations, storage.checkpoints), (4, 1));
    assert!(storage.limit > storage.kept_when_full && storage.oldest.is_some());
    // Both texts together, but not what the branches have anyway
    assert!(storage.size.unwrap() > 5000, "{storage:?}");
    assert_eq!(refs(&repo), before);
    let path = repo.sibling("side");
    repo.repo.add_worktree(&path, "side", true).unwrap();
    std::fs::write(path.join("big"), noise(3)).unwrap();
    repo.repo.remove_worktree(&path, true).unwrap();
    let storage = repo.repo.snapshot_storage(&Cancel::new()).unwrap();
    assert_eq!(storage.removed_worktrees, 1);
    assert!(storage.removed_worktrees_size > 4000);
}

#[test]
fn cleaning_removes_what_was_planned_and_spares_checkpoints() {
    let repo = used_repo();
    let entries = repo.repo.journal(100).unwrap();
    let checkpoint = entries.iter().find(|entry| entry.action == "checkpoint").unwrap();
    let plan = plan(&repo, 1);
    assert_eq!(
        (plan.operations.len(), plan.undoable, plan.checkpoints),
        (3, 3, 1)
    );
    assert!(!plan.operations.contains(&checkpoint.id));
    // The discarded text, but not that of the checkpoint
    let all = repo.repo.snapshot_storage(&Cancel::new()).unwrap().size.unwrap();
    let size = plan.size.unwrap();
    assert!(size > 2500 && size + 2500 < all, "{size} of {all}");
    assert_eq!(
        repo.repo.journal(100).unwrap(),
        entries,
        "a preview removes nothing"
    );

    let status = repo.git(&["status", "--porcelain=v2", "--branch"]);
    repo.repo.clean_snapshots(&plan).unwrap();
    assert_eq!(repo.git(&["status", "--porcelain=v2", "--branch"]), status);
    let left = repo.repo.journal(100).unwrap();
    let actions: Vec<_> = left.iter().map(|entry| entry.action.as_str()).collect();
    assert_eq!(actions, ["snapshots.clean", "branch.create", "checkpoint"]);
    assert_eq!(refs(&repo), 3);
    // What stays still works: the latest operation can be undone and the checkpoint restored
    repo.repo.undo().unwrap();
    assert!(repo.git(&["branch", "--list", "b3"]).is_empty());
    assert_eq!(repo.repo.undo().unwrap_err().code, ErrorCode::NotFound);
    repo.repo.restore_snapshot(&checkpoint.id).unwrap();
    assert_eq!(repo.read("a"), noise(2));
}

#[test]
fn content_is_not_erased_right_away() {
    let repo = used_repo();
    let id = &repo.repo.journal(100).unwrap().last().unwrap().id.clone();
    let snapshot = repo.git(&["rev-parse", &format!("refs/gitxium/snapshots/{id}")]);
    repo.repo.clean_snapshots(&plan(&repo, 0)).unwrap();
    assert_eq!(repo.git(&["cat-file", "-t", &snapshot]), "commit");
    let error = repo.repo.restore_snapshot(id).unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
}

#[test]
fn commits_only_snapshots_know_are_counted_and_checked_again() {
    let repo = TestRepo::new();
    repo.commit("a", "a\n", "one");
    repo.repo.create_branch("topic", None, true).unwrap();
    repo.commit("b", "b\n", "two");
    repo.commit("c", "c\n", "three");
    repo.repo.switch("main").unwrap();
    repo.repo.create_branch("later", None, false).unwrap();
    let before = plan(&repo, 0);
    assert_eq!(before.lost_commits, 0, "the branch still has them");
    repo.git(&["branch", "-q", "-D", "topic"]);
    repo.git(&["reflog", "expire", "--expire=all", "--all"]);
    let entries = repo.repo.journal(100).unwrap().len();
    let stale = repo.repo.clean_snapshots(&before).unwrap_err();
    assert_eq!(stale.code, ErrorCode::StalePlan);
    assert_eq!(
        repo.repo.journal(100).unwrap().len(),
        entries + 1,
        "only the attempt was added"
    );
    let now = plan(&repo, 0);
    assert_eq!(now.lost_commits, 2);
    repo.repo.clean_snapshots(&now).unwrap();
    assert_eq!(repo.repo.journal(100).unwrap().len(), 1);
}

#[test]
fn newer_operations_and_repeated_cleaning_are_safe() {
    let repo = used_repo();
    let plan = plan(&repo, 1);
    // An agent keeps working between the preview and the confirmation
    repo.repo.create_branch("meanwhile", None, false).unwrap();
    repo.repo.clean_snapshots(&plan).unwrap();
    let left = repo.repo.journal(100).unwrap();
    assert!(left.iter().any(|entry| entry.target == "meanwhile"));
    assert!(left.iter().any(|entry| entry.target == "b3"));
    // The same plan again has nothing left to remove
    repo.repo.clean_snapshots(&plan).unwrap();
    assert_eq!(repo.repo.journal(100).unwrap().len(), left.len() + 1);

    let id = left
        .iter()
        .find(|entry| entry.action == "checkpoint")
        .unwrap()
        .id
        .clone();
    let forged = CleaningPlan {
        operations: vec![id],
        ..plan
    };
    assert!(repo.repo.clean_snapshots(&forged).is_err());
    assert!(
        repo.repo
            .journal(100)
            .unwrap()
            .iter()
            .any(|entry| entry.action == "checkpoint")
    );
}

#[test]
fn a_cancelled_estimate_is_an_error() {
    let repo = used_repo();
    let cancel = Cancel::new();
    cancel.cancel();
    assert_eq!(
        repo.repo.snapshot_storage(&cancel).unwrap_err().code,
        ErrorCode::Cancelled
    );
    assert_eq!(
        repo.repo.inspect_cleaning(1, &cancel).unwrap_err().code,
        ErrorCode::Cancelled
    );
}
