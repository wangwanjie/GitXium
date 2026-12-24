//! UI text. Keys are dot-separated; four languages are embedded in the binary, falling back to English.
//!
//! Text lives in `locales/<language>/<namespace>.json`. A key is the dot-joined path inside the JSON
//! object; the file name only partitions ownership and is not part of the key. Keys must be unique
//! across the files of one language.

use std::{
    collections::HashMap,
    sync::{
        OnceLock,
        atomic::{AtomicU8, Ordering},
    },
};

include!(concat!(env!("OUT_DIR"), "/locales.rs"));

/// Supported languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    ZhHans,
    ZhHant,
    En,
    Ja,
}

impl Language {
    /// Every supported language, in the order a language picker should list them.
    pub const ALL: [Language; 4] = [Self::ZhHans, Self::ZhHant, Self::En, Self::Ja];

    /// Stable tag used for locale folders and settings files.
    pub fn code(self) -> &'static str {
        match self {
            Self::ZhHans => "zh-Hans",
            Self::ZhHant => "zh-Hant",
            Self::En => "en",
            Self::Ja => "ja",
        }
    }

    /// The language's name in itself, for a language picker.
    pub fn native_name(self) -> &'static str {
        match self {
            Self::ZhHans => "简体中文",
            Self::ZhHant => "繁體中文",
            Self::En => "English",
            Self::Ja => "日本語",
        }
    }

    /// Maps a locale identifier such as `zh_TW.UTF-8`, `zh-Hant-HK` or `ja-JP`.
    /// Returns `None` for languages without a translation.
    pub fn from_locale(locale: &str) -> Option<Self> {
        let locale = locale.split(['.', '@']).next().unwrap_or_default();
        let mut parts = locale.split(['-', '_']).map(str::to_ascii_lowercase);
        match parts.next()?.as_str() {
            "en" => Some(Self::En),
            "ja" => Some(Self::Ja),
            "zh" => {
                let rest: Vec<String> = parts.collect();
                let has = |tag: &str| rest.iter().any(|part| part == tag);
                // An explicit script wins over the region, so `zh-Hans-HK` stays simplified
                let traditional = has("hant") || (!has("hans") && (has("tw") || has("hk") || has("mo")));
                Some(if traditional { Self::ZhHant } else { Self::ZhHans })
            }
            _ => None,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::ZhHans => 0,
            Self::ZhHant => 1,
            Self::En => 2,
            Self::Ja => 3,
        }
    }
}

/// `0` follows the system; otherwise the language index plus one.
static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Switches the current language; thread-safe.
pub fn set_language(language: Language) {
    CURRENT.store(language.index() as u8 + 1, Ordering::Relaxed);
}

/// Goes back to the operating system's language, which is also the initial state.
pub fn follow_system() {
    CURRENT.store(0, Ordering::Relaxed);
}

/// Whether no explicit language has been chosen.
pub fn follows_system() -> bool {
    CURRENT.load(Ordering::Relaxed) == 0
}

/// The language in effect.
pub fn current_language() -> Language {
    match CURRENT.load(Ordering::Relaxed) {
        0 => system_language(),
        chosen => Language::ALL[usize::from(chosen - 1) % Language::ALL.len()],
    }
}

/// The operating system's preferred language among the supported ones, English otherwise.
/// Detected once per process because it is read on every frame.
pub fn system_language() -> Language {
    static SYSTEM: OnceLock<Language> = OnceLock::new();
    *SYSTEM.get_or_init(|| {
        sys_locale::get_locales()
            .find_map(|locale| Language::from_locale(&locale))
            .unwrap_or(Language::En)
    })
}

type Table = HashMap<String, String>;

fn tables() -> &'static [Table; 4] {
    static TABLES: OnceLock<[Table; 4]> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut tables: [Table; 4] = Default::default();
        for (code, _, text) in LOCALE_FILES {
            let Some(language) = Language::ALL
                .into_iter()
                .find(|language| language.code() == *code)
            else {
                continue;
            };
            // Invalid JSON is caught by the tests; at runtime the file is skipped and English is used
            if let Ok(value) = serde_json::from_str(text) {
                flatten(&mut tables[language.index()], String::new(), value);
            }
        }
        tables
    })
}

fn flatten(table: &mut Table, prefix: String, value: serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (name, child) in map {
                let key = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}.{name}")
                };
                flatten(table, key, child);
            }
        }
        serde_json::Value::String(text) => {
            table.insert(prefix, text);
        }
        _ => {}
    }
}

fn lookup(language: Language, key: &str) -> Option<&'static str> {
    let tables = tables();
    tables[language.index()]
        .get(key)
        .or_else(|| tables[Language::En.index()].get(key))
        .map(String::as_str)
}

/// Looks up a text in the given language; a missing key is returned unchanged so it is visible.
pub fn translate_in(language: Language, key: &str, args: &[(&str, &str)]) -> String {
    let Some(text) = lookup(language, key) else {
        return key.to_owned();
    };
    if args.is_empty() {
        return text.to_owned();
    }
    substitute(text, args)
}

/// Looks up a text; placeholders like `{name}` are replaced from `args`.
pub fn translate(key: &str, args: &[(&str, &str)]) -> String {
    translate_in(current_language(), key, args)
}

/// Replaces placeholders in a single pass, so braces inside a value are never expanded again.
fn substitute(text: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let value = rest.find('}').and_then(|end| {
            args.iter()
                .find(|(name, _)| *name == &rest[1..end])
                .map(|(_, value)| (end, *value))
        });
        match value {
            Some((end, value)) => {
                out.push_str(value);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Short description of an error, from the serialized `ErrorCode` such as `not_a_repository`.
pub fn error_title(code: &str) -> String {
    translate(&format!("error.{code}.title"), &[])
}

/// What to do about an error with this code.
pub fn error_hint(code: &str) -> String {
    translate(&format!("error.{code}.hint"), &[])
}

/// Name of a journal action such as `branch.delete`; unknown identifiers are shown as they are.
pub fn action_name(action: &str) -> String {
    lookup(current_language(), &format!("action.{action}")).map_or_else(|| action.to_owned(), str::to_owned)
}

/// `t!("toolbar.push")` or `t!("sync.ahead", count = 3)`.
#[macro_export]
macro_rules! t {
    ($key:expr) => { $crate::translate($key, &[]) };
    ($key:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::translate($key, &[$((stringify!($name), &$value.to_string())),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_once_and_keeps_unknown_braces() {
        assert_eq!(
            substitute("{a} of {b} {c} {", &[("a", "{b}"), ("b", "2")]),
            "{b} of 2 {c} {"
        );
    }
}
