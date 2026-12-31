use super::*;
use crate::{branches::TidyBranch, runner::trace, testing::TestRepo};

fn listed(repo: &TestRepo, name: &str) -> Option<TidyBranch> {
    let plan = repo.repo.tidy_plan().unwrap();
    plan.branches.into_iter().find(|branch| branch.name == name)
}

fn how(repo: &TestRepo, name: &str) -> Option<Absorbed> {
    listed(repo, name).and_then(|branch| branch.absorbed)
}

/// `topic` with two commits, and `main` with one that happened meanwhile.
fn topic() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("shared", "1\n2\n3\n", "Start");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("shared", "1\n2\n3\n4\n", "Four");
    repo.commit("new file.txt", "new\n", "New");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("other", "x\n", "Meanwhile");
    repo
}

fn squash(repo: &TestRepo, message: &str) -> String {
    repo.git(&["merge", "-q", "--squash", "topic"]);
    repo.git(&["commit", "-qm", message]);
    repo.git(&["rev-parse", "HEAD"])
}

#[test]
fn a_squashed_branch_is_recognized() {
    let repo = topic();
    assert_eq!(how(&repo, "topic"), None);
    let commit = squash(&repo, "Topic (#12)\n\nbody");
    repo.commit("shared", "0\n1\n2\n3\n4\n", "Later");
    let branch = listed(&repo, "topic").unwrap();
    let expected = Absorbed::Squashed {
        commit,
        subject: "Topic (#12)".into(),
    };
    assert_eq!(branch.absorbed, Some(expected));
    // The commits themselves are still only there, and that is what it says
    assert!(!branch.merged && !branch.kept && branch.lonely_commits == 2);
    assert!(branch.is_safe());
}

#[test]
fn a_rebased_branch_is_recognized_commit_by_commit() {
    let repo = topic();
    repo.git(&["cherry-pick", "topic~1"]);
    // One of the two is not enough
    assert_eq!(how(&repo, "topic"), None);
    repo.commit("between", "x\n", "Between");
    repo.git(&["cherry-pick", "topic"]);
    let expected = Absorbed::Rebased {
        commits: 2,
        commit: repo.git(&["rev-parse", "HEAD"]),
        subject: "New".into(),
    };
    assert_eq!(how(&repo, "topic"), Some(expected));
}

#[test]
fn a_branch_that_was_kept_up_to_date_is_compared_with_the_latest_main() {
    let repo = topic();
    repo.git(&["switch", "-q", "topic"]);
    repo.git(&["merge", "-q", "--no-edit", "main"]);
    repo.commit("late", "x\n", "Late");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("other", "y\n", "Meanwhile again");
    squash(&repo, "All of it");
    assert!(matches!(how(&repo, "topic"), Some(Absorbed::Squashed { .. })));
}

#[test]
fn what_the_remote_main_has_counts_before_it_is_pulled() {
    let repo = topic();
    repo.add_origin();
    squash(&repo, "Topic");
    repo.git(&["push", "-q"]);
    repo.git(&["reset", "-q", "--hard", "HEAD~"]);
    assert!(how(&repo, "topic").is_some());
}

#[test]
fn later_commits_and_other_content_are_not_claimed() {
    let repo = topic();
    squash(&repo, "Topic");
    repo.git(&["switch", "-q", "topic"]);
    repo.commit("more", "x\n", "After the merge");
    repo.git(&["switch", "-q", "main"]);
    assert_eq!(how(&repo, "topic"), None);

    // The same files, other lines
    let repo = topic();
    repo.git(&["merge", "-q", "--squash", "topic"]);
    repo.commit("shared", "1\n2\n3\n5\n", "Almost");
    assert_eq!(how(&repo, "topic"), None);

    // Only whitespace differs, which can matter
    let repo = topic();
    repo.git(&["merge", "-q", "--squash", "topic"]);
    repo.commit("shared", "1\n2\n3\n 4\n", "Indented");
    assert_eq!(how(&repo, "topic"), None);
}

