//! A snapshot takes over from the one before what did not change. Here each is compared with one made from scratch,
//! after changes that nothing announced.

use std::collections::BTreeSet;

use super::{
    super::{
        copy_index,
        files::{index_key, parse_index},
        known::Known,
        lock,
        raw::Raw,
        state::{self, State, parse_entries},
    },
    *,
};

fn known_file(repo: &Repository) -> std::path::PathBuf {
    repo.git_dir().join("gitxium/known.json")
}

/// Captures with everything that is remembered, then again without any of it.
#[track_caller]
fn assert_reuse_is_right(repo: &Repository, what: &str) -> State {
    let _guard = repo.exclusive();
    let _lock = lock(repo).unwrap();
    let reused = state::capture(repo).unwrap();
    let index = repo.git_dir().join("gitxium/shadow/index");
    let kept = index.with_file_name("kept-index");
    let shadow = copy_index(&index, &kept).unwrap_or(false);
    let known = fs::read(known_file(repo)).ok();
    Known::forget(repo);
    let fresh = state::capture(repo).unwrap();
    assert_eq!(reused.state, fresh.state, "{what}");
    assert_eq!(reused.objects(), fresh.objects(), "{what}");
    // The next one builds on what it would have built on
    if shadow {
        copy_index(&kept, &index).unwrap();
    }
    if let Some(known) = known {
        fs::write(known_file(repo), known).unwrap();
    }
    fresh.state
}

/// The paths of a tree with their blobs.
fn listed(repo: &Repository, tree: &str) -> BTreeMap<String, String> {
    let output = repo.git().args(["ls-tree", "-r", "-z", tree]).run().unwrap();
    let text = output.text();
    let records = text.split('\0').filter_map(|record| record.split_once('\t'));
    records
        .map(|(head, path)| {
            let id = head.split(' ').nth(2).unwrap();
            (path.to_owned(), id.to_owned())
        })
        .collect()
}

/// What a snapshot has to contain according to git: all that is tracked or not ignored, with the bytes on disk.
#[track_caller]
fn assert_complete(repo: &Repository, state: &State, what: &str) {
    let mut wanted = BTreeSet::new();
    for args in [&["-c"][..], &["-o", "--exclude-standard"]] {
        let output = repo.git().args(["ls-files", "-z"]).args(args).run().unwrap();
        wanted.extend(
            output
                .text()
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_owned),
        );
    }
    wanted.retain(|path| fs::symlink_metadata(repo.root().join(path)).is_ok());
    let saved = listed(repo, state.worktree.as_ref().unwrap());
    let names: BTreeSet<String> = saved.keys().cloned().collect();
    assert_eq!(names, wanted, "{what}");
    for (path, id) in saved {
        let full = repo.root().join(&path);
        if fs::symlink_metadata(&full).unwrap().is_symlink() {
            continue;
        }
        let actual = repo
            .git()
            .args(["hash-object", "--stdin"])
            .stdin(fs::read(full).unwrap())
            .run()
            .unwrap()
            .line();
        assert_eq!(id, actual, "{what}: {path}");
    }
}

#[track_caller]
fn check(repo: &Repository, what: &str) {
    let state = assert_reuse_is_right(repo, what);
    if !repo.is_bare() {
        assert_complete(repo, &state, what);
    }
    repo.checkpoint(what).unwrap();
}

