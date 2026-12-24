use super::*;
use crate::{model::Actor, testing::TestRepo};

fn statement(title: &str) -> Statement {
    Statement {
        title: title.into(),
        summary: String::new(),
        checks: vec![Check {
            name: "cargo test".into(),
            result: CheckResult::Passed,
        }],
        unfinished: vec!["the docs".into()],
    }
}

fn lines(first: &str, last: &str) -> String {
    format!("{first}\n{}{last}\n", "same\n".repeat(20))
}

/// An agent working through GitXium in its own folder.
fn agent(repo: &TestRepo, name: &str) -> Repository {
    let folder = repo.sibling(name);
    let head = repo.git(&["rev-parse", "HEAD"]);
    repo.repo.add_task_worktree(&folder, name, &head).unwrap();
    Repository::open(folder).unwrap().with_actor(Actor::Agent)
}

fn commit(work: &Repository, path: &str, text: &str, message: &str) -> Oid {
    fs::write(work.root().join(path), text).unwrap();
    work.stage(&[path.into()]).unwrap();
    work.commit(message, &Default::default()).unwrap()
}

fn whole(path: &str) -> Piece {
    Piece {
        path: path.into(),
        old_path: None,
        part: None,
        seen: vec![],
    }
}

fn committed(task: &Task) -> TaskSource {
    TaskSource::Committed {
        from: task.base.as_ref().unwrap().id.clone(),
        to: task.summary.head.clone(),
    }
}

/// The acceptance scenario of the plan: a draft and two tasks that change the same file; one commit is taken.
#[test]
fn one_commit_of_one_task_is_taken_and_everything_else_stays() {
    let repo = TestRepo::new();
    repo.commit("shared", &lines("a", "z"), "base");
    repo.commit("mine", "1\n", "mine");
    let one = agent(&repo, "one");
    let two = agent(&repo, "two");
    // On the same parent within the same second, the copy would be the very same commit
    repo.commit("ours", "1\n", "ours");
    let wanted = commit(&one, "shared", &lines("one", "z"), "Task one, part one");
    commit(&one, "shared", &lines("one", "ONE"), "Task one, part two");
    commit(&two, "shared", &lines("two", "z"), "Task two");
    fs::write(two.root().join("shared"), lines("two", "draft")).unwrap();
    repo.write("mine", "draft\n");
    repo.write("untracked", "draft\n");

    let task = repo.repo.task("one").unwrap();
    assert_eq!((task.commit_count, task.files.len()), (2, 1));
    let plan = repo
        .repo
        .replay_plan(
            crate::sequence::ReplayAction::CherryPick,
            std::slice::from_ref(&wanted),
        )
        .unwrap();
    repo.repo
        .replay_planned(&plan, std::slice::from_ref(&wanted), None)
        .unwrap();

    assert_eq!(repo.read("shared"), lines("one", "z"));
    assert_eq!(repo.git(&["status", "--porcelain"]), " M mine\n?? untracked");
    assert_eq!(
        fs::read_to_string(two.root().join("shared")).unwrap(),
        lines("two", "draft")
    );
    assert_eq!(repo.repo.task("two").unwrap().summary.commits, 1);
    let after = repo.repo.task("one").unwrap();
    let taken: Vec<_> = after.commits.iter().map(|commit| commit.taken).collect();
    assert_eq!(
        taken,
        [false, true],
        "only the commit that was taken counts as such"
    );
    assert!(!after.files[0].same_here);
    assert_eq!(after.commit_count, 2, "the task itself is left alone");
}

