//! Subject lines after the Conventional Commits and gitmoji conventions. Works on text only.

/// Types in the order people need them most.
pub const TYPES: [&str; 11] = [
    "feat", "fix", "docs", "refactor", "perf", "test", "build", "ci", "style", "chore", "revert",
];

/// A symbol with the name other tools know it by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Emoji {
    pub symbol: &'static str,
    pub name: &'static str,
}

macro_rules! emojis {
    ($($name:literal $symbol:literal)*) => {
        /// The most common ones, in the order people need them most.
        pub const EMOJIS: &[Emoji] = &[$(Emoji { symbol: $symbol, name: $name }),*];
    };
}

emojis! {
    "sparkles" "✨"
    "bug" "🐛"
    "ambulance" "🚑️"
    "memo" "📝"
    "recycle" "♻️"
    "zap" "⚡️"
    "art" "🎨"
    "fire" "🔥"
    "white_check_mark" "✅"
    "lock" "🔒️"
    "lipstick" "💄"
    "tada" "🎉"
    "bookmark" "🔖"
    "construction" "🚧"
    "green_heart" "💚"
    "construction_worker" "👷"
    "arrow_up" "⬆️"
    "arrow_down" "⬇️"
    "heavy_plus_sign" "➕"
    "heavy_minus_sign" "➖"
    "wrench" "🔧"
    "globe_with_meridians" "🌐"
    "pencil2" "✏️"
    "rewind" "⏪️"
    "twisted_rightwards_arrows" "🔀"
    "truck" "🚚"
    "boom" "💥"
    "wheelchair" "♿️"
    "card_file_box" "🗃️"
    "loud_sound" "🔊"
    "rotating_light" "🚨"
    "rocket" "🚀"
}

/// The part before the colon: `type(scope)!: `.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prefix {
    pub kind: String,
    pub scope: Option<String>,
    pub breaking: bool,
}

/// Splits a subject such as `feat(ui)!: text`. Only known types count, because `Note: text` is an ordinary sentence.
fn split(subject: &str) -> Option<(Prefix, &str)> {
    let (head, rest) = subject.split_once(':')?;
    let (head, breaking) = match head.strip_suffix('!') {
        Some(head) => (head, true),
        None => (head, false),
    };
    let (kind, scope) = match head.split_once('(') {
        Some((kind, scope)) => (kind, Some(scope.strip_suffix(')')?)),
        None => (head, None),
    };
    TYPES.contains(&kind).then(|| {
        let prefix = Prefix {
            kind: kind.to_owned(),
            scope: scope.map(str::to_owned).filter(|scope| !scope.is_empty()),
            breaking,
        };
        (prefix, rest.trim_start())
    })
}

pub fn prefix(message: &str) -> Option<Prefix> {
    split(message.lines().next().unwrap_or_default()).map(|(prefix, _)| prefix)
}

/// Applies a change to the first line and leaves the rest alone.
fn change_subject(message: &str, change: impl FnOnce(&str) -> String) -> String {
    match message.split_once('\n') {
        Some((subject, body)) => format!("{}\n{body}", change(subject)),
        None => change(message),
    }
}

/// Puts a prefix in front of the subject, in place of the one it had; `None` takes it away.
pub fn with_prefix(message: &str, prefix: Option<&Prefix>) -> String {
    change_subject(message, |subject| {
        let text = split(subject).map_or(subject, |(_, text)| text);
        let Some(prefix) = prefix else {
            return text.to_owned();
        };
        let scope = prefix
            .scope
            .as_ref()
            .map_or_else(String::new, |scope| format!("({scope})"));
        let breaking = if prefix.breaking { "!" } else { "" };
        format!("{}{scope}{breaking}: {text}", prefix.kind)
    })
}

/// The symbol a text begins with, written as itself or as `:name:`, and what follows.
fn split_emoji(text: &str) -> Option<(Emoji, &str)> {
    EMOJIS.iter().find_map(|emoji| {
        // Some programs leave out the character that asks for the colorful form
        let plain = emoji.symbol.trim_end_matches('\u{fe0f}');
        let rest = text
            .strip_prefix(emoji.symbol)
            .or_else(|| text.strip_prefix(plain))
            .or_else(|| {
                text.strip_prefix(':')?
                    .strip_prefix(emoji.name)?
                    .strip_prefix(':')
            })?;
        Some((*emoji, rest.trim_start()))
    })
}

pub fn emoji(message: &str) -> Option<Emoji> {
    let subject = message.lines().next().unwrap_or_default();
    let text = split(subject).map_or(subject, |(_, text)| text);
    split_emoji(text).map(|(emoji, _)| emoji)
}

/// Begins the subject with a symbol, after a type if there is one, in place of the one it had.
pub fn with_emoji(message: &str, emoji: Option<Emoji>) -> String {
    let prefix = prefix(message);
    let changed = change_subject(message, |subject| {
        let text = split(subject).map_or(subject, |(_, text)| text);
        let text = split_emoji(text).map_or(text, |(_, text)| text);
        match emoji {
            Some(emoji) => format!("{} {text}", emoji.symbol),
            None => text.to_owned(),
        }
    });
    match prefix {
        Some(prefix) => with_prefix(&changed, Some(&prefix)),
        None => changed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(kind: &str) -> Prefix {
        Prefix {
            kind: kind.into(),
            ..Prefix::default()
        }
    }

    #[test]
    fn a_type_is_added_replaced_and_taken_away() {
        let message = "Log in\n\nfix: not a subject\n";
        let added = with_prefix(message, Some(&typed("feat")));
        assert_eq!(added, "feat: Log in\n\nfix: not a subject\n");
        let full = Prefix {
            kind: "fix".into(),
            scope: Some("界面".into()),
            breaking: true,
        };
        let replaced = with_prefix(&added, Some(&full));
        assert!(replaced.starts_with("fix(界面)!: Log in\n"));
        assert_eq!(prefix(&replaced), Some(full));
        assert_eq!(with_prefix(&replaced, None), message);
        assert_eq!(with_prefix("", Some(&typed("docs"))), "docs: ");
    }

    #[test]
    fn ordinary_sentences_have_no_type() {
        for message in ["Note: read this", "feature: x", "fix(a: b", "a feat: b", ""] {
            assert_eq!(prefix(message), None, "{message}");
        }
        assert_eq!(prefix("fix(): x").unwrap().scope, None);
    }

    #[test]
    fn a_symbol_goes_behind_the_type() {
        let (sparkles, bug) = (EMOJIS[0], EMOJIS[1]);
        assert_eq!(with_emoji("Log in\n\nWhy", Some(sparkles)), "✨ Log in\n\nWhy");
        let both = with_emoji("feat(ui): Log in", Some(sparkles));
        assert_eq!(both, "feat(ui): ✨ Log in");
        assert_eq!(with_emoji(&both, Some(bug)), "feat(ui): 🐛 Log in");
        assert_eq!(with_prefix(&both, Some(&typed("fix"))), "fix: ✨ Log in");
        assert_eq!(with_emoji(&both, None), "feat(ui): Log in");
        assert_eq!(emoji(":bug: text"), Some(bug));
        assert_eq!(emoji("♻ text").unwrap().name, "recycle");
        assert_eq!(emoji("bug"), None);
        let names: std::collections::HashSet<_> = EMOJIS.iter().map(|emoji| emoji.name).collect();
        assert_eq!(names.len(), EMOJIS.len());
    }
}
