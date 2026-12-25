//! The versions of a text cut into sections that are the same or differ.

use std::{collections::BTreeMap, ops::Range, sync::Arc};

use super::lines::{LineEdit, line_edits, starts};
use crate::{
    conflict::{changed_words, leftover, merge_words},
    model::{ConflictFile, ConflictPart},
};

/// Longer sections are not combined or marked word by word: nobody would check the outcome.
const MAX_WORDS_BYTES: usize = 64 << 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// What a section of the result is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Left,
    Right,
    /// Both, the left side first.
    Both,
    /// Both, the right side first.
    BothReversed,
    /// The common ancestor, which undoes what both sides did. Nothing when two versions are merged without one.
    Neither,
    /// Both sides changed different words of the same lines.
    Words,
}

/// What happened to the lines of a section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Same,
    /// Only this side changed them, so there is nothing to ask.
    Changed(Side),
    /// Both sides made the same change.
    Agreed,
    /// Both sides changed them, each in its own way.
    Conflict,
    /// Two versions differ and no common ancestor tells which one is newer.
    Differs,
}

/// A part of one version.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Span {
    pub bytes: Range<usize>,
    pub lines: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub kind: Kind,
    pub left: Span,
    pub right: Span,
    /// The same lines in the common ancestor, if there is one.
    pub base: Option<Span>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    base: Option<Version>,
    left: Version,
    right: Version,
    sections: Vec<Section>,
    /// Names of the two sides, for the markers around what is still open.
    labels: [String; 2],
    /// What comes out of combining the words of both sides, for the conflicts where that works.
    words: BTreeMap<usize, String>,
}

/// Text that something else follows, so it must end with a newline.
fn push_lines(target: &mut String, text: &str) {
    target.push_str(text);
    if !text.is_empty() && !text.ends_with('\n') {
        target.push('\n');
    }
}

/// Where a place between two old lines went, for a place outside of every edit.
fn shifted(at: usize, edit: Option<&LineEdit>) -> usize {
    edit.map_or(at, |(old, new)| at - old.end + new.end)
}

/// One version with the places where its lines begin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Version {
    text: Arc<str>,
    starts: Vec<usize>,
}

impl Version {
    fn new(text: impl Into<Arc<str>>) -> Self {
        let text = text.into();
        Self {
            starts: starts(&text),
            text,
        }
    }

    fn line(&self, line: usize) -> &str {
        &self.text[self.starts[line]..self.starts[line + 1]]
    }

    fn lines(&self) -> usize {
        self.starts.len() - 1
    }

    fn span(&self, lines: Range<usize>) -> Span {
        Span {
            bytes: self.starts[lines.start]..self.starts[lines.end],
            lines,
        }
    }
}

impl Plan {
    /// Two versions without a common ancestor. Every difference is a choice.
    pub fn two_way(left: impl Into<Arc<str>>, right: impl Into<Arc<str>>) -> Self {
        Self::of_two(left.into(), right.into(), Kind::Differs)
    }

    /// Two versions of a file that both sides added. Nothing tells which lines are right, so all differences are open.
    pub fn unrelated(left: impl Into<Arc<str>>, right: impl Into<Arc<str>>, labels: [String; 2]) -> Self {
        Self {
            labels,
            ..Self::of_two(left.into(), right.into(), Kind::Conflict)
        }
    }

    fn of_two(left: Arc<str>, right: Arc<str>, differing: Kind) -> Self {
        let edits = line_edits(&left, &right);
        let (left, right) = (Version::new(left), Version::new(right));
        let mut sections = vec![];
        let mut push = |kind, ours: Range<usize>, theirs: Range<usize>| {
            if !ours.is_empty() || !theirs.is_empty() {
                sections.push(Section {
                    kind,
                    left: left.span(ours),
                    right: right.span(theirs),
                    base: None,
                });
            }
        };
        let (mut a, mut b) = (0, 0);
        for (old, new) in edits {
            push(Kind::Same, a..old.start, b..new.start);
            (a, b) = (old.end, new.end);
            push(differing, old, new);
        }
        push(Kind::Same, a..left.lines(), b..right.lines());
        Self {
            left,
            right,
            sections,
            ..Self::default()
        }
    }