#[test]
fn only_recorded_commits_have_an_origin() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    let work = agent(&repo, "task");
    let recorded = commit(&work, "a", "2\n", "Through GitXium");
    fs::write(work.root().join("a"), "3\n").unwrap();
    work.git()
        .writes()
        .args(["commit", "-qam", "In a terminal"])
        .run()
        .unwrap();
    fs::write(work.root().join("b"), "new\n").unwrap();
    work.stage(&["b".into()]).unwrap();

    let task = repo.repo.task("task").unwrap();
    let origins: Vec<_> = task
        .commits
        .iter()
        .map(|commit| commit.origin.as_ref().map(|origin| origin.actor))
        .collect();
    assert_eq!(origins, [None, Some(Actor::Agent)]);
    assert_eq!(task.commits[1].id, recorded);
    assert_eq!(task.uncommitted.len(), 1);
    let actions: Vec<_> = task
        .steps
        .steps
        .iter()
        .map(|step| step.entry.action.as_str())
        .collect();
    assert_eq!(actions, ["stage", "commit", "stage"]);
    // The edits between the operations belong to nobody
    let outside = &task.steps.steps[2].outside;
    assert_eq!(
        (outside.count, outside.paths.clone()),
        (2, vec!["a".to_owned(), "b".to_owned()])
    );
    assert_eq!(task.steps.steps[2].files.count, 0);
    assert!(task.summary.agent_seen);
}

#[test]
fn a_folder_nobody_recorded_anything_in_is_listed_without_an_origin() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    let folder = repo.sibling("外部");
    repo.git(&["worktree", "add", "-q", "-b", "外部", &folder.to_string_lossy()]);
    fs::write(folder.join("a"), "2\n").unwrap();
    crate::runner::Git::at(&folder)
        .writes()
        .args(["commit", "-qam", "x"])
        .run()
        .unwrap();
    let task = repo.repo.task("外部").unwrap();
    assert!(!task.summary.agent_seen && task.summary.statement.is_none());
    assert!(task.steps.steps.is_empty() && task.commits[0].origin.is_none());
    // Looking at a task leaves no trace in it
    assert!(!repo.path().join(".git/worktrees/外部/gitxium").exists());
}

#[test]
fn a_statement_reaches_the_person_and_the_answer_reaches_the_agent() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    let work = agent(&repo, "task");
    repo.repo
        .reply_to_task("task", None, "Please fix the parser")
        .unwrap();
    let own = work.own_notes().unwrap();
    assert_eq!(own.notes.len(), 1);
    assert_eq!((own.notes[0].actor, own.changed_since), (Actor::User, None));

    fs::write(work.root().join("new"), "x\n").unwrap();
    work.hand_over(&statement("Fix the parser")).unwrap();
    let task = repo.repo.task("task").unwrap();
    assert_eq!(task.changed_since, Some(false));
    assert_eq!(task.summary.statement.as_ref().unwrap().actor, Actor::Agent);
    // Staging is no change of the work, an edit is one
    work.stage(&["new".into()]).unwrap();
    assert_eq!(repo.repo.task("task").unwrap().changed_since, Some(false));
    fs::write(work.root().join("new"), "y\n").unwrap();
    assert_eq!(repo.repo.task("task").unwrap().changed_since, Some(true));

    let answer = Some(Decision::ChangesWanted);
    assert!(repo.repo.reply_to_task("task", answer, " ").is_err());
    repo.repo
        .reply_to_task("task", answer, "Keep the old error")
        .unwrap();
    let own = work.own_notes().unwrap();
    let last = own.notes.last().unwrap();
    assert!(
        matches!(&last.body, Content::Reply { decision, text } if *decision == answer && text == "Keep the old error")
    );
    // Declining keeps the folder and the branch
    repo.repo
        .reply_to_task("task", Some(Decision::Declined), "")
        .unwrap();
    assert!(work.root().join("new").exists());
    assert_eq!(repo.repo.tasks().unwrap()[0].id, "task");
}

#[test]
fn notes_are_no_step_to_undo_and_bad_ones_are_refused() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    repo.write("a", "2\n");
    repo.repo.stage(&[]).unwrap();
    repo.repo.hand_over(&statement("Half done")).unwrap();
    repo.repo.undo().unwrap();
    assert_eq!(repo.git(&["status", "--porcelain"]), " M a");
    let entries = repo.repo.journal(10).unwrap().len();
    for bad in ["", " ", "two\nlines"] {
        assert!(repo.repo.hand_over(&statement(bad)).is_err());
    }
    assert!(repo.repo.hand_over(&statement(&"x".repeat(TITLE + 1))).is_err());
    assert_eq!(repo.repo.journal(10).unwrap().len(), entries);
}

