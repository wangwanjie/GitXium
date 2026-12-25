//! Reports about crashes, kept on this computer only. A report tells where in the program something went wrong;
//! texts that may come from files, logins and the name of the user are left out.

use std::{
    backtrace::Backtrace,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::SystemTime,
};

use gitxium_core::error::redact;

const FOLDER: &str = "crashes";
const KEPT: usize = 20;
/// Something that goes wrong in a loop must not fill the disk.
const MAX_PER_RUN: usize = 5;
const MAX_MESSAGE: usize = 300;
const QUOTES: &[char] = &['`', '"', '“', '”', '«', '»'];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Begins with the time, so names sort by age.
    pub name: String,
    pub path: PathBuf,
}

/// Writes a report for every panic from now on. The usual message on the error stream stays.
pub fn install(config: &Path) {
    let folder = config.join(FOLDER);
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        static WRITTEN: AtomicUsize = AtomicUsize::new(0);
        if WRITTEN.fetch_add(1, Ordering::Relaxed) < MAX_PER_RUN {
            let message = info
                .payload_as_str()
                .map_or_else(|| "unknown".to_owned(), str::to_owned);
            let place = info.location().map(ToString::to_string).unwrap_or_default();
            let thread = std::thread::current().name().unwrap_or("unnamed").to_owned();
            let trace = Backtrace::force_capture().to_string();
            // Nothing can be done about a report that cannot be written
            let _ = write(&folder, &compose(&message, &place, &thread, &trace));
        }
        usual(info);
    }));
}

fn compose(message: &str, place: &str, thread: &str, trace: &str) -> String {
    let text = format!(
        "GitXium {}\nSystem: {} {}\nThread: {thread}\nPlace: {place}\nMessage: {}\n\n{trace}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        clean(message),
    );
    without_home(&text)
}

/// Panics quote what they stumbled over: a slice of a file, a path, the text of an error. Only the words of the
/// program itself are kept.
fn clean(message: &str) -> String {
    // The value behind these comes from anywhere
    for prefix in [
        "called `Result::unwrap()` on an `Err` value",
        "called `Result::expect()` on an `Err` value",
        "assertion `left == right` failed",
        "assertion `left != right` failed",
        "assertion failed",
    ] {
        if message.starts_with(prefix) {
            return prefix.to_owned();
        }
    }
    let line = message.lines().next().unwrap_or_default();
    let mut out = String::new();
    if let Some((at, open)) = line.char_indices().find(|(_, c)| QUOTES.contains(c)) {
        let start = at + open.len_utf8();
        out.push_str(&line[..start]);
        let close = match open {
            '“' => '”',
            '«' => '»',
            same => same,
        };
        // What is quoted may hold the same mark, so only the last one is sure to be the end of it
        if let Some(end) = line[start..].rfind(close) {
            out.push('…');
            out.push(close);
            let rest = &line[start + end + close.len_utf8()..];
            // Another mark leaves open what belongs to whom
            if !rest.contains(QUOTES) {
                out.push_str(rest);
            }
        }
    } else {
        out.push_str(line);
    }
    let out: String = out.chars().take(MAX_MESSAGE).collect();
    // An error after a colon was formatted by whoever called `expect`
    let own = out.split_once(": ").map_or(out.as_str(), |(own, _)| own);
    redact(own)
}

fn without_home(text: &str) -> String {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"));
    match home {
        Ok(home) if home.len() > 1 => text.replace(&home, "~"),
        _ => text.to_owned(),
    }
}

fn write(folder: &Path, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    // Local time would need the time zone database, which is too much to ask in the middle of a crash
    // Several can fall into one millisecond, and none of them may replace another
    let names = (now.as_millis()..).map(|time| format!("{time:013}-{}.txt", std::process::id()));
    let path = names
        .map(|name| folder.join(name))
        .find(|path| !path.exists())
        .ok_or(std::io::ErrorKind::AlreadyExists)?;
    std::fs::write(&path, text)?;
    let all = list_in(folder);
    for old in all.iter().skip(KEPT) {
        let _ = std::fs::remove_file(&old.path);
    }
    Ok(path)
}

