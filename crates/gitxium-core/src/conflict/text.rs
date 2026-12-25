//! Checks on a merged text before it is saved: forgotten markers and line endings.

use std::collections::HashSet;

use crate::model::{ConflictFile, ConflictPart};

/// Every text that went into the merge.
fn sources(file: &ConflictFile) -> impl Iterator<Item = &str> {
    file.parts.iter().flat_map(|part| match part {
        ConflictPart::Common { text } => vec![text.as_str()],
        ConflictPart::Conflict { ours, base, theirs } => {
            let base = base.as_deref().unwrap_or_default();
            vec![ours.as_str(), base, theirs.as_str()]
        }
    })
}

fn is_marker(line: &str) -> bool {
    let mut chars = line.chars();
    let symbol = chars.next().filter(|symbol| "<|=>".contains(*symbol));
    let Some(symbol) = symbol else {
        return false;
    };
    if !(0..6).all(|_| chars.next() == Some(symbol)) {
        return false;
    }
    let rest = chars.as_str().trim_end_matches('\r');
    rest.is_empty() || symbol != '=' && rest.starts_with(' ')
}

/// Line numbers, from 1, that still hold a conflict marker. Lines that one of the versions really contains, such as an
/// underlined heading or an example in a manual, do not count.
pub fn leftover_markers(text: &str, file: &ConflictFile) -> Vec<usize> {
    leftover(text, || sources(file))
}

/// The same for any versions a text was merged from.
pub(crate) fn leftover<'a, I: Iterator<Item = &'a str>>(
    text: &str,
    sources: impl FnOnce() -> I,
) -> Vec<usize> {
    let found: Vec<(usize, &str)> = text
        .lines()
        .enumerate()
        .filter(|(_, line)| is_marker(line))
        .collect();
    // Reading all versions is only worth it when there is something to compare
    if found.is_empty() {
        return vec![];
    }
    let known: HashSet<&str> = sources()
        .flat_map(str::lines)
        .filter(|line| is_marker(line))
        .collect();
    found
        .into_iter()
        .filter(|(_, line)| !known.contains(line))
        .map(|(ix, _)| ix + 1)
        .collect()
}

/// Gives lines typed or pasted into the result the line ending that all versions of the file use. A file that already
/// mixes both is left as it is.
pub fn keep_line_endings(text: String, file: &ConflictFile) -> String {
    let (mut windows, mut unix) = (false, false);
    for line in sources(file).flat_map(|text| text.split_inclusive('\n')) {
        if line.ends_with("\r\n") {
            windows = true;
        } else if line.ends_with('\n') {
            unix = true;
        }
        if windows && unix {
            return text;
        }
    }
    if windows {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    } else if unix && text.contains("\r\n") {
        text.replace("\r\n", "\n")
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(common: &str, ours: &str, theirs: &str) -> ConflictFile {
        ConflictFile {
            path: "f".into(),
            binary: false,
            ours_label: "a".into(),
            theirs_label: "b".into(),
            ours_deleted: false,
            theirs_deleted: false,
            parts: vec![
                ConflictPart::Common { text: common.into() },
                ConflictPart::Conflict {
                    ours: ours.into(),
                    base: None,
                    theirs: theirs.into(),
                },
            ],
        }
    }

    #[test]
    fn only_markers_from_the_merge_count() {
        let plain = file("x\n", "a\n", "b\n");
        let text = "x\n<<<<<<< main\na\n||||||| base\n=======\r\nb\n>>>>>>> topic\n<<<<<<<< eight\n";
        assert_eq!(leftover_markers(text, &plain), [2, 4, 5, 7]);
        assert!(leftover_markers("a\n<<<<<<\n======= x\n", &plain).is_empty());
        let manual = file("Title\n=======\n<<<<<<< HEAD\n", "a\n", "b\n");
        assert!(leftover_markers("Title\n=======\n<<<<<<< HEAD\na\n", &manual).is_empty());
        assert_eq!(leftover_markers("<<<<<<< main\n=======\n", &manual), [1]);
    }

    #[test]
    fn new_lines_take_the_line_ending_of_the_file() {
        let keep = |text: &str, file: &ConflictFile| keep_line_endings(text.into(), file);
        let windows = file("x\r\n", "a\r\n", "b");
        assert_eq!(keep("x\r\na\nb", &windows), "x\r\na\r\nb");
        let unix = file("x\n", "a\n", "b\n");
        assert_eq!(keep("x\r\na\n", &unix), "x\na\n");
        let mixed = file("x\r\n", "a\n", "b\n");
        assert_eq!(keep("x\r\na\n", &mixed), "x\r\na\n");
        assert_eq!(keep("a\r\nb", &file("", "a", "b")), "a\r\nb");
    }
}
