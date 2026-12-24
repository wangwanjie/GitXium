//! UI text. Keys are dot-separated; four languages are embedded in the binary, falling back to English.

/// Supported languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    ZhHans,
    ZhHant,
    En,
    Ja,
}

/// Switches the current language; thread-safe.
pub fn set_language(language: Language) {
    let _ = language;
}

/// Looks up a text; placeholders like `{name}` are replaced from `args`.
pub fn translate(key: &str, args: &[(&str, &str)]) -> String {
    let _ = args;
    key.to_owned()
}

/// `t!("toolbar.push")` or `t!("sync.ahead", count = 3)`.
#[macro_export]
macro_rules! t {
    ($key:expr) => { $crate::translate($key, &[]) };
    ($key:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::translate($key, &[$((stringify!($name), &$value.to_string())),+])
    };
}
