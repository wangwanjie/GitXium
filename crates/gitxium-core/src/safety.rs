//! Pre-commit checks: secrets, large files and build output committed by mistake.

use std::{collections::HashSet, sync::OnceLock};

use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};

use crate::{error::Result, index::LITERAL, journal::Raw, repo::Repository};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    Secret,
    LargeFile,
    /// Content that usually should not be committed, such as `node_modules`, `target` or `.env`.
    Unwanted,
    ConflictMarker,
    /// Blanks at the end of a line and the like, by Git's own rules.
    Whitespace,
    /// A new note about work that is left to do.
    Todo,
}

/// Which checks run besides the ones for secrets and unwanted files, which always do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckOptions {
    pub conflict_markers: bool,
    pub large_files: bool,
    pub whitespace: bool,
    pub todos: bool,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            conflict_markers: true,
            large_files: true,
            whitespace: false,
            todos: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub kind: FindingKind,
    pub path: String,
    pub line: Option<u32>,
    /// Rule identifier, such as `aws_access_key`.
    pub rule: String,
    /// Masked excerpt; never contains a complete secret.
    pub excerpt: String,
}

/// GitHub warns at 50 MB and rejects at 100 MB; anything above this is already worth a second look.
const LARGE_FILE: u64 = 5 << 20;
/// Characters of a line shown with a finding.
const SHOWN: usize = 120;

struct Rule {
    name: &'static str,
    /// The first capture group is the secret itself; without one the whole match is.
    pattern: &'static str,
    /// Minimum Shannon entropy in bits per character. Random keys are high; words and placeholders are low.
    entropy: f64,
}

/// Specific rules come first: a match hides later rules on the same text.
const RULES: &[Rule] = &[
    Rule {
        name: "anthropic_api_key",
        pattern: r"\b(sk-ant-[a-z0-9]+-[A-Za-z0-9_-]{20,})",
        entropy: 3.5,
    },
    Rule {
        name: "openai_api_key",
        pattern: r"\b(sk-(?:proj|svcacct|admin|None)-[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9]{48}|sk-[A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20})",
        entropy: 3.5,
    },
    Rule {
        name: "aws_access_key",
        pattern: r"\b((?:AKIA|ASIA)[0-9A-Z]{16})\b",
        entropy: 2.8,
    },
    Rule {
        name: "aws_secret_key",
        pattern: r#"(?i:aws)[\w.\s-]{0,20}(?i:secret|key)[\w.\s-]{0,20}["']?\s*(?::|=>|=)\s*["']?([A-Za-z0-9/+]{40})(?:[^A-Za-z0-9/+=]|$)"#,
        entropy: 4.0,
    },
    Rule {
        name: "github_token",
        pattern: r"\b(gh[pousr]_[A-Za-z0-9]{36,255}|github_pat_[A-Za-z0-9_]{60,})",
        entropy: 3.3,
    },
    Rule {
        name: "gitlab_token",
        pattern: r"\b(glpat-[A-Za-z0-9_-]{20,})",
        entropy: 3.3,
    },
    Rule {
        name: "slack_token",
        pattern: r"\b(xox[abeoprs]-[A-Za-z0-9-]{20,}|xapp-\d-[A-Za-z0-9-]{20,})",
        entropy: 3.0,
    },
    Rule {
        name: "slack_webhook",
        pattern: r"https://hooks\.slack\.com/services/(T[A-Za-z0-9_]+/B[A-Za-z0-9_]+/[A-Za-z0-9_]{16,})",
        entropy: 3.3,
    },
    Rule {
        name: "google_api_key",
        pattern: r"\b(AIza[0-9A-Za-z_-]{35})",
        entropy: 3.5,
    },
    Rule {
        name: "google_oauth_secret",
        pattern: r"\b(GOCSPX-[0-9A-Za-z_-]{28})",
        entropy: 3.5,
    },
    Rule {
        name: "stripe_secret_key",
        pattern: r"\b([sr]k_live_[0-9A-Za-z]{20,})",
        entropy: 3.3,
    },
    Rule {
        name: "jwt",
        pattern: r"\b(eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{20,})",
        entropy: 4.0,
    },
    Rule {
        name: "connection_string",
        pattern: r#"\b[a-zA-Z][a-zA-Z0-9+.-]*://[^\s:/@"'`<>]*:([^\s/@"'`<>]{4,})@[^\s/"'`]+"#,
        entropy: 1.5,
    },
    Rule {
        name: "generic_secret",
        pattern: r#"(?i:api[_-]?key|secret|token|passw(?:or)?d|private[_-]?key|access[_-]?key)["']?\s*(?::|=>|=)\s*["']([A-Za-z0-9+/=_-]{20,})["']"#,
        entropy: 4.0,
    },
];