#[test]
fn a_reused_branch_name_does_not_inherit_notes() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    let work = agent(&repo, "task");
    commit(&work, "a", "2\n", "work");
    work.hand_over(&statement("First")).unwrap();
    // Without the folder, the branch still leads to the statement
    repo.repo.remove_worktree(work.root(), false).unwrap();
    let task = repo.repo.task("task").unwrap();
    assert_eq!(
        (task.summary.folder.clone(), task.commits[0].origin.is_some()),
        (None, true)
    );
    repo.repo.delete_branch("task", true).unwrap();
    assert!(repo.repo.tasks().unwrap().is_empty());
    let again = repo.sibling("again");
    repo.repo.add_worktree(&again, "task", true).unwrap();
    let task = repo.repo.task("task").unwrap();
    assert!(task.notes.is_empty() && !task.summary.agent_seen);
}

#[test]
fn blocks_and_files_arrive_next_to_a_draft_and_are_undone_as_one_step() {
    let repo = TestRepo::new();
    repo.commit("file", &lines("a", "z"), "base");
    let work = agent(&repo, "task");
    commit(&work, "file", &lines("A", "Z"), "both ends");
    fs::write(work.root().join("图 [1].bin"), [0u8, 1, 255]).unwrap();
    // The draft sits in the middle of the same file
    let mut draft = lines("a", "z");
    draft = draft.replacen(
        "same\n".repeat(10).as_str(),
        &format!("{}mine\n", "same\n".repeat(9)),
        1,
    );
    repo.write("file", &draft);

    let task = repo.repo.task("task").unwrap();
    let source = committed(&task);
    let base = task.base.as_ref().unwrap().id.clone();
    let shown = DiffSource::Range {
        from: base,
        to: task.summary.head.clone(),
        three_dot: false,
    };
    let seen = repo
        .repo
        .file_diff(&shown, "file", crate::model::DiffOptions::default())
        .unwrap()
        .hunks;
    let block = Piece {
        part: Some(crate::model::LineSelection::Hunks(vec![1])),
        seen: seen.clone(),
        ..whole("file")
    };
    // Another block on screen than the one with this number
    let other = Piece {
        seen: seen.into_iter().rev().collect(),
        ..block.clone()
    };
    let error = repo.repo.inspect_acceptance(&source, &[other]).unwrap_err();
    assert_eq!(error.code, ErrorCode::StalePlan);
    let plan = repo.repo.inspect_acceptance(&source, &[block]).unwrap();
    assert!(plan.check.fits(), "{:?}", plan.check);
    repo.repo.accept_pieces(&plan).unwrap();
    assert_eq!(repo.read("file"), draft.replace("z\n", "Z\n"));

    let folder = work.root().to_owned();
    let content = task.content.clone().unwrap();
    let source = TaskSource::Uncommitted { folder, content };
    let plan = repo
        .repo
        .inspect_acceptance(&source, &[whole("图 [1].bin")])
        .unwrap();
    repo.repo.accept_pieces(&plan).unwrap();
    assert_eq!(fs::read(repo.path().join("图 [1].bin")).unwrap(), [0, 1, 255]);
    assert!(repo.repo.task("task").unwrap().uncommitted[0].same_here);
    assert_eq!(repo.git(&["log", "--format=%s"]), "base");
    repo.repo.undo().unwrap();
    assert!(!repo.path().join("图 [1].bin").exists());
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("file"), draft);
    assert_eq!(repo.git(&["diff", "--cached"]), "");
}

#[test]
fn stale_or_unfitting_parts_change_nothing_and_leave_no_entry() {
    let repo = TestRepo::new();
    repo.commit("file", &lines("a", "z"), "base");
    let work = agent(&repo, "task");
    fs::write(work.root().join("file"), lines("A", "z")).unwrap();
    let task = repo.repo.task("task").unwrap();
    let source = TaskSource::Uncommitted {
        folder: work.root().to_owned(),
        content: task.content.clone().unwrap(),
    };
    let plan = repo.repo.inspect_acceptance(&source, &[whole("file")]).unwrap();
    let entries = repo.repo.journal(100).unwrap().len();
    let refused = |code: ErrorCode| {
        assert_eq!(repo.repo.accept_pieces(&plan).unwrap_err().code, code);
        assert_eq!(repo.repo.journal(100).unwrap().len(), entries);
    };

    // The person kept writing at the same place
    repo.write("file", lines("mine", "z"));
    assert!(
        !repo
            .repo
            .inspect_acceptance(&source, &[whole("file")])
            .unwrap()
            .check
            .fits()
    );
    refused(ErrorCode::Conflict);
    assert_eq!(repo.read("file"), lines("mine", "z"));
    repo.git(&["checkout", "-q", "--", "file"]);
    // Another branch is checked out now
    repo.git(&["checkout", "-q", "-b", "elsewhere"]);
    refused(ErrorCode::StalePlan);
    repo.git(&["checkout", "-q", "main"]);
    // The agent kept writing as well
    fs::write(work.root().join("file"), lines("B", "z")).unwrap();
    refused(ErrorCode::StalePlan);
    assert_eq!(repo.read("file"), lines("a", "z"));
    assert!(repo.repo.inspect_acceptance(&source, &[]).is_err());
    assert!(repo.repo.inspect_acceptance(&source, &[whole("../x")]).is_err());
}

