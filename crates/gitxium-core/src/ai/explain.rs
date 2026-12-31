//! Explanations of changes, errors and conflicts. A question is put together first and can be shown to the user;
//! exactly that is sent, and only when they ask for it.

use serde::Serialize;

use super::*;

const PREVIEWED: usize = 8_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Changes,
    Error,
    Conflict,
    /// A summary of what somebody did, for a report.
    Recap,
}

/// Everything that goes to the model, already without secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Question {
    pub subject: Subject,
    /// Files with content in it.
    pub sent: Vec<String>,
    /// Files whose content stays here because it is sensitive, binary or too long.
    pub withheld: Vec<String>,
    /// The end was cut to stay within the size limit.
    pub truncated: bool,
    /// The material, as the model gets it.
    pub text: String,
}

impl Question {
    /// Size of the material in bytes.
    pub fn size(&self) -> usize {
        self.text.len()
    }
}

/// Leaves private keys out. `in_key` tells whether the text begins inside of one, and afterwards whether it ends there.
fn without_keys(text: &str, in_key: &mut bool) -> String {
    let mut out = String::new();
    if *in_key && !text.is_empty() {
        out.push_str(KEY_OMITTED);
        out.push('\n');
    }
    for line in text.lines() {
        match key_line(line, in_key) {
            Some("") => continue,
            instead => out.push_str(instead.unwrap_or(line)),
        }
        out.push('\n');
    }
    out
}

