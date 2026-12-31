//! How many git processes the common operations start. Starting one costs about 70 ms on Windows, so the limits here
//! keep the number from creeping up again.

use std::fmt::Write as _;

use crate::{
    Repository,
    branches::{BranchPullOptions, Picked},
    carry::Carry,
    commit::{CommitOptions, ResetMode},
    impact::Change,
    projects::Advance,
    runner::{Cancel, trace},
    testing::TestRepo,
};

fn refresh(repo: &Repository) {
    repo.status().unwrap();
    repo.refs().unwrap();
    repo.remotes().unwrap();
    let _ = repo.sync_plan(None);
    repo.stashes().unwrap();
    repo.worktrees().unwrap();
    repo.journal(500).unwrap();
}

/// Prints the table; run with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn table() {
    let test = TestRepo::new();
    for ix in 0..5 {
        test.commit(&format!("dir/{ix}"), "text\n", "file");
    }
    test.git(&["branch", "side"]);
    test.add_origin();
    let repo = &test.repo;
    let mut table = String::new();
    let mut run = |name: &str, work: &dyn Fn()| {
        let start = std::time::Instant::now();
        let ((), commands) = trace::during(repo.root(), work);
        writeln!(table, "{name}: {} ({:?})", commands.len(), start.elapsed()).unwrap();
        for command in &commands {
            writeln!(table, "    {}", command.chars().take(110).collect::<String>()).unwrap();
        }
    };
    run("first operation", &|| {
        repo.create_branch("zero", None, false).unwrap()
    });
    run("create branch", &|| {
        repo.create_branch("one", Some("main"), false).unwrap()
    });
    test.write("dir/1", "changed\n");
    run("stage one file", &|| repo.stage(&["dir/1".into()]).unwrap());
    run("commit", &|| {
        repo.commit("subject", &CommitOptions::default()).unwrap();
    });
    run("switch", &|| repo.switch("side").unwrap());
    run("undo", &|| {
        repo.undo().unwrap();
    });
    test.write("dir/2", "changed\n");
    run("discard", &|| repo.discard(&["dir/2".into()]).unwrap());
    test.write("dir/2", "changed\n");
    run("full refresh", &|| refresh(repo));
    run("open", &|| {
        Repository::open(repo.root()).unwrap();
    });
    println!("{table}");
}

/// What a refresh in the middle of an operation costs that operation; run with `--ignored --nocapture`, best while
/// something else keeps every core busy, such as a build.
#[test]
#[ignore = "a measurement, not a check"]
fn switching_with_and_without_a_refresh() {
    let test = TestRepo::new();
    for ix in 0..50 {
        test.commit(&format!("dir/{ix}"), "text\n", "file");
    }
    test.git(&["branch", "side"]);
    test.commit("other", "text\n", "other");
    let repo = &test.repo;
    repo.switch("side").unwrap();
    let mut times = [vec![], vec![]];
    for round in 0..12 {
        let refreshes = round % 2 == 1;
        std::thread::scope(|scope| {
            if refreshes {
                // The application asks for all of these at the same time
                scope.spawn(|| repo.status());
                scope.spawn(|| repo.refs());
                scope.spawn(|| repo.remotes());
                scope.spawn(|| repo.sync_plan(None));
                scope.spawn(|| repo.stashes());
                scope.spawn(|| repo.worktrees());
                scope.spawn(|| repo.submodules());
                scope.spawn(|| repo.flow_config());
                scope.spawn(|| repo.recent_branches(5));
            }
            // There and back, so that both cases do the same work
            let start = std::time::Instant::now();
            repo.switch("main").unwrap();
            repo.switch("side").unwrap();
            times[usize::from(refreshes)].push(start.elapsed());
        });
    }
    for (name, mut times) in ["alone", "with a refresh"].into_iter().zip(times) {
        times.sort();
        println!(
            "{name}: median {:?}, worst {:?}",
            times[times.len() / 2],
            times.last()
        );
    }
}

/// Times the steps behind deleting a branch and undoing it. Only for a disposable copy, because it changes it:
/// `GITXIUM_BENCH_REPO=/copy GITXIUM_BENCH_BRANCH=name cargo test --release -p gitxium-core -- --ignored --nocapture deleting`
#[test]
#[ignore = "changes the repository in GITXIUM_BENCH_REPO"]
fn deleting_and_undoing_in_a_large_repository() {
    let path = std::env::var("GITXIUM_BENCH_REPO").unwrap();
    let name = std::env::var("GITXIUM_BENCH_BRANCH").unwrap();
    let repo = Repository::open(path).unwrap();
    let run = |name: &str, work: &mut dyn FnMut()| {
        let start = std::time::Instant::now();
        let ((), commands) = trace::during(repo.root(), work);
        println!("{name}: {:?}, {} processes", start.elapsed(), commands.len());
    };
    for _ in 0..2 {
        run("refs", &mut || drop(repo.refs().unwrap()));
        run("recent branches", &mut || drop(repo.recent_branches(5).unwrap()));
        run("sync plan", &mut || drop(repo.sync_plan(None)));
        run("status", &mut || drop(repo.status().unwrap()));
        let change = Change::DeleteBranch { name: name.clone() };
        let mut state = String::new();
        run("preview of the deletion", &mut || {
            state = repo.inspect(&change).unwrap().state;
        });
        run("deletion", &mut || repo.carry_out(&change, &state).unwrap());
        let mut undo = None;
        run("preview of the undo", &mut || {
            let id = repo.journal(1).unwrap()[0].id.clone();
            let change = Change::Undo { id };
            let state = repo.inspect(&change).unwrap().state;
            undo = Some((change, state));
        });
        let (change, state) = undo.unwrap();
        run("undo", &mut || repo.carry_out(&change, &state).unwrap());
    }
}