const PRIVATE_KEY: &str = r"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----";

/// Fragments that mark documentation and templates rather than real values.
const PLACEHOLDERS: &[&str] = &[
    "example",
    "placeholder",
    "changeme",
    "change_me",
    "change-me",
    "redacted",
    "xxxx",
    "your_",
    "your-",
    "yourtoken",
    "yourkey",
    "dummy",
    "fake",
    "sample",
    "insert",
    "****",
    "....",
    "${",
    "{{",
    "$(",
    "%(",
    "123456789",
    "abcdefgh",
];

/// Passwords that only protect throwaway databases and tutorials.
const COMMON_PASSWORDS: &[&str] = &[
    "password", "passwd", "pass", "postgres", "root", "admin", "secret", "mysql", "test", "guest", "user",
    "pwd", "redis", "mongo",
];

struct Matchers {
    set: RegexSet,
    rules: Vec<Regex>,
    private_key: Regex,
}

fn matchers() -> Option<&'static Matchers> {
    static MATCHERS: OnceLock<Option<Matchers>> = OnceLock::new();
    MATCHERS
        .get_or_init(|| {
            Some(Matchers {
                set: RegexSet::new(RULES.iter().map(|rule| rule.pattern)).ok()?,
                rules: RULES
                    .iter()
                    .map(|rule| Regex::new(rule.pattern).ok())
                    .collect::<Option<_>>()?,
                private_key: Regex::new(PRIVATE_KEY).ok()?,
            })
        })
        .as_ref()
}

/// Shannon entropy in bits per character.
fn entropy(text: &str) -> f64 {
    let mut counts = std::collections::HashMap::new();
    let mut total = 0.0;
    for character in text.chars() {
        *counts.entry(character).or_insert(0.0) += 1.0;
        total += 1.0;
    }
    counts
        .values()
        .map(|count: &f64| {
            let share = count / total;
            -share * share.log2()
        })
        .sum()
}

fn is_placeholder(rule: &str, secret: &str, whole: &str) -> bool {
    let lower = secret.to_lowercase();
    if PLACEHOLDERS.iter().any(|word| lower.contains(word)) {
        return true;
    }
    if rule == "connection_string" {
        let user = whole
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once(':'))
            .map_or("", |(user, _)| user);
        // `$PASSWORD`, `%s` and `{password}` are filled in at run time
        return lower == user.to_lowercase()
            || COMMON_PASSWORDS.contains(&lower.as_str())
            || secret.starts_with(['$', '%', '{', '[', '*'])
            || secret.starts_with("process.env");
    }
    if rule == "generic_secret" {
        // Identifiers such as `authentication_token_name` have no digits
        return !secret.bytes().any(|byte| byte.is_ascii_digit())
            || !secret.bytes().any(|byte| byte.is_ascii_alphabetic());
    }
    false
}

/// Keeps just enough to recognize the key: at most four characters and a fifth of its length.
fn mask(secret: &str) -> String {
    let length = secret.chars().count();
    let shown: String = secret.chars().take((length / 5).min(4)).collect();
    format!("{shown}**** ({length} characters)")
}