#[test]
fn renames_deletions_and_conflicts_are_described() {
    let repo = TestRepo::new();
    repo.commit("old", &lines("a", "z"), "base");
    repo.commit("gone", "1\n", "two");
    let work = agent(&repo, "task");
    fs::rename(work.root().join("old"), work.root().join("new")).unwrap();
    fs::remove_file(work.root().join("gone")).unwrap();
    work.stage(&[]).unwrap();
    work.commit("move", &Default::default()).unwrap();
    let task = repo.repo.task("task").unwrap();
    assert!(task.files.iter().all(|file| !file.same_here));
    let pieces: Vec<Piece> = task
        .files
        .iter()
        .map(|file| Piece {
            old_path: file.change.old_path.clone(),
            ..whole(&file.change.path)
        })
        .collect();
    let plan = repo.repo.inspect_acceptance(&committed(&task), &pieces).unwrap();
    repo.repo.accept_pieces(&plan).unwrap();
    assert!(!repo.path().join("old").exists() && !repo.path().join("gone").exists());
    assert_eq!(repo.read("new"), lines("a", "z"));
    assert!(
        repo.repo
            .task("task")
            .unwrap()
            .files
            .iter()
            .all(|file| file.same_here)
    );

    commit(&work, "clash", "one\n", "clash");
    repo.git(&["branch", "other", "main"]);
    work.git()
        .writes()
        .args(["checkout", "-q", "other"])
        .run()
        .unwrap();
    commit(&work, "clash", "two\n", "clash too");
    assert!(work.merge("task", Default::default()).is_err());
    let task = repo.repo.task("other").unwrap();
    assert!(task.content.is_none(), "conflicts are shown but cannot be taken");
    assert!(!task.uncommitted.is_empty());
}

/// Work of a person and of an agent in one folder is never told apart by guessing.
#[test]
fn mixed_work_in_one_folder_starts_at_the_first_step_of_the_agent() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    assert!(repo.repo.tasks().unwrap().is_empty(), "nothing to hand over yet");
    repo.write("a", "2\n");
    repo.repo.stage(&[]).unwrap();
    repo.repo.commit("By the person", &Default::default()).unwrap();
    let start = repo.git(&["rev-parse", "HEAD"]);
    let same = Repository::open(repo.path()).unwrap().with_actor(Actor::Agent);
    commit(&same, "b", "1\n", "By the agent");
    repo.write("a", "3\n");
    let task = repo.repo.task("main").unwrap();
    assert!(task.summary.here);
    assert_eq!(task.base.as_ref().unwrap().id, start);
    assert_eq!(task.commits.len(), 1);
    assert_eq!(task.commits[0].origin.as_ref().unwrap().actor, Actor::Agent);
    assert_eq!(task.uncommitted.len(), 1);
    // Once accepted, the next round starts with the next step
    repo.repo
        .reply_to_task("main", Some(Decision::Accepted), "")
        .unwrap();
    assert!(repo.repo.task("main").unwrap().steps.steps.is_empty());
}

