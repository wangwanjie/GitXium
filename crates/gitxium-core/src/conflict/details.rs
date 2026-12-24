//! Everything needed to decide about one conflicted file: what kind of conflict it is, where the sides come from, and
//! whether someone already worked on it outside.

use std::fs;

use super::{ConflictOrigin, Stage, Stages, keep_line_endings, origin::Trees, parse_merged};
use crate::{
    error::{ErrorCode, GitError, Result},
    journal::nul_split,
    model::{ConflictFile, ConflictPart},
    repo::Repository,
    rewrite::CommitTitle,
    runner::Git,
};

/// A change shown for a decision is cut after this many lines.
const MAX_CHANGE_LINES: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    Text,
    Binary,
    /// A symbolic link.
    Link,
    Submodule,
}

/// The file in one of the three versions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SideVersion {
    pub size: u64,
    /// Where a link points.
    pub link: Option<String>,
    /// The commit a submodule is at. The subject is empty when the submodule does not have the commit.
    pub commit: Option<CommitTitle>,
    /// Its name there, when it was renamed.
    pub renamed_from: Option<String>,
}

/// Both sides gave the same file different names. The three names conflict together and are decided together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameConflict {
    pub old: String,
    pub ours: String,
    pub theirs: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameChoice {
    /// One file with this name and the changes of both sides.
    Ours,
    Theirs,
    /// Two files, each with the content of its side.
    Both,
}

/// What became of the file in the worktree since Git stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnDisk {
    AsGitLeftIt,
    /// Edited or replaced. The text, for a file that could be merged as text.
    Changed(Option<String>),
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictDetails {
    pub file: ConflictFile,
    pub kind: ConflictKind,
    pub origin: ConflictOrigin,
    pub base: Option<SideVersion>,
    pub ours: Option<SideVersion>,
    pub theirs: Option<SideVersion>,
    pub rename: Option<RenameConflict>,
    /// When only one side still has the file: what that side did to it, as lines starting with `+`, `-` or a space.
    pub change: Option<String>,
    /// For a rename, whether either of the new names was touched.
    pub on_disk: OnDisk,
    /// The commit checked out in the folder of a submodule.
    pub checked_out: Option<CommitTitle>,
    /// See `Repository::conflict_version`; covers all names of a rename.
    pub version: String,
}

impl Repository {
    pub fn conflict_details(&self, path: &str) -> Result<ConflictDetails> {
        // Taken before reading: a change in between makes the resolution stale rather than wrong
        let own_version = self.conflict_version(path)?;
        let stages = self.stages(path)?;
        let file = self.conflict(path)?;
        let kind = kind(&stages, &file);
        let (origin, trees) = self.conflict_origin(path, stages[2].as_ref().map(|stage| stage.oid.as_str()));
        let mut sides = [None, None, None];
        for (side, stage) in sides.iter_mut().zip(&stages) {
            if let Some(stage) = stage {
                *side = Some(self.side_version(path, stage)?);
            }
        }
        let [base, mut ours, mut theirs] = sides;
        let rename = self.rename_conflict(path, &stages, &trees)?;
        if rename.is_none() {
            let (from_ours, from_theirs) = self.earlier_names(path, &stages, &trees)?;
            for (side, from) in [(&mut ours, from_ours), (&mut theirs, from_theirs)] {
                if let Some(side) = side {
                    side.renamed_from = from;
                }
            }
        }
        let change = match (&stages, kind) {
            ([base, Some(only), None] | [base, None, Some(only)], ConflictKind::Text) => {
                Some(self.change_text(base.as_ref(), only)?)
            }
            _ => None,
        };
        let checked_out = match kind {
            ConflictKind::Submodule => self.checked_out_submodule(path, "HEAD"),
            _ => None,
        };
        let on_disk = if kind == ConflictKind::Submodule {
            let known = [&ours, &theirs].into_iter().flatten().any(|side| {
                side.commit.as_ref().map(|commit| &commit.id) == checked_out.as_ref().map(|now| &now.id)
            });
            // A submodule that is not checked out has nothing to compare
            if known || checked_out.is_none() {
                OnDisk::AsGitLeftIt
            } else {
                OnDisk::Changed(None)
            }
        } else {
            self.on_disk(path, &stages, &file, kind)?
        };
        let (version, on_disk) = match &rename {
            Some(rename) => {
                let version = self.rename_version(rename)?;
                let mut on_disk = OnDisk::AsGitLeftIt;
                for name in [&rename.ours, &rename.theirs] {
                    let now = self.on_disk(name, &self.stages(name)?, &file, kind)?;
                    if now != OnDisk::AsGitLeftIt {
                        on_disk = now;
                    }
                }
                (version, on_disk)
            }
            None => (own_version, on_disk),
        };
        Ok(ConflictDetails {
            file,
            kind,
            origin,
            base,
            ours,
            theirs,
            rename,
            change,
            on_disk,
            checked_out,
            version,
        })
    }