/// Secrets in one line as `(rule, masked excerpt)`.
fn scan_line(line: &str) -> Vec<(&'static str, String)> {
    let Some(matchers) = matchers() else {
        return vec![];
    };
    let mut found = vec![];
    let mut taken: Vec<std::ops::Range<usize>> = vec![];
    for index in matchers.set.matches(line) {
        let rule = &RULES[index];
        for captures in matchers.rules[index].captures_iter(line) {
            let (Some(whole), Some(secret)) = (captures.get(0), captures.get(1).or(captures.get(0))) else {
                continue;
            };
            let range = secret.range();
            let overlaps = taken
                .iter()
                .any(|other| other.start < range.end && range.start < other.end);
            if overlaps
                || entropy(secret.as_str()) < rule.entropy
                || is_placeholder(rule.name, secret.as_str(), whole.as_str())
            {
                continue;
            }
            // Passwords are short, so not even their first characters are shown
            let excerpt = if rule.name == "connection_string" {
                let scheme = whole.as_str().split_once("://").map_or("", |(scheme, _)| scheme);
                format!("{scheme}://****:****@")
            } else {
                mask(secret.as_str())
            };
            taken.push(range);
            found.push((rule.name, excerpt));
        }
    }
    found
}

/// The rule matching a path that rarely belongs in a repository, with the part to report.
fn unwanted(path: &str) -> Option<(&'static str, String)> {
    let parts: Vec<&str> = path.split('/').collect();
    let (name, folders) = parts.split_last()?;
    for (depth, folder) in folders.iter().enumerate() {
        let next = parts.get(depth + 1).copied().unwrap_or_default();
        let rule = match *folder {
            "node_modules" | "bower_components" => "dependencies",
            ".venv" | "venv" | "__pycache__" | ".gradle" | "DerivedData" | ".next" | ".nuxt" | ".turbo" => {
                "build_output"
            }
            // `target` is also an ordinary folder name; Cargo and Maven give it away by what is inside
            "target"
                if matches!(
                    next,
                    "debug" | "release" | "doc" | "classes" | "CACHEDIR.TAG" | ".rustc_info.json"
                ) =>
            {
                "build_output"
            }
            _ => continue,
        };
        return Some((rule, format!("{}/", parts[..=depth].join("/"))));
    }
    let template = [".example", ".sample", ".template", ".dist", ".defaults"]
        .iter()
        .any(|suffix| name.ends_with(suffix));
    let rule = if (*name == ".env" || name.starts_with(".env.")) && !template {
        "env_file"
    } else if matches!(*name, "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519")
        || [".p12", ".pfx", ".jks", ".keystore"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
    {
        "key_file"
    } else if matches!(*name, ".DS_Store" | "Thumbs.db" | "desktop.ini") {
        "system_file"
    } else if name.ends_with(".pyc") || name.ends_with(".class") {
        "build_output"
    } else {
        return None;
    };
    Some((rule, path.to_owned()))
}

/// What is worth a second look about a listed file, judged by name and size alone; the check before a commit also reads
/// the content.
pub fn file_note(root: &std::path::Path, path: &str) -> Option<FindingKind> {
    if unwanted(path).is_some() {
        return Some(FindingKind::Unwanted);
    }
    let file = std::fs::symlink_metadata(root.join(path)).ok()?;
    (file.is_file() && file.len() > LARGE_FILE).then_some(FindingKind::LargeFile)
}

/// A file with staged changes.
struct Staged {
    path: String,
    oid: String,
    added: bool,
}

/// Reads the added lines of a patch.
struct Scanner<'a> {
    files: &'a [Staged],
    options: CheckOptions,
    findings: Vec<Finding>,
    /// Index of the current file plus one; 0 before the first header.
    file: usize,
    line: u32,
    in_hunk: bool,
    /// Line of a private key header that still needs key material below it.
    key_header: Option<u32>,
}

