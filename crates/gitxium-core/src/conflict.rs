//! Reading and resolving conflicts.

mod details;
mod lock_file;
mod memory;
mod origin;
mod reopen;
#[cfg(test)]
mod scenarios;
mod sides;
mod text;
mod tool;
mod words;

use std::{collections::HashMap, fs};

use crate::{
    error::{ErrorCode, GitError, Result},
    fingerprint::digest,
    index::{clean_paths, summary},
    integrate::OngoingKind,
    journal::{IndexEntry, Raw, index_entries, nul_joined},
    model::{ConflictFile, ConflictPart},
    repo::Repository,
    runner::Git,
};

pub use details::*;
pub use lock_file::{LockFile, lock_file};
pub use origin::{ConflictCause, ConflictOrigin, ConflictSource};
pub use sides::{ConflictSide, ConflictSides};
pub(crate) use text::leftover;
pub use text::{keep_line_endings, leftover_markers};
pub use words::{changed_words, merge_words};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// Take our side; deletes the file when our side deleted it.
    Ours,
    Theirs,
    /// Write the fully edited content.
    Content(String),
    Delete,
    /// Take the file as it is on disk, the commit checked out in a submodule, or the deletion when it is gone.
    Worktree,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stage {
    mode: String,
    oid: String,
}

/// Base, ours and theirs; a missing stage means that side has no such file.
type Stages = [Option<Stage>; 3];

impl Repository {
    /// Three-way content rebuilt from the three index stages, unaffected by markers the user already edited.
    pub fn conflict(&self, path: &str) -> Result<ConflictFile> {
        let stages = self.stages(path)?;
        let (ours_label, theirs_label) = self.conflict_labels(path, stages[2].as_ref());
        let mut file = ConflictFile {
            path: path.to_owned(),
            binary: false,
            ours_label,
            theirs_label,
            ours_deleted: stages[1].is_none(),
            theirs_deleted: stages[2].is_none(),
            parts: vec![],
        };
        // Links and submodules have no text to merge
        if stages
            .iter()
            .flatten()
            .any(|stage| !stage.mode.starts_with("100"))
        {
            file.binary = true;
            return Ok(file);
        }
        let mut contents: [Option<String>; 3] = [None, None, None];
        for (content, stage) in contents.iter_mut().zip(&stages) {
            let Some(stage) = stage else {
                continue;
            };
            let data = self.git().args(["cat-file", "blob", &stage.oid]).run()?.stdout;
            match String::from_utf8(data) {
                Ok(text) if !text.contains('\0') => *content = Some(text),
                _ => {
                    file.binary = true;
                    return Ok(file);
                }
            }
        }
        let [base, ours, theirs] = contents;
        file.parts = match (ours, theirs) {
            (Some(ours), Some(theirs)) => self.merge_texts(base, &ours, &theirs, None)?,
            (ours, theirs) => vec![ConflictPart::Conflict {
                ours: ours.unwrap_or_default(),
                base,
                theirs: theirs.unwrap_or_default(),
            }],
        };
        Ok(file)
    }

    /// Identifies what resolving would replace: the three sides in the index and the file in the worktree.
    pub fn conflict_version(&self, path: &str) -> Result<String> {
        self.version_with(path, self.stages(path)?)
    }

    fn version_with(&self, path: &str, stages: Stages) -> Result<String> {
        let mut data = Vec::new();
        for stage in stages {
            let line = stage.map_or_else(
                || "-\n".to_owned(),
                |stage| format!("{} {}\n", stage.mode, stage.oid),
            );
            data.extend_from_slice(line.as_bytes());
        }
        let full = self.root().join(path);
        match self.file_metadata(path)? {
            Some(meta) if meta.is_symlink() => {
                data.extend_from_slice(b"link\n");
                data.extend_from_slice(fs::read_link(&full)?.as_os_str().as_encoded_bytes());
            }
            Some(meta) if meta.is_file() => {
                data.extend_from_slice(b"file\n");
                data.extend(fs::read(&full)?);
            }
            Some(_) => data.extend_from_slice(b"folder"),
            None => data.extend_from_slice(b"absent"),
        }
        Ok(digest(data))
    }

    /// The sides of all conflicted files, read in one go.
    fn all_stages(&self) -> Result<HashMap<Raw, Stages>> {
        let mut all: HashMap<Raw, Stages> = HashMap::new();
        for IndexEntry {
            stage,
            mode,
            oid,
            path,
            ..
        } in index_entries(self)?
        {
            if let Some(ix) = usize::from(stage).checked_sub(1).filter(|ix| *ix < 3) {
                all.entry(path).or_default()[ix] = Some(Stage { mode, oid });
            }
        }
        Ok(all)
    }

