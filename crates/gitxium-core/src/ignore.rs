//! Files Git leaves alone: which rule does it, and what a new rule would hide.

use std::{collections::HashSet, fs, io::ErrorKind};

use serde::Serialize;

use crate::{
    error::{GitError, Result},
    repo::Repository,
};

const FILE: &str = ".gitignore";

/// What a new rule is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IgnoreKind {
    /// Exactly this file.
    File,
    /// The folder it is in.
    Folder,
    /// Every file with the same ending, wherever it is.
    Ending,
}

/// The effect of a rule before it is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IgnorePreview {
    /// The line that goes into `.gitignore` at the top of the repository.
    pub rule: String,
    /// New files that would no longer be offered.
    pub hidden: Vec<String>,
    /// Files that match but are part of the history already: they stay tracked, whatever the rule says.
    pub tracked: Vec<String>,
}

/// A file or folder that is left out, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ignored {
    /// Folders end with a slash and stand for everything in them.
    pub path: String,
    /// The file with the rule, such as `.gitignore`; may lie outside the repository.
    pub source: String,
    pub line: u32,
    pub pattern: String,
}

/// The rule for a file, or `None` when it has no folder or no ending.
pub fn ignore_rule(path: &str, kind: IgnoreKind) -> Option<String> {
    let (folder, name) = path
        .rsplit_once('/')
        .map_or((None, path), |(folder, name)| (Some(folder), name));
    match kind {
        IgnoreKind::File => Some(format!("/{}", escape(path))),
        IgnoreKind::Folder => folder.map(|folder| format!("/{}/", escape(folder))),
        IgnoreKind::Ending => {
            let (stem, ending) = name.rsplit_once('.')?;
            // `.env` is a name, not an ending
            (!stem.is_empty() && !ending.is_empty()).then(|| format!("*.{}", escape(ending)))
        }
    }
}

/// Takes the special meaning from characters that have one in patterns.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '*' | '?' | '[' | ']' | '\\') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    // Git drops blanks at the end of a line
    let kept = escaped.trim_end_matches(' ').len();
    let blanks = escaped.len() - kept;
    escaped.truncate(kept);
    escaped.push_str(&"\\ ".repeat(blanks));
    escaped
}

pub(crate) fn check_rule(rule: &str) -> Result<()> {
    if rule.trim().is_empty() || rule.contains(['\n', '\r', '\0']) {
        return Err(GitError::invalid(format!("not a rule: {rule:?}")));
    }
    Ok(())
}

impl Repository {
    /// Works out what a rule would hide. Reads only.
    pub fn preview_ignore(&self, path: &str, kind: IgnoreKind) -> Result<IgnorePreview> {
        if path.contains(['\n', '\r']) {
            return Err(GitError::invalid("a rule cannot name a file with a line break"));
        }
        let rule =
            ignore_rule(path, kind).ok_or_else(|| GitError::invalid(format!("no such rule for {path:?}")))?;
        let exclude = format!("--exclude={rule}");
        // All of these are new to Git; what older rules hide is left out below
        let new = self.list_files(&["--others", "--exclude-standard"])?;
        let matching: HashSet<String> = self
            .list_files(&["--others", "--ignored", &exclude])?
            .into_iter()
            .collect();
        let mut hidden: Vec<String> = new.into_iter().filter(|path| matching.contains(path)).collect();
        let folder = (kind == IgnoreKind::Folder)
            .then(|| path.rsplit_once('/'))
            .flatten()
            .map(|(folder, _)| folder.to_owned());
        if let Some(folder) = folder {
            // Git does not look into an ignored folder, so only rules above it count
            if !self.kept_by_folders(&[folder])?.is_empty() {
                hidden.clear();
            }
        } else {
            let kept = self.kept_by_folders(&hidden)?;
            hidden.retain(|path| !kept.contains(path));
        }
        Ok(IgnorePreview {
            hidden,
            tracked: self.list_files(&["--cached", "--ignored", &exclude])?,
            rule,
        })
    }

