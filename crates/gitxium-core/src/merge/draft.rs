//! Follows a result while it is edited.
//!
//! Choosing replaces the lines of a section in the text, typing changes the text directly, and what is still open is
//! read back from it. So both can be mixed in any order, and one undo history covers everything.

use std::{ops::Range, sync::Arc};

use super::plan::{Choice, Kind, Plan};

/// Looking for the sections in a text that was replaced as a whole stops after this many bytes.
const MAX_SEARCH: usize = 32 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunkState {
    Undecided,
    Chosen(Choice),
    /// The user wrote something of their own.
    Edited,
}

/// Where a section that is not the same everywhere is in the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// Index of the section in the plan.
    pub section: usize,
    pub range: Range<usize>,
    pub state: HunkState,
}

/// Text to put into the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replacement {
    pub range: Range<usize>,
    pub text: String,
}

/// What an edit means for the known places.
#[derive(Debug, PartialEq, Eq)]
enum Effect {
    /// Text of this place changed.
    Place(usize),
    Elsewhere,
    /// More than single places were replaced, so they have to be found again.
    Unclear,
}

#[derive(Debug, Clone)]
pub struct Draft {
    plan: Arc<Plan>,
    /// `None` when the sections can no longer be told apart in the text.
    places: Option<Vec<Place>>,
}

impl Draft {
    /// The result before anybody decided anything.
    pub fn new(plan: Arc<Plan>) -> (Self, String) {
        let (text, places) = compose(&plan);
        let places = Some(places);
        (Self { plan, places }, text)
    }

    /// Takes up a text that was begun earlier.
    pub fn resume(plan: Arc<Plan>, text: &str) -> Self {
        let places = locate(&plan, text);
        Self { plan, places }
    }

    pub fn plan(&self) -> &Arc<Plan> {
        &self.plan
    }

    /// Whether the sections can still be told apart, which choosing needs.
    pub fn is_located(&self) -> bool {
        self.places.is_some()
    }

    pub fn places(&self) -> &[Place] {
        self.places.as_deref().unwrap_or_default()
    }

    pub fn place(&self, section: usize) -> Option<&Place> {
        let places = self.places();
        let ix = places
            .binary_search_by_key(&section, |place| place.section)
            .ok()?;
        Some(&places[ix])
    }

    pub fn state(&self, section: usize) -> Option<HunkState> {
        Some(self.place(section)?.state)
    }

    /// How many sections are still open. `None` when nobody can tell, which does not mean that everything is decided.
    pub fn undecided(&self) -> Option<usize> {
        let places = self.places.as_ref()?.iter();
        Some(places.filter(|place| place.state == HunkState::Undecided).count())
    }

    /// The open conflicts that can be decided without a question of content.
    pub fn simple(&self) -> impl Iterator<Item = usize> + '_ {
        let places = self.places().iter();
        places
            .filter(|place| place.state == HunkState::Undecided && self.plan.has_words(place.section))
            .map(|place| place.section)
    }

    /// The edit that decides a section. Choosing the same thing again goes back to the beginning.
    pub fn choose(&self, section: usize, choice: Choice) -> Option<Replacement> {
        let place = self.place(section)?;
        let choice = if place.state == HunkState::Chosen(choice) {
            self.plan.initial(section)
        } else {
            Some(choice)
        };
        Some(Replacement {
            range: place.range.clone(),
            text: self.plan.section_text(section, choice),
        })
    }

    /// Combines the words of both sides wherever they do not touch. Everything else stays open.
    pub fn combine_words(&self, read: impl Fn(Range<usize>) -> String) -> Option<(Self, Replacement)> {
        self.decide_all(read, |place| {
            let is_simple = place.state == HunkState::Undecided && self.plan.has_words(place.section);
            is_simple.then_some(Choice::Words)
        })
    }

    /// Makes the same choice everywhere it is offered. What was typed between the sections stays.
    pub fn choose_all(
        &self,
        choice: Choice,
        read: impl Fn(Range<usize>) -> String,
    ) -> Option<(Self, Replacement)> {
        self.decide_all(read, |place| {
            let is_new = place.state != HunkState::Chosen(choice);
            (is_new && self.plan.offers(place.section, choice)).then_some(choice)
        })
    }

    /// Decides many sections in one edit, which is one step to undo however many there are. `read` returns a part of the
    /// text. The draft that comes with the edit already knows the places after it.
    fn decide_all(
        &self,
        read: impl Fn(Range<usize>) -> String,
        choose: impl Fn(&Place) -> Option<Choice>,
    ) -> Option<(Self, Replacement)> {
        let mut places = self.places().to_vec();
        let first = places.iter().position(|place| choose(place).is_some())?;
        let last = places.iter().rposition(|place| choose(place).is_some())?;
        let range = places[first].range.start..places[last].range.end;
        let old = read(range.clone());
        let mut text = String::with_capacity(old.len());
        let mut at = range.start;
        for place in &mut places[first..=last] {
            let known = place.range.clone();
            text.push_str(&old[at - range.start..known.start - range.start]);
            at = known.end;
            let start = range.start + text.len();
            match choose(place) {
                Some(choice) => {
                    text.push_str(&self.plan.section_text(place.section, Some(choice)));
                    place.state = HunkState::Chosen(choice);
                }
                None => text.push_str(&old[known.start - range.start..known.end - range.start]),
            }
            place.range = start..range.start + text.len();
        }
        let end = range.start + text.len();
        for place in &mut places[last + 1..] {
            place.range = place.range.start - range.end + end..place.range.end - range.end + end;
        }
        let after = Self {
            plan: self.plan.clone(),
            places: Some(places),
        };
        Some((after, Replacement { range, text }))
    }

    /// Takes note that `old` was replaced by `new_len` bytes. `read` returns a part of the text after the edit.
    /// Returns whether the places are still known.
    pub fn follow(
        &mut self,
        old: Range<usize>,
        new_len: usize,
        read: impl Fn(Range<usize>) -> String,
    ) -> bool {
        let Some(places) = &mut self.places else {
            return false;
        };
        match follow(places, old, new_len) {
            Effect::Elsewhere => {}
            Effect::Place(ix) => {
                let place = &mut places[ix];
                place.state = state_of(&self.plan, place.section, &read(place.range.clone()));
            }
            Effect::Unclear => self.places = None,
        }
        self.places.is_some()
    }
}

