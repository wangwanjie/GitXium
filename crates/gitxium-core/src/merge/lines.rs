//! Comparing texts line by line.

use std::ops::Range;

use imara_diff::{Algorithm, Diff, InternedInput, Token};

/// Lines that were replaced, and the lines that took their place. Lines count from 0.
pub(crate) type LineEdit = (Range<usize>, Range<usize>);

/// What turns `old` into `new`, in order. A last line without its newline differs from the same line with one. The result
/// is always right, but not always the shortest one.
///
/// Lines that both texts have exactly once hold everything else in place. Only what is between two of them is compared,
/// so thousands of scattered changes cost no more than a single one.
pub(crate) fn line_edits(old: &str, new: &str) -> Vec<LineEdit> {
    let input = InternedInput::new(old, new);
    let mut edits = vec![];
    let (mut a, mut b) = (0, 0);
    let end = (input.before.len(), input.after.len());
    for (to_a, to_b) in anchors(&input).into_iter().chain([end]) {
        compare(&input, a..to_a, b..to_b, &mut edits);
        (a, b) = (to_a + 1, to_b + 1);
    }
    edits
}

/// Compares a part of both texts that has no anchor inside.
fn compare(input: &InternedInput<&str>, old: Range<usize>, new: Range<usize>, edits: &mut Vec<LineEdit>) {
    if old.is_empty() && new.is_empty() {
        return;
    }
    let (before, after) = (&input.before[old.clone()], &input.after[new.clone()]);
    let is_simple = before.is_empty() || after.is_empty() || before.len() == 1 && after.len() == 1;
    if is_simple {
        if before != after {
            edits.push((old, new));
        }
        return;
    }
    // Numbered again, as the cost grows with the highest number
    let text = |token: &Token| input.interner[*token];
    let mut part = InternedInput::default();
    part.update_before(before.iter().map(text));
    part.update_after(after.iter().map(text));
    let mut diff = Diff::compute(Algorithm::Histogram, &part);
    diff.postprocess_lines(&part);
    let within = |range: Range<u32>, start: usize| start + range.start as usize..start + range.end as usize;
    let found = diff.hunks();
    edits.extend(found.map(|hunk| (within(hunk.before, old.start), within(hunk.after, new.start))));
}

/// Pairs of lines that occur once in each text: as many as there are in the same order in both.
fn anchors(input: &InternedInput<&str>) -> Vec<(usize, usize)> {
    const NONE: u32 = u32::MAX;
    const MANY: u32 = u32::MAX - 1;
    let places = |tokens: &[Token]| {
        let mut places = vec![NONE; input.interner.num_tokens() as usize];
        for (line, token) in tokens.iter().enumerate() {
            let place = &mut places[token.0 as usize];
            *place = if *place == NONE { line as u32 } else { MANY };
        }
        places
    };
    let (olds, news) = (places(&input.before), places(&input.after));
    let is_place = |place: u32| place < MANY;
    let pairs: Vec<(u32, u32)> = input
        .before
        .iter()
        .map(|token| (olds[token.0 as usize], news[token.0 as usize]))
        .filter(|(old, new)| is_place(*old) && is_place(*new))
        .collect();
    // The longest run that rises on the new side, by patience sorting. `ends` has the best last pair for each length
    let mut ends: Vec<usize> = vec![];
    let mut previous = vec![usize::MAX; pairs.len()];
    for (ix, (_, new)) in pairs.iter().enumerate() {
        let length = ends.partition_point(|end| pairs[*end].1 < *new);
        if let Some(before) = length.checked_sub(1) {
            previous[ix] = ends[before];
        }
        if length == ends.len() {
            ends.push(ix);
        } else {
            ends[length] = ix;
        }
    }
    let mut found = Vec::with_capacity(ends.len());
    let mut at = ends.last().copied();
    while let Some((old, new)) = at.and_then(|at| pairs.get(at)) {
        found.push((*old as usize, *new as usize));
        at = at.map(|at| previous[at]);
    }
    found.reverse();
    found
}

/// Where each line begins, and the end of the text. Without the end when the text is empty.
pub(super) fn starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(memchr::memchr_iter(b'\n', text.as_bytes()).map(|at| at + 1));
    if starts.last() != Some(&text.len()) {
        starts.push(text.len());
    }
    starts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_name_lines() {
        assert_eq!(line_edits("a\nb\nc\n", "a\nx\ny\nc\n"), [(1..2, 1..3)]);
        assert_eq!(line_edits("a\n", "a"), [(0..1, 0..1)]);
        assert_eq!(line_edits("", "a\n"), [(0..0, 0..1)]);
        assert!(line_edits("a\n", "a\n").is_empty());
        // Lines that changed places cannot both hold on
        assert_eq!(line_edits("a\nb\nc\n", "b\na\nc\n").len(), 2);
        // Around lines that are there more than once
        assert_eq!(line_edits("x\n}\ny\n}\n", "x\n}\nz\n}\ny\n}\n"), [(2..2, 2..4)]);
    }

    #[test]
    fn starts_include_the_end() {
        assert_eq!(starts(""), [0]);
        assert_eq!(starts("a\n"), [0, 2]);
        assert_eq!(starts("a\nb"), [0, 2, 3]);
    }

    /// Repeated lines without anything to hold on to are what quadratic algorithms fail at.
    #[test]
    fn hopeless_texts_are_compared_in_time() {
        let text = |factor: usize| -> String {
            (0..40_000usize)
                .map(|ix| format!("{}\n", (ix * factor + ix / 7) % 5))
                .collect()
        };
        let scattered = |word: &str| -> String {
            (0..50_000)
                .map(|ix| format!("line {ix} {}\n", if ix % 2 == 0 { word } else { "" }))
                .collect()
        };
        let begin = std::time::Instant::now();
        assert!(!line_edits(&text(3), &text(7)).is_empty());
        assert_eq!(line_edits(&scattered("a"), &scattered("b")).len(), 25_000);
        assert!(begin.elapsed().as_secs() < 10, "{:?}", begin.elapsed());
    }
}
