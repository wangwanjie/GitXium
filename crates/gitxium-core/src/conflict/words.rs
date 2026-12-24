//! Comparing texts piece by piece: which words both sides changed, and whether their changes fit next to each other.

use std::ops::Range;

/// Texts that differ in more places than this are not taken apart; the comparison would need too much memory.
const MAX_STEPS: usize = 1500;

/// What was replaced: a range of the old pieces and the range of the new ones that took its place.
pub(super) type Edit = (Range<usize>, Range<usize>);

/// The fewest replacements that turn `old` into `new`, in order. `None` when the two differ too much.
pub(super) fn edits<T: PartialEq>(old: &[T], new: &[T]) -> Option<Vec<Edit>> {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (&old[head..old.len() - tail], &new[head..new.len() - tail]);
    if a.is_empty() && b.is_empty() {
        return Some(vec![]);
    }
    if a.is_empty() || b.is_empty() {
        return Some(vec![(head..head + a.len(), head..head + b.len())]);
    }
    // Myers' algorithm: `reach[k]` is how far into `a` the diagonal `k` gets with the steps so far
    let (n, m) = (a.len() as isize, b.len() as isize);
    let limit = (a.len() + b.len()).min(MAX_STEPS) as isize;
    let at = |k: isize| (k + limit + 1) as usize;
    let mut reach = vec![0isize; at(limit + 1) + 1];
    let mut history: Vec<Vec<isize>> = vec![];
    let from_above =
        |reach: &dyn Fn(isize) -> isize, d: isize, k: isize| k == -d || k != d && reach(k - 1) < reach(k + 1);
    let steps = 'search: {
        for d in 0..=limit {
            history.push(reach[at(-d - 1)..=at(d + 1)].to_vec());
            for k in (-d..=d).step_by(2) {
                let mut x = if from_above(&|k| reach[at(k)], d, k) {
                    reach[at(k + 1)]
                } else {
                    reach[at(k - 1)] + 1
                };
                while x < n && x - k < m && a[x as usize] == b[(x - k) as usize] {
                    x += 1;
                }
                reach[at(k)] = x;
                if x >= n && x - k >= m {
                    break 'search d;
                }
            }
        }
        return None;
    };
    // Back from the end, collecting the steps that were not matches
    let mut found: Vec<Edit> = vec![];
    let (mut x, mut y) = (n, m);
    for d in (1..=steps).rev() {
        let known = &history[d as usize];
        let reach = |k: isize| known[(k + d + 1) as usize];
        let k = x - y;
        let before = if from_above(&reach, d, k) { k + 1 } else { k - 1 };
        let (from_x, from_y) = (reach(before), reach(before) - before);
        let (to_x, to_y) = if before > k {
            (from_x, from_y + 1)
        } else {
            (from_x + 1, from_y)
        };
        let range = |from: isize, to: isize| head + from as usize..head + to as usize;
        let edit = (range(from_x, to_x), range(from_y, to_y));
        match found.last_mut() {
            Some(next) if next.0.start == edit.0.end && next.1.start == edit.1.end => {
                next.0.start = edit.0.start;
                next.1.start = edit.1.start;
            }
            _ => found.push(edit),
        }
        (x, y) = (from_x, from_y);
    }
    found.reverse();
    Some(found)
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Class {
    Word,
    Space,
    /// Stands for itself: punctuation, line breaks, and characters of scripts that do not separate words.
    Single,
}

fn class(character: char) -> Class {
    let unspaced = matches!(u32::from(character),
        0x0E00..=0x0EFF | 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF);
    if unspaced {
        Class::Single
    } else if character.is_alphanumeric() || character == '_' {
        Class::Word
    } else if character.is_whitespace() && !matches!(character, '\n' | '\r') {
        Class::Space
    } else {
        Class::Single
    }
}

fn words(text: &str) -> Vec<&str> {
    let mut words = vec![];
    let (mut start, mut last) = (0, None);
    for (at, character) in text.char_indices() {
        let now = class(character);
        if last.is_some_and(|last| last != now || now == Class::Single) {
            words.push(&text[start..at]);
            start = at;
        }
        last = Some(now);
    }
    if start < text.len() {
        words.push(&text[start..]);
    }
    words
}