fn list_in(folder: &Path) -> Vec<Report> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut reports: Vec<Report> = entries
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_stem()?.to_str()?.to_owned();
            let is_report = path.extension().is_some_and(|ending| ending == "txt");
            is_report.then_some(Report { name, path })
        })
        .collect();
    reports.sort_by(|a, b| b.name.cmp(&a.name));
    reports
}

/// Latest first.
pub fn list(config: &Path) -> Vec<Report> {
    list_in(&config.join(FOLDER))
}

impl Report {
    /// Seconds since 1970.
    pub fn time(&self) -> i64 {
        let millis = self
            .name
            .split('-')
            .next()
            .and_then(|time| time.parse::<i64>().ok());
        millis.unwrap_or(0) / 1000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_keep_the_words_of_the_program_only() {
        for (message, kept) in [
            ("index out of bounds", "index out of bounds"),
            (
                "byte index 5 is not a char boundary; it is inside '中' (bytes 4..7) of `password = 中文`",
                "byte index 5 is not a char boundary; it is inside '中' (bytes 4..7) of `…`",
            ),
            (
                "called `Result::unwrap()` on an `Err` value: GitError { message: \"secret\" }",
                "called `Result::unwrap()` on an `Err` value",
            ),
            (
                "assertion `left == right` failed\n  left: \"secret\"",
                "assertion `left == right` failed",
            ),
            ("cannot read: secret text", "cannot read"),
            ("first\nsecret", "first"),
            ("unclosed `secret", "unclosed `"),
            ("inside `a`secret`b`secret` at 5", "inside `…` at 5"),
            ("no \"a\" secret \"b\"", "no \"…\""),
            ("in “a”secret” there", "in “…” there"),
            ("`a` is not \"b`secret\"", "`…`"),
            ("`a` is not \"secret", "`…`"),
        ] {
            assert_eq!(clean(message), kept);
        }
        assert!(!clean("push to https://me:token@host/x").contains("token"));
    }

    const CHILD: &str = "GITXIUM_TEST_CRASH_FOLDER";

    /// Runs in a process of its own, started by the test below: the hook counts for the whole process.
    #[test]
    fn crash_in_a_child_process() {
        let Some(folder) = std::env::var_os(CHILD) else {
            return;
        };
        install(Path::new(&folder));
        for _ in 0..8 {
            let work = std::thread::Builder::new().name("worker".into()).spawn(|| {
                let secret = "the content of a file";
                panic!("lost in \"{secret}\"");
            });
            let _ = work.unwrap().join();
        }
    }

    #[test]
    fn a_crash_leaves_a_report_without_what_it_was_about() {
        let folder = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash::tests::crash_in_a_child_process"])
            .env(CHILD, folder.path())
            .output()
            .unwrap()
            .status;
        assert!(status.success());
        let reports = list(folder.path());
        assert_eq!(reports.len(), MAX_PER_RUN);
        assert!(reports[0].time() > 1_700_000_000);
        let text = std::fs::read_to_string(&reports[0].path).unwrap();
        assert!(
            text.contains("Thread: worker") && text.contains("crash.rs"),
            "{text}"
        );
        assert!(!text.contains("the content of a file"));
        if let Ok(home) = std::env::var("HOME") {
            assert!(!text.contains(&home), "{text}");
        }
    }

    #[test]
    fn old_reports_make_room() {
        let folder = tempfile::tempdir().unwrap();
        for age in 0..KEPT + 3 {
            std::fs::write(folder.path().join(format!("{age:013}-1.txt")), "old").unwrap();
        }
        for _ in 0..5 {
            write(folder.path(), "new").unwrap();
        }
        assert_eq!(
            list_in(folder.path())
                .iter()
                .filter(|report| report.time() > 0)
                .count(),
            5
        );
        let newest = write(folder.path(), "new").unwrap();
        let left = list_in(folder.path());
        assert_eq!((left.len(), &left[0].path), (KEPT, &newest));
    }
}