fn state_of(plan: &Plan, section: usize, text: &str) -> HunkState {
    use Choice::{Both, BothReversed, Left, Neither, Right, Words};
    let is =
        |choice: &Choice| plan.offers(section, *choice) && plan.section_text(section, Some(*choice)) == text;
    if let Some(choice) = [Words, Left, Right, Both, BothReversed, Neither]
        .into_iter()
        .find(is)
    {
        return HunkState::Chosen(choice);
    }
    if plan.sections()[section].kind != Kind::Conflict || plan.leftover_markers(text).is_empty() {
        HunkState::Edited
    } else {
        HunkState::Undecided
    }
}

/// The result with every section as it is at the beginning.
fn compose(plan: &Plan) -> (String, Vec<Place>) {
    let (mut text, mut places) = (String::new(), vec![]);
    for (section, content) in plan.sections().iter().enumerate() {
        if content.kind == Kind::Same {
            text.push_str(plan.text(super::Side::Left, section));
            continue;
        }
        let choice = plan.initial(section);
        let start = text.len();
        text.push_str(&plan.section_text(section, choice));
        places.push(Place {
            section,
            range: start..text.len(),
            state: choice.map_or(HunkState::Undecided, HunkState::Chosen),
        });
    }
    (text, places)
}

/// Finds the sections in a text that was replaced as a whole, by the unchanged parts between them. `None` unless their
/// places are beyond doubt: a wrong guess would let a choice replace the wrong lines.
fn locate(plan: &Plan, text: &str) -> Option<Vec<Place>> {
    let mut places: Vec<Place> = vec![];
    let (mut at, mut searched) = (0, 0);
    let last = plan.sections().len().checked_sub(1)?;
    for (section, content) in plan.sections().iter().enumerate() {
        if content.kind != Kind::Same {
            places.push(Place {
                section,
                range: at..at,
                state: HunkState::Undecided,
            });
            continue;
        }
        let common = plan.text(super::Side::Left, section);
        let rest = &text[at..];
        let start = if section == 0 {
            rest.starts_with(common).then_some(0)?
        } else if section == last {
            rest.ends_with(common).then(|| rest.len() - common.len())?
        } else {
            let mut found = rest.match_indices(common);
            let (start, _) = found.next()?;
            // Only once in all that follows
            searched += rest.len();
            if searched > MAX_SEARCH || found.next().is_some() {
                return None;
            }
            start
        };
        // Has to begin a line, or it is part of something else
        if start > 0 && !rest[..start].ends_with('\n') {
            return None;
        }
        if let Some(place) = places.last_mut() {
            place.range.end = at + start;
        }
        at += start + common.len();
    }
    if let Some(place) = places.last_mut()
        && place.section == last
    {
        place.range.end = text.len();
    } else if at != text.len() {
        return None;
    }
    for place in &mut places {
        place.state = state_of(plan, place.section, &text[place.range.clone()]);
    }
    Some(places)
}

