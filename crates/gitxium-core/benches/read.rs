//! Read performance on a generated repository; results are recorded in docs/PERFORMANCE.md.
//!
//! `GITXIUM_BENCH_COMMITS` sets the size of the history (100000 by default).

use std::{fmt::Write, hint::black_box, path::Path, time::Duration};

use criterion::{Criterion, criterion_group, criterion_main};
use gitxium_core::{
    Repository,
    graph::{GraphBuilder, GraphRows},
    history::{Commit, HistoryQuery, HistoryStore},
    model::{DiffOptions, DiffSource},
    runner::{Cancel, Git},
};

const SUBJECTS: [&str; 6] = [
    "Fix crash when opening an empty repository",
    "修复登录页面在深色模式下的显示问题",
    "Refactor the diff parser to stream its input",
    "Update dependencies and regenerate the lock file",
    "docs: explain how snapshots keep objects alive",
    "增加历史搜索，支持作者、邮箱与提交编号",
];

fn commit_count() -> usize {
    std::env::var("GITXIUM_BENCH_COMMITS")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(100_000)
}

/// A main line with short-lived branches: in every 10 commits, 3 are on a branch and 1 merges it.
fn generate(repo: &Repository, count: usize) {
    let mut stream = String::with_capacity(count * 260);
    for index in 0..count {
        let step = index % 10;
        let branch = if (3..6).contains(&step) { "topic" } else { "main" };
        let person = index * 7919 % 500;
        let subject = SUBJECTS[index % SUBJECTS.len()];
        let message = format!("{subject} #{index}");
        let _ = write!(
            stream,
            "commit refs/heads/{branch}\nmark :{}\ncommitter Author {person} <dev{person}@example.com> {} +0800\ndata {}\n{message}\n",
            index + 1,
            1_400_000_000 + index * 60,
            message.len(),
        );
        // Marks start at 1, so `:index` is the previous commit
        match step {
            _ if index == 0 => {}
            // Branches off the main line, which continues in parallel
            3 => {
                let _ = writeln!(stream, "from :{index}");
            }
            6 => {
                let _ = writeln!(stream, "from :{}", index - 3);
            }
            7 => {
                let _ = writeln!(stream, "from :{index}\nmerge :{}", index - 1);
            }
            _ => {
                let _ = writeln!(stream, "from :{index}");
            }
        }
        let _ = write!(stream, "M 100644 inline f{}\ndata 8\n{index:08}\n\n", index % 50);
    }
    git(repo.root(), &["fast-import", "--quiet"], stream);
}

fn git(dir: &Path, args: &[&str], input: String) {
    Git::at(dir)
        .writes()
        .args(args)
        .stdin(input)
        .run()
        .expect("git succeeds");
}

fn load(repo: &Repository, mut on_batch: impl FnMut(Vec<Commit>) -> bool) {
    repo.history(&HistoryQuery::default(), &Cancel::new(), &mut on_batch)
        .expect("history loads");
}

fn history(c: &mut Criterion) {
    let dir = tempfile::tempdir().expect("temp dir");
    let repo = Repository::init(dir.path().join("history")).expect("init");
    let count = commit_count();
    generate(&repo, count);

    let mut commits = Vec::with_capacity(count);
    load(&repo, |batch| {
        commits.extend(batch);
        true
    });
    assert_eq!(commits.len(), count);
    let mut store = HistoryStore::new();
    store.extend(commits.iter().cloned());
    eprintln!("store: {} bytes per commit", store.memory_usage() / count);

    let mut group = c.benchmark_group(format!("history_{count}"));
    group
        .sample_size(10)
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2));
    group.bench_function("first_batch", |b| {
        b.iter(|| {
            load(&repo, |batch| {
                black_box(batch);
                false
            });
        });
    });
    group.bench_function("load_all_into_store", |b| {
        b.iter(|| {
            let mut store = HistoryStore::new();
            load(&repo, |batch| {
                store.extend(batch);
                true
            });
            store
        });
    });
    for (name, text) in [
        ("search_english", "SNAPSHOTS keep"),
        ("search_chinese", "登录页面"),
        ("search_author", "dev123@"),
        ("search_common_letter", "e"),
        ("search_no_match", "zebra"),
        ("search_accented", "É"),
    ] {
        group.bench_function(name, |b| b.iter(|| store.search(text, &Cancel::new())));
    }
    group.bench_function("graph_layout", |b| {
        b.iter(|| {
            let (mut builder, mut rows) = (GraphBuilder::new(), GraphRows::new());
            for commit in &commits {
                rows.push(&mut builder, &commit.id, &commit.parents);
            }
            rows
        });
    });
    // What every frame of a scrolling list needs, where 400 branches are open at the same time
    let (mut builder, mut rows) = (GraphBuilder::new(), GraphRows::new());
    for index in 0..10_000 {
        rows.push(&mut builder, &index.to_string(), &[(index + 400).to_string()]);
    }
    group.bench_function("graph_screen_400_lanes", |b| {
        b.iter(|| {
            (5000..5060)
                .filter_map(|row| rows.get(black_box(row)))
                .map(|row| row.edges.len())
                .sum::<usize>()
        });
    });
    group.finish();
}

fn diff(c: &mut Criterion) {
    let dir = tempfile::tempdir().expect("temp dir");
    let repo = Repository::init(dir.path().join("diff")).expect("init");
    let root = repo.root();
    let text = |tag: &str, lines: usize| -> String {
        (0..lines).fold(String::new(), |mut text, line| {
            let _ = writeln!(
                text,
                "    let {tag}_{line} = compute(input[{line}], \"{tag}\"); // 注释"
            );
            text
        })
    };
    std::fs::write(root.join("changed"), text("old", 25_000)).expect("write");
    git(root, &["add", "-A"], String::new());
    git(
        root,
        &[
            "-c",
            "user.name=bench",
            "-c",
            "user.email=b@x",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "-qm",
            "one",
        ],
        String::new(),
    );
    std::fs::write(root.join("changed"), text("new", 25_000)).expect("write");
    std::fs::write(root.join("untracked"), text("new", 50_000)).expect("write");

    let mut group = c.benchmark_group("diff_50000_lines");
    group
        .sample_size(20)
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(3));
    for path in ["changed", "untracked"] {
        let load = || {
            repo.file_diff(&DiffSource::Unstaged, path, DiffOptions::default())
                .expect("diff loads")
        };
        assert_eq!(load().hunks[0].lines.len(), 50_000);
        group.bench_function(path, |b| b.iter(load));
    }
    group.bench_function("status", |b| b.iter(|| repo.status().expect("status loads")));
    group.finish();
}

criterion_group!(benches, history, diff);
criterion_main!(benches);