    /// Two versions and what both began as. Changes that touch each other are a conflict, as they are for Git.
    pub fn three_way(
        base: impl Into<Arc<str>>,
        left: impl Into<Arc<str>>,
        right: impl Into<Arc<str>>,
        labels: [String; 2],
    ) -> Self {
        let (base, left, right) = (base.into(), left.into(), right.into());
        let (ours, theirs) = crate::diff::join(|| line_edits(&base, &left), || line_edits(&base, &right));
        let (base, left, right) = (Version::new(base), Version::new(left), Version::new(right));
        let mut sections = vec![];
        let mut push = |kind, old: Range<usize>, one: Range<usize>, other: Range<usize>| {
            if !old.is_empty() || !one.is_empty() || !other.is_empty() {
                sections.push(Section {
                    kind,
                    left: left.span(one),
                    right: right.span(other),
                    base: Some(base.span(old)),
                });
            }
        };
        let (mut a, mut b, mut at) = (0, 0, 0);
        // The edits before `a` and `b`, which say how far the lines of each side have moved
        let before = |edits: &[LineEdit], next: usize, line| shifted(line, edits[..next].last());
        while let Some(start) = [ours.get(a), theirs.get(b)]
            .into_iter()
            .flatten()
            .map(|(old, _)| old.start)
            .min()
        {
            let from = [before(&ours, a, start), before(&theirs, b, start)];
            push(
                Kind::Same,
                at..start,
                before(&ours, a, at)..from[0],
                before(&theirs, b, at)..from[1],
            );
            let first = (a, b);
            let mut end = start;
            loop {
                if let Some((old, _)) = ours.get(a).filter(|(old, _)| old.start <= end) {
                    end = end.max(old.end);
                    a += 1;
                } else if let Some((old, _)) = theirs.get(b).filter(|(old, _)| old.start <= end) {
                    end = end.max(old.end);
                    b += 1;
                } else {
                    break;
                }
            }
            let (ours_now, theirs_now) = (from[0]..before(&ours, a, end), from[1]..before(&theirs, b, end));
            let kind = match (a > first.0, b > first.1) {
                (true, false) => Kind::Changed(Side::Left),
                (false, true) => Kind::Changed(Side::Right),
                _ => {
                    let one = left.span(ours_now.clone()).bytes;
                    let other = right.span(theirs_now.clone()).bytes;
                    if left.text[one] == right.text[other] {
                        Kind::Agreed
                    } else {
                        Kind::Conflict
                    }
                }
            };
            push(kind, start..end, ours_now, theirs_now);
            at = end;
        }
        push(
            Kind::Same,
            at..base.lines(),
            before(&ours, a, at)..left.lines(),
            before(&theirs, b, at)..right.lines(),
        );
        Self {
            base: Some(base),
            left,
            right,
            sections,
            labels,
            words: BTreeMap::new(),
        }
        .with_words()
    }

    /// The parts of a conflicted file as Git merged it, one section for each. What Git combined by itself is the same
    /// on both sides here.
    pub fn of_conflict(file: &ConflictFile) -> Self {
        let (mut base, mut left, mut right) = (String::new(), String::new(), String::new());
        let has_base = |part: &ConflictPart| matches!(part, ConflictPart::Conflict { base: Some(_), .. });
        let mut sections = vec![];
        let mut lines = [0; 3];
        let mut add = |target: &mut String, version: usize, text: &str| {
            let start = target.len();
            target.push_str(text);
            let first = lines[version];
            lines[version] += text.lines().count();
            Span {
                bytes: start..target.len(),
                lines: first..lines[version],
            }
        };
        for part in &file.parts {
            sections.push(match part {
                ConflictPart::Common { text } => Section {
                    kind: Kind::Same,
                    left: add(&mut left, 0, text),
                    right: add(&mut right, 1, text),
                    base: None,
                },
                ConflictPart::Conflict {
                    ours,
                    base: old,
                    theirs,
                } => Section {
                    kind: Kind::Conflict,
                    left: add(&mut left, 0, ours),
                    right: add(&mut right, 1, theirs),
                    base: old.as_ref().map(|old| add(&mut base, 2, old)),
                },
            });
        }
        Self {
            base: file.parts.iter().any(has_base).then(|| Version::new(base)),
            left: Version::new(left),
            right: Version::new(right),
            sections,
            labels: [file.ours_label.clone(), file.theirs_label.clone()],
            words: BTreeMap::new(),
        }
        .with_words()
    }

    fn with_words(mut self) -> Self {
        let combined = |section: usize| {
            let base = self.base_text(section)?;
            let (left, right) = (self.text(Side::Left, section), self.text(Side::Right, section));
            let is_small = [base, left, right]
                .iter()
                .all(|text| text.len() <= MAX_WORDS_BYTES);
            is_small.then(|| merge_words(base, left, right)).flatten()
        };
        self.words = (0..self.sections.len())
            .filter(|section| self.sections[*section].kind == Kind::Conflict)
            .filter_map(|section| Some((section, combined(section)?)))
            .collect();
        self
    }

    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    fn version(&self, side: Side) -> &Version {
        match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }

    pub fn whole(&self, side: Side) -> &Arc<str> {
        &self.version(side).text
    }

    /// How many lines a version has.
    pub fn line_count(&self, side: Side) -> usize {
        self.version(side).lines()
    }

    pub fn has_base(&self) -> bool {
        self.base.is_some()
    }

    /// Whether there is anything the user has to decide.
    pub fn has_conflicts(&self) -> bool {
        self.sections.iter().any(|section| section.kind == Kind::Conflict)
    }

    pub fn span(&self, side: Side, section: usize) -> &Span {
        let section = &self.sections[section];
        match side {
            Side::Left => &section.left,
            Side::Right => &section.right,
        }
    }

    pub fn text(&self, side: Side, section: usize) -> &str {
        &self.whole(side)[self.span(side, section).bytes.clone()]
    }

    pub fn base_text(&self, section: usize) -> Option<&str> {
        let span = self.sections[section].base.as_ref()?;
        Some(&self.base.as_ref()?.text[span.bytes.clone()])
    }

    pub fn has_words(&self, section: usize) -> bool {
        self.words.contains_key(&section)
    }

    /// Whether a section can be decided this way.
    pub fn offers(&self, section: usize, choice: Choice) -> bool {
        match choice {
            Choice::Words => self.has_words(section),
            Choice::Neither => {
                self.sections[section].base.is_some() || self.sections[section].kind == Kind::Differs
            }
            _ => true,
        }
    }

    /// What a section is before anybody decided. `None` leaves it open.
    pub fn initial(&self, section: usize) -> Option<Choice> {
        match self.sections[section].kind {
            Kind::Same | Kind::Agreed | Kind::Changed(Side::Left) => Some(Choice::Left),
            Kind::Changed(Side::Right) | Kind::Differs => Some(Choice::Right),
            Kind::Conflict => None,
        }
    }

    /// The lines a section has in the result. Open ones keep standard markers, so editing starts from something
    /// familiar.
    pub fn section_text(&self, section: usize, choice: Option<Choice>) -> String {
        let (left, right) = (self.text(Side::Left, section), self.text(Side::Right, section));
        let mut text = String::new();
        match choice {
            Some(Choice::Left) => text.push_str(left),
            Some(Choice::Right) => text.push_str(right),
            Some(Choice::Neither) => text.push_str(self.base_text(section).unwrap_or_default()),
            Some(Choice::Words) => {
                text.push_str(self.words.get(&section).map(String::as_str).unwrap_or_default());
            }
            Some(Choice::Both | Choice::BothReversed) => {
                let (first, second) = if choice == Some(Choice::Both) {
                    (left, right)
                } else {
                    (right, left)
                };
                if second.is_empty() {
                    text.push_str(first);
                } else {
                    push_lines(&mut text, first);
                    text.push_str(second);
                }
            }
            None => {
                // The markers go the same way as the lines around them
                let end = if left.contains("\r\n") || right.contains("\r\n") {
                    "\r\n"
                } else {
                    "\n"
                };
                text.push_str(&format!("<<<<<<< {}{end}", self.labels[0]));
                push_lines(&mut text, left);
                text.push_str(&format!("======={end}"));
                push_lines(&mut text, right);
                text.push_str(&format!(">>>>>>> {}{end}", self.labels[1]));
            }
        }
        text
    }

    /// Lines of a result, from 1, that still hold a conflict marker which none of the versions has.
    pub fn leftover_markers(&self, text: &str) -> Vec<usize> {
        leftover(text, || {
            [Some(&self.left), self.base.as_ref(), Some(&self.right)]
                .into_iter()
                .flatten()
                .map(|version| version.text.as_ref())
        })
    }