    /// Those that a `!` rule further down keeps, which wins over anything written at the top.
    fn kept_by_folders(&self, paths: &[String]) -> Result<HashSet<String>> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let output = self
            .git()
            .args(["check-ignore", "--verbose", "-z", "--stdin"])
            .stdin(paths.join("\0"))
            .output()?;
        // 1 means that no rule is about any of them
        if !matches!(output.code, 0 | 1) {
            return Err(GitError::from_output(
                "git check-ignore",
                &String::from_utf8_lossy(&output.stderr),
            ));
        }
        let text = output.text();
        let fields: Vec<&str> = text.split('\0').collect();
        Ok(fields
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|rule| rule[0].ends_with("/.gitignore") && rule[2].starts_with('!'))
            .map(|rule| rule[3].to_owned())
            .collect())
    }

    fn list_files(&self, options: &[&str]) -> Result<Vec<String>> {
        let output = self.git().args(["ls-files", "-z"]).args(options).run()?;
        Ok(output
            .text()
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// Adds the previewed rule to `.gitignore` at the top of the repository. The files themselves are not touched.
    pub fn add_ignore_rule(&self, rule: &str) -> Result<()> {
        check_rule(rule)?;
        self.mutate("ignore.add", rule, |_| self.write_ignore_rule(rule))
    }

    /// Called inside `mutate`, with a rule that was checked.
    pub(crate) fn write_ignore_rule(&self, rule: &str) -> Result<()> {
        let path = self.root().join(FILE);
        let mut text = match fs::symlink_metadata(&path) {
            // Writing through a link would change a file somewhere else
            Ok(entry) if !entry.is_file() => {
                return Err(GitError::invalid(".gitignore is not a regular file"));
            }
            Ok(_) => fs::read(&path)?,
            Err(error) if error.kind() == ErrorKind::NotFound => vec![],
            Err(error) => return Err(error.into()),
        };
        if text
            .split(|byte| *byte == b'\n')
            .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == rule.as_bytes())
        {
            return Ok(());
        }
        let line_end: &[u8] = if text.windows(2).any(|pair| pair == b"\r\n") {
            b"\r\n"
        } else {
            b"\n"
        };
        if !text.is_empty() && !text.ends_with(b"\n") {
            text.extend_from_slice(line_end);
        }
        text.extend_from_slice(rule.as_bytes());
        text.extend_from_slice(line_end);
        fs::write(&path, text)?;
        Ok(())
    }

    /// Lists what is left out and the rule responsible, at most `limit` entries. The flag tells whether there are more.
    pub fn ignored(&self, limit: usize) -> Result<(Vec<Ignored>, bool)> {
        let mut paths = vec![];
        let mut more = false;
        self.git()
            .args(["ls-files", "-z", "--others", "--ignored"])
            .args(["--exclude-standard", "--directory"])
            .stream(0, |path| {
                if paths.len() == limit {
                    more = true;
                    return false;
                }
                paths.push(path.to_vec());
                true
            })?;
        if paths.is_empty() {
            return Ok((vec![], false));
        }
        let mut input = paths.join(&0);
        input.push(0);
        let output = self
            .git()
            .args(["check-ignore", "--verbose", "-z", "--stdin"])
            .stdin(input)
            .output()?;
        // 1 means that none of them is ignored any more
        if !matches!(output.code, 0 | 1) {
            return Err(GitError::from_output(
                "git check-ignore",
                &String::from_utf8_lossy(&output.stderr),
            ));
        }
        let text = output.text();
        let fields: Vec<&str> = text.split('\0').collect();
        let ignored = fields
            .as_chunks::<4>()
            .0
            .iter()
            .map(|record| Ignored {
                source: record[0].to_owned(),
                line: record[1].parse().unwrap_or(0),
                pattern: record[2].to_owned(),
                path: record[3].to_owned(),
            })
            .collect();
        Ok((ignored, more))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    #[test]
    fn a_rule_hides_exactly_what_the_preview_said() {
        let repo = TestRepo::new();
        repo.commit("logs/kept.log", "1", "one");
        repo.write("logs/new.log", "2");
        repo.write("other/new.log", "3");
        repo.write("notes.txt", "4");
        let preview = repo
            .repo
            .preview_ignore("logs/new.log", IgnoreKind::Ending)
            .unwrap();
        assert_eq!(preview.rule, "*.log");
        assert_eq!(preview.hidden, ["logs/new.log", "other/new.log"]);
        assert_eq!(preview.tracked, ["logs/kept.log"]);
        let folder = repo
            .repo
            .preview_ignore("logs/new.log", IgnoreKind::Folder)
            .unwrap();
        assert_eq!((folder.rule.as_str(), folder.hidden.len()), ("/logs/", 1));

        repo.repo.add_ignore_rule(&preview.rule).unwrap();
        let left: Vec<_> = repo
            .repo
            .status()
            .unwrap()
            .unstaged
            .into_iter()
            .map(|file| file.path)
            .collect();
        assert_eq!(left, [".gitignore", "notes.txt"]);
        let (ignored, more) = repo.repo.ignored(10).unwrap();
        assert!(!more && ignored.len() == 2, "{ignored:?}");
        assert_eq!((ignored[0].source.as_str(), ignored[0].line), (".gitignore", 1));

        repo.repo.undo().unwrap();
        assert!(!repo.path().join(".gitignore").exists());
        assert_eq!(repo.read("other/new.log"), "3");
    }

    #[test]
    fn odd_names_are_taken_literally() {
        let repo = TestRepo::new();
        repo.write("a[1].txt", "x");
        repo.write("a1.txt", "x");
        repo.write("#note", "x");
        repo.write("!bang", "x");
        for name in ["a[1].txt", "#note", "!bang"] {
            let preview = repo.repo.preview_ignore(name, IgnoreKind::File).unwrap();
            assert_eq!(preview.hidden, [name]);
        }
        assert_eq!(ignore_rule(".env", IgnoreKind::Ending), None);
        assert_eq!(ignore_rule("top", IgnoreKind::Folder), None);
        assert!(repo.repo.preview_ignore("a\nb", IgnoreKind::File).is_err());
    }

    #[test]
    fn existing_rules_keep_their_line_ends() {
        let repo = TestRepo::new();
        repo.write(".gitignore", "one\r\ntwo");
        repo.repo.add_ignore_rule("/three").unwrap();
        repo.repo.add_ignore_rule("two").unwrap();
        assert_eq!(repo.read(".gitignore"), "one\r\ntwo\r\n/three\r\n");
    }

    #[test]
    fn a_folder_that_keeps_its_files_is_respected() {
        let repo = TestRepo::new();
        repo.write("sub/.gitignore", "!*.log\n!deep/\n");
        for path in ["a.log", "sub/b.log", "sub/deep/c.txt"] {
            repo.write(path, "x");
        }
        let hidden = |path: &str, kind| {
            let preview = repo.repo.preview_ignore(path, kind).unwrap();
            repo.repo.add_ignore_rule(&preview.rule).unwrap();
            let left = repo.repo.list_files(&["--others", "--exclude-standard"]).unwrap();
            repo.write(".gitignore", "");
            (preview.hidden, left)
        };
        let (gone, left) = hidden("a.log", IgnoreKind::Ending);
        assert_eq!(gone, ["a.log"]);
        assert!(left.contains(&"sub/b.log".to_owned()));
        let (gone, left) = hidden("sub/b.log", IgnoreKind::File);
        assert!(gone.is_empty() && left.contains(&"sub/b.log".to_owned()));
        let (gone, left) = hidden("sub/deep/c.txt", IgnoreKind::Folder);
        assert!(gone.is_empty() && left.contains(&"sub/deep/c.txt".to_owned()));
        // Inside a folder that is left out, nobody asks its rules
        let (gone, left) = hidden("sub/b.log", IgnoreKind::Folder);
        assert_eq!(gone.len(), 3);
        assert!(!left.iter().any(|path| path.starts_with("sub/")));
    }
}
