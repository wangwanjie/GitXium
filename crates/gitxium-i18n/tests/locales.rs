//! Consistency of the embedded locale files and of the keys the sources use.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use gitxium_core::ErrorCode;
use gitxium_i18n::{
    LOCALE_FILES, Language, current_language, follow_system, follows_system, set_language, system_language,
    t, translate, translate_in,
};

fn flatten(prefix: &str, value: &serde_json::Value, out: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::Object(map) => {
            for (name, child) in map {
                let key = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                flatten(&key, child, out);
            }
        }
        serde_json::Value::String(text) => out.push((prefix.to_owned(), text.clone())),
        other => panic!("{prefix}: only objects and strings are allowed, found {other}"),
    }
}

fn entries(language: Language) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    for (code, namespace, text) in LOCALE_FILES {
        if *code != language.code() {
            continue;
        }
        let value =
            serde_json::from_str(text).unwrap_or_else(|error| panic!("{code}/{namespace}.json: {error}"));
        let mut pairs = Vec::new();
        flatten("", &value, &mut pairs);
        for (key, text) in pairs {
            assert!(
                all.insert(key.clone(), text).is_none(),
                "{code}: duplicate key {key}"
            );
        }
    }
    all
}

fn placeholders(text: &str) -> BTreeSet<&str> {
    text.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(name, _)| name))
        .collect()
}

#[test]
fn languages_share_keys_and_placeholders_without_empty_values() {
    let english = entries(Language::En);
    assert!(!english.is_empty());
    for language in Language::ALL {
        let other = entries(language);
        assert_eq!(
            other.keys().collect::<Vec<_>>(),
            english.keys().collect::<Vec<_>>(),
            "key sets differ for {}",
            language.code()
        );
        for (key, text) in &other {
            assert!(!text.trim().is_empty(), "{}: {key} is empty", language.code());
            assert_eq!(
                placeholders(text),
                placeholders(&english[key]),
                "{}: placeholders of {key}",
                language.code()
            );
        }
    }
}

#[test]
fn every_error_code_has_a_title_and_a_hint() {
    use ErrorCode::*;
    let codes = [
        GitNotFound,
        NotARepository,
        InvalidArgument,
        NotFound,
        AlreadyExists,
        DirtyWorktree,
        Conflict,
        NothingToCommit,
        IdentityMissing,
        AuthFailed,
        Network,
        NonFastForward,
        NoUpstream,
        HookFailed,
        Locked,
        Cancelled,
        ConfirmationRequired,
        SecretDetected,
        Io,
        CommandFailed,
        StalePlan,
        OutcomeUnknown,
        NotPermitted,
        GitTooOld,
        NoWorktree,
        LocalFilesInTheWay,
        TransportBlocked,
    ];
    let english = entries(Language::En);
    for code in codes {
        // A new variant must be added to the list above and to the locale files
        match code {
            GitNotFound | NotARepository | InvalidArgument | NotFound | AlreadyExists | DirtyWorktree
            | Conflict | NothingToCommit | IdentityMissing | AuthFailed | Network | NonFastForward
            | NoUpstream | HookFailed | Locked | Cancelled | ConfirmationRequired | SecretDetected | Io
            | CommandFailed | StalePlan | OutcomeUnknown | NotPermitted | GitTooOld | NoWorktree
            | LocalFilesInTheWay | TransportBlocked => {}
        }
        let name = serde_json::to_value(code).unwrap();
        let name = name.as_str().unwrap();
        for part in ["title", "hint"] {
            let key = format!("error.{name}.{part}");
            assert!(english.contains_key(&key), "missing {key}");
        }
    }
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                sources(&path, out);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

/// Literal keys passed to `t!`, ignoring comment lines.
fn used_keys(source: &str) -> Vec<String> {
    let code: String = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut keys = Vec::new();
    for (index, _) in code.match_indices("t!(") {
        let is_other_macro = code[..index]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        if is_other_macro {
            continue;
        }
        if let Some(literal) = code[index + 3..].trim_start().strip_prefix('"')
            && let Some(end) = literal.find('"')
        {
            keys.push(literal[..end].to_owned());
        }
    }
    keys
}

#[test]
fn keys_used_in_sources_exist() {
    assert_eq!(
        used_keys("let a = t!(\"x.y\"); assert!(\"no\"); t!(\n  \"z\", n = 1)"),
        ["x.y", "z"]
    );
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    sources(crates, &mut files);
    let english = entries(Language::En);
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in files.iter().filter(|file| !file.starts_with(own)) {
        for key in used_keys(&fs::read_to_string(file).unwrap()) {
            assert!(
                english.contains_key(&key),
                "{}: unknown key {key}",
                file.display()
            );
        }
    }
}

// One test owns the process-wide language so parallel tests cannot interfere
#[test]
fn switching_fallback_and_placeholders() {
    assert!(follows_system());
    assert_eq!(current_language(), system_language());
    set_language(Language::Ja);
    assert_eq!(current_language(), Language::Ja);
    assert_eq!(t!("action.commit"), "コミット");
    assert_eq!(gitxium_i18n::action_name("branch.delete"), "ブランチを削除");
    assert_eq!(gitxium_i18n::action_name("unknown.thing"), "unknown.thing");
    set_language(Language::ZhHans);
    assert_eq!(gitxium_i18n::error_title("locked"), "仓库正被占用");
    assert_eq!(translate("no.such.key", &[]), "no.such.key");
    follow_system();
    assert!(follows_system());
    assert_eq!(translate_in(Language::En, "action.push", &[("x", "y")]), "Push");
}

#[test]
fn maps_system_locales() {
    let cases = [
        ("zh-CN", Some(Language::ZhHans)),
        ("zh_TW.UTF-8", Some(Language::ZhHant)),
        ("zh-Hant-CN", Some(Language::ZhHant)),
        ("zh-Hans-HK", Some(Language::ZhHans)),
        ("zh", Some(Language::ZhHans)),
        ("ja-JP", Some(Language::Ja)),
        ("en_GB.UTF-8", Some(Language::En)),
        ("fr-FR", None),
        ("", None),
    ];
    for (locale, language) in cases {
        assert_eq!(Language::from_locale(locale), language, "{locale}");
    }
}
