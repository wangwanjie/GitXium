//! Takes out of a text what could belong to the user. The words of Git and of GitXium stay, as they tell what went
//! wrong; names, paths, addresses and everything quoted go.

use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::LazyLock,
};

use gitxium_core::{ErrorCode, GitError};
use regex::{Captures, Regex};

/// More than this is no message any more.
const MAX_TEXT: usize = 64 * 1024;
const MAX_LINES: usize = 20;
/// Shorter names are ordinary words too often, and tell nothing.
const SHORTEST: usize = 3;

/// How lines by Git and SSH begin. Hooks and servers write whatever they like, often with the same output.
const OWN_LINES: [&str; 11] = [
    "fatal:",
    "error:",
    "warning:",
    "hint:",
    "CONFLICT ",
    "! [",
    "ssh:",
    "kex_exchange_identification:",
    "Host key verification failed",
    "Permission denied",
    "Automatic merge failed",
];

fn pattern(text: &str) -> Regex {
    // Each one is a constant below, and a test goes through all of them
    #[allow(clippy::expect_used)]
    Regex::new(text).expect("a valid pattern")
}

/// Applied in this order: what is found first is not looked at again by a more general one.
static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        // What a conflict is about, and where a push went. Servers may give reasons of their own
        (r"^(CONFLICT \([^)]*\)).*$", "$1"),
        (r"^(\s*! \[[^\]]*\]).*?(\((?:non-fast-forward|fetch first|stale info|already exists|needs force|would clobber existing tag|(?:pre-receive |protected branch )?hook declined)\))?$", "$1 <name> $2"),
        (r"(?i)\b([a-z][a-z0-9+.-]*)://[^\s'\x22<>]*", "<$1-address>"),
        (r"[^\s'\x22<>@]+@[^\s'\x22<>]+", "<address>"),
        // The title of a commit follows its number
        (r"(?i)\b(could not (?:apply|revert)) .*$", "$1 <name>"),
        // Quotes that Git puts around names. An apostrophe within a word is none
        (r"(^|[^\w])'[^'<>][^\n]*?'($|[^\w])", "$1'…'$2"),
        (r#""[^"\n]*""#, "\"…\""),
        (r"`[^`\n]*`", "`…`"),
        (r"[“«][^”»\n]*[”»]", "“…”"),
        // Names that follow these words without quotes
        (
            r"(?i)\b(conflict in|resolve host(?:name)?:?|connect to(?: host)?|host key for|on branch|current branch|upstream branch of|login for|user|as user|find remote ref|src refspec|invalid reference:|valid object name) +[^\s<'\x22:,]+",
            "$1 <name>",
        ),
        (r"[^\s'\x22<>]*[/\\][^\s'\x22<>]*", "<path>"),
    ]
    .into_iter()
    .map(|(text, with)| (pattern(text), with))
    .collect()
});

/// Files that Git names without quotes, spaces and all. A file called "secret notes" looks like a password with its
/// value, and what is left after that was masked is not recognized, so these go first.
static FILES: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        pattern(r"(?im)^(\s*error: patch failed:) .*$"),
        pattern(
            r"(?m)^(\s*error:) .+(: (?:patch does not apply|needs merge|needs update|already exists in (?:index|working directory)|does not exist in index|does not match index))$",
        ),
    ]
});

static DOTTED: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\w-]*(?:\.[\w-]+)+"));
static VERSION: LazyLock<Regex> = LazyLock::new(|| pattern(r"^v?\d+(\.\d+){1,2}$"));
static OBJECT: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b[0-9a-f]{7,64}\b"));
static LONG: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b[A-Za-z0-9_-]{28,}\b"));
static FOREIGN: LazyLock<Regex> = LazyLock::new(|| pattern(r"[^\x00-\x7F…“”]+"));
static WORD: LazyLock<Regex> = LazyLock::new(|| pattern(r"[^\s'\x22`()<>,;:]+"));

pub(super) struct Scrubber {
    /// Texts that may hold spaces, with what takes their place.
    /// The longest first, or a part of it would be left. Sorted at all times, as there may be very many.
    texts: BTreeMap<(Reverse<usize>, String), &'static str>,
    names: HashSet<String>,
}