    fn stages(&self, path: &str) -> Result<Stages> {
        clean_paths(&[path.to_owned()])?;
        let output = self
            .git()
            .args(["--literal-pathspecs", "ls-files", "-u", "-z", "--", path])
            .run()?
            .text();
        let mut stages: Stages = [None, None, None];
        let mut found = false;
        for record in output.split('\0') {
            let Some((head, name)) = record.split_once('\t') else {
                continue;
            };
            let fields: Vec<&str> = head.split(' ').collect();
            let [mode, oid, stage] = fields[..] else {
                continue;
            };
            // A folder name would match files below it
            if name != path {
                continue;
            }
            if let Some(slot) = stage
                .parse::<usize>()
                .ok()
                .and_then(|stage| stages.get_mut(stage.wrapping_sub(1)))
            {
                found = true;
                *slot = Some(Stage {
                    mode: mode.to_owned(),
                    oid: oid.to_owned(),
                });
            }
        }
        if found {
            Ok(stages)
        } else {
            Err(
                GitError::new(ErrorCode::NotFound, format!("{path} has no conflict"))
                    .with_hint("It may have been resolved already. Refresh the status."),
            )
        }
    }

    /// `algorithm` compares the texts in another way than `git merge-file` does by default.
    fn merge_texts(
        &self,
        base: Option<String>,
        ours: &str,
        theirs: &str,
        algorithm: Option<&str>,
    ) -> Result<Vec<ConflictPart>> {
        // Longer than any similar run in the files, so content can never be mistaken for a marker
        let longest = [base.as_deref().unwrap_or_default(), ours, theirs]
            .iter()
            .flat_map(|text| text.lines())
            .map(marker_run)
            .max()
            .unwrap_or(0);
        let size = longest.max(6) + 1;
        let dir = self.git_dir().join("gitxium").join(format!(
            "merge-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&dir)?;
        let run = || -> Result<Vec<u8>> {
            for (name, text) in [
                ("ours", ours),
                ("base", base.as_deref().unwrap_or_default()),
                ("theirs", theirs),
            ] {
                fs::write(dir.join(name), text)?;
            }
            let output = self
                .git()
                .args(["merge-file", "-p", "-q", "--diff3"])
                .arg(format!("--marker-size={size}"))
                .args(algorithm.map(|name| format!("--diff-algorithm={name}")))
                .args(["-L", "ours", "-L", "base", "-L", "theirs"])
                .args([dir.join("ours"), dir.join("base"), dir.join("theirs")])
                .output()?;
            // The exit code counts conflicts up to 127; real failures are reported above that
            if !(0..=127).contains(&output.code) {
                return Err(GitError::from_output(
                    "git merge-file",
                    &String::from_utf8_lossy(&output.stderr),
                ));
            }
            Ok(output.stdout)
        };
        let merged = run();
        let _ = fs::remove_dir_all(&dir);
        let merged = String::from_utf8_lossy(&merged?).into_owned();
        let mut parts = parse_merged(&merged, size, base.is_some());
        // Git completes unterminated last lines inside conflicts; take that back
        if let Some(ConflictPart::Conflict {
            ours: our_part,
            base: base_part,
            theirs: their_part,
        }) = parts.last_mut()
        {
            trim_newline(our_part, ours);
            trim_newline(their_part, theirs);
            if let (Some(part), Some(base)) = (base_part, &base) {
                trim_newline(part, base);
            }
        }
        Ok(parts)
    }

    /// Names both sides the way the user knows them. During a rebase "ours" is the new base.
    fn conflict_labels(&self, path: &str, other: Option<&Stage>) -> (String, String) {
        let describe = |revision: &str| -> Option<String> {
            let output = self
                .git()
                .args([
                    "log",
                    "-1",
                    "--no-show-signature",
                    "--format=%h (%s)",
                    revision,
                    "--",
                ])
                .output()
                .ok()?;
            (output.code == 0).then(|| output.line())
        };
        let current = self
            .current_branch()
            .ok()
            .flatten()
            .or_else(|| describe("HEAD"))
            .unwrap_or_else(|| "HEAD".into());
        let theirs = |revision: &str| describe(revision).unwrap_or_else(|| revision.to_owned());
        match self.ongoing_kind() {
            Some(OngoingKind::Merge) => {
                let other = self
                    .merged_name(&self.resolve("MERGE_HEAD").ok())
                    .or_else(|| self.branch_at("MERGE_HEAD"))
                    .unwrap_or_else(|| theirs("MERGE_HEAD"));
                (current, other)
            }
            Some(OngoingKind::Rebase) => {
                let onto = fs::read_to_string(self.git_dir().join("rebase-merge").join("onto"))
                    .ok()
                    .and_then(|onto| self.branch_at(onto.trim()))
                    .unwrap_or(current);
                (onto, theirs("REBASE_HEAD"))
            }
            Some(OngoingKind::CherryPick) => (current, theirs("CHERRY_PICK_HEAD")),
            Some(OngoingKind::Revert) => (current, theirs("REVERT_HEAD^")),
            _ => {
                let object = other.map(|stage| stage.oid.as_str());
                let from = match object.and_then(|object| self.stash_containing(path, object)) {
                    Some(_) => "stash".to_owned(),
                    None => self
                        .squashed()
                        .map_or_else(|| "other side".to_owned(), |id| theirs(&id)),
                };
                (current, from)
            }
        }
    }

    /// Writes the result and marks the file as resolved.
    pub fn resolve_conflict(&self, path: &str, resolution: &Resolution) -> Result<()> {
        self.resolve_conflict_if(path, resolution, None)
    }

    /// Like `resolve_conflict`, but only while `conflict_version` still returns `expected`.
    pub fn resolve_conflict_if(
        &self,
        path: &str,
        resolution: &Resolution,
        expected: Option<&str>,
    ) -> Result<()> {
        self.stages(path)?;
        self.mutate("conflict.resolve", path, |git| {
            // Checked here so that no other writer can get in between
            if let Some(expected) = expected
                && self.conflict_version(path)? != expected
            {
                return Err(GitError::stale(format!("the conflicted file {path}")));
            }
            self.settle(git, path, resolution)
        })
    }

    /// Takes one side of several files as a whole, as one step. Each comes with what `conflict_version` returned for it;
    /// if one is no longer like that, none is touched.
    pub fn resolve_conflicts(&self, files: &[(String, String)], resolution: &Resolution) -> Result<()> {
        if !matches!(resolution, Resolution::Ours | Resolution::Theirs) {
            return Err(GitError::invalid(
                "several files can only take one of the two sides",
            ));
        }
        let paths: Vec<Raw> = files.iter().map(|(path, _)| Raw::from(path.as_str())).collect();
        if paths.is_empty() {
            return Ok(());
        }
        clean_paths(&files.iter().map(|(path, _)| path.clone()).collect::<Vec<_>>())?;
        self.mutate("conflict.resolve", &summary(&paths), |_| {
            let mut stages = self.all_stages()?;
            for (path, expected) in files {
                let known = stages.get(&Raw::from(path.as_str())).cloned();
                if known
                    .map(|stages| self.version_with(path, stages))
                    .transpose()?
                    .as_ref()
                    != Some(expected)
                {
                    return Err(GitError::stale(format!("the conflicted file {path}")));
                }
                self.refuse_displaced(&Raw::from(path.as_str()))?;
            }
            let side = if *resolution == Resolution::Ours { 1 } else { 2 };
            let chosen: Vec<_> = paths
                .iter()
                .map(|path| {
                    (
                        path,
                        stages.remove(path).and_then(|mut stages| stages[side].take()),
                    )
                })
                .collect();
            self.take_sides(&chosen)
        })
    }

    /// Settles many files at once, so that the index is written once and not for each of them.
    fn take_sides(&self, chosen: &[(&Raw, Option<Stage>)]) -> Result<()> {
        let id_length = self.empty_tree()?.len();
        let mut input = vec![];
        let mut written = vec![];
        let mut gone = vec![];
        for (path, side) in chosen {
            let info = match side {
                Some(Stage { mode, oid }) => {
                    if mode != "160000" {
                        written.push((*path).clone());
                    }
                    format!("{mode} {oid} 0")
                }
                None => {
                    gone.push(path.text());
                    // Mode 0 removes an entry, and any object is fine for that
                    format!("0 {}", "0".repeat(id_length))
                }
            };
            input.extend(info.bytes());
            input.push(b'\t');
            input.extend(&path.0);
            input.push(0);
        }
        self.git()
            .writes()
            .args(["update-index", "--add", "-z", "--index-info"])
            .stdin(input)
            .run()?;
        for path in &gone {
            self.delete_file(path)?;
        }
        if !written.is_empty() {
            self.git()
                .writes()
                .args(["checkout-index", "-f", "-u", "-z", "--stdin"])
                .stdin(nul_joined(&written))
                .run()?;
        }
        Ok(())
    }

    fn settle(&self, git: Git, path: &str, resolution: &Resolution) -> Result<()> {
        let [base, ours, theirs] = self.stages(path)?;
        if matches!(resolution, Resolution::Content(_))
            && [&base, &ours, &theirs]
                .into_iter()
                .flatten()
                .any(|stage| !stage.mode.starts_with("100"))
        {
            return Err(
                GitError::invalid(format!("{path} is a link or a submodule, not text"))
                    .with_hint("Choose one of the two sides instead."),
            );
        }
        let chosen = match resolution {
            Resolution::Ours => ours,
            Resolution::Theirs => theirs,
            Resolution::Delete => None,
            Resolution::Worktree => {
                return self.add_paths(&git, &[Raw::from(path)]);
            }
            Resolution::Content(text) => {
                let mode = merged_mode(&base, &ours, &theirs);
                // Naming the path applies the line ending rules, like `git add` would
                let oid = self
                    .git()
                    .writes()
                    // The file is written again from the object, so a conversion loses nothing to refuse over
                    .args(["-c", "core.safecrlf=false"])
                    .args(["hash-object", "-w", "--stdin", &format!("--path={path}")])
                    .stdin(text.as_str())
                    .run()?
                    .line();
                Some(Stage { mode, oid })
            }
        };
        let Some(Stage { mode, oid }) = chosen else {
            git.args(["update-index", "--force-remove", "--", path]).run()?;
            self.delete_file(path)?;
            return Ok(());
        };
        if mode != "160000" {
            // For example a submodule on the other side, with work in it that no snapshot has
            self.refuse_displaced(&Raw::from(path))?;
        }
        git.args(["update-index", "--add", "-z", "--index-info"])
            .stdin(format!("{mode} {oid} 0\t{path}\0"))
            .run()?;
        if mode != "160000" {
            self.git()
                .writes()
                .args(["checkout-index", "-f", "-u", "--", path])
                .run()?;
        }
        Ok(())
    }
}

/// The file mode of merged text: whichever side changed it wins.
fn merged_mode(base: &Option<Stage>, ours: &Option<Stage>, theirs: &Option<Stage>) -> String {
    let mode = |stage: &Option<Stage>| {
        stage
            .as_ref()
            .map(|stage| stage.mode.clone())
            .filter(|mode| mode.starts_with("100"))
    };
    let (base, ours, theirs) = (mode(base), mode(ours), mode(theirs));
    match (ours, theirs) {
        (Some(ours), Some(theirs)) if base.as_ref() == Some(&ours) => theirs,
        (Some(only), _) | (None, Some(only)) => only,
        (None, None) => base.unwrap_or_else(|| "100644".into()),
    }
}

fn marker_run(line: &str) -> usize {
    let Some(first) = line.bytes().next().filter(|byte| b"<=>|".contains(byte)) else {
        return 0;
    };
    line.bytes().take_while(|byte| *byte == first).count()
}

fn trim_newline(part: &mut String, whole: &str) {
    if whole.is_empty() || whole.ends_with('\n') || !part.ends_with('\n') {
        return;
    }
    part.pop();
    if part.ends_with('\r') && !whole.ends_with('\r') {
        part.pop();
    }
}

fn parse_merged(text: &str, size: usize, has_base: bool) -> Vec<ConflictPart> {
    #[derive(PartialEq)]
    enum In {
        Common,
        Ours,
        Base,
        Theirs,
    }
    let marker = |symbol: &str| symbol.repeat(size);
    let (start, middle, split, end) = (marker("<"), marker("|"), marker("="), marker(">"));
    let mut parts = vec![];
    let mut place = In::Common;
    let (mut common, mut ours, mut base, mut theirs) =
        (String::new(), String::new(), String::new(), String::new());
    for line in text.split_inclusive('\n') {
        match place {
            In::Common if line.starts_with(&start) => {
                if !common.is_empty() {
                    parts.push(ConflictPart::Common {
                        text: std::mem::take(&mut common),
                    });
                }
                place = In::Ours;
            }
            In::Common => common.push_str(line),
            In::Ours if line.starts_with(&middle) => place = In::Base,
            // The common marker style leaves out the base
            In::Ours if line.trim_end() == split => place = In::Theirs,
            In::Ours => ours.push_str(line),
            In::Base if line.starts_with(&split) => place = In::Theirs,
            In::Base => base.push_str(line),
            In::Theirs if line.starts_with(&end) => {
                let base = std::mem::take(&mut base);
                parts.push(ConflictPart::Conflict {
                    ours: std::mem::take(&mut ours),
                    base: has_base.then_some(base),
                    theirs: std::mem::take(&mut theirs),
                });
                place = In::Common;
            }
            In::Theirs => theirs.push_str(line),
        }
    }
    if !common.is_empty() {
        parts.push(ConflictPart::Common { text: common });
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{integrate::MergeMode, testing::TestRepo};

    #[test]
    fn several_files_take_one_side_as_one_step() {
        let repo = TestRepo::new();
        let write = |text: &str| {
            for name in ["a", "[b]", "gone"] {
                repo.write(name, format!("{name} {text}\n"));
            }
            repo.git(&["add", "-A"]);
        };
        write("base");
        repo.git(&["commit", "-qm", "base"]);
        repo.git(&["checkout", "-q", "-b", "other"]);
        write("theirs");
        repo.git(&["rm", "-qf", "gone"]);
        repo.git(&["commit", "-qm", "theirs"]);
        repo.git(&["checkout", "-q", "main"]);
        write("ours");
        repo.git(&["commit", "-qm", "ours"]);
        assert!(repo.repo.merge("other", MergeMode::Auto).is_err());
        let files = |names: &[&str]| -> Vec<(String, String)> {
            let version = |name: &str| repo.repo.conflict_version(name).unwrap();
            names
                .iter()
                .map(|name| ((*name).to_owned(), version(name)))
                .collect()
        };
        let all = files(&["a", "[b]", "gone"]);
        let open = || repo.repo.status().unwrap().conflicts.len();
        // Somebody worked on one of them in the meantime
        repo.write("[b]", "mine\n");
        let error = repo
            .repo
            .resolve_conflicts(&all, &Resolution::Theirs)
            .unwrap_err();
        assert_eq!((error.code, open()), (ErrorCode::StalePlan, 3));
        assert!(repo.repo.resolve_conflicts(&all, &Resolution::Delete).is_err());

        let all = files(&["a", "[b]", "gone"]);
        repo.repo.resolve_conflicts(&all, &Resolution::Theirs).unwrap();
        assert_eq!(open(), 0);
        assert_eq!(
            (repo.read("a"), repo.read("[b]")),
            ("a theirs\n".into(), "[b] theirs\n".into())
        );
        assert!(!repo.path().join("gone").exists());
        repo.repo.undo().unwrap();
        assert_eq!((repo.read("[b]"), open()), ("mine\n".into(), 3));
        repo.repo
            .resolve_conflicts(&files(&["a", "gone"]), &Resolution::Ours)
            .unwrap();
        assert_eq!(
            (repo.read("a"), repo.read("gone"), open()),
            ("a ours\n".into(), "gone ours\n".into(), 1)
        );
    }

    /// Merges two versions of a file; `None` means the side deletes it.
    fn merged(base: Option<&str>, ours: Option<&str>, theirs: Option<&str>) -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("keep", "keep", "start");
        let put = |text: Option<&str>, message: &str| {
            match text {
                Some(text) => repo.write("目录/f.txt", text),
                None => {
                    let _ = fs::remove_file(repo.path().join("目录/f.txt"));
                }
            }
            repo.git(&["add", "-A"]);
            repo.git(&["commit", "-q", "--allow-empty", "-m", message]);
        };
        put(base, "base");
        repo.git(&["switch", "-qc", "topic"]);
        put(theirs, "theirs");
        repo.git(&["switch", "-q", "main"]);
        put(ours, "ours");
        let error = repo.repo.merge("topic", MergeMode::Auto).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        repo
    }

    const PATH: &str = "目录/f.txt";

    fn side(ours: &str, base: Option<&str>, theirs: &str) -> ConflictPart {
        ConflictPart::Conflict {
            ours: ours.into(),
            base: base.map(str::to_owned),
            theirs: theirs.into(),
        }
    }

    fn common(text: &str) -> ConflictPart {
        ConflictPart::Common { text: text.into() }
    }

    #[test]
    fn rebuilds_three_sides_ignoring_user_edits() {
        let repo = merged(Some("1\n2\n3\n"), Some("1\nours\n3\n"), Some("1\ntheirs\n3\n"));
        repo.write(PATH, "the user already broke the markers");
        let file = repo.repo.conflict(PATH).unwrap();
        assert_eq!(
            (file.ours_label.as_str(), file.theirs_label.as_str()),
            ("main", "topic")
        );
        let expected = [
            common("1\n"),
            side("ours\n", Some("2\n"), "theirs\n"),
            common("3\n"),
        ];
        assert_eq!(file.parts, expected);
        assert_eq!(repo.repo.conflict("keep").unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn keeps_line_endings_missing_newlines_and_marker_lookalikes() {
        let repo = merged(Some("a"), Some("b"), Some("c\n"));
        assert_eq!(
            repo.repo.conflict(PATH).unwrap().parts,
            [side("b", Some("a"), "c\n")]
        );
        let repo = merged(Some("1\r\na\r\n"), Some("1\r\nb\r\n"), Some("1\r\nc"));
        assert_eq!(
            repo.repo.conflict(PATH).unwrap().parts,
            [common("1\r\n"), side("b\r\n", Some("a\r\n"), "c")]
        );
        let title = "Title\n=======\n<<<<<<< HEAD\n";
        let repo = merged(
            Some(&format!("{title}a\n")),
            Some(&format!("{title}b\n")),
            Some(&format!("{title}=========\n")),
        );
        assert_eq!(
            repo.repo.conflict(PATH).unwrap().parts,
            [common(title), side("b\n", Some("a\n"), "=========\n")]
        );
    }

    #[test]
    fn handles_deleted_added_and_binary_files() {
        let repo = merged(Some("1\n"), None, Some("2\n"));
        let file = repo.repo.conflict(PATH).unwrap();
        assert!(file.ours_deleted && !file.theirs_deleted);
        assert_eq!(file.parts, [side("", Some("1\n"), "2\n")]);
        repo.repo.resolve_conflict(PATH, &Resolution::Ours).unwrap();
        assert!(!repo.path().join(PATH).exists());
        assert_eq!(repo.git(&["ls-files", "-u"]), "");

        let repo = merged(None, Some("x\n"), Some("y\n"));
        assert_eq!(
            repo.repo.conflict(PATH).unwrap().parts,
            [side("x\n", None, "y\n")]
        );
        repo.repo.resolve_conflict(PATH, &Resolution::Delete).unwrap();
        assert!(!repo.path().join(PATH).exists());

        let repo = merged(Some("\0a"), Some("\0b"), Some("\0c"));
        assert!(repo.repo.conflict(PATH).unwrap().binary);
        repo.repo.resolve_conflict(PATH, &Resolution::Theirs).unwrap();
        assert_eq!(repo.read(PATH), "\0c");
    }

    #[test]
    fn writes_edited_content_and_continues() {
        let repo = merged(Some("1\n"), Some("2\n"), Some("3\n"));
        assert_eq!(
            repo.repo.continue_ongoing().unwrap_err().code,
            ErrorCode::Conflict
        );
        let content = Resolution::Content("2 和 3\n".into());
        repo.repo.resolve_conflict(PATH, &content).unwrap();
        assert_eq!(repo.read(PATH), "2 和 3\n");
        repo.repo.continue_ongoing().unwrap();
        assert_eq!(repo.git(&["status", "--porcelain"]), "");
        assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Merge branch 'topic'");
    }

    #[test]
    fn links_and_submodules_take_a_side_but_no_text() {
        let repo = TestRepo::new();
        let head = repo.commit("a", "1\n", "one");
        let blob = repo.git(&["rev-parse", "HEAD:a"]);
        let folder = Repository::init(repo.path().join("sub")).unwrap();
        fs::write(folder.root().join("work"), "mine\n").unwrap();
        let stages = format!("160000 {head} 1\tsub\0160000 {head} 2\tsub\0100644 {blob} 3\tsub\0");
        repo.repo
            .git()
            .writes()
            .args(["update-index", "-z", "--index-info"])
            .stdin(stages)
            .run()
            .unwrap();
        let text = Resolution::Content("text\n".into());
        assert!(repo.repo.resolve_conflict_if("sub", &text, None).is_err());
        // The other side is a file, which would take the place of the folder
        assert!(
            repo.repo
                .resolve_conflict_if("sub", &Resolution::Theirs, None)
                .is_err()
        );
        assert_eq!(repo.read("sub/work"), "mine\n");
        repo.repo
            .resolve_conflict_if("sub", &Resolution::Ours, None)
            .unwrap();
        assert_eq!(repo.read("sub/work"), "mine\n");
    }
}