    /// The words that differ in some lines of a section, in bytes of the whole text of that side. Compared with the
    /// common ancestor when there is one, otherwise with the other side: line by line while both have as many, and as
    /// a whole for short sections.
    pub fn words_in(&self, side: Side, section: usize, lines: Range<usize>) -> Vec<Range<usize>> {
        let known = &self.sections[section];
        let own = self.version(side);
        let (other, theirs) = match (&self.base, &known.base, side) {
            (Some(base), Some(span), _) if !span.lines.is_empty() => (base, span),
            (_, _, Side::Left) => (&self.right, &known.right),
            (_, _, Side::Right) => (&self.left, &known.left),
        };
        let mine = self.span(side, section);
        // Where everything is new there is nothing to point out
        if mine.lines.is_empty() || theirs.lines.is_empty() {
            return vec![];
        }
        let marked = |at: usize, old: &str, new: &str| {
            let words = if old.len().max(new.len()) > MAX_WORDS_BYTES {
                vec![]
            } else {
                changed_words(old, new)
            };
            words.into_iter().map(move |word| at + word.start..at + word.end)
        };
        if mine.lines.len() != theirs.lines.len() {
            let (old, new) = (&other.text[theirs.bytes.clone()], self.text(side, section));
            return marked(mine.bytes.start, old, new).collect();
        }
        let lines = lines.start.max(mine.lines.start)..lines.end.min(mine.lines.end);
        lines
            .flat_map(|line| {
                let counterpart = theirs.lines.start + (line - mine.lines.start);
                marked(own.starts[line], other.line(counterpart), own.line(line))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels() -> [String; 2] {
        ["left".into(), "right".into()]
    }

    fn kinds(plan: &Plan) -> Vec<Kind> {
        plan.sections().iter().map(|section| section.kind).collect()
    }

    #[test]
    fn two_versions_are_cut_where_they_differ() {
        let plan = Plan::two_way("a\nb\nc\n", "a\nB\nc\nd");
        assert_eq!(
            kinds(&plan),
            [Kind::Same, Kind::Differs, Kind::Same, Kind::Differs]
        );
        assert_eq!(plan.span(Side::Left, 3).lines, 3..3);
        assert_eq!(plan.text(Side::Right, 3), "d");
        assert!(plan.offers(1, Choice::Neither) && !plan.offers(1, Choice::Words));
        assert!(Plan::two_way("", "").sections().is_empty());
        assert_eq!(kinds(&Plan::two_way("", "a")), [Kind::Differs]);
    }

    #[test]
    fn one_sided_changes_are_told_from_conflicts() {
        let base = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
        let left = "one\n2\n3\n4\nfive\n6\n7\n8!\n9\n";
        let right = "1\n2\ntwo and a half\n3\n4\nFIVE\n6\n7\n8!\n9\n";
        let plan = Plan::three_way(base, left, right, labels());
        assert_eq!(
            kinds(&plan),
            [
                Kind::Changed(Side::Left),
                Kind::Same,
                Kind::Changed(Side::Right),
                Kind::Same,
                Kind::Conflict,
                Kind::Same,
                Kind::Agreed,
                Kind::Same
            ]
        );
        assert_eq!(plan.base_text(4), Some("5\n"));
        assert_eq!(plan.base_text(2), Some(""));
        assert_eq!(plan.initial(2), Some(Choice::Right));
        assert_eq!(plan.initial(4), None);
    }

    #[test]
    fn changes_that_touch_are_one_conflict() {
        let plan = Plan::three_way("a\nb\nc\nd\n", "A\nb\nc\nd\n", "a\nB\nc\nd\n", labels());
        assert_eq!(kinds(&plan), [Kind::Conflict, Kind::Same]);
        assert_eq!(plan.text(Side::Left, 0), "A\nb\n");
        let apart = Plan::three_way("a\nb\nc\n", "A\nb\nc\n", "a\nb\nC\n", labels());
        assert_eq!(
            kinds(&apart),
            [Kind::Changed(Side::Left), Kind::Same, Kind::Changed(Side::Right)]
        );
    }

    #[test]
    fn words_that_differ_are_marked_in_both_versions() {
        let plan = Plan::two_way("x\nlet a = 1;\n", "x\nlet b = 1;\n");
        let marked = |side| {
            let words = plan.words_in(side, 1, 0..9).into_iter();
            words
                .map(|word| plan.whole(side)[word].to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(marked(Side::Left), ["a"]);
        assert_eq!(marked(Side::Right), ["b"]);
        // Nothing to compare with
        assert!(
            Plan::two_way("", "new\n")
                .words_in(Side::Right, 0, 0..1)
                .is_empty()
        );
    }

    #[test]
    fn both_sides_can_go_in_either_order() {
        let plan = Plan::two_way("one", "two\n");
        assert_eq!(plan.section_text(0, Some(Choice::Both)), "one\ntwo\n");
        assert_eq!(plan.section_text(0, Some(Choice::BothReversed)), "two\none");
        assert_eq!(plan.section_text(0, Some(Choice::Neither)), "");
        let added = Plan::two_way("", "new");
        assert_eq!(added.section_text(0, Some(Choice::BothReversed)), "new");
    }
}
