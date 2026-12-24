use super::*;
use crate::{error::ErrorCode, testing::TestRepo};

/// `base`, then two commits on main and three on a side branch, merged with a conflict solved by hand, then two more.
fn merged() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("both", "0\n", "base");
    repo.git(&["switch", "-qc", "side"]);
    repo.commit("side1", "1", "side one");
    repo.commit("side2", "2", "side two");
    repo.commit("both", "side\n", "side both");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("main1", "1", "main one");
    repo.commit("both", "main\n", "main both");
    let merge = crate::runner::Git::at(repo.path())
        .writes()
        .args(["merge", "side"]);
    assert_ne!(merge.output().unwrap().code, 0, "a conflict");
    repo.write("both", "by hand\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "merge"]);
    repo.commit("late1", "1", "late one");
    repo.commit("late2", "2", "late two");
    repo
}

fn steps(plan: &RebasePlan, changes: &[(&str, RebaseAction, Option<&str>)]) -> Vec<RebaseStep> {
    plan.commits
        .iter()
        .map(|commit| {
            let change = changes.iter().find(|(subject, ..)| commit.subject() == *subject);
            RebaseStep {
                action: change.map_or(RebaseAction::Pick, |(_, action, _)| *action),
                commit: commit.id.clone(),
                message: change.and_then(|(_, _, text)| text.map(str::to_owned)),
            }
        })
        .collect()
}

fn tree(repo: &TestRepo) -> String {
    repo.git(&["rev-parse", "HEAD^{tree}"])
}

#[test]
fn commits_around_a_merge_are_organized_and_the_merge_stays() {
    let repo = merged();
    let (old, files) = (repo.git(&["rev-parse", "HEAD"]), tree(&repo));
    let plan = repo.repo.rebase_plan("main~5").unwrap();
    assert_eq!(plan.blockers, []);
    assert_eq!(plan.commits.len(), 8);
    let steps = steps(
        &plan,
        &[
            ("side one", RebaseAction::Reword, Some("Side, better")),
            ("side two", RebaseAction::Fixup, None),
            ("late two", RebaseAction::Squash, Some("late, both")),
        ],
    );
    let preview = repo.repo.rebuild_preview(&plan, &steps).unwrap().unwrap();
    // Everything but the two commits of the other side
    assert_eq!((preview.rewritten, preview.same_files), (6, true));
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    let own_side = repo.git(&["rev-parse", "main~2^1"]);
    let result = repo.repo.rebase_planned(&plan, &steps).unwrap();
    assert!(result.same_files);
    assert_eq!(tree(&repo), files);
    let log = repo.git(&["log", "--first-parent", "--reverse", "--format=%s"]);
    assert_eq!(log, "base\nmain one\nmain both\nmerge\nlate, both");
    assert_eq!(
        repo.git(&["log", "--reverse", "--format=%s", "main~1^1..main~1^2"]),
        "Side, better\nside both"
    );
    assert_eq!(repo.git(&["show", "main~1:both"]), "by hand");
    assert_eq!(repo.git(&["rev-parse", "main~1^1"]), own_side);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    repo.git(&["fsck", "--strict", "--no-dangling"]);
    assert_eq!(repo.repo.journal(5).unwrap().len(), 1);
    repo.repo.undo().unwrap();
    assert_eq!(repo.git(&["rev-parse", "main"]), old);
}

#[test]
fn dropping_below_a_merge_works_where_nothing_was_decided_by_hand() {
    let repo = merged();
    let plan = repo.repo.rebase_plan("main~5").unwrap();
    repo.write("ignored-not", "untracked");
    let drop_one = steps(&plan, &[("side one", RebaseAction::Drop, None)]);
    let preview = repo.repo.rebuild_preview(&plan, &drop_one).unwrap().unwrap();
    assert!(!preview.same_files);
    repo.repo.rebase_planned(&plan, &drop_one).unwrap();
    assert_eq!(repo.git(&["ls-files"]), "both\nlate1\nlate2\nmain1\nside2");
    assert!(!repo.path().join("side1").exists());
    assert_eq!(repo.read("both"), "by hand\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), "?? ignored-not");
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("side1"), "1");

    // The file somebody combined by hand
    let head = repo.git(&["rev-parse", "HEAD"]);
    let drop_both = steps(&plan, &[("side both", RebaseAction::Drop, None)]);
    let obstacle = repo.repo.rebuild_preview(&plan, &drop_both).unwrap().unwrap_err();
    let Obstacle::MergeAgain { commit, files } = &obstacle else {
        panic!("{obstacle:?}");
    };
    assert_eq!(
        (commit.subject.as_str(), files.as_slice()),
        ("merge", &["both".to_owned()][..])
    );
    let journal = repo.repo.journal(9).unwrap().len();
    let error = repo.repo.rebase_planned(&plan, &drop_both).unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.repo.journal(9).unwrap().len(), journal);
    assert_eq!(repo.repo.sequence_progress().unwrap(), None);
}