    fn side_version(&self, path: &str, stage: &Stage) -> Result<SideVersion> {
        if stage.mode == "160000" {
            return Ok(SideVersion {
                commit: Some(
                    self.checked_out_submodule(path, &stage.oid)
                        .unwrap_or(CommitTitle {
                            id: stage.oid.clone(),
                            subject: String::new(),
                        }),
                ),
                ..SideVersion::default()
            });
        }
        let size = self.git().args(["cat-file", "-s", &stage.oid]).run()?.line();
        let link = match stage.mode.as_str() {
            "120000" => Some(self.git().args(["cat-file", "blob", &stage.oid]).run()?.text()),
            _ => None,
        };
        Ok(SideVersion {
            size: size.parse().unwrap_or(0),
            link,
            ..SideVersion::default()
        })
    }

    /// `None` when the submodule is not checked out or lacks the commit.
    fn checked_out_submodule(&self, path: &str, revision: &str) -> Option<CommitTitle> {
        let folder = self.root().join(path);
        // Without its own repository, git would answer for the outer one
        fs::symlink_metadata(folder.join(".git")).ok()?;
        let output = Git::at(folder)
            .args([
                "log",
                "-1",
                "--no-show-signature",
                "--format=%H%n%s",
                revision,
                "--",
            ])
            .output()
            .ok()
            .filter(|output| output.code == 0)?
            .text();
        let (id, subject) = output.split_once('\n')?;
        Some(CommitTitle {
            id: id.to_owned(),
            subject: subject.trim_end().to_owned(),
        })
    }

    /// The three names, when `path` is one of the names of a file that both sides renamed differently.
    fn rename_conflict(&self, path: &str, stages: &Stages, trees: &Trees) -> Result<Option<RenameConflict>> {
        let (Some(base), Some(our_tree), Some(their_tree)) = (&trees.base, &trees.ours, &trees.theirs) else {
            return Ok(None);
        };
        // Each name is known to one version only
        if stages.iter().flatten().count() != 1 {
            return Ok(None);
        }
        let ours = self.renames_between(base, our_tree)?;
        let theirs = self.renames_between(base, their_tree)?;
        let find = |renames: &[(String, String)], by_new: bool, name: &str| {
            renames
                .iter()
                .find(|(old, new)| name == if by_new { new } else { old })
                .cloned()
        };
        let old = match stages {
            [Some(_), None, None] => Some(path.to_owned()),
            [None, Some(_), None] => find(&ours, true, path).map(|(old, _)| old),
            _ => find(&theirs, true, path).map(|(old, _)| old),
        };
        let Some(old) = old else {
            return Ok(None);
        };
        let (Some((_, ours)), Some((_, theirs))) = (find(&ours, false, &old), find(&theirs, false, &old))
        else {
            return Ok(None);
        };
        // The other names may have been decided already
        let open = |path: &str| self.stages(path).is_ok();
        if ours == theirs || !open(&old) || !open(&ours) || !open(&theirs) {
            return Ok(None);
        }
        Ok(Some(RenameConflict { old, ours, theirs }))
    }

