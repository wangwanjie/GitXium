//! A diff prepared for reading: together with the unchanged rest of the file, and in the encoding of the file.
//!
//! `FileView::diff` keeps the hunks of the default options, so that chosen lines still mean the same to `index`.

use encoding_rs::Encoding;

use crate::{
    content::MAX_LIMIT,
    diff::{Reading, join},
    encoding::{self, is_wide},
    error::{ErrorCode, Result},
    model::{ChangeKind, DiffLine, DiffOptions, DiffSource, FileDiff, Hunk, LineKind},
    pairs,
    repo::Repository,
    runner::Cancel,
};

/// More context than any file that is shown as a whole has lines.
const EVERYTHING: u32 = 10_000_000;
/// Larger files are only shown around their changes.
pub const WHOLE_LINES: usize = 100_000;
pub(crate) const WHOLE_BYTES: u64 = 16 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileView {
    pub diff: FileDiff,
    /// The same change with every unchanged line around it.
    pub whole: Option<Vec<Hunk>>,
    /// There are unchanged lines, but too many to have them at hand.
    pub too_large: bool,
    /// The encoding the text was read in, unless it is plain UTF-8.
    pub encoding: Option<&'static str>,
    /// Nobody named the encoding: it follows from the content.
    pub guessed: bool,
}

impl FileView {
    /// Everything there is to show: the whole file where it is known, otherwise the hunks.
    pub fn hunks(&self) -> &[Hunk] {
        self.whole.as_deref().unwrap_or(&self.diff.hunks)
    }

    pub(crate) fn plain(diff: FileDiff) -> Self {
        Self {
            diff,
            whole: None,
            too_large: false,
            encoding: None,
            guessed: false,
        }
    }

    /// Adds the version with all lines, provided it still is the same change.
    pub(crate) fn with_whole(mut self, whole: Option<FileDiff>) -> Self {
        if !has_rest(&self.diff) {
            return self;
        }
        match whole {
            Some(whole) if !whole.truncated => {
                // The file may have been saved between the two reads; the next refresh is on its way then
                if changed(&whole.hunks).eq(changed(&self.diff.hunks)) {
                    self.whole = Some(whole.hunks);
                }
            }
            _ => self.too_large = true,
        }
        self
    }
}

/// Added and deleted files have no unchanged lines, and nothing is certain about a diff that was cut.
fn has_rest(diff: &FileDiff) -> bool {
    let new = matches!(
        diff.change.kind,
        ChangeKind::Added | ChangeKind::Untracked | ChangeKind::Deleted
    );
    !new && !diff.hunks.is_empty() && !diff.truncated && !diff.change.is_submodule
}

fn changed(hunks: &[Hunk]) -> impl Iterator<Item = &DiffLine> {
    let lines = hunks.iter().flat_map(|hunk| &hunk.lines);
    lines.filter(|line| line.kind != LineKind::Context)
}

/// The same options, but for the whole file.
pub(crate) fn whole_options(options: DiffOptions) -> DiffOptions {
    DiffOptions {
        context: EVERYTHING,
        max_lines: WHOLE_LINES,
        ..options
    }
}

impl Repository {
    /// The diff of one file for reading. Without an encoding, text that is not UTF-8 is read as what it looks like.
    pub fn file_view(
        &self,
        source: &DiffSource,
        path: &str,
        options: DiffOptions,
        encoding: Option<&str>,
    ) -> Result<FileView> {
        let chosen = encoding.map(encoding::find).transpose()?;
        let bytewise = chosen.filter(|encoding| *encoding != encoding_rs::UTF_8 && !is_wide(encoding));
        let view = self.bytewise_view(
            source,
            path,
            Reading {
                options,
                encoding: bytewise,
            },
        )?;
        if view.diff.change.is_submodule {
            return Ok(view);
        }
        if view.diff.binary || chosen.is_some_and(is_wide) {
            let wide = self.converted_view(source, &view.diff, options, chosen)?;
            return Ok(wide.unwrap_or(view));
        }
        if chosen.is_some() || !view.diff.lossy {
            return Ok(FileView {
                encoding: chosen.map(Encoding::name),
                ..view
            });
        }
        let old_path = view.diff.change.old_path.clone();
        let Some(guess) = self.guess_encoding(source, path, old_path.as_deref())? else {
            return Ok(view);
        };
        let reading = Reading {
            options,
            encoding: Some(guess),
        };
        Ok(FileView {
            encoding: Some(guess.name()),
            guessed: true,
            ..self.bytewise_view(source, path, reading)?
        })
    }