#[test]
fn a_side_without_commits_is_no_merge() {
    let repo = merged();
    let plan = repo.repo.rebase_plan("main~5").unwrap();
    let all = [
        ("side one", RebaseAction::Drop, None),
        ("side two", RebaseAction::Drop, None),
        ("side both", RebaseAction::Drop, None),
    ];
    let obstacle = repo.repo.rebuild_preview(&plan, &steps(&plan, &all)).unwrap();
    assert!(
        matches!(obstacle, Err(Obstacle::NothingToMerge(_))),
        "{obstacle:?}"
    );
}

#[test]
fn nothing_crosses_a_merge() {
    let repo = merged();
    let plan = repo.repo.rebase_plan("main~5").unwrap();
    let same = steps(&plan, &[]);
    assert_eq!(misplaced(&plan.commits, &same), None);
    let row = |subject: &str| {
        let found = plan.commits.iter().position(|commit| commit.subject() == subject);
        found.unwrap()
    };
    let refused = |steps: &[RebaseStep], at: usize| {
        assert_eq!(misplaced(&plan.commits, steps), Some(at));
        let error = repo.repo.rebuild_preview(&plan, steps).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    };
    // The merge itself, and combining with it
    refused(
        &steps(&plan, &[("merge", RebaseAction::Drop, None)]),
        row("merge"),
    );
    refused(
        &steps(&plan, &[("merge", RebaseAction::Reword, Some("x"))]),
        row("merge"),
    );
    refused(
        &steps(&plan, &[("late one", RebaseAction::Fixup, None)]),
        row("late one"),
    );
    // The first commit of either side
    let second = row("side one").max(row("main one"));
    let subject = plan.commits[second].subject().to_owned();
    refused(&steps(&plan, &[(&subject, RebaseAction::Fixup, None)]), second);
    let mut moved = same.clone();
    moved.swap(row("merge"), row("late one"));
    assert!(misplaced(&plan.commits, &moved).is_some());
    let mut moved = same.clone();
    moved.swap(row("main one"), row("side one"));
    assert!(misplaced(&plan.commits, &moved).is_some());
    // Within a side the order is free
    let mut moved = same.clone();
    moved.swap(row("side one"), row("side two"));
    assert_eq!(misplaced(&plan.commits, &moved), None);
    assert!(
        repo.repo
            .rebuild_preview(&plan, &moved)
            .unwrap()
            .unwrap()
            .same_files
    );
    // Incomplete, or something twice
    assert!(repo.repo.rebuild_preview(&plan, &same[1..]).is_err());
    let mut twice = same.clone();
    twice[row("side two")] = twice[row("side one")].clone();
    assert!(repo.repo.rebuild_preview(&plan, &twice).is_err());
}

#[test]
fn an_unchanged_plan_and_a_stale_one_change_nothing() {
    let repo = merged();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let plan = repo.repo.rebase_plan("main~5").unwrap();
    let preview = repo
        .repo
        .rebuild_preview(&plan, &steps(&plan, &[]))
        .unwrap()
        .unwrap();
    assert_eq!((preview.rewritten, preview.same_files), (0, true));
    let change = steps(&plan, &[("late one", RebaseAction::Reword, Some("x"))]);
    repo.write("both", "edited");
    let error = repo.repo.rebase_planned(&plan, &change).unwrap_err();
    assert_eq!(error.code, ErrorCode::StalePlan);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
}

#[test]
fn a_file_and_a_folder_in_one_place_are_a_conflict() {
    let repo = merged();
    // On the way to "late two" a file is in the place of the folder it needs
    repo.commit("place", "file", "file");
    repo.git(&["rm", "-q", "place"]);
    repo.git(&["commit", "-qm", "no file"]);
    repo.commit("place/inner", "x", "folder");
    let plan = repo.repo.rebase_plan("main~8").unwrap();
    let drop = steps(&plan, &[("no file", RebaseAction::Drop, None)]);
    let result = repo.repo.rebuild_preview(&plan, &drop);
    assert!(!matches!(result, Ok(Ok(_))), "{result:?}");
}

#[test]
fn published_and_signed_commits_are_counted_only_when_they_change() {
    let repo = merged();
    repo.git(&["update-ref", "refs/remotes/origin/side", "side"]);
    let plan = repo.repo.rebase_plan("main~5").unwrap();
    assert_eq!(plan.published(), 3);
    let late = steps(&plan, &[("late one", RebaseAction::Reword, Some("x"))]);
    let preview = repo.repo.rebuild_preview(&plan, &late).unwrap().unwrap();
    assert_eq!((preview.rewritten, preview.published), (2, 0));
    let side = steps(&plan, &[("side two", RebaseAction::Reword, Some("x"))]);
    let preview = repo.repo.rebuild_preview(&plan, &side).unwrap().unwrap();
    assert_eq!((preview.rewritten, preview.published), (5, 2));
}
