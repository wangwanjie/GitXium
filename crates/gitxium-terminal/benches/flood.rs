//! What a flood of output costs whoever paints: how long a frame takes while a program writes as fast as it can, how
//! long the output takes, and how much memory remains. Takes about ten seconds.
//!
//! `cargo bench -p gitxium-terminal --bench flood`

#[cfg(unix)]
fn main() {
    unix::main();
}

#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
mod unix {
    use std::{
        io::Write as _,
        process::Command,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use gitxium_terminal::{Event, Options, Session, Size, Step};

    const FRAME: Duration = Duration::from_micros(8333);
    const MEGABYTE: usize = 1 << 20;
    const SIZE: Size = Size {
        columns: 200,
        rows: 60,
        cell: (8, 16),
    };

    /// Memory of this process in megabytes.
    fn memory() -> usize {
        let id = std::process::id().to_string();
        let output = Command::new("ps").args(["-o", "rss=", "-p", &id]).output();
        let text = output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
        text.unwrap_or_default().trim().parse::<usize>().unwrap_or(0) / 1024
    }

    struct Run {
        session: Session,
        ended: Arc<AtomicBool>,
        news: Arc<AtomicUsize>,
    }

    fn start(folder: &std::path::Path, script: &str, history: usize) -> Run {
        let mut options = Options::new(folder);
        options.size = SIZE;
        options.preferences.history = history;
        options.program = Some(("/bin/sh".into(), vec!["-c".into(), script.into()]));
        let (ended, news) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let (end, count) = (ended.clone(), news.clone());
        let session = Session::open(options, move |event| {
            count.fetch_add(1, Ordering::Relaxed);
            if matches!(event, Event::Exited(_)) {
                end.store(true, Ordering::Release);
            }
        });
        Run {
            session: session.expect("the shell starts"),
            ended,
            news,
        }
    }

    /// Takes frames like a screen with 120 Hz until the program or the time ends.
    fn watch(run: &Run, limit: Duration) -> (Vec<Duration>, Duration) {
        let start = Instant::now();
        let mut frames = Vec::new();
        while !run.ended.load(Ordering::Acquire) && start.elapsed() < limit {
            let before = Instant::now();
            std::hint::black_box(run.session.frame_now());
            let took = before.elapsed();
            frames.push(took);
            std::thread::sleep(FRAME.saturating_sub(took));
        }
        (frames, start.elapsed())
    }

    fn report(name: &str, mut frames: Vec<Duration>, took: Duration, run: &Run) {
        frames.sort();
        let at = |part: usize| frames[(frames.len() - 1) * part / 100].as_secs_f64() * 1000.;
        println!(
            "{name:<34} {:>6.2} s  frame: median {:.2} ms, 99% {:.2} ms, worst {:.2} ms  {} frames, {} events, {} MB",
            took.as_secs_f64(),
            at(50),
            at(99),
            at(100),
            frames.len(),
            run.news.load(Ordering::Relaxed),
            memory()
        );
    }

    pub fn main() {
        let folder = tempfile::tempdir().expect("a folder");
        let write = |name: &str, line: &str| {
            let file = std::fs::File::create(folder.path().join(name)).expect("a file");
            let mut file = std::io::BufWriter::new(file);
            for _ in 0..100 * MEGABYTE / line.len() {
                file.write_all(line.as_bytes()).expect("space on the disk");
            }
        };
        write(
            "plain",
            "The quick brown fox jumps over the lazy dog, again and again and again.\n",
        );
        write(
            "colors",
            "\x1b[32m+ added\x1b[0m \x1b[1;34mname\x1b[0m = \x1b[38;5;208mvalue\x1b[0m 中文\n",
        );
        println!("{} MB before", memory());
        for (name, script, history) in [
            ("100 MB plain, 10,000 lines", "cat plain", 10_000),
            ("100 MB colored, 10,000 lines", "cat colors", 10_000),
            ("yes for 2 s, 10,000 lines", "yes", 10_000),
            ("100 MB plain, 100,000 lines", "cat plain", 100_000),
        ] {
            let limit = Duration::from_secs(if script == "yes" { 2 } else { 60 });
            let run = start(folder.path(), script, history);
            let (frames, took) = watch(&run, limit);
            report(name, frames, took, &run);
            if history == 100_000 {
                long(&run);
            }
            run.session.end();
            run.session.wait_gone(Duration::from_secs(5));
        }
    }

    /// What runs outside the thread that paints.
    fn long(run: &Run) {
        let background = run.session.background();
        let time = |name: &str, work: &dyn Fn()| {
            let start = Instant::now();
            work();
            println!("  {name:<32} {:>6.0} ms", start.elapsed().as_secs_f64() * 1000.);
        };
        time("search without a match", &|| {
            background.find("not to be found", Step::Stay);
        });
        time("fit to another width", &|| {
            let other = Size { columns: 120, ..SIZE };
            if run.session.resize(other) {
                background.fit();
            }
        });
        run.session.select_all();
        time("copy everything", &|| {
            background.selected_text();
        });
    }
}