impl Scanner<'_> {
    fn report(&mut self, kind: FindingKind, line: u32, rule: &str, excerpt: String) {
        let Some(file) = self.file.checked_sub(1).and_then(|index| self.files.get(index)) else {
            return;
        };
        self.findings.push(Finding {
            kind,
            path: file.path.clone(),
            line: Some(line),
            rule: rule.to_owned(),
            excerpt,
        });
    }

    fn feed(&mut self, line: &[u8]) {
        if line.starts_with(b"diff --git ") {
            // Hunk lines always start with a marker, so this can only be a header
            self.file += 1;
            self.in_hunk = false;
            self.key_header = None;
        } else if line.starts_with(b"@@ ") {
            self.in_hunk = true;
            self.key_header = None;
            // `@@ -a,b +c,d @@`
            self.line = String::from_utf8_lossy(line)
                .split(' ')
                .nth(2)
                .and_then(|range| range.trim_start_matches('+').split(',').next()?.parse().ok())
                .unwrap_or(1);
        } else if self.in_hunk && line.first() == Some(&b'+') {
            let text = String::from_utf8_lossy(&line[1..]);
            self.added(text.trim_end());
            self.line += 1;
        }
    }

    fn added(&mut self, text: &str) {
        let is_key = |text: &str| {
            let run = text
                .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
                .bytes()
                .take_while(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(byte))
                .count();
            run >= 24
        };
        if let Some(header) = self.key_header.take() {
            let trimmed = text.trim();
            if is_key(trimmed) {
                self.report(
                    FindingKind::Secret,
                    header,
                    "private_key",
                    "-----BEGIN PRIVATE KEY----- ****".into(),
                );
            } else if trimmed.is_empty() || trimmed.contains(": ") {
                // Headers such as `Proc-Type: 4,ENCRYPTED` come before the key itself
                self.key_header = Some(header);
            }
        }
        if let Some(found) = matchers().and_then(|matchers| matchers.private_key.find(text)) {
            // Code that merely mentions the header has no key material after it
            let rest = text[found.end()..].replace("\\n", "").replace("\\r", "");
            if is_key(&rest) {
                self.report(
                    FindingKind::Secret,
                    self.line,
                    "private_key",
                    "-----BEGIN PRIVATE KEY----- ****".into(),
                );
            } else if rest.trim().is_empty() {
                self.key_header = Some(self.line);
            }
        }
        let secrets = scan_line(text);
        if self.options.todos
            && let Some(word) = todo(text)
        {
            // The line must not give away what the other check hides
            let excerpt = if secrets.is_empty() {
                text.trim().chars().take(SHOWN).collect()
            } else {
                word.to_owned()
            };
            self.report(FindingKind::Todo, self.line, "todo", excerpt);
        }
        for (rule, excerpt) in secrets {
            self.report(FindingKind::Secret, self.line, rule, excerpt);
        }
        // `=======` alone also underlines headings, so only the outer markers count
        if self.options.conflict_markers && (text.starts_with("<<<<<<< ") || text.starts_with(">>>>>>> ")) {
            self.report(
                FindingKind::ConflictMarker,
                self.line,
                "conflict_marker",
                text[..7].to_owned(),
            );
        }
    }
}

/// The word that marks work left to do. Capitals only, because "todo" is also an ordinary name.
fn todo(line: &str) -> Option<&'static str> {
    let is_word = |character: Option<char>| character.is_some_and(|c| c.is_alphanumeric() || c == '_');
    ["TODO", "FIXME", "XXX", "HACK"].into_iter().find(|word| {
        line.match_indices(word).any(|(at, _)| {
            !is_word(line[..at].chars().next_back()) && !is_word(line[at + word.len()..].chars().next())
        })
    })
}

impl Repository {
    /// Checks only content added in the index.
    pub fn check_staged(&self) -> Result<Vec<Finding>> {
        self.check_staged_with(CheckOptions::default())
    }

    /// Blanks where they do not belong, by the rules of `core.whitespace` and the attributes. One finding per file.
    fn whitespace_errors(&self) -> Result<Vec<Finding>> {
        let mut findings: Vec<Finding> = vec![];
        let mut counts: Vec<usize> = vec![];
        let output = self
            .git()
            .args(["diff", "--cached", "--check", "--no-ext-diff", "--no-textconv"])
            .arg("--ignore-submodules=all")
            .output()?;
        // 2 stands for errors that were found
        if !matches!(output.code, 0 | 2) {
            return Err(crate::error::GitError::from_output(
                "git diff --check",
                &String::from_utf8_lossy(&output.stderr),
            ));
        }
        // `path:line: what is wrong.`, followed by the line itself with a plus sign
        for line in output.text().lines().filter(|line| !line.starts_with('+')) {
            let Some((place, problem)) = line.rsplit_once(": ") else {
                continue;
            };
            let Some((path, number)) = place.rsplit_once(':') else {
                continue;
            };
            let (Ok(number), false) = (number.parse::<u32>(), problem.contains("conflict marker")) else {
                continue;
            };
            match findings.iter().position(|finding| finding.path == path) {
                Some(ix) => counts[ix] += 1,
                None => {
                    counts.push(1);
                    findings.push(Finding {
                        kind: FindingKind::Whitespace,
                        path: path.to_owned(),
                        line: Some(number),
                        rule: "whitespace".into(),
                        excerpt: problem.trim_end_matches('.').to_owned(),
                    });
                }
            }
        }
        for (finding, count) in findings.iter_mut().zip(counts) {
            if count > 1 {
                finding.excerpt.push_str(&format!(" (×{count})"));
            }
        }
        Ok(findings)
    }

