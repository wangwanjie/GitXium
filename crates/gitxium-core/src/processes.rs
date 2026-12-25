//! How many git processes the common operations start. Starting one costs about 70 ms on Windows, so the limits here
//! keep the number from creeping up again.

use std::fmt::Write as _;

use crate::{
    Repository,
    branches::{BranchPullOptions, Picked},
    commit::CommitOptions,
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
    count(10, &mut || {
        let plan = repo.gone_plan().unwrap();
        assert_eq!(plan.branches.len(), names.len());
        assert!(plan.branches.iter().all(|branch| branch.lonely_commits == 1));
        picked = plan.branches.iter().map(Picked::from).collect::<Vec<_>>();
    });
    count(14, &mut || repo.delete_refs(&picked).unwrap());
}