/// Limits, not exact numbers: fewer are welcome. Raise one only for something that is worth the time it takes.
#[test]
fn common_operations_start_few_processes() {
    let test = TestRepo::new();
    test.commit("a", "one\n", "one");
    test.commit("b", "one\n", "two");
    test.git(&["branch", "side"]);
    test.git(&["tag", "-a", "-m", "note", "v1"]);
    let repo = &test.repo;
    let limit = |name: &str, most: usize, work: &dyn Fn()| {
        let ((), commands) = trace::during(repo.root(), work);
        let list = commands.join("\n");
        assert!(
            commands.len() <= most,
            "{name}: {} processes, at most {most} allowed\n{list}",
            commands.len()
        );
        // The trace itself works
        assert!(!commands.is_empty(), "{name}");
    };
    // Nothing is known yet
    limit("first operation", 19, &|| {
        repo.create_branch("first", None, false).unwrap()
    });
    limit("create a branch", 12, &|| {
        repo.create_branch("second", Some("main"), false).unwrap()
    });
    test.write("a", "two\n");
    limit("stage a file", 12, &|| repo.stage(&["a".into()]).unwrap());
    limit("commit", 12, &|| {
        repo.commit("three", &CommitOptions::default()).unwrap();
    });
    limit("switch", 14, &|| repo.switch("side").unwrap());
    limit("undo", 20, &|| {
        repo.undo().unwrap();
    });
    // The number must not grow with the number of files
    for file in 0..40 {
        test.write(&format!("many/{file}"), "one\n");
    }
    test.git(&["add", "-A"]);
    test.git(&["commit", "-qm", "many"]);
    for file in 0..40 {
        test.write(&format!("many/{file}"), "two\n");
    }
    limit("discard many files", 19, &|| {
        repo.discard(&["many".into()]).unwrap()
    });
    test.write("a", "three\n");
    test.add_origin();
    limit("refresh", 18, &|| refresh(repo));
    limit("open", 1, &|| drop(Repository::open(repo.root()).unwrap()));
}

/// Two snapshots, a stash and a switch in one step. Whoever does the four by hand starts more.
#[test]
fn switching_with_changes_is_one_operation() {
    let test = TestRepo::new();
    test.commit("a", "one\n", "one");
    test.git(&["branch", "side"]);
    test.commit("a", "two\n", "two");
    let repo = &test.repo;
    // The first operation finds nothing known, which has a limit of its own
    repo.create_branch("first", None, false).unwrap();
    for (carry, most) in [(Carry::Leave, 38), (Carry::Bring, 42)] {
        for file in 0..40 {
            test.write(&format!("many/{file}"), "new\n");
        }
        test.write("a", "three\n");
        let (_, commands) = trace::during(repo.root(), || repo.switch_with("side", carry).unwrap());
        assert!(
            commands.len() <= most,
            "{carry:?}: {}\n{}",
            commands.len(),
            commands.join("\n")
        );
        repo.undo().unwrap();
    }
}

/// Remote branches come in thousands, so no operation may ask about them one by one.
#[test]
fn many_remote_branches_start_no_more_processes() {
    let test = TestRepo::new();
    test.commit("a", "one\n", "one");
    test.git(&["branch", "side"]);
    test.commit("a", "two\n", "two");
    let repo = &test.repo;
    let count = || {
        let preview = |change: Change| {
            let (state, commands) = trace::during(repo.root(), || repo.inspect(&change).unwrap().state);
            (change, state, commands.len())
        };
        let (delete, state, deletion) = preview(Change::DeleteBranch { name: "side".into() });
        repo.carry_out(&delete, &state).unwrap();
        repo.undo().unwrap();
        // Taking this back moves a branch, which raises the question what the remotes have
        repo.reset("HEAD~1", ResetMode::Soft).unwrap();
        let id = repo.journal(1).unwrap()[0].id.clone();
        let (undo, state, undoing) = preview(Change::Undo { id });
        repo.carry_out(&undo, &state).unwrap();
        let refs = || drop((repo.refs().unwrap(), repo.recent_branches(5).unwrap()));
        (deletion, undoing, trace::during(repo.root(), refs).1.len())
    };
    let few = count();
    for ix in 0..60 {
        let id = test.git(&["commit-tree", "-m", &format!("remote {ix}"), "HEAD^{tree}"]);
        test.git(&["update-ref", &format!("refs/remotes/origin/r{ix}"), &id]);
    }
    assert_eq!(count(), few);
}

