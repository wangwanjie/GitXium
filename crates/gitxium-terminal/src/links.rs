//! Web addresses and file names in the output. The output may come from anywhere, so nothing is ever opened by
//! itself, addresses are limited to the web, and names only count for files that exist.

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use alacritty_terminal::{
    index::{Column, Point},
    term::Term,
};

use crate::lines::Written;

/// Nobody could check anything longer before opening it.
const MAX_LENGTH: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Web(String),
    /// What the name may mean, the most likely first. See [`existing`].
    File(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub target: Target,
    /// Rows of the screen with the columns covered.
    pub cells: Vec<(usize, Range<usize>)>,
}

fn is_web(address: &str) -> bool {
    let begins = |scheme: &str| {
        address
            .get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    };
    (begins("https://") || begins("http://"))
        && address.len() <= MAX_LENGTH
        && !address.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Finds the link in a cell of the grid.
pub(crate) fn at<T>(term: &Term<T>, point: Point) -> Option<Link> {
    let grid = term.grid();
    let written = Written::around(grid, point.line);
    let ix = written.at(point)?;
    let (target, range) = match grid[point].hyperlink() {
        // The text may say anything, so the address itself is what counts and what is shown
        Some(link) => {
            let same = |cell: &Point| grid[*cell].hyperlink().as_ref() == Some(&link);
            let cells = written.cells(0..written.chars.len());
            let start = cells[..ix]
                .iter()
                .rposition(|cell| !same(cell))
                .map_or(0, |ix| ix + 1);
            let length = cells[ix..].iter().take_while(|cell| same(cell)).count();
            let address = link.uri().to_owned();
            (
                is_web(&address).then_some(Target::Web(address))?,
                start..ix + length,
            )
        }
        None => in_text(&written.chars, ix)?,
    };
    let offset = grid.display_offset() as i32;
    let mut cells: Vec<(usize, Range<usize>)> = Vec::new();
    for cell in written.cells(range) {
        let Ok(row) = usize::try_from(cell.line.0 + offset) else {
            continue;
        };
        let Column(column) = cell.column;
        match cells.last_mut() {
            Some((last, columns)) if *last == row => columns.end = column + 1,
            _ => cells.push((row, column..column + 1)),
        }
    }
    Some(Link { target, cells })
}

/// Finds the link around a character.
fn in_text(chars: &[char], ix: usize) -> Option<(Target, Range<usize>)> {
    web(chars, ix).or_else(|| file(chars, ix))
}

fn web(chars: &[char], ix: usize) -> Option<(Target, Range<usize>)> {
    let belongs =
        |c: &char| !(c.is_whitespace() || c.is_control() || r#""'`<>|\^{}“”‘’「」（），。；"#.contains(*c));
    if !belongs(&chars[ix]) {
        return None;
    }
    let start = chars[..ix]
        .iter()
        .rposition(|c| !belongs(c))
        .map_or(0, |ix| ix + 1);
    let length = chars[ix..].iter().take_while(|c| belongs(c)).count();
    let word = &chars[start..ix + length];
    let begins = |at: usize, scheme: &str| {
        scheme.chars().enumerate().all(|(offset, wanted)| {
            word.get(at + offset)
                .is_some_and(|c| c.eq_ignore_ascii_case(&wanted))
        })
    };
    // It may follow something else directly, as in `url=https://…` or `(https://…)`
    let first = (0..=ix - start)
        .rev()
        .find(|at| begins(*at, "https://") || begins(*at, "http://"))?;
    let mut end = word.len();
    while end > first {
        let count = |wanted: char| word[first..end].iter().filter(|c| **c == wanted).count();
        let ends_sentence = match word[end - 1] {
            '.' | ',' | ';' | ':' | '!' | '?' | '*' | '_' => true,
            // Closes a bracket that was opened before the address
            ')' => count(')') > count('('),
            ']' => count(']') > count('['),
            _ => false,
        };
        if !ends_sentence {
            break;
        }
        end -= 1;
    }
    let address: String = word[first..end].iter().collect();
    let range = start + first..start + end;
    let host = address
        .split_once("://")
        .is_some_and(|(_, rest)| !rest.is_empty());
    (range.contains(&ix) && host && is_web(&address)).then_some((Target::Web(address), range))
}

fn file(chars: &[char], ix: usize) -> Option<(Target, Range<usize>)> {
    let belongs = |c: &char| {
        !(c.is_whitespace() || c.is_control() || r#""'`<>|()[]{}=,;*?“”‘’「」（），。；"#.contains(*c))
    };
    if !belongs(&chars[ix]) {
        return None;
    }
    let start = chars[..ix]
        .iter()
        .rposition(|c| !belongs(c))
        .map_or(0, |ix| ix + 1);
    let mut end = ix + chars[ix..].iter().take_while(|c| belongs(c)).count();
    while end > ix + 1 && matches!(chars[end - 1], '.' | ':') {
        end -= 1;
    }
    let word: String = chars[start..end].iter().collect();
    if word.len() > MAX_LENGTH {
        return None;
    }
    let mut names = vec![word.clone()];
    // Compilers add the line and the column
    let mut rest = word.as_str();
    for _ in 0..2 {
        if let Some((name, number)) = rest.rsplit_once(':')
            && !name.is_empty()
            && !number.is_empty()
            && number.bytes().all(|byte| byte.is_ascii_digit())
        {
            rest = name;
            names.push(name.to_owned());
        }
    }
    // Git names the two sides of a change
    if let Some(name) = rest.strip_prefix("a/").or_else(|| rest.strip_prefix("b/")) {
        names.push(name.to_owned());
    }
    Some((Target::File(names), start..end))
}

/// Whether a path on Windows is on a drive with a letter. Merely looking at a share sends the user's credentials to its
/// server, and there are many ways to write one, so everything else is refused.
fn is_on_drive(path: &str) -> bool {
    // As the system itself writes long paths
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    matches!(path.as_bytes(), [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic())
}

/// The first of these names that is a file or folder, seen from the folder of the shell. Reads the disk.
pub fn existing(names: &[String], folder: &Path) -> Option<PathBuf> {
    names.iter().filter(|name| !name.is_empty()).find_map(|name| {
        let path = match name.strip_prefix("~/") {
            Some(rest) => {
                let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
                PathBuf::from(std::env::var_os(home)?).join(rest)
            }
            None => folder.join(name),
        };
        // Only the whole path tells, as a name can replace the folder it is added to
        if !path.is_absolute() || cfg!(windows) && !path.to_str().is_some_and(is_on_drive) {
            return None;
        }
        // Devices and pipes would block whoever reads them
        let kind = path.metadata().ok()?;
        (kind.is_file() || kind.is_dir()).then_some(path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(line: &str, at: &str) -> Option<(Target, String)> {
        let chars: Vec<char> = line.chars().collect();
        let ix = line[..line.find(at).unwrap()].chars().count();
        let (target, range) = in_text(&chars, ix)?;
        Some((target, chars[range].iter().collect()))
    }

    #[test]
    fn addresses_end_where_the_sentence_goes_on() {
        for (line, address) in [
            ("see https://a.example/x?y=1#z.", "https://a.example/x?y=1#z"),
            ("(https://a.example/x)", "https://a.example/x"),
            ("https://a.example/x_(y), next", "https://a.example/x_(y)"),
            ("[t](https://a.example/x)", "https://a.example/x"),
            ("url=HTTP://a.example:80/中", "HTTP://a.example:80/中"),
            ("见（https://a.example/x）。", "https://a.example/x"),
        ] {
            let (target, shown) = found(line, "a.example").unwrap();
            assert_eq!(target, Target::Web(address.into()), "{line}");
            assert_eq!(shown, address, "{line}");
        }
    }

    #[test]
    fn only_the_web_can_be_opened() {
        for line in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ssh://host/x",
            "https://",
            "x-apple:settings",
        ] {
            let target = found(line, ":").map(|(target, _)| target);
            assert!(!matches!(target, Some(Target::Web(_))), "{line}");
        }
        assert!(is_web("https://a"));
        assert!(!is_web("https://a\u{1b}b") && !is_web("https://a b"));
        assert!(!is_web(&format!("https://{}", "a".repeat(MAX_LENGTH))));
    }

    #[test]
    fn names_are_tried_with_and_without_what_was_added() {
        let names = |line: &str, at: &str| match found(line, at) {
            Some((Target::File(names), _)) => names,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            names("error: src/a.rs:12:5: bad", "a.rs"),
            ["src/a.rs:12:5", "src/a.rs:12", "src/a.rs"]
        );
        assert_eq!(names("--- a/src/x.rs", "x.rs"), ["a/src/x.rs", "src/x.rs"]);
        assert_eq!(names("modified: \"b.txt\".", "b.txt"), ["b.txt"]);
        assert_eq!(found("a  b", "  "), None);
    }

    /// Merely looking at anything else can send the user's credentials to a server.
    #[test]
    fn only_paths_on_a_drive_are_looked_at_on_windows() {
        for local in [
            r"C:\src\x.rs",
            "c:/src/x.rs",
            r"D:\a\/server/share",
            r"\\?\C:\src",
            r"C:\",
        ] {
            assert!(is_on_drive(local), "{local}");
        }
        for other in [
            r"\\server\share\x",
            "//server/share/x",
            r"\/server/share/x",
            r"/\server\share\x",
            r"\\?\UNC\server\share",
            r"\\.\pipe\x",
            r"\??\UNC\server\share",
            r"\src\x",
            "C:x",
            "C:",
            "1:\\x",
            "é:\\x",
            "src/x",
            "",
        ] {
            assert!(!is_on_drive(other), "{other}");
        }
    }

    #[test]
    fn only_existing_files_and_folders_count() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("src")).unwrap();
        std::fs::write(folder.path().join("src/x.rs"), "").unwrap();
        let look = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
            existing(&names, folder.path())
        };
        assert_eq!(
            look(&["src/x.rs:1", "src/x.rs"]),
            Some(folder.path().join("src/x.rs"))
        );
        assert_eq!(look(&["src"]), Some(folder.path().join("src")));
        assert_eq!(look(&["gone", ""]), None);
        #[cfg(unix)]
        assert_eq!(look(&["/dev/null"]), None);
    }
}