impl Assistant<'_> {
    /// Collects what explaining some changes needs: the diff without secrets. No paths mean every changed file. Sends
    /// nothing.
    pub fn changes_question(
        &self,
        repo: &Repository,
        source: &DiffSource,
        paths: &[String],
    ) -> Result<Question> {
        self.provider()?;
        let limit = self.settings.input_limit();
        // A little more than is sent, to notice when something is cut
        let patch = repo.patch_text(source, paths, limit + 4_096)?;
        if patch.trim().is_empty() {
            return Err(GitError::new(
                ErrorCode::NothingToCommit,
                "there are no changes to explain",
            ));
        }
        let long = patch.len() > limit;
        let (text, present) = sanitize_diff(&patch, limit);
        let (mut sent, mut withheld) = (vec![], vec![]);
        for file in repo.changed_files(source)? {
            let wanted = paths.is_empty() || paths.contains(&file.path);
            if !wanted {
                continue;
            }
            let old_is_secret = file.old_path.as_deref().is_some_and(is_sensitive_file);
            let binary = file.additions.is_none() && file.deletions.is_none();
            if !is_sensitive_file(&file.path) && !old_is_secret && !binary && present.contains(&file.path) {
                sent.push(file.path);
            } else {
                withheld.push(file.path);
            }
        }
        if sent.is_empty() {
            return Err(GitError::invalid(
                "these files are binary or sensitive and are never sent to a model",
            ));
        }
        Ok(Question {
            subject: Subject::Changes,
            sent,
            withheld,
            truncated: long || text.ends_with("[truncated]\n"),
            text,
        })
    }

    pub fn error_question(&self, error: &GitError) -> Result<Question> {
        self.provider()?;
        let details = format!(
            "code: {:?}\ncommand: {}\noutput: {}\n",
            error.code,
            error.command.as_deref().unwrap_or("-"),
            error.message
        );
        let text = sanitize(&details, PREVIEWED);
        Ok(Question {
            subject: Subject::Error,
            sent: vec![],
            withheld: vec![],
            truncated: text.ends_with("[truncated]\n"),
            text,
        })
    }

    pub fn conflict_question(&self, conflict: &ConflictFile) -> Result<Question> {
        self.provider()?;
        if conflict.binary || is_sensitive_file(&conflict.path) {
            return Err(GitError::invalid(
                "this file is binary or sensitive and is never sent to a model",
            ));
        }
        let mut text = format!(
            "file: {}\nours: {}\ntheirs: {}\n",
            conflict.path, conflict.ours_label, conflict.theirs_label
        );
        // A key may begin or end outside of the conflict, so each side is followed through the whole file
        let mut in_key = [false; 3];
        for part in &conflict.parts {
            match part {
                ConflictPart::Common { text } => {
                    for side in &mut in_key {
                        without_keys(text, side);
                    }
                }
                ConflictPart::Conflict { ours, base, theirs } => {
                    text.push_str("=== ours ===\n");
                    text.push_str(&without_keys(ours, &mut in_key[0]));
                    if let Some(base) = base {
                        text.push_str("=== common base ===\n");
                        text.push_str(&without_keys(base, &mut in_key[1]));
                    }
                    text.push_str("=== theirs ===\n");
                    text.push_str(&without_keys(theirs, &mut in_key[2]));
                    if base.is_none() {
                        in_key[1] |= in_key[0] || in_key[2];
                    }
                }
            }
        }
        let text = sanitize(&text, self.settings.input_limit());
        Ok(Question {
            subject: Subject::Conflict,
            sent: vec![conflict.path.clone()],
            withheld: vec![],
            truncated: text.ends_with("[truncated]\n"),
            text,
        })
    }

    /// `report` is a finished recap, and `repositories` are the names of those with commits in it. Only messages of
    /// commits are in there, never content of files.
    pub fn recap_question(&self, repositories: Vec<String>, report: &str) -> Result<Question> {
        self.provider()?;
        if repositories.is_empty() {
            return Err(GitError::new(
                ErrorCode::NothingToCommit,
                "there are no commits to summarize",
            ));
        }
        let text = sanitize(report, self.settings.input_limit());
        Ok(Question {
            subject: Subject::Recap,
            sent: repositories,
            withheld: vec![],
            truncated: text.ends_with("[truncated]\n"),
            text,
        })
    }

    /// Sends a question and returns the explanation.
    pub fn ask(&self, question: &Question, language: &str, cancel: &Cancel) -> Result<String> {
        let language = language_name(language);
        let (task, label) = match question.subject {
            Subject::Changes => (
                format!(
                    "Explain these code changes in plain {language} for someone who may not be a programmer: what \
changes, why it matters, and anything risky to check before saving them. Be brief."
                ),
                "Diff",
            ),
            Subject::Error => (
                format!(
                    "A Git operation failed. In plain {language}, say what happened and the safest next steps. Never \
suggest a command that discards work without saying so. Be brief."
                ),
                "Error",
            ),
            Subject::Conflict => (
                format!(
                    "Explain this merge conflict in plain {language}: what each side intended, whether both can be \
kept, and a suggested resolution. Be brief."
                ),
                "Conflict",
            ),
            Subject::Recap => (
                format!(
                    "Write a short work report in plain {language} from this list of commits. Put the most important \
results first, by project, combine commits that belong together, and leave out trifles. List unfinished work at the end \
if there is any. Use Markdown, state only what the list says, and reply with the report alone."
                ),
                "Commits",
            ),
        };
        self.complete(&format!("{task} {GUARD}"), &wrap(label, &question.text), cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    struct NoKeys;

    impl KeyStore for NoKeys {
        fn get(&self, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        fn set(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn delete(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    fn enabled() -> AiSettings {
        AiSettings {
            enabled: true,
            provider: Some(Provider::OpenAiCompatible),
            ..AiSettings::default()
        }
    }

    #[test]
    fn a_question_lists_what_is_sent_and_what_stays() {
        let t = TestRepo::new();
        t.commit("a.txt", "one\n", "First");
        t.write("a.txt", "two\n");
        t.write(".env", "DB_PASSWORD=hunter2hunter2\n");
        t.write("x.bin", b"\0\x01\x02");
        let settings = enabled();
        let assistant = Assistant::new(&settings, &NoKeys);
        let question = assistant
            .changes_question(&t.repo, &DiffSource::Worktree, &[])
            .unwrap();
        assert_eq!(question.sent, ["a.txt"]);
        assert_eq!(question.withheld, [".env", "x.bin"]);
        assert!(question.text.contains("+two") && !question.text.contains("hunter2"));
        assert!(!question.truncated);

        let only = assistant
            .changes_question(&t.repo, &DiffSource::Worktree, &["a.txt".into()])
            .unwrap();
        assert!(only.withheld.is_empty());
        let secret = assistant.changes_question(&t.repo, &DiffSource::Worktree, &[".env".into()]);
        assert_eq!(secret.unwrap_err().code, ErrorCode::InvalidArgument);
        let nothing = assistant.changes_question(&t.repo, &DiffSource::Staged, &[]);
        assert_eq!(nothing.unwrap_err().code, ErrorCode::NothingToCommit);

        let small = AiSettings {
            max_input_bytes: 90,
            ..enabled()
        };
        let cut = Assistant::new(&small, &NoKeys)
            .changes_question(&t.repo, &DiffSource::Worktree, &["a.txt".into()])
            .unwrap();
        assert!(cut.truncated && cut.size() < 110);

        let off = AiSettings::default();
        let refused = Assistant::new(&off, &NoKeys).changes_question(&t.repo, &DiffSource::Worktree, &[]);
        assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn a_recap_is_sent_without_secrets_and_only_with_commits() {
        let settings = enabled();
        let assistant = Assistant::new(&settings, &NoKeys);
        let report = "## app\n\n- Use password=hunter2hunter2\n";
        let question = assistant.recap_question(vec!["app".into()], report).unwrap();
        assert_eq!(
            (question.subject, question.sent.as_slice()),
            (Subject::Recap, &["app".to_owned()][..])
        );
        assert!(!question.text.contains("hunter2"), "{}", question.text);
        assert!(assistant.recap_question(vec![], report).is_err());
        let off = AiSettings::default();
        assert!(
            Assistant::new(&off, &NoKeys)
                .recap_question(vec!["app".into()], report)
                .is_err()
        );
    }

    // Windows has no such names
    #[cfg(unix)]
    #[test]
    fn sensitive_files_in_quoted_folders_stay_here() {
        let t = TestRepo::new();
        t.commit("we\"ird/.env", "PLAIN=one\n", "First");
        t.write("we\"ird/.env", "PLAIN=hello-there\n");
        t.write("we\"ird/a.txt", "fine\n");
        let settings = enabled();
        let question = Assistant::new(&settings, &NoKeys)
            .changes_question(&t.repo, &DiffSource::Worktree, &[])
            .unwrap();
        assert!(!question.text.contains("hello-there"), "{}", question.text);
        assert_eq!(question.sent, ["we\"ird/a.txt"]);
        assert_eq!(question.withheld, ["we\"ird/.env"]);
    }

    #[test]
    fn a_key_that_begins_outside_of_the_conflict_stays_here() {
        let settings = enabled();
        let common = |text: &str| ConflictPart::Common { text: text.into() };
        let conflict = |ours: &str, base: Option<&str>, theirs: &str| ConflictPart::Conflict {
            ours: ours.into(),
            base: base.map(str::to_owned),
            theirs: theirs.into(),
        };
        let file = ConflictFile {
            path: "notes.txt".into(),
            binary: false,
            ours_label: "main".into(),
            theirs_label: "topic".into(),
            ours_deleted: false,
            theirs_deleted: false,
            parts: vec![
                common("intro\n-----BEGIN OPENSSH PRIVATE KEY-----\n"),
                conflict("OURSBODY\n", Some("BASEBODY\n"), "THEIRSBODY\n"),
                common("MOREBODY\n-----END OPENSSH PRIVATE KEY-----\n"),
                // Only one side has a key here, and it ends behind the conflict
                conflict(
                    "-----BEGIN PRIVATE KEY-----\nSECONDBODY\n",
                    Some("plain base\n"),
                    "plain theirs\n",
                ),
                common("-----END PRIVATE KEY-----\n"),
                conflict("left\n", None, "right\n"),
            ],
        };
        let text = Assistant::new(&settings, &NoKeys)
            .conflict_question(&file)
            .unwrap()
            .text;
        assert!(!text.contains("BODY"), "{text}");
        for kept in ["plain base", "plain theirs", "left", "right", KEY_OMITTED] {
            assert!(text.contains(kept), "{kept}: {text}");
        }
    }

    #[test]
    fn errors_and_conflicts_lose_their_secrets_first() {
        let settings = enabled();
        let assistant = Assistant::new(&settings, &NoKeys);
        let error = GitError::new(ErrorCode::AuthFailed, "remote said token=abcdef123456 is bad");
        let question = assistant.error_question(&error).unwrap();
        assert!(question.text.contains("AuthFailed") && !question.text.contains("abcdef123456"));
        let mut conflict = ConflictFile {
            path: "a.txt".into(),
            binary: false,
            ours_label: "main".into(),
            theirs_label: "topic".into(),
            ours_deleted: false,
            theirs_deleted: false,
            parts: vec![ConflictPart::Conflict {
                ours: "left\n".into(),
                base: Some("old\n".into()),
                theirs: "right\n".into(),
            }],
        };
        let question = assistant.conflict_question(&conflict).unwrap();
        assert!(
            question.text.contains("left")
                && question.text.contains("old")
                && question.text.contains("right")
        );
        conflict.path = "id_rsa".into();
        assert!(assistant.conflict_question(&conflict).is_err());
    }
}