#[test]
fn an_interrupted_step_is_shown_as_such() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    let work = agent(&repo, "task");
    commit(&work, "a", "2\n", "done");
    // Cut off the end of the last operation, as a crash would
    let path = repo.path().join(".git/gitxium/journal.jsonl");
    let text = fs::read_to_string(&path).unwrap();
    let kept: Vec<&str> = text.lines().collect();
    fs::write(&path, kept[..kept.len() - 1].join("\n") + "\n").unwrap();
    let task = repo.repo.task("task").unwrap();
    let last = task.steps.steps.last().unwrap();
    assert!(!last.finished && last.commits.is_empty());
    assert!(
        task.commits[0].origin.is_none(),
        "nothing proves that this step got that far"
    );
    assert_eq!(task.steps.steps.len(), 2);
}

#[test]
fn statements_cannot_pretend_and_old_decisions_do_not_cover_new_work() {
    let repo = TestRepo::new();
    repo.commit("file", "1\n", "base");
    let work = agent(&repo, "task");
    let first = commit(&work, "file", "2\n", "first");
    let say = |title: &str| {
        work.hand_over(&Statement {
            title: title.into(),
            summary: String::new(),
            checks: vec![],
            unfinished: vec![],
        })
        .unwrap()
    };
    let note = say("ok\u{202e}\u{1b}[2Jdone");
    assert_eq!(note.statement().unwrap().title, "ok[2Jdone");
    repo.repo
        .reply_to_task("task", Some(Decision::Accepted), "")
        .unwrap();
    let summary = || repo.repo.task("task").unwrap().summary;
    assert!(summary().decision_holds && summary().head == first);
    commit(&work, "file", "3\n", "more");
    assert!(!summary().decision_holds);
    repo.repo
        .reply_to_task("task", Some(Decision::Accepted), "")
        .unwrap();
    assert!(summary().decision_holds);
    say("again");
    assert!(!summary().decision_holds && summary().reply.is_some());
}

/// Moves everything recorded about a folder back in time: its operations and what its HEAD did.
fn age(repo: &TestRepo, work: &Repository, time: i64) {
    let key = work.worktree_id().unwrap();
    let path = repo.path().join(".git/gitxium/journal.jsonl");
    let lines: Vec<String> = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut entry: serde_json::Value = serde_json::from_str(line).unwrap();
            if entry["worktree"] == key.as_str() {
                entry["time"] = time.into();
            }
            entry.to_string()
        })
        .collect();
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    let path = work.git_dir().join("logs/HEAD");
    let lines: Vec<String> = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| {
            let (who, rest) = line.split_once("> ").unwrap();
            let (_, rest) = rest.split_once(' ').unwrap();
            format!("{who}> {time} {rest}")
        })
        .collect();
    fs::write(&path, lines.join("\n") + "\n").unwrap();
}

#[test]
fn the_latest_activity_of_a_task_is_known_from_every_trace_of_it() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    let work = agent(&repo, "task");
    let last = || repo.repo.task("task").unwrap().summary.last_active;
    let now = i64::try_from(journal::now().as_secs()).unwrap();
    assert!(last() >= now - 60, "creating the folder counts");
    commit(&work, "a", "2\n", "work");
    age(&repo, &work, 1_000);
    assert_eq!(last(), 1_000);
    // Editing leaves no record, but the file has a date
    fs::write(work.root().join("new"), "1\n").unwrap();
    assert!(last() >= now - 60);
    fs::remove_file(work.root().join("new")).unwrap();
    assert_eq!(last(), 1_000);
    repo.repo.reply_to_task("task", None, "Go on").unwrap();
    assert!(last() >= now - 60);
}

#[test]
fn a_step_names_the_plan_and_the_request_behind_it() {
    use std::sync::Arc;
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    let work = agent(&repo, "task");
    fs::write(work.root().join("a"), "2\n").unwrap();
    let execution = crate::fingerprint::Execution::new(Some("hash".into()))
        .from_call(Some("gxp1.x".into()), Some("fix\u{202e}-1".into()));
    let planned = work.clone().with_execution(Arc::new(execution));
    planned.stage(&[]).unwrap();
    work.unstage(&[]).unwrap();
    let steps = repo.repo.task("task").unwrap().steps.steps;
    let via: Vec<_> = steps
        .iter()
        .map(|step| (step.entry.plan_id.as_deref(), step.entry.request_id.as_deref()))
        .collect();
    assert_eq!(via, [(Some("gxp1.x"), Some("fix-1")), (None, None)]);
}