    pub fn check_staged_with(&self, options: CheckOptions) -> Result<Vec<Finding>> {
        // Added and modified files only; the patch below then lists the same files in the same order
        let diff = || {
            self.git().args(["diff", "--cached", "--no-renames"]).args([
                "--no-ext-diff",
                "--no-textconv",
                "--diff-filter=AM",
                "--ignore-submodules=all",
            ])
        };
        let output = diff().args(["--raw", "--no-abbrev", "-z"]).run()?;
        let mut files = vec![];
        let mut records = output.stdout.split(|byte| *byte == 0);
        while let (Some(head), Some(path)) = (records.next(), records.next()) {
            let head = String::from_utf8_lossy(head);
            let fields: Vec<&str> = head.split(' ').collect();
            let [_, _, _, oid, status] = fields[..] else {
                continue;
            };
            files.push(Staged {
                path: String::from_utf8_lossy(path).into_owned(),
                oid: oid.to_owned(),
                added: status == "A",
            });
        }
        if files.is_empty() {
            return Ok(vec![]);
        }
        let mut findings = self.check_files(&files, options)?;
        if options.whitespace {
            findings.extend(self.whitespace_errors()?);
        }
        let mut scanner = Scanner {
            files: &files,
            options,
            findings: vec![],
            file: 0,
            line: 0,
            in_hunk: false,
            key_header: None,
        };
        diff()
            .args(["-p", "-U0", "--submodule=short"])
            .stream(b'\n', |line| {
                scanner.feed(line);
                true
            })?;
        let mut found = scanner.findings;
        let hidden = self.text_called_binary(files)?;
        if !hidden.is_empty() {
            let mut scanner = Scanner {
                files: &hidden,
                options,
                findings: vec![],
                file: 0,
                line: 0,
                in_hunk: false,
                key_header: None,
            };
            let paths: Vec<Raw> = hidden.iter().map(|file| Raw::from(file.path.as_str())).collect();
            self.git()
                .args([LITERAL, "diff", "--cached", "--no-renames", "--no-ext-diff"])
                .args(["--no-textconv", "--diff-filter=AM", "--ignore-submodules=all"])
                .args(["-p", "-U0", "--submodule=short", "--text", "--"])
                .args(paths.iter().map(Raw::text))
                .stream(b'\n', |line| {
                    scanner.feed(line);
                    true
                })?;
            found.extend(scanner.findings);
        }
        findings.splice(0..0, found);
        Ok(findings)
    }