    /// Git splits the lines and only their text is decoded, which works for every encoding that keeps ASCII.
    fn bytewise_view(&self, source: &DiffSource, path: &str, reading: Reading) -> Result<FileView> {
        let whole = Reading {
            options: whole_options(reading.options),
            ..reading
        };
        let find = |paths: &[&str]| -> Result<Option<FileDiff>> {
            let found = self.diffs_within(source, whole, paths, WHOLE_BYTES)?;
            Ok(found.and_then(|diffs| diffs.into_iter().find(|diff| diff.change.path == path)))
        };
        // Both at once: the second one is nearly free that way
        let (diff, mut rest) = join(|| self.read_diff(source, path, reading), || find(&[path]));
        let view = FileView::plain(diff?);
        if !has_rest(&view.diff) {
            return Ok(view);
        }
        if let Some(old) = &view.diff.change.old_path {
            // Asked about one name only, Git takes a renamed file for a new one
            rest = find(&[old, path]);
        }
        Ok(view.with_whole(rest?))
    }

    /// For encodings Git takes for binary data: both sides are converted first. `None` when they are no text.
    fn converted_view(
        &self,
        source: &DiffSource,
        diff: &FileDiff,
        options: DiffOptions,
        chosen: Option<&'static Encoding>,
    ) -> Result<Option<FileView>> {
        let change = &diff.change;
        let sides = self.raw_sides(
            source,
            &change.path,
            change.old_path.as_deref(),
            WHOLE_BYTES,
            &Cancel::new(),
        );
        let sides = match sides {
            Ok(sides) => sides,
            // Told by the binary diff itself
            Err(error) if error.code == ErrorCode::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(view) = pairs::converted(sides.old.as_ref(), sides.new.as_ref(), options, chosen)? else {
            return Ok(None);
        };
        let mut converted = diff.clone();
        converted.change.additions = view.diff.change.additions;
        converted.change.deletions = view.diff.change.deletions;
        converted.binary = false;
        converted.lossy = true;
        converted.truncated = view.diff.truncated;
        converted.hunks = view.diff.hunks;
        Ok(Some(FileView {
            diff: converted,
            ..view
        }))
    }

    /// What the new side looks like, or the old one of a deleted file.
    fn guess_encoding(
        &self,
        source: &DiffSource,
        path: &str,
        old_path: Option<&str>,
    ) -> Result<Option<&'static Encoding>> {
        let sides = self.raw_sides(source, path, old_path, MAX_LIMIT, &Cancel::new())?;
        for side in [sides.new, sides.old].into_iter().flatten() {
            let Some(found) = encoding::decode(&side.data, None) else {
                continue;
            };
            if found.encoding != encoding_rs::UTF_8 && !is_wide(found.encoding) {
                return Ok(Some(found.encoding));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{index::LineEdit, model::LineSelection, model::Whitespace, testing::TestRepo};

    fn numbered(count: usize, end: &str) -> String {
        (1..=count).map(|n| format!("line {n}{end}")).collect()
    }

    fn view(repo: &TestRepo, source: DiffSource, path: &str) -> FileView {
        repo.repo
            .file_view(&source, path, DiffOptions::default(), None)
            .unwrap()
    }

    fn sides(hunks: &[Hunk]) -> (String, String) {
        let (mut old, mut new) = (String::new(), String::new());
        for line in hunks.iter().flat_map(|hunk| &hunk.lines) {
            let end = if line.no_newline { "" } else { "\n" };
            if line.kind != LineKind::Added {
                old += &format!("{}{end}", line.text);
            }
            if line.kind != LineKind::Removed {
                new += &format!("{}{end}", line.text);
            }
        }
        (old, new)
    }

    #[test]
    fn the_rest_of_the_file_comes_along_and_the_hunks_stay() {
        for end in ["\n", "\r\n"] {
            for last in ["", "no newline"] {
                let repo = TestRepo::new();
                let old = numbered(100, end) + last;
                let new = old.replace("line 20", "twenty").replace("line 80", "eighty");
                repo.commit("f", &old, "one");
                repo.write("f", &new);
                let view = view(&repo, DiffSource::Unstaged, "f");
                let exact = repo
                    .repo
                    .file_diff(&DiffSource::Unstaged, "f", DiffOptions::default());
                assert_eq!(view.diff, exact.unwrap());
                assert_eq!(view.diff.hunks.len(), 2);
                assert_eq!(sides(view.whole.as_deref().unwrap()), (old, new));
            }
        }
    }

    #[test]
    fn a_hunk_chosen_in_the_view_is_staged_alone() {
        let repo = TestRepo::new();
        let old = numbered(100, "\r\n");
        repo.commit("f", &old, "one");
        repo.write(
            "f",
            old.replace("line 20\r", "twenty\r")
                .replace("line 80\r", "eighty\r"),
        );
        let view = view(&repo, DiffSource::Unstaged, "f");
        let chosen = LineSelection::Hunks(vec![1]);
        repo.repo
            .edit_seen_lines(LineEdit::Stage, "f", &chosen, &view.diff.hunks)
            .unwrap();
        assert_eq!(
            repo.git(&["show", ":f"]) + "\r\n",
            old.replace("line 80\r", "eighty\r")
        );
    }

    #[test]
    fn renamed_files_have_a_rest_and_new_ones_do_not() {
        let repo = TestRepo::new();
        let old = numbered(60, "\n");
        repo.commit("old name", &old, "one");
        repo.git(&["mv", "old name", "new name"]);
        let new = old.replace("line 30\n", "thirty\n");
        repo.write("new name", &new);
        repo.write("added", "one\ntwo\n");
        repo.git(&["add", "-A"]);
        let renamed = view(&repo, DiffSource::Staged, "new name");
        assert_eq!(renamed.diff.change.kind, ChangeKind::Renamed);
        assert_eq!(sides(renamed.whole.as_deref().unwrap()), (old, new));
        let added = view(&repo, DiffSource::Staged, "added");
        assert_eq!((added.whole, added.too_large), (None, false));
    }

    #[test]
    fn huge_files_only_show_their_changes_and_say_so() {
        let repo = TestRepo::new();
        let old = numbered(WHOLE_LINES + 10, "\n");
        repo.commit("f", &old, "one");
        repo.write("f", old.replace("line 50\n", "fifty\n"));
        let view = view(&repo, DiffSource::Unstaged, "f");
        assert_eq!((view.whole.is_none(), view.too_large), (true, true));
        assert_eq!(view.hunks().len(), 1);
    }

    #[test]
    fn whitespace_is_ignored_in_degrees() {
        let repo = TestRepo::new();
        repo.commit("f", "end\namount a b\nnone ab\nreal\n", "one");
        repo.write("f", "end  \r\namount  a   b\nnone a b\nREAL\n");
        let count = |whitespace| {
            let options = DiffOptions {
                whitespace,
                ..DiffOptions::default()
            };
            let view = repo.repo.file_view(&DiffSource::Unstaged, "f", options, None);
            view.unwrap().diff.change.additions
        };
        assert_eq!(count(Whitespace::Exact), Some(4));
        assert_eq!(count(Whitespace::AtLineEnd), Some(3));
        assert_eq!(count(Whitespace::Amount), Some(2));
        assert_eq!(count(Whitespace::All), Some(1));
        let nothing = TestRepo::new();
        nothing.commit("f", "a\n", "one");
        nothing.write("f", "a \n");
        let options = DiffOptions {
            whitespace: Whitespace::AtLineEnd,
            ..DiffOptions::default()
        };
        let view = nothing
            .repo
            .file_view(&DiffSource::Unstaged, "f", options, None)
            .unwrap();
        assert!(view.diff.hunks.is_empty());
    }

    fn added(view: &FileView) -> Vec<&str> {
        changed(view.hunks())
            .filter(|line| line.kind == LineKind::Added)
            .map(|line| line.text.as_str())
            .collect()
    }

    #[test]
    fn other_encodings_are_recognized_or_chosen() {
        for (name, old, new) in [
            (
                "gb18030",
                "第一行文字\n第二行文字\n",
                "第一行文字\n修改后的文字\n",
            ),
            (
                "Shift_JIS",
                "これはテストです\nつぎの行\n",
                "これはテストです\nかわった行\n",
            ),
            ("UTF-16LE", "第一行\r\nsecond\r\n", "第一行\r\nchanged 二\r\n"),
            ("UTF-16BE", "one\ntwo", "one\nthree"),
        ] {
            let encoding = encoding::find(name).unwrap();
            let write = |text: &str| encoding::encode(text, encoding, is_wide(encoding)).unwrap();
            let repo = TestRepo::new();
            repo.write("f", write(old));
            repo.git(&["add", "f"]);
            repo.git(&["commit", "-qm", "one"]);
            repo.write("f", write(new));
            let guessed = view(&repo, DiffSource::Unstaged, "f");
            assert_eq!((guessed.encoding, guessed.guessed), (Some(encoding.name()), true));
            assert!(guessed.diff.lossy && !guessed.diff.binary, "{name}");
            let expected = new.lines().nth(1).unwrap();
            assert_eq!(added(&guessed)[0].trim_end_matches('\r'), expected, "{name}");
            let chosen = repo
                .repo
                .file_view(&DiffSource::Unstaged, "f", DiffOptions::default(), Some(name))
                .unwrap();
            assert_eq!(chosen.diff, guessed.diff);
            assert!(!chosen.guessed);
        }
    }

    #[test]
    fn utf_16_without_a_mark_is_text_once_the_user_says_so() {
        let repo = TestRepo::new();
        let encoding = encoding::find("UTF-16LE").unwrap();
        repo.write("f", encoding::encode("one\ntwo\n", encoding, false).unwrap());
        assert!(view(&repo, DiffSource::Unstaged, "f").diff.binary);
        let read = repo
            .repo
            .file_view(
                &DiffSource::Unstaged,
                "f",
                DiffOptions::default(),
                Some("utf-16le"),
            )
            .unwrap();
        assert_eq!(added(&read), ["one", "two"]);
        assert_eq!(read.diff.change.kind, ChangeKind::Untracked);
        repo.write("bin", b"\x01\0\x02");
        assert!(view(&repo, DiffSource::Unstaged, "bin").diff.binary);
    }
}