#[test]
fn images_and_modes_have_to_match_as_well() {
    let start = || {
        let repo = TestRepo::new();
        repo.commit("logo", "\0one", "Start");
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("logo", "\0two", "Logo");
        repo.git(&["switch", "-q", "main"]);
        repo
    };
    let repo = start();
    // Git describes both with the same words
    repo.commit("logo", "\0three", "Another logo");
    assert_eq!(how(&repo, "topic"), None);
    let repo = start();
    repo.commit("logo", "\0two", "Logo by hand");
    assert!(how(&repo, "topic").is_some());

    let repo = topic();
    repo.git(&["merge", "-q", "--squash", "topic"]);
    repo.git(&["update-index", "--chmod=+x", "shared"]);
    repo.git(&["commit", "-qm", "Executable"]);
    assert_eq!(how(&repo, "topic"), None);
}

#[test]
fn a_merge_that_was_taken_back_is_not_claimed() {
    for message in [
        "Revert \"Topic (#1)\" (#2)",
        "Take it back\n\nThis reverts commit ID.",
    ] {
        let repo = topic();
        let id = squash(&repo, "Topic (#1)");
        assert!(how(&repo, "topic").is_some());
        repo.git(&["revert", "--no-edit", &id]);
        repo.git(&["commit", "-q", "--amend", "-m", &message.replace("ID", &id)]);
        assert_eq!(how(&repo, "topic"), None, "{message}");
    }
}

#[test]
fn what_was_there_before_the_branch_started_does_not_count() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "Start");
    repo.commit("a", "2\n", "Two");
    repo.commit("a", "1\n", "Back to one");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("a", "2\n", "Two again");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("b", "1\n", "Meanwhile");
    assert_eq!(how(&repo, "topic"), None);
}

#[test]
fn nothing_is_claimed_without_changes_or_a_common_start() {
    let repo = topic();
    repo.git(&["switch", "-qc", "empty"]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "Nothing"]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "Nothing again"]);
    repo.git(&["switch", "-q", "--orphan", "stranger"]);
    repo.commit("x", "x\n", "Unrelated");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "Nothing here"]);
    assert_eq!(how(&repo, "empty"), None);
    assert_eq!(how(&repo, "stranger"), None);
}

#[test]
fn protected_branches_are_not_examined() {
    let repo = topic();
    repo.git(&["branch", "-m", "topic", "develop"]);
    repo.git(&["merge", "-q", "--squash", "develop"]);
    repo.git(&["commit", "-qm", "Release"]);
    assert!(listed(&repo, "develop").is_none());
}

#[test]
fn many_branches_take_as_few_processes_as_one() {
    let repo = TestRepo::new();
    let base = repo.commit("a", "1\n", "Start");
    let names: Vec<String> = (0..20).map(|ix| format!("topic/{ix}")).collect();
    for name in &names {
        repo.git(&["switch", "-qc", name, &base]);
        repo.commit("a", &format!("1\n{name}\n"), "One");
        repo.commit("b", name, "Two");
    }
    repo.git(&["switch", "-q", "main"]);
    for name in &names {
        // As the platform does it, whatever main has by then
        repo.git(&["checkout", "-q", name, "--", "a", "b"]);
        repo.git(&["commit", "-qm", name]);
        repo.git(&["rm", "-q", "b"]);
        repo.commit("a", "1\n", "Clear");
    }
    let (plan, commands) = trace::during(repo.path(), || repo.repo.tidy_plan().unwrap());
    let found = plan.branches.iter().filter(|branch| branch.absorbed.is_some());
    assert_eq!(found.count(), names.len());
    assert!(
        commands.len() <= 14,
        "{}\n{}",
        commands.len(),
        commands.join("\n")
    );
}

#[test]
fn looking_can_be_stopped() {
    let repo = topic();
    squash(&repo, "Topic");
    let cancel = Cancel::new();
    cancel.cancel();
    let error = repo.repo.tidy_plan_with(&cancel).unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);
}