impl Scrubber {
    pub fn new() -> Self {
        let mut this = Self {
            texts: BTreeMap::new(),
            names: HashSet::new(),
        };
        if let Some(home) = std::env::home_dir() {
            this.hide_path(&home);
            if let Some(name) = home.file_name() {
                this.hide_name(&name.to_string_lossy());
            }
        }
        for variable in ["USER", "USERNAME", "LOGNAME", "COMPUTERNAME", "HOSTNAME"] {
            this.hide_name(&std::env::var(variable).unwrap_or_default());
        }
        this
    }

    fn hide_text(&mut self, text: &str, with: &'static str) {
        if text.chars().count() >= SHORTEST {
            self.texts.insert((Reverse(text.len()), text.to_owned()), with);
        }
    }

    pub fn hide_path(&mut self, path: &Path) {
        let text = path.to_string_lossy();
        self.hide_text(&text, "<path>");
        if text.contains('\\') {
            self.hide_text(&text.replace('\\', "/"), "<path>");
        }
        // Messages by GitXium name a repository by its folder
        if let Some(name) = path.file_name() {
            self.hide_name(&name.to_string_lossy());
        }
    }

    pub fn hide_person(&mut self, name: &str) {
        self.hide_text(name.trim(), "<person>");
    }

    pub fn hide_name(&mut self, name: &str) {
        if name.contains(char::is_whitespace) {
            self.hide_text(name, "<name>");
        } else if name.chars().count() >= SHORTEST {
            self.names.insert(name.to_owned());
        }
    }

    fn without_known(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for ((_, known), with) in &self.texts {
            if text.contains(known.as_str()) {
                text = text.replace(known.as_str(), with);
            }
        }
        text
    }

    fn without_names<'a>(&self, text: &'a str) -> Cow<'a, str> {
        WORD.replace_all(text, |found: &Captures| {
            let word = &found[0];
            let name = word.trim_end_matches(['.', '!', '?']);
            if self.names.contains(name) {
                format!("<name>{}", &word[name.len()..])
            } else {
                word.to_owned()
            }
        })
    }

    fn line(&self, line: &str) -> String {
        // Names first: a branch may hold a slash, and a path may be one of a known file
        let mut line = self.without_names(&self.without_known(line)).into_owned();
        for (rule, with) in RULES.iter() {
            line = rule.replace_all(&line, *with).into_owned();
        }
        let line = DOTTED.replace_all(&line, |found: &Captures| {
            if VERSION.is_match(&found[0]) {
                found[0].to_owned()
            } else {
                "<name>".to_owned()
            }
        });
        let line = OBJECT.replace_all(&line, "<id>");
        let line = LONG.replace_all(&line, "<id>");
        // Git speaks English here, so this is a name or a part of one
        FOREIGN.replace_all(&line, "<text>").trim_end().to_owned()
    }

    /// The lines of a message that Git or GitXium wrote, without names.
    fn message(&self, error: &GitError) -> Vec<String> {
        let text = cut(&error.message);
        let text = FILES[0].replace_all(text, "$1 <name>");
        let text = FILES[1].replace_all(&text, "$1 <name>$2");
        // Tokens have to go before anything that looks at single words
        let text = gitxium_core::ai::sanitize(&text, MAX_TEXT);
        let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
        let is_own = |line: &&&str| OWN_LINES.iter().any(|start| line.trim_start().starts_with(start));
        let mut kept: Vec<&str> = lines.iter().filter(is_own).copied().collect();
        // GitXium's own messages are one line without such a beginning. What a hook wrote may be anything
        if kept.is_empty() && lines.len() == 1 && error.code != ErrorCode::HookFailed {
            kept = lines.clone();
        }
        kept.truncate(MAX_LINES);
        let mut out: Vec<String> = kept.iter().map(|line| self.line(line)).collect();
        if out.len() < lines.len() {
            out.push(format!("({} more lines left out)", lines.len() - out.len()));
        }
        out
    }

    pub fn error(&self, error: &GitError) -> String {
        let code = serde_json::to_value(error.code).unwrap_or_default();
        let mut out = format!("code: {}", code.as_str().unwrap_or("unknown"));
        if let Some(cause) = gitxium_core::diagnose::diagnose(error) {
            out.push_str(&format!("\ncause: {}", cause.id()));
        }
        if let Some(command) = error.command.as_deref().and_then(subcommand) {
            out.push_str(&format!("\ngit: {command}"));
        }
        for line in self.message(error) {
            out.push_str("\n  ");
            out.push_str(&line);
        }
        out
    }

    /// A crash report, which was written without personal parts already. Only known names are looked for, as the rest
    /// are places in the program.
    pub fn report(&self, text: &str) -> String {
        let text = self.without_known(cut(text));
        let lines = text.lines().map(|line| {
            let line = RULES[2].0.replace_all(line, RULES[2].1);
            RULES[3].0.replace_all(&line, RULES[3].1).into_owned()
        });
        lines.collect::<Vec<_>>().join("\n")
    }
}