#[test]
fn notices_what_the_terminal_did_in_between() {
    let repo = busy();
    repo.repo.checkpoint("start").unwrap();
    let git = |args: &[&str]| drop(repo.git(args));
    type Step<'a> = (&'a str, Box<dyn Fn() + 'a>);
    let steps: Vec<Step> = vec![
        ("nothing", Box::new(|| {})),
        ("branch", Box::new(|| git(&["branch", "topic"]))),
        (
            "packed refs",
            Box::new(|| git(&["pack-refs", "--all", "--prune"])),
        ),
        (
            "moved branch",
            Box::new(|| git(&["branch", "-f", "topic", "HEAD~1"])),
        ),
        ("tag", Box::new(|| git(&["tag", "-a", "-m", "note", "v1"]))),
        (
            "tag of a tag",
            Box::new(|| git(&["tag", "-a", "-m", "note", "v2", "v1"])),
        ),
        ("tag of a file", Box::new(|| git(&["tag", "blob", "HEAD:b.txt"]))),
        ("removed tag", Box::new(|| git(&["tag", "-d", "v1"]))),
        (
            "symbolic ref",
            Box::new(|| git(&["symbolic-ref", "refs/remotes/o/HEAD", "refs/heads/topic"])),
        ),
        ("removed branch", Box::new(|| git(&["branch", "-D", "topic"]))),
        ("staged", Box::new(|| git(&["add", "b.txt"]))),
        (
            "ignored file added",
            Box::new(|| git(&["add", "-f", "debug.log"])),
        ),
        (
            "ignored file gone",
            Box::new(|| fs::remove_file(repo.path().join("debug.log")).unwrap()),
        ),
        (
            "ignored file back",
            Box::new(|| repo.write("debug.log", "again\n")),
        ),
        (
            "ignored file untracked",
            Box::new(|| git(&["rm", "-q", "-f", "--cached", "debug.log"])),
        ),
        ("other rules", Box::new(|| repo.write(".gitignore", "*.txt\n"))),
        (
            "rules outside",
            Box::new(|| repo.write(".git/info/exclude", "empty\n")),
        ),
        (
            "rules that ignore themselves",
            Box::new(|| repo.write("new/.gitignore", "*\n")),
        ),
        ("rules back", Box::new(|| repo.write(".gitignore", "*.log\n"))),
        ("only announced", Box::new(|| git(&["add", "-N", "empty", "-f"]))),
        (
            "flag",
            Box::new(|| git(&["update-index", "--assume-unchanged", "c.txt"])),
        ),
        ("setting", Box::new(|| git(&["config", "some.key", "value"]))),
        (
            "filter",
            Box::new(|| {
                git(&["config", "filter.cut.clean", "true"]);
                repo.write(".gitattributes", "b.txt filter=cut\n");
                repo.write("b.txt", "must stay as it is\n");
            }),
        ),
        ("commit", Box::new(|| git(&["commit", "-qam", "terminal"]))),
        (
            "stash",
            Box::new(|| {
                repo.write("c.txt", "stashed\n");
                git(&["update-index", "--no-assume-unchanged", "c.txt"]);
                git(&["stash", "push", "-q", "-m", "one\ttab"]);
            }),
        ),
        (
            "second stash",
            Box::new(|| {
                repo.write("c.txt", "stashed again\n");
                git(&["stash", "push", "-q"]);
            }),
        ),
        (
            "older stash dropped",
            Box::new(|| git(&["stash", "drop", "-q", "stash@{1}"])),
        ),
        ("no stash", Box::new(|| git(&["stash", "clear"]))),
        ("detached", Box::new(|| git(&["checkout", "-q", "--detach"]))),
        (
            "another format",
            Box::new(|| git(&["update-index", "--index-version", "4"])),
        ),
        (
            "no checksum",
            Box::new(|| {
                git(&["config", "index.skipHash", "true"]);
                git(&["update-index", "--force-write-index"]);
            }),
        ),
    ];
    for (what, step) in steps {
        step();
        check(&repo.repo, what);
        // And once more, now that nothing happened
        check(&repo.repo, what);
    }
}

/// Neither the size nor the time of the file, nor of the index, tells about these edits.
#[test]
fn notices_edits_within_the_same_tick() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "0000", "one");
    repo.repo.checkpoint("start").unwrap();
    let file = repo.path().join("a.txt");
    for round in 1..=30 {
        let entry = if round % 2 == 0 {
            repo.repo.stage(&[]).unwrap();
            repo.repo.journal(1).unwrap().remove(0)
        } else {
            repo.repo.checkpoint("x").unwrap()
        };
        let time = fs::metadata(&file).unwrap().modified().unwrap();
        let content = format!("{round:04}");
        fs::write(&file, &content).unwrap();
        if round % 3 == 0 {
            // A coarse clock would give both the same time, provided neither index is older. Nobody could notice an
            // edit from before the staging it follows.
            let written = |index: &str| {
                let index = repo.repo.git_dir().join(index);
                fs::metadata(index).unwrap().modified().unwrap()
            };
            let mut coarse = written("gitxium/shadow/index").max(time);
            if cfg!(windows) {
                // Git compares whole seconds there
                coarse = coarse.max(written("index"));
            }
            let open = fs::File::options().write(true).open(&file).unwrap();
            open.set_modified(coarse).unwrap();
        }
        let state = assert_reuse_is_right(&repo.repo, &content);
        assert_complete(&repo.repo, &state, &format!("{content} after {}", entry.action));
    }
}