    /// Old and new names of the files renamed between two versions.
    fn renames_between(&self, from: &str, to: &str) -> Result<Vec<(String, String)>> {
        let output = self
            .git()
            // The same limit as for a merge, so both find the same
            .args([
                "diff-tree",
                "-r",
                "-z",
                "-M",
                "-l7000",
                "--diff-filter=R",
                "--name-status",
            ])
            .args([from, to])
            .run()?;
        // Status, old name and new name of each
        let mut fields = nul_split(&output.stdout).map(|field| field.text());
        let mut renames = vec![];
        while let (Some(_), Some(old), Some(new)) = (fields.next(), fields.next(), fields.next()) {
            renames.push((old, new));
        }
        Ok(renames)
    }

    /// What the file was called before our and before their side renamed it to `path`.
    fn earlier_names(
        &self,
        path: &str,
        stages: &Stages,
        trees: &Trees,
    ) -> Result<(Option<String>, Option<String>)> {
        let none = Ok((None, None));
        let Some(base) = &trees.base else {
            return none;
        };
        // Comparing whole versions takes a while, so only when the name is new
        if self.entry_at(base, path)?.is_some() {
            return none;
        }
        let find = |tree: &Option<String>| -> Result<Option<String>> {
            let Some(tree) = tree else {
                return Ok(None);
            };
            Ok(self
                .renames_between(base, tree)?
                .into_iter()
                .find(|(_, new)| new == path)
                .map(|(old, _)| old))
        };
        let side = |stage: &Option<Stage>, tree: &Option<String>| match stage {
            Some(_) => find(tree),
            None => Ok(None),
        };
        Ok((side(&stages[1], &trees.ours)?, side(&stages[2], &trees.theirs)?))
    }

    fn entry_at(&self, tree: &str, path: &str) -> Result<Option<Stage>> {
        let output = self
            .git()
            .args([
                "--literal-pathspecs",
                "ls-tree",
                "-z",
                "--full-tree",
                tree,
                "--",
                path,
            ])
            .run()?
            .text();
        Ok(output.split('\0').find_map(|record| {
            let (head, name) = record.split_once('\t')?;
            let mut fields = head.split(' ');
            let (mode, _, oid) = (fields.next()?, fields.next()?, fields.next()?);
            (name == path).then(|| Stage {
                mode: mode.to_owned(),
                oid: oid.to_owned(),
            })
        }))
    }