/// Combines two versions whose changes are in different words. `None` when they touch: which one is right, or in which
/// order both belong, is not for a program to decide.
pub fn merge_words(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let (base, ours, theirs) = (words(base), words(ours), words(theirs));
    let (our_edits, their_edits) = (edits(&base, &ours)?, edits(&base, &theirs)?);
    let mut result = String::new();
    let (mut left, mut right) = (our_edits.iter().peekable(), their_edits.iter().peekable());
    let mut at = 0;
    loop {
        let (edit, source) = match (left.peek(), right.peek()) {
            (None, None) => break,
            (Some(a), Some(b)) if a.0 == b.0 && ours[a.1.clone()] == theirs[b.1.clone()] => {
                right.next();
                (left.next()?, &ours)
            }
            (Some(a), Some(b)) if a.0.start <= b.0.end && b.0.start <= a.0.end => return None,
            (Some(a), Some(b)) if a.0.start > b.0.start => (right.next()?, &theirs),
            (None, Some(_)) => (right.next()?, &theirs),
            (Some(_), _) => (left.next()?, &ours),
        };
        result.extend(base[at..edit.0.start].iter().copied());
        result.extend(source[edit.1.clone()].iter().copied());
        at = edit.0.end;
    }
    result.extend(base[at..].iter().copied());
    Some(result)
}

/// The parts of `new`, in bytes, that are not in `old`. Empty when nearly everything differs, as marking it all would
/// tell nothing.
pub fn changed_words(old: &str, new: &str) -> Vec<Range<usize>> {
    let (old, new) = (words(old), words(new));
    let Some(edits) = edits(&old, &new) else {
        return vec![];
    };
    let mut starts = Vec::with_capacity(new.len() + 1);
    let mut at = 0;
    for word in &new {
        starts.push(at);
        at += word.len();
    }
    starts.push(at);
    edits
        .into_iter()
        .filter(|(_, range)| !range.is_empty())
        .map(|(_, range)| starts[range.start]..starts[range.end])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_rebuild_the_new_text() {
        // Every pair of short sequences over a small alphabet, which includes all kinds of overlaps
        let all: Vec<Vec<u8>> = (0..4usize.pow(5))
            .map(|n| {
                (0..5)
                    .map(|i| (n / 4usize.pow(i) % 4) as u8)
                    .filter(|x| *x > 0)
                    .collect()
            })
            .step_by(7)
            .collect();
        for old in &all {
            for new in &all {
                let mut built = vec![];
                let mut at = 0;
                for (from, to) in edits(old, new).unwrap() {
                    built.extend_from_slice(&old[at..from.start]);
                    built.extend_from_slice(&new[to]);
                    at = from.end;
                }
                built.extend_from_slice(&old[at..]);
                assert_eq!(&built, new, "{old:?}");
            }
        }
        let long: Vec<usize> = (0..4000).collect();
        let other: Vec<usize> = (5000..9000).collect();
        assert_eq!(edits(&long, &other), None);
        assert_eq!(edits(&long, &long[1..]).unwrap(), [(0..1, 0..0)]);
    }

    #[test]
    fn changes_in_different_words_of_a_line_go_together() {
        let merged = |base, ours, theirs| merge_words(base, ours, theirs);
        assert_eq!(
            merged(
                "let total = price * 2;\n",
                "let sum = price * 2;\n",
                "let total = price * 3;\n"
            )
            .as_deref(),
            Some("let sum = price * 3;\n")
        );
        assert_eq!(
            merged("版本一的说明\n", "版本二的说明\n", "版本一的文档\n").as_deref(),
            Some("版本二的文档\n")
        );
        // Both did the same, and one of them something else as well
        assert_eq!(
            merged("a b c\n", "x b c\n", "x b y\n").as_deref(),
            Some("x b y\n")
        );
        assert_eq!(merged("a b\r\n", "a\r\n", "a b!\r\n"), None);
    }

    #[test]
    fn changes_that_touch_stay_a_conflict() {
        assert_eq!(merge_words("a b c\n", "a x c\n", "a y c\n"), None);
        // Both add something at the same place
        assert_eq!(merge_words("f(a)\n", "f(a, b)\n", "f(a, c)\n"), None);
        // Next to each other: deleting a word while the blank after it is changed
        assert_eq!(merge_words("a b\n", "b\n", "a\tb\n"), None);
        assert_eq!(merge_words("", "a\n", "b\n"), None);
    }

    #[test]
    fn changed_words_are_byte_ranges() {
        let new = "größe = 二十\n";
        let changed: Vec<&str> = changed_words("breite = 十\n", new)
            .into_iter()
            .map(|range| &new[range])
            .collect();
        assert_eq!(changed, ["größe", "二"]);
        assert!(changed_words("same\n", "same\n").is_empty());
    }
}