#[test]
fn starts_over_when_the_last_snapshot_is_gone() {
    let repo = busy();
    repo.repo.stage(&paths(&["b.txt"])).unwrap();
    let remembered = fs::read(known_file(&repo.repo)).unwrap();
    // Nothing keeps the trees of the last snapshot now
    repo.repo.prune_journal(0).unwrap();
    repo.git(&["reflog", "expire", "--expire=now", "--all"]);
    repo.git(&["gc", "--quiet", "--prune=now"]);
    assert_eq!(fs::read(known_file(&repo.repo)).unwrap(), remembered);
    let before = fingerprint(&repo.repo);
    let entry = repo.repo.checkpoint("after gc").unwrap();
    repo.git(&["fsck", "--strict", "--connectivity-only"]);
    repo.repo.discard(&[]).unwrap();
    repo.repo.restore_snapshot(&entry.id).unwrap();
    assert_same(&fingerprint(&repo.repo), &before, "restored");
}

#[test]
fn ignores_damaged_and_foreign_notes() {
    let repo = busy();
    repo.repo.checkpoint("start").unwrap();
    let good = fs::read_to_string(known_file(&repo.repo)).unwrap();
    // Trees that do not exist, as after half a copy of the folder
    let mut broken: serde_json::Value = serde_json::from_str(&good).unwrap();
    broken["shadow"][1] = "1234567890123456789012345678901234567890".into();
    for text in ["", "{", "{\"version\":99}", &broken.to_string()] {
        fs::write(known_file(&repo.repo), text).unwrap();
        repo.repo.checkpoint("x").unwrap();
        check(&repo.repo, "damaged note");
    }
    let left = fs::read_dir(repo.repo.git_dir()).unwrap().flatten();
    let reports = left.filter(|entry| entry.file_name().to_string_lossy().contains("crash"));
    assert_eq!(reports.count(), 0);
}

#[test]
fn several_handles_share_what_is_known() {
    let repo = busy();
    let other = Repository::open(repo.path()).unwrap();
    for round in 0..3 {
        repo.write("b.txt", format!("{round}\n"));
        repo.repo.stage(&paths(&["b.txt"])).unwrap();
        check(&other, "first handle staged");
        other.create_branch(&format!("b{round}"), None, true).unwrap();
        check(&repo.repo, "second handle switched");
    }
}

#[test]
fn reuse_in_linked_and_bare_repositories() {
    let repo = busy();
    let path = repo.sibling("linked");
    repo.repo.add_worktree(&path, "linked", true).unwrap();
    let linked = Repository::open(&path).unwrap();
    let bare = Repository::open(repo.add_origin()).unwrap();
    for round in 0..3 {
        fs::write(path.join("b.txt"), format!("linked {round}\n")).unwrap();
        check(&linked, "edited in linked");
        linked.stage(&[]).unwrap();
        commit(&linked, "linked");
        check(&repo.repo, "committed in linked");
        repo.repo
            .create_branch(&format!("main{round}"), None, false)
            .unwrap();
        check(&linked, "branch in main");
        repo.git(&["push", "-q", "origin", &format!("HEAD:refs/heads/new{round}")]);
        check(&bare, "pushed");
        // Refs that belong to one worktree only
        for (dir, name) in [(repo.path(), "refs/worktree/a"), (&path, "refs/bisect/b")] {
            let git = Git::at(dir).writes();
            git.args(["update-ref", name, ["HEAD", "HEAD~1", "HEAD"][round]])
                .run()
                .unwrap();
        }
        check(&repo.repo, "own refs");
        check(&linked, "own refs in linked");
    }
}

#[test]
fn reuse_with_other_repository_formats() {
    for option in ["--object-format=sha256", "--ref-format=reftable"] {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| Git::at(dir.path()).writes().args(args).run();
        if git(&["init", "-q", "-b", "main", option]).is_err() {
            // Older git versions lack the format
            continue;
        }
        let repo = Repository::open(dir.path()).unwrap();
        repo.set_identity("n", "n@example.com", false).unwrap();
        for round in 0..3 {
            fs::write(dir.path().join("a.txt"), format!("{round}")).unwrap();
            check(&repo, "edited");
            repo.stage(&[]).unwrap();
            check(&repo, "staged");
            git(&["commit", "-qm", "terminal"]).unwrap();
            check(&repo, "committed in the terminal");
            git(&["tag", "-a", "-m", "note", &format!("v{round}")]).unwrap();
            check(&repo, "tagged in the terminal");
        }
        // Without the last snapshot nothing may be taken over
        repo.prune_journal(0).unwrap();
        git(&["gc", "--quiet", "--prune=now"]).unwrap();
        check(&repo, "after gc");
        git(&["fsck", "--strict", "--connectivity-only"]).unwrap();
    }
}