    /// Files that are text, although attributes such as `-diff` make Git treat them as binary. A repository can bring
    /// such attributes along, so they must not decide what gets checked.
    fn text_called_binary(&self, files: Vec<Staged>) -> Result<Vec<Staged>> {
        /// Git looks at as many bytes to tell text from binary content.
        const SAMPLE: usize = 8000;
        let input: String = files.iter().map(|file| format!("{}\0", file.path)).collect();
        let output = self
            .git()
            .args(["check-attr", "--cached", "-z", "--stdin", "diff"])
            .stdin(input)
            .run()?
            .text();
        // `path NUL diff NUL value NUL`; without a value Git looks at the content, which is right for real binaries
        let fields: Vec<&str> = output.split('\0').collect();
        let binary: HashSet<&str> = fields
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|record| record[2] == "unset")
            .map(|record| record[0])
            .collect();
        let mut hidden = vec![];
        for file in files {
            if !binary.contains(file.path.as_str()) || self.object_bytes(&file.oid)? > LARGE_FILE {
                continue;
            }
            let content = self.git().args(["cat-file", "blob", &file.oid]).run()?.stdout;
            if !content[..content.len().min(SAMPLE)].contains(&0) {
                hidden.push(file);
            }
        }
        Ok(hidden)
    }

    fn object_bytes(&self, id: &str) -> Result<u64> {
        let size = self.git().args(["cat-file", "-s", id]).run()?.line();
        Ok(size.parse().unwrap_or(u64::MAX))
    }

    /// Checks names and sizes.
    fn check_files(&self, files: &[Staged], options: CheckOptions) -> Result<Vec<Finding>> {
        let mut findings = vec![];
        let mut reported = HashSet::new();
        for file in files.iter().filter(|file| file.added) {
            if let Some((rule, place)) = unwanted(&file.path)
                && reported.insert(place.clone())
            {
                // One finding for a whole folder, since `node_modules` has thousands of files
                findings.push(Finding {
                    kind: FindingKind::Unwanted,
                    path: place.clone(),
                    line: None,
                    rule: rule.to_owned(),
                    excerpt: place,
                });
            }
        }
        if !options.large_files {
            return Ok(findings);
        }
        let ids: String = files.iter().map(|file| format!("{}\n", file.oid)).collect();
        let sizes = self
            .git()
            .args(["cat-file", "--batch-check=%(objectsize)"])
            .stdin(ids)
            .run()?
            .text();
        for (file, size) in files.iter().zip(sizes.lines()) {
            let size: u64 = size.parse().unwrap_or(0);
            if size > LARGE_FILE {
                findings.push(Finding {
                    kind: FindingKind::LargeFile,
                    path: file.path.clone(),
                    line: None,
                    rule: "large_file".into(),
                    excerpt: format!("{} MB", size >> 20),
                });
            }
        }
        Ok(findings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    /// Random looking but fixed text, assembled at run time so this file does not trip secret scanners itself.
    fn noise(length: usize, alphabet: &str) -> String {
        let alphabet: Vec<char> = alphabet.chars().collect();
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                alphabet[usize::try_from(state % alphabet.len() as u64).unwrap()]
            })
            .collect()
    }

    const BASE62: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const UPPER: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

    fn samples() -> Vec<(&'static str, String, String)> {
        let long = |length| noise(length, BASE62);
        let mut samples = vec![
            ("aws_access_key", format!("AKIA{}", noise(16, UPPER))),
            ("github_token", format!("ghp_{}", long(36))),
            ("github_token", format!("github_pat_{}_{}", long(22), long(59))),
            ("openai_api_key", format!("sk-proj-{}", long(60))),
            ("openai_api_key", format!("sk-{}", long(48))),
            ("anthropic_api_key", format!("sk-ant-api03-{}", long(90))),
            (
                "slack_token",
                format!("xoxb-{}-{}", noise(12, "0123456789"), long(24)),
            ),
            ("google_api_key", format!("AIza{}", long(35))),
            ("google_oauth_secret", format!("GOCSPX-{}", long(28))),
            ("stripe_secret_key", format!("sk_live_{}", long(24))),
            ("gitlab_token", format!("glpat-{}", long(20))),
            ("jwt", format!("eyJ{}.eyJ{}.{}", long(30), long(60), long(43))),
        ]
        .into_iter()
        .map(|(rule, secret)| (rule, format!("value = {secret}"), secret))
        .collect::<Vec<_>>();
        let secret = long(40);
        samples.push((
            "aws_secret_key",
            format!("aws_secret_access_key = {secret}"),
            secret,
        ));
        let secret = long(12);
        samples.push((
            "connection_string",
            format!("DB=postgres://app:{secret}@db.internal/x"),
            secret,
        ));
        let secret = format!("{}7", long(31));
        samples.push(("generic_secret", format!("api_key: \"{secret}\""), secret));
        let hook = format!("T{}/B{}/{}", noise(9, UPPER), noise(9, UPPER), long(24));
        samples.push((
            "slack_webhook",
            format!("https://hooks.slack.com/services/{hook}"),
            hook,
        ));
        samples
    }

    #[test]
    fn finds_common_secrets_and_masks_them() {
        for (rule, line, secret) in samples() {
            let found = scan_line(&line);
            assert_eq!(found.len(), 1, "{rule}: {found:?}");
            assert_eq!(found[0].0, rule);
            assert!(!found[0].1.contains(&secret[..6]), "{rule} leaks: {}", found[0].1);
        }
    }

    #[test]
    fn ignores_placeholders_and_ordinary_code() {
        for line in [
            "AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE",
            "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "OPENAI_API_KEY=sk-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            "token: \"your_token_goes_here_1234\"",
            "ghp_000000000000000000000000000000000000",
            "postgres://postgres:postgres@localhost/db",
            "postgres://user:password@localhost/db",
            "postgres://user:${DB_PASSWORD}@host/db",
            "url = f\"mysql://{user}:{password}@{host}\"",
            "https://example.com/a:b/c@d",
            "secret = \"authentication-token-provider-name\"",
            "integrity sha512-Vd0bC8qXQKQ3dQ3Q0Q3Q0Q3Q0Q3Q0Q3Q==",
            "commit 7f94d1f3a1b2c3d4e5f60718293a4b5c6d7e8f90",
            "const PASSWORD_FIELD = \"password\";",
        ] {
            assert_eq!(scan_line(line), vec![], "{line}");
        }
    }

    #[test]
    fn checks_only_added_lines_and_reports_positions() {
        let repo = TestRepo::new();
        // Git quotes such names in patches; Windows does not allow quotes in them
        let odd = if cfg!(windows) {
            "中文 q.txt"
        } else {
            "中文 \"q\".txt"
        };
        let old = format!("ghp_{}", noise(36, BASE62));
        repo.commit("a b.txt", &format!("1\n{old}\n3\n"), "already there");
        assert_eq!(repo.repo.check_staged().unwrap(), vec![]);
        let new = format!("AKIA{}", noise(16, UPPER));
        repo.write("a b.txt", format!("1\n{old}\n3\n4\nkey {new}\n"));
        repo.write(odd, format!("{new}\n"));
        repo.write("unstaged.txt", &new);
        repo.git(&["add", "--", "a b.txt", odd]);
        let findings = repo.repo.check_staged().unwrap();
        let places: Vec<_> = findings
            .iter()
            .map(|finding| (finding.path.as_str(), finding.line))
            .collect();
        assert_eq!(places, [("a b.txt", Some(5)), (odd, Some(1))]);
        let json = serde_json::to_string(&findings).unwrap();
        assert!(!json.contains(&new[..8]), "{json}");
    }

    #[test]
    fn private_keys_need_key_material() {
        let repo = TestRepo::new();
        let body = noise(64, BASE62);
        let begin = format!("-----BEGIN {}PRIVATE KEY-----", "RSA ");
        repo.write("key.pem", format!("{begin}\nProc-Type: 4,ENCRYPTED\n\n{body}\n"));
        repo.write("inline.json", format!("\"key\": \"{begin}\\n{body}\\n\""));
        repo.write(
            "parser.rs",
            format!("if text.starts_with(\"{begin}\") {{\n    parse(text);\n}}\n"),
        );
        repo.git(&["add", "-A"]);
        let findings = repo.repo.check_staged().unwrap();
        let mut found: Vec<_> = findings
            .iter()
            .map(|finding| (finding.path.as_str(), finding.rule.as_str(), finding.line))
            .collect();
        found.sort_unstable();
        assert_eq!(
            found,
            [
                ("inline.json", "private_key", Some(1)),
                ("key.pem", "private_key", Some(1)),
            ]
        );
    }

    #[test]
    fn reports_unwanted_large_and_conflicted_files() {
        let repo = TestRepo::new();
        repo.write("web/node_modules/a/index.js", "1");
        repo.write("web/node_modules/b/index.js", "2");
        repo.write("target/debug/app", "3");
        repo.write("src/target/mod.rs", "fine");
        repo.write(".env", "A=1");
        repo.write(".env.example", "A=");
        repo.write("sub/.DS_Store", "x");
        repo.write("big.bin", vec![0u8; (LARGE_FILE + 1) as usize]);
        repo.write(
            "c.txt",
            "Title\n=======\n<<<<<<< HEAD\na\n=======\nb\n>>>>>>> topic\n",
        );
        // Forced, because a global ignore file may cover some of these
        repo.git(&["add", "-A", "-f"]);
        let findings = repo.repo.check_staged().unwrap();
        let mut found: Vec<_> = findings
            .iter()
            .map(|finding| (finding.path.as_str(), finding.rule.as_str(), finding.line))
            .collect();
        found.sort_unstable();
        assert_eq!(
            found,
            [
                (".env", "env_file", None),
                ("big.bin", "large_file", None),
                ("c.txt", "conflict_marker", Some(3)),
                ("c.txt", "conflict_marker", Some(7)),
                ("sub/.DS_Store", "system_file", None),
                ("target/", "build_output", None),
                ("web/node_modules/", "dependencies", None),
            ]
        );
    }

    #[test]
    fn optional_checks_run_when_asked_for() {
        let repo = TestRepo::new();
        repo.commit("old", "TODO: known\nx \n", "old");
        let secret = format!("ghp_{}", noise(36, BASE62));
        repo.write("old", "TODO: known\nx \nmore\n");
        repo.write(
            "目录/a b",
            format!("// TODO: later\nlet todo = TODOS;  \nend\t\n# FIXME {secret}\n>>>>>>> x\n"),
        );
        repo.write("big", vec![0u8; (LARGE_FILE + 1) as usize]);
        repo.git(&["add", "-A"]);
        let run = |options| {
            let mut found: Vec<_> = repo
                .repo
                .check_staged_with(options)
                .unwrap()
                .into_iter()
                .map(|finding| (finding.rule, finding.line, finding.excerpt))
                .collect();
            found.sort();
            found
        };
        let rules = |found: &[(String, Option<u32>, String)]| {
            let rules: Vec<_> = found.iter().map(|(rule, ..)| rule.clone()).collect();
            rules.join(" ")
        };
        assert_eq!(
            rules(&run(CheckOptions::default())),
            "conflict_marker github_token large_file"
        );
        let found = run(CheckOptions {
            conflict_markers: false,
            large_files: false,
            whitespace: true,
            todos: true,
        });
        assert_eq!(rules(&found), "github_token todo todo whitespace");
        assert_eq!(found[1], ("todo".into(), Some(1), "// TODO: later".into()));
        assert_eq!(found[2], ("todo".into(), Some(4), "FIXME".into()));
        assert_eq!(
            found[3],
            ("whitespace".into(), Some(2), "trailing whitespace (×2)".into())
        );
        // The rules of the repository count
        repo.write(".gitattributes", "* -whitespace\n");
        assert!(
            !rules(&run(CheckOptions {
                whitespace: true,
                ..CheckOptions::default()
            }))
            .contains("whitespace")
        );
    }

    #[test]
    fn deleting_a_secret_is_fine() {
        let repo = TestRepo::new();
        repo.commit("a.txt", &format!("ghp_{}\n", noise(36, BASE62)), "leak");
        repo.write("a.txt", "clean\n");
        repo.git(&["add", "-A"]);
        assert_eq!(repo.repo.check_staged().unwrap(), vec![]);
    }

    #[test]
    fn neither_attributes_nor_settings_hide_a_secret() {
        let repo = TestRepo::new();
        let key = format!("AKIA{}", noise(16, UPPER));
        repo.write(".gitattributes", "*.json -diff\n");
        repo.write("lock.json", format!("a\nkey {key}\n"));
        repo.write("plain.txt", format!("key {key}\n"));
        repo.write("real.bin", [0u8, 1, 2, 3]);
        repo.git(&["config", "color.diff", "always"]);
        repo.git(&["add", "-A"]);
        let findings = repo.repo.check_staged().unwrap();
        let mut found: Vec<_> = findings
            .iter()
            .map(|finding| (finding.path.as_str(), finding.line))
            .collect();
        found.sort_unstable();
        assert_eq!(found, [("lock.json", Some(2)), ("plain.txt", Some(1))]);
    }
}