/// Work on many branches must not start processes for each of them.
#[test]
fn many_branches_take_as_few_processes_as_one() {
    let test = TestRepo::new();
    test.commit("a", "one\n", "one");
    let origin = test.add_origin();
    let origin = origin.to_string_lossy();
    let base = test.git(&["rev-parse", "HEAD"]);
    let names: Vec<String> = (0..12).map(|ix| format!("topic/{ix}")).collect();
    for name in &names {
        test.git(&["checkout", "-q", "-b", name, &base]);
        test.commit("b", name, name);
    }
    test.git(&["checkout", "-q", "main"]);
    test.git(&["push", "-q", "-u", "origin", "refs/heads/topic/*"]);
    for name in &names {
        test.git(&["update-ref", &format!("refs/heads/{name}"), &base]);
    }
    let repo = &test.repo;
    let quiet = &mut |_| {};
    let count = |most: usize, work: &mut dyn FnMut()| {
        let ((), commands) = trace::during(repo.root(), work);
        assert!(
            commands.len() <= most,
            "{}\n{}",
            commands.len(),
            commands.join("\n")
        );
    };
    count(22, &mut || {
        let pulled = repo
            .pull_branches(&BranchPullOptions::default(), &Cancel::new(), quiet)
            .unwrap();
        let updated = pulled
            .iter()
            .filter(|branch| matches!(&branch.result, Ok(Advance::Updated { commits: 1, .. })));
        assert_eq!(updated.count(), names.len());
    });
    for name in &names {
        test.git(&["-C", &origin, "update-ref", "-d", &format!("refs/heads/{name}")]);
    }
    repo.fetch(None, &Cancel::new(), quiet).unwrap();
    let mut picked = vec![];
    // Git before 2.48 does not note the default branch of a remote while fetching, so its name takes one more
    count(11, &mut || {
        let plan = repo.gone_plan().unwrap();
        assert_eq!(plan.branches.len(), names.len());
        assert!(plan.branches.iter().all(|branch| branch.lonely_commits == 1));
        picked = plan.branches.iter().map(Picked::from).collect::<Vec<_>>();
    });
    count(14, &mut || repo.delete_refs(&picked).unwrap());
}

/// Restoring, staging and settling many files must not start processes for each of them.
#[test]
fn many_files_take_as_few_processes_as_two() {
    let count = |files: usize| {
        let test = TestRepo::new();
        let names: Vec<String> = (0..files).map(|ix| format!("dir/{ix}")).collect();
        let write = |text: &str| {
            for name in &names {
                test.write(name, format!("{text}\n"));
            }
            test.git(&["add", "-A"]);
            test.git(&["commit", "-qm", text]);
        };
        write("base");
        test.git(&["switch", "-qc", "side"]);
        write("theirs");
        test.git(&["switch", "-q", "main"]);
        write("ours");
        let repo = &test.repo;
        let ((), restoring) = trace::during(repo.root(), || {
            for change in [
                Change::RestoreFiles {
                    revision: "side".into(),
                    paths: names.clone(),
                },
                Change::StageFiles {
                    revision: "side".into(),
                    paths: names.clone(),
                },
            ] {
                let impact = repo.inspect(&change).unwrap();
                repo.carry_out(&change, &impact.state).unwrap();
            }
        });
        test.git(&["reset", "-q", "--hard"]);
        assert!(repo.merge("side", crate::integrate::MergeMode::Auto).is_err());
        let files: Vec<(String, String)> = names
            .iter()
            .map(|name| (name.clone(), repo.conflict_version(name).unwrap()))
            .collect();
        let ((), settling) = trace::during(repo.root(), || {
            repo.resolve_conflicts(&files, &crate::conflict::Resolution::Theirs)
                .unwrap();
        });
        assert!(repo.status().unwrap().conflicts.is_empty());
        assert_eq!(test.read("dir/0"), "theirs\n");
        (restoring.len(), settling.len())
    };
    assert_eq!(count(2), count(30));
}

#[test]
fn reverts_that_do_not_concern_the_other_side_cost_nothing() {
    let count = |reverts: usize| {
        let test = TestRepo::new();
        test.commit("base", "base", "base");
        test.git(&["branch", "topic"]);
        for ix in 0..reverts {
            test.commit("own", &ix.to_string(), "own");
            test.git(&["revert", "--no-edit", "HEAD"]);
        }
        let search = || {
            test.repo
                .taken_back("main", "topic", false, &Cancel::new())
                .unwrap()
        };
        let (found, commands) = trace::during(test.repo.root(), search);
        assert!(found.found.is_empty());
        commands.len()
    };
    assert_eq!(count(1), count(12));
}