#[test]
fn random_changes_are_never_missed() {
    for seed in 1..=4u64 {
        let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let repo = TestRepo::new();
        repo.write(".gitignore", "*.log\n");
        repo.write("a.txt", "a\n");
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", "base"]);
        let mut log = vec![];
        for _ in 0..12 {
            log.push(random_operation(&repo.repo, &mut random));
            for _ in 0..random.below(3) {
                random_edit(&repo, &mut random);
            }
            match random.below(6) {
                0 => drop(repo.git(&["pack-refs", "--all"])),
                1 => drop(repo.git(&["add", "-f", "-A"])),
                2 => repo.write(".gitignore", ["*.log\n", "e\n", ""][random.below(3)]),
                _ => {}
            }
            let what = format!("seed {seed}, {log:#?}");
            let state = assert_reuse_is_right(&repo.repo, &what);
            assert_complete(&repo.repo, &state, &what);
        }
    }
}

#[test]
fn reads_indexes_like_git() {
    for format in ["sha1", "sha256"] {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| Git::at(dir.path()).writes().args(args).run();
        if git(&["init", "-q", "-b", "main", &format!("--object-format={format}")]).is_err() {
            continue;
        }
        let hash = if format == "sha1" { 20 } else { 32 };
        // Every length of padding, and shared beginnings of every kind
        let long = "l".repeat(200);
        let names = (1..20).map(|length| "n".repeat(length));
        let more = [
            "dir/a", "dir/b/c", "dir/b/d", "dir.x", "dirt", "文件", "sp ace", &long,
        ]
        .map(str::to_owned);
        for (ix, name) in names.chain(more).enumerate() {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("{ix}")).unwrap();
        }
        git(&["add", "-A"]).unwrap();
        fs::write(dir.path().join("intent"), "").unwrap();
        fs::write(dir.path().join("empty"), "").unwrap();
        let blob = git(&["rev-parse", ":dir/a"]).unwrap().line();
        let conflict: String = (1..=3)
            .map(|stage| format!("100755 {blob} {stage}\tconflict\n"))
            .collect();
        let info = Git::at(dir.path())
            .writes()
            .args(["update-index", "--index-info"]);
        info.stdin(conflict).run().unwrap();
        let compare = |what: &str, intents: &[&str]| {
            let data = fs::read(dir.path().join(".git/index")).unwrap();
            let index = parse_index(&data, hash).unwrap_or_else(|| panic!("{format} {what}"));
            let expected = parse_entries(&git(&["ls-files", "-s", "-v", "-z"]).unwrap().stdout);
            assert_eq!(index.entries, expected, "{format} {what}");
            let found: Vec<String> = index.intents.iter().map(Raw::text).collect();
            assert_eq!(found, intents, "{format} {what}");
            for cut in 0..data.len().min(3000) {
                // Whatever is damaged must never get further than this
                let _ = parse_index(&data[..cut], hash);
            }
        };
        compare("version 2", &[]);
        git(&["add", "-N", "intent"]).unwrap();
        git(&["add", "empty"]).unwrap();
        git(&["update-index", "--assume-unchanged", "dir/a"]).unwrap();
        git(&["update-index", "--skip-worktree", "dirt", "dir/b/c"]).unwrap();
        compare("version 3", &["intent"]);
        git(&["update-index", "--index-version", "4"]).unwrap();
        compare("version 4", &["intent"]);
        let data = fs::read(dir.path().join(".git/index")).unwrap();
        assert!(index_key(&data, hash).is_some());
        // Entries are left out here, so reading it alone would be wrong
        git(&["update-index", "--split-index"]).unwrap();
        fs::write(dir.path().join("n"), "changed").unwrap();
        git(&["add", "n"]).unwrap();
        let data = fs::read(dir.path().join(".git/index")).unwrap();
        assert!(parse_index(&data, hash).is_none(), "{format} split");
    }
}