    /// What the side that kept the file changed in it; all of it when the file is new.
    fn change_text(&self, base: Option<&Stage>, only: &Stage) -> Result<String> {
        let cut = |lines: &mut dyn Iterator<Item = String>| {
            let mut text = String::new();
            for (ix, line) in lines.enumerate() {
                if ix == MAX_CHANGE_LINES {
                    text.push('…');
                    break;
                }
                text.push_str(&line);
                text.push('\n');
            }
            text
        };
        let Some(base) = base else {
            let text = self.git().args(["cat-file", "blob", &only.oid]).run()?.text();
            return Ok(cut(&mut text.lines().map(|line| format!("+{line}"))));
        };
        let text = self
            .git()
            .args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                &base.oid,
                &only.oid,
                "--",
            ])
            .run()?
            .text();
        // The header names objects instead of files, which says nothing here
        Ok(cut(&mut text
            .lines()
            .skip_while(|line| !line.starts_with("@@"))
            .filter(|line| !line.starts_with("@@"))
            .map(str::to_owned)))
    }

    fn on_disk(
        &self,
        path: &str,
        stages: &Stages,
        file: &ConflictFile,
        kind: ConflictKind,
    ) -> Result<OnDisk> {
        let full = self.root().join(path);
        let metadata = match fs::symlink_metadata(&full) {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let [_, ours, theirs] = stages;
        let Some(metadata) = metadata else {
            return Ok(match (ours, theirs) {
                (None, None) => OnDisk::AsGitLeftIt,
                _ => OnDisk::Deleted,
            });
        };
        if kind == ConflictKind::Link {
            let target = fs::read_link(&full).ok();
            let target = target.as_ref().map(|target| target.to_string_lossy());
            for stage in [ours, theirs].into_iter().flatten() {
                let known = self.git().args(["cat-file", "blob", &stage.oid]).run()?.text();
                if target.as_deref() == Some(known.as_str()) {
                    return Ok(OnDisk::AsGitLeftIt);
                }
            }
            return Ok(OnDisk::Changed(None));
        }
        if !metadata.is_file() {
            return Ok(OnDisk::Changed(None));
        }
        if let (ConflictKind::Text, Some(_), Some(_)) = (kind, ours, theirs) {
            return self.merged_on_disk(path, stages, file);
        }
        // Git leaves the version of one side
        let object = self.git().args(["hash-object", "--", path]).run()?.line();
        if [ours, theirs]
            .into_iter()
            .flatten()
            .any(|stage| stage.oid == object)
        {
            return Ok(OnDisk::AsGitLeftIt);
        }
        Ok(OnDisk::Changed(None))
    }

    /// Whether a file with conflict markers still is what Git wrote. Labels, the marker style and line endings do not
    /// matter, and neither does how finely Git divided the conflicts.
    fn merged_on_disk(&self, path: &str, stages: &Stages, file: &ConflictFile) -> Result<OnDisk> {
        let Ok(text) = String::from_utf8(fs::read(self.root().join(path))?) else {
            return Ok(OnDisk::Changed(None));
        };
        let found = both_sides(&parse_merged(&text, 7, false));
        if found == both_sides(&file.parts) {
            return Ok(OnDisk::AsGitLeftIt);
        }
        // Merging compares the texts in another way than `git merge-file` does, which rarely makes a difference
        let read = |stage: &Option<Stage>| -> Result<Option<String>> {
            stage
                .as_ref()
                .map(|stage| Ok(self.git().args(["cat-file", "blob", &stage.oid]).run()?.text()))
                .transpose()
        };
        let [base, ours, theirs] = stages;
        let (ours, theirs) = (read(ours)?.unwrap_or_default(), read(theirs)?.unwrap_or_default());
        // Older versions of Git lack the option
        if let Ok(parts) = self.merge_texts(read(base)?, &ours, &theirs, Some("histogram"))
            && found == both_sides(&parts)
        {
            return Ok(OnDisk::AsGitLeftIt);
        }
        Ok(OnDisk::Changed(Some(keep_line_endings(text, file))))
    }

    /// Whether deciding on the basis of `details` would still find what they describe.
    pub fn conflict_is_current(&self, details: &ConflictDetails, version: &str) -> Result<bool> {
        let now = match &details.rename {
            Some(rename) => self.rename_version(rename),
            None => self.conflict_version(&details.file.path),
        };
        match now {
            Ok(now) => Ok(now == version),
            // Decided by someone else
            Err(error) if error.code == ErrorCode::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn rename_version(&self, rename: &RenameConflict) -> Result<String> {
        let mut version = String::new();
        for path in [&rename.old, &rename.ours, &rename.theirs] {
            version.push_str(&self.conflict_version(path)?);
        }
        Ok(version)
    }

    /// Decides under which name a file goes on that both sides renamed. When both also changed the same place in it, an
    /// ordinary conflict under the chosen name is left.
    pub fn resolve_rename(
        &self,
        rename: &RenameConflict,
        choice: RenameChoice,
        expected: &str,
    ) -> Result<()> {
        let RenameConflict { old, ours, theirs } = rename;
        self.mutate("conflict.resolve", old, |git| {
            if self.rename_version(rename)? != expected {
                return Err(GitError::stale(format!("the conflicted file {old}")));
            }
            let their_stage = self.stages(theirs)?[2].take();
            let (_, trees) =
                self.conflict_origin(theirs, their_stage.as_ref().map(|stage| stage.oid.as_str()));
            // The index has a merged version under both names, possibly with markers inside
            let original = |tree: &Option<String>, path: &str| -> Result<Stage> {
                tree.as_ref()
                    .map(|tree| self.entry_at(tree, path))
                    .transpose()?
                    .flatten()
                    .ok_or_else(|| GitError::stale(format!("the conflicted file {path}")))
            };
            let base = original(&trees.base, old)?;
            let our_file = original(&trees.ours, ours)?;
            let their_file = original(&trees.theirs, theirs)?;
            let none = "0".repeat(base.oid.len());
            let mut index: String = [old, ours, theirs]
                .map(|path| format!("0 {none}\t{path}\0"))
                .concat();
            let entry = |stage: &Stage, number: u8, path: &str| {
                format!("{} {} {number}\t{path}\0", stage.mode, stage.oid)
            };
            let update = |index: String| {
                self.git()
                    .writes()
                    .args(["update-index", "--add", "-z", "--index-info"])
                    .stdin(index)
                    .run()
            };
            let checkout = |options: &[&str], paths: &[&String]| {
                self.git().writes().args(options).arg("--").args(paths).run()
            };
            let (name, other) = match choice {
                RenameChoice::Both => {
                    index.push_str(&entry(&our_file, 0, ours));
                    index.push_str(&entry(&their_file, 0, theirs));
                    update(index)?;
                    checkout(&["checkout-index", "-f", "-u"], &[ours, theirs])?;
                    return Ok(());
                }
                RenameChoice::Ours => (ours, theirs),
                RenameChoice::Theirs => (theirs, ours),
            };
            for (number, stage) in [(1, &base), (2, &our_file), (3, &their_file)] {
                index.push_str(&entry(stage, number, name));
            }
            update(index)?;
            let leftover = self.root().join(other);
            if fs::symlink_metadata(&leftover).is_ok_and(|metadata| !metadata.is_dir()) {
                fs::remove_file(leftover)?;
            }
            let merged = self.conflict(name)?;
            if merged.binary {
                git.args(["--literal-pathspecs", "checkout", "-q", "--ours", "--", name])
                    .run()?;
                return Ok(());
            }
            let clean: Option<String> = merged
                .parts
                .iter()
                .map(|part| match part {
                    ConflictPart::Common { text } => Some(text.as_str()),
                    ConflictPart::Conflict { .. } => None,
                })
                .collect();
            let Some(text) = clean else {
                git.args(["--literal-pathspecs", "checkout", "-q", "--merge", "--", name])
                    .run()?;
                return Ok(());
            };
            let mode = super::merged_mode(&Some(base), &Some(our_file), &Some(their_file));
            let oid = git
                // The text comes from objects, so it is already in the form that is stored
                .args(["hash-object", "-w", "--stdin", "--no-filters"])
                .stdin(text)
                .run()?
                .line();
            update(entry(&Stage { mode, oid }, 0, name))?;
            checkout(&["checkout-index", "-f", "-u"], &[name])?;
            Ok(())
        })
    }
}

fn kind(stages: &Stages, file: &ConflictFile) -> ConflictKind {
    let has = |mode: &str| stages.iter().flatten().any(|stage| stage.mode == mode);
    if has("160000") {
        ConflictKind::Submodule
    } else if has("120000") {
        ConflictKind::Link
    } else if file.binary {
        ConflictKind::Binary
    } else {
        ConflictKind::Text
    }
}

/// The file as it would be with all conflicts decided for one side, for each side.
fn both_sides(parts: &[ConflictPart]) -> [String; 2] {
    let (mut all_ours, mut all_theirs) = (String::new(), String::new());
    for part in parts {
        let (ours, theirs) = match part {
            ConflictPart::Common { text } => (text, text),
            ConflictPart::Conflict { ours, theirs, .. } => (ours, theirs),
        };
        for (whole, piece) in [(&mut all_ours, ours), (&mut all_theirs, theirs)] {
            whole.push_str(piece);
            if !piece.is_empty() && !piece.ends_with('\n') {
                whole.push('\n');
            }
        }
    }
    [all_ours, all_theirs].map(|text| text.replace("\r\n", "\n"))
}