fn cut(text: &str) -> &str {
    &text[..text.floor_char_boundary(MAX_TEXT)]
}

/// Whether a text is a name that the program gave, such as `branch.delete`.
pub(super) fn is_identifier(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || matches!(byte, b'.' | b'_'))
}

/// What Git was asked to do. Everything after it may hold names and messages.
fn subcommand(command: &str) -> Option<&str> {
    let mut words = command.split_whitespace();
    let first = words.next()?;
    let name = if first == "git" { words.next()? } else { first };
    let is_plain = name.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'-');
    (is_plain && !name.starts_with('-')).then_some(name)
}

/// How a remote is reached, without where it is.
pub(super) fn transport(address: &str) -> &'static str {
    let scheme = address.split_once("://").map(|(scheme, _)| scheme);
    match scheme.map(str::to_ascii_lowercase).as_deref() {
        Some("https") => "https",
        Some("http") => "http",
        Some("ssh" | "git+ssh" | "ssh+git") => "ssh",
        Some("git") => "git",
        Some("file") => "file",
        Some(_) => "other",
        // `host:path`, unless it is a drive
        None => match address.split_once(':') {
            Some((host, _)) if host.len() > 1 && !host.contains(['/', '\\']) => "ssh",
            _ => "file",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrubber() -> Scrubber {
        let mut scrubber = Scrubber::new();
        scrubber.hide_path(Path::new("/work/secret place/secret-project"));
        scrubber.hide_person("Secret Person");
        scrubber.hide_name("secret-branch");
        scrubber.hide_name("feature/secret");
        scrubber
    }

    fn message(text: &str) -> String {
        let error = GitError::new(ErrorCode::CommandFailed, text);
        scrubber().message(&error).join("\n")
    }

    #[test]
    fn what_git_says_stays_and_what_it_says_it_about_goes() {
        for (text, kept) in [
            (
                "fatal: unable to access 'https://me:pass@secret.example.com/secret.git/': Could not resolve host: secret.example.com",
                "fatal: unable to access '<https-address>': Could not resolve host: <name>",
            ),
            (
                "fatal: pathspec 'it's secret.txt' did not match any files",
                "fatal: pathspec '…' did not match any files",
            ),
            (
                "fatal: The current branch secret-branch has no upstream branch.",
                "fatal: The current branch <name> has no upstream branch.",
            ),
            (
                "CONFLICT (content): Merge conflict in secret notes",
                "CONFLICT (content)",
            ),
            (
                " ! [rejected]        secret -> secret (non-fast-forward)",
                " ! [rejected] <name> (non-fast-forward)",
            ),
            (
                "ssh: connect to host intranet port 22: Connection refused",
                "ssh: connect to host <name> port 22: Connection refused",
            ),
            (
                "error: Could not read 1234567890123456789012345678901234567890",
                "error: Could not read <id>",
            ),
            ("error: src/secret.rs: needs merge", "error: <name>: needs merge"),
            ("error: secret.rs: needs merge", "error: <name>: needs merge"),
            (
                "fatal: cannot open /work/secret place/secret-project/.git",
                "fatal: cannot open <path><path>",
            ),
            (
                "fatal: no email was given for Secret Person <secret@example.com>",
                "fatal: no email was given for <person> <<address>>",
            ),
            // Names and titles that Git writes without quotes
            (
                "error: could not apply 1234567... Secret plan for launch",
                "error: could not apply <name>",
            ),
            (
                "error: could not revert 1234567... # Secret plan",
                "error: could not revert <name>",
            ),
            (
                "fatal: couldn't find remote ref secretbranch",
                "fatal: couldn't find remote ref <name>",
            ),
            (
                "error: src refspec secretbranch does not match any",
                "error: src refspec <name> does not match any",
            ),
            (
                "fatal: invalid reference: secretbranch",
                "fatal: invalid reference: <name>",
            ),
            (
                "fatal: Not a valid object name secretbranch",
                "fatal: Not a valid object name <name>",
            ),
            (
                "error: patch failed: Secret notes:12",
                "error: patch failed: <name>",
            ),
            (
                "error: Secret notes: patch does not apply",
                "error: <name>: patch does not apply",
            ),
            (
                "error: Secret notes: already exists in index",
                "error: <name>: already exists in index",
            ),
            ("git 2.39 or newer is needed", "git 2.39 or newer is needed"),
            ("there is no 秘密 here", "there is no <text> here"),
            ("could not connect to 10.1.2.3", "could not connect to <name>"),
        ] {
            let found = message(text);
            assert_eq!(found, kept, "{text}");
            assert!(!found.to_lowercase().contains("secret"), "{found}");
        }
    }

    #[test]
    fn output_of_hooks_and_servers_and_lists_of_files_stay_here() {
        let text = "remote: secret policy\nerror: Your local changes would be overwritten by merge:\n\tsecret.txt\nAborting";
        assert_eq!(
            message(text),
            "error: Your local changes would be overwritten by merge:\n(3 more lines left out)"
        );
        let hook = GitError::new(ErrorCode::HookFailed, "secret rule broken");
        assert_eq!(scrubber().message(&hook), ["(1 more lines left out)"]);
    }

    #[test]
    fn tokens_go_wherever_they_are() {
        let token = format!("ghp_{}", "a1B2".repeat(9));
        for text in [
            format!("fatal: refused {token}"),
            format!("error: password=hunter2hunter2 {token}"),
        ] {
            let found = message(&text);
            assert!(!found.contains("a1B2") && !found.contains("hunter2"), "{found}");
        }
    }

    #[test]
    fn an_error_names_its_code_and_command_only() {
        let mut error = GitError::from_output(
            "push origin secret",
            "fatal: Authentication failed for 'https://secret/'",
        );
        error.command = Some("git push --force origin secret".into());
        let text = scrubber().error(&error);
        assert!(text.starts_with("code: auth_failed\n"), "{text}");
        assert!(text.contains("\ngit: push\n"), "{text}");
        assert!(!text.contains("secret"), "{text}");
        assert_eq!(subcommand("-c user.name=secret commit"), None);
        assert_eq!(subcommand("commit -m secret"), Some("commit"));
    }

    #[test]
    fn a_crash_report_keeps_the_places_in_the_program() {
        let text = "Place: crates/gitxium-app/src/main.rs:12:3\n at /work/secret place/secret-project/x.rs\n mail a@secret.com";
        assert_eq!(
            scrubber().report(text),
            "Place: crates/gitxium-app/src/main.rs:12:3\n at <path>/x.rs\n mail <address>"
        );
    }

    #[test]
    fn remotes_tell_how_they_are_reached() {
        for (address, kind) in [
            ("https://secret.com/a", "https"),
            ("SSH://git@secret.com/a", "ssh"),
            ("git@secret.com:a/b", "ssh"),
            ("/home/secret", "file"),
            (r"C:\secret", "file"),
            ("codecommit://secret", "other"),
        ] {
            assert_eq!(transport(address), kind, "{address}");
        }
    }

    #[test]
    fn identifiers_are_recognized() {
        assert!(is_identifier("branch.delete") && is_identifier("stash"));
        assert!(!is_identifier("") && !is_identifier("My Action") && !is_identifier("a/b"));
    }
}