/// Moves the known places along with an edit that replaced `old` by `new_len` bytes.
fn follow(places: &mut [Place], old: Range<usize>, new_len: usize) -> Effect {
    let new_end = old.start + new_len;
    let moved = |at: usize| at - old.end + new_end;
    let mut effect = Effect::Elsewhere;
    // Everything before the edit stays where it is
    let first = places.partition_point(|place| place.range.end < old.start);
    for (ix, place) in places.iter_mut().enumerate().skip(first) {
        let Range { start, end } = place.range;
        if old == place.range {
            place.range.end = new_end;
        } else if old.end <= start {
            place.range = moved(start)..moved(end);
            continue;
        } else if old.start >= end {
            continue;
        } else if old.start <= start && old.end >= end || effect != Effect::Elsewhere {
            return Effect::Unclear;
        } else {
            // What was typed over the border of a section belongs to it from now on
            place.range = start.min(old.start)..if old.end > end { new_end } else { moved(end) };
        }
        effect = Effect::Place(ix);
    }
    effect
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        merge::Side,
        model::{ConflictFile, ConflictPart},
    };

    fn conflict(ours: &str, base: Option<&str>, theirs: &str) -> ConflictPart {
        ConflictPart::Conflict {
            ours: ours.into(),
            base: base.map(str::to_owned),
            theirs: theirs.into(),
        }
    }

    fn common(text: &str) -> ConflictPart {
        ConflictPart::Common { text: text.into() }
    }

    fn plan(parts: Vec<ConflictPart>) -> Arc<Plan> {
        Arc::new(Plan::of_conflict(&ConflictFile {
            path: "a.txt".into(),
            binary: false,
            ours_label: "main".into(),
            theirs_label: "topic".into(),
            ours_deleted: false,
            theirs_deleted: false,
            parts,
        }))
    }

    fn sample() -> Arc<Plan> {
        plan(vec![
            common("top\n"),
            conflict("one\n", Some("zero\n"), "two\n"),
            common("middle\n"),
            conflict("", Some("old\n"), "new"),
        ])
    }

    #[test]
    fn composes_each_choice() {
        let plan = plan(vec![common("top\n"), conflict("one\n", None, "two")]);
        let with = |choice| plan.section_text(1, choice);
        assert_eq!(with(Some(Choice::Left)), "one\n");
        assert_eq!(with(Some(Choice::Right)), "two");
        assert_eq!(with(Some(Choice::Both)), "one\ntwo");
        let (draft, text) = Draft::new(plan.clone());
        assert_eq!(text, "top\n<<<<<<< main\none\n=======\ntwo\n>>>>>>> topic\n");
        assert_eq!(draft.places()[0].range, 4..text.len());
        for choice in [Choice::Left, Choice::Right, Choice::Both, Choice::BothReversed] {
            assert_eq!(state_of(&plan, 1, &with(Some(choice))), HunkState::Chosen(choice));
        }
        assert_eq!(state_of(&plan, 1, &with(None)), HunkState::Undecided);
        assert_eq!(state_of(&plan, 1, "one\n=======\n"), HunkState::Undecided);
        assert_eq!(state_of(&plan, 1, "mine\n"), HunkState::Edited);
        // Without a common ancestor there is no such choice, although nothing would be left
        assert_eq!(state_of(&plan, 1, ""), HunkState::Edited);
    }

    #[test]
    fn different_words_of_a_line_are_one_more_choice() {
        let plan = plan(vec![conflict(
            "let a = 1;\n",
            Some("let b = 1;\n"),
            "let b = 2;\n",
        )]);
        assert_eq!(plan.section_text(0, Some(Choice::Words)), "let a = 2;\n");
        let (draft, text) = Draft::new(plan);
        let (after, edit) = draft.combine_words(|range| text[range].to_owned()).unwrap();
        assert_eq!((edit.range, edit.text.as_str()), (0..text.len(), "let a = 2;\n"));
        assert_eq!(after.state(0), Some(HunkState::Chosen(Choice::Words)));
        assert_eq!(after.combine_words(|_| String::new()).map(|(_, edit)| edit), None);
    }

    #[test]
    fn markers_use_the_line_ending_of_the_lines_around_them() {
        let plan = plan(vec![conflict("one\r\n", None, "two\r\n")]);
        assert_eq!(
            plan.section_text(0, None),
            "<<<<<<< main\r\none\r\n=======\r\ntwo\r\n>>>>>>> topic\r\n"
        );
    }

    #[test]
    fn places_follow_edits() {
        let place = |range: Range<usize>| Place {
            section: 0,
            range,
            state: HunkState::Undecided,
        };
        let after = |old: Range<usize>, new_len: usize| {
            let mut places = [place(10..20), place(30..30)];
            let effect = follow(&mut places, old, new_len);
            (effect, places.map(|place| place.range))
        };
        assert_eq!(after(10..20, 3), (Effect::Place(0), [10..13, 23..23]));
        assert_eq!(after(0..4, 0), (Effect::Elsewhere, [6..16, 26..26]));
        assert_eq!(after(10..10, 2), (Effect::Elsewhere, [12..22, 32..32]));
        assert_eq!(after(20..20, 2), (Effect::Elsewhere, [10..20, 32..32]));
        assert_eq!(after(15..16, 5), (Effect::Place(0), [10..24, 34..34]));
        // An emptied place still takes in what is put there
        assert_eq!(after(30..30, 7), (Effect::Place(1), [10..20, 30..37]));
        // Over the end and over the beginning of a place
        assert_eq!(after(18..22, 1), (Effect::Place(0), [10..19, 27..27]));
        assert_eq!(after(8..12, 1), (Effect::Place(0), [8..17, 27..27]));
        assert_eq!(after(5..25, 1).0, Effect::Unclear);
        assert_eq!(after(0..40, 40).0, Effect::Unclear);
    }

    #[test]
    fn lost_places_do_not_count_as_decided() {
        let plan = Arc::new(Plan::unrelated(
            "a\nsame\nb\n",
            "A\nsame\nB\n",
            ["l".to_owned(), "r".to_owned()],
        ));
        let (mut draft, mut text) = Draft::new(plan.clone());
        assert_eq!(draft.undecided(), Some(2));
        let from = text.find("=======").unwrap();
        let to = text.rfind("=======").unwrap();
        text.replace_range(from..to, "");
        assert!(!draft.follow(from..to, 0, |range| text[range].to_owned()));
        assert_eq!(draft.undecided(), None);
        assert!(plan.has_conflicts());
        assert_eq!(plan.leftover_markers(&text), [1, 3, 5]);
        assert_eq!(Draft::resume(plan, &text).undecided(), None);
    }

    #[test]
    fn sections_are_found_again_only_without_doubt() {
        let plan = sample();
        let (draft, text) = Draft::new(plan.clone());
        assert_eq!(locate(&plan, &text).as_deref(), Some(draft.places()));
        let found = locate(&plan, "top\nmine\nmiddle\nnew").unwrap();
        assert_eq!(
            (found[0].range.clone(), found[0].state),
            (4..9, HunkState::Edited)
        );
        assert_eq!(
            (found[1].range.clone(), found[1].state),
            (16..19, HunkState::Chosen(Choice::Right))
        );
        let empty = locate(&plan, "top\nmiddle\n").unwrap();
        assert_eq!((empty[0].range.clone(), empty[1].range.clone()), (4..4, 11..11));
        for text in [
            "",
            "other\nmiddle\n",
            "top\nmiddle\nmiddle\n",
            "top\nxmiddle\n",
            "top\nx\n",
        ] {
            assert_eq!(locate(&plan, text), None, "{text:?}");
        }
    }

    /// A small generator, so that failures repeat.
    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as usize % limit
        }

        fn text(&mut self) -> String {
            let ending = ["\n", "\r\n"][self.below(2)];
            let count = self.below(12);
            let mut text: String = (0..count)
                .map(|_| format!("{}{ending}", ["", "a", "b", "c d", "c e", "中 文"][self.below(6)]))
                .collect();
            if self.below(3) == 0 {
                text.push_str("last");
            }
            text
        }

        /// The text with some lines removed, added or changed.
        fn changed(&mut self, text: &str) -> String {
            let mut out = String::new();
            for line in text.split_inclusive('\n') {
                match self.below(6) {
                    0 => {}
                    1 => out.push_str(&format!("new\n{line}")),
                    2 => out.push_str("c x\n"),
                    _ => out.push_str(line),
                }
            }
            out
        }
    }

    /// Applies an edit the way an editor reports it.
    fn apply(draft: &mut Draft, text: &mut String, edit: Replacement) {
        text.replace_range(edit.range.clone(), &edit.text);
        let now = text.clone();
        draft.follow(edit.range, edit.text.len(), |range| now[range].to_owned());
    }

    fn everywhere(draft: &Draft, text: &str, choice: Choice) -> (Draft, String) {
        let mut text = text.to_owned();
        match draft.choose_all(choice, |range| text[range].to_owned()) {
            Some((after, edit)) => {
                text.replace_range(edit.range, &edit.text);
                (after, text)
            }
            None => (draft.clone(), text),
        }
    }

    #[test]
    fn one_side_everywhere_is_exactly_that_version() {
        let mut random = Random(7);
        for round in 0..3_000 {
            let base = random.text();
            let (left, right) = match round % 3 {
                0 => (random.text(), random.text()),
                _ => (random.changed(&base), random.changed(&base)),
            };
            let labels = || ["left".to_owned(), "right".to_owned()];
            for plan in [
                Plan::two_way(left.as_str(), right.as_str()),
                Plan::three_way(base.as_str(), left.as_str(), right.as_str(), labels()),
            ] {
                let plan = Arc::new(plan);
                let (draft, text) = Draft::new(plan.clone());
                for (side, whole) in [(Choice::Left, &left), (Choice::Right, &right)] {
                    let (all, result) = everywhere(&draft, &text, side);
                    assert_eq!(&result, whole, "{base:?} {left:?} {right:?}");
                    assert_eq!(all.undecided(), Some(0));
                    assert_eq!(Draft::new(plan.clone()).0.places().len(), all.places().len());
                    for place in all.places() {
                        assert_eq!(
                            result[place.range.clone()],
                            *plan.section_text(place.section, Some(side))
                        );
                    }
                    // One by one it comes to the same
                    let (mut draft, mut text) = (draft.clone(), text.clone());
                    let mut sections: Vec<usize> = draft.places().iter().map(|place| place.section).collect();
                    while !sections.is_empty() {
                        let section = sections.swap_remove(random.below(sections.len()));
                        if draft.state(section) != Some(HunkState::Chosen(side)) {
                            let edit = draft.choose(section, side).unwrap();
                            apply(&mut draft, &mut text, edit);
                        }
                    }
                    assert_eq!(&text, whole, "{base:?} {left:?} {right:?}");
                }
                if plan.has_base() {
                    assert_eq!(everywhere(&draft, &text, Choice::Neither).1, base);
                }
            }
        }
    }

    #[test]
    fn a_merge_without_changes_on_one_side_is_the_other_side() {
        let mut random = Random(11);
        for _ in 0..1_000 {
            let base = random.text();
            let other = random.changed(&base);
            let labels = || ["left".to_owned(), "right".to_owned()];
            let merged = |left: &str, right: &str| {
                let plan = Plan::three_way(base.as_str(), left, right, labels());
                let (draft, text) = Draft::new(Arc::new(plan));
                assert_eq!(draft.undecided(), Some(0));
                text
            };
            assert_eq!(merged(&base, &other), other);
            assert_eq!(merged(&other, &base), other);
            assert_eq!(merged(&other, &other), other);
        }
    }

    /// Places have to stay right through choices and typing in any order.
    #[test]
    fn choices_and_typing_never_lose_a_place() {
        let mut random = Random(23);
        for _ in 0..500 {
            let base = random.text();
            let (left, right) = (random.changed(&base), random.changed(&base));
            let labels = ["left".to_owned(), "right".to_owned()];
            let plan = Arc::new(Plan::three_way(
                base.as_str(),
                left.as_str(),
                right.as_str(),
                labels,
            ));
            let (mut draft, mut text) = Draft::new(plan.clone());
            for _ in 0..12 {
                if draft.places().is_empty() {
                    break;
                }
                let place = draft.places()[random.below(draft.places().len())].clone();
                if random.below(3) == 0 && !place.range.is_empty() {
                    let at = place.range.start + 1;
                    if text.is_char_boundary(at) && at < place.range.end {
                        let edit = Replacement {
                            range: at..at,
                            text: "typed".into(),
                        };
                        apply(&mut draft, &mut text, edit);
                    }
                    continue;
                }
                let choice = [Choice::Left, Choice::Right, Choice::Both, Choice::Neither][random.below(4)];
                let edit = draft.choose(place.section, choice).unwrap();
                apply(&mut draft, &mut text, edit);
                let place = draft.place(place.section).unwrap();
                if let HunkState::Chosen(choice) = place.state {
                    let expected = plan.section_text(place.section, Some(choice));
                    assert_eq!(text[place.range.clone()], expected);
                }
            }
            // What is the same on both sides is still there between the places
            let mut rest = text.clone();
            for place in draft.places().iter().rev() {
                rest.replace_range(place.range.clone(), "");
            }
            let same = plan.sections().iter().enumerate();
            let same: String = same
                .filter(|(_, section)| section.kind == Kind::Same)
                .map(|(ix, _)| plan.text(Side::Left, ix))
                .collect();
            assert_eq!(rest, same);
        }
    }
}
