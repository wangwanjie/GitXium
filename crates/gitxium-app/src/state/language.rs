//! Which texts get syntax colors.

use gpui_kit::{SharedString, component::diff::DiffFile};

/// Longer texts are shown without syntax colors. Working them out takes about 0.1 ms for each line, cannot be stopped,
/// and starts over whenever something is typed.
pub const MAX_COLORED_LINES: usize = 10_000;

/// Nothing is colored in a text of this language.
pub const PLAIN: &str = "text";

/// The name of the language of a file, found in the same way as for diffs.
pub fn of(path: &str, lines: usize) -> SharedString {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    if lines > MAX_COLORED_LINES || !name.chars().all(safe) {
        return PLAIN.into();
    }
    let patch = format!("--- a/{name}\n+++ b/{name}\n@@ -1 +1 @@\n-a\n+b\n");
    let file = DiffFile::parse(&patch)
        .ok()
        .and_then(|files| files.into_iter().next());
    file.map_or_else(|| PLAIN.into(), |file| file.language())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_follow_the_name() {
        assert_eq!(of("src/main.rs", 1).as_ref(), "rust");
        assert_eq!(of("说明 文件", 1).as_ref(), PLAIN);
        assert_eq!(of("src/main.rs", MAX_COLORED_LINES + 1).as_ref(), PLAIN);
    }
}
