//! Longer texts others wrote: descriptions, comments, answers of a model and Markdown files. They are shown formatted,
//! and one click away as they were typed.
//!
//! Formatting must not hide where something leads or tell anybody that it was read. So a link shows its target and only
//! opens web pages, and pictures are links: loading them would contact whatever server the text names.

use std::sync::LazyLock;

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, ClickEvent, ElementId, IntoElement as _, SharedString, Styled as _, Window,
    component::{
        Selectable as _, Sizable as _,
        button::Button,
        text::{TextView, TextViewStyle},
        tooltip::Tooltip,
    },
    rems,
};
use regex::Regex;

use super::common;
use crate::{hosting, icons::IconName};

/// `![text](address "title")`, with the bracket before it if it is itself the text of a link.
static PICTURE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(\[)?!\[([^\]]*)\]\(\s*<?([^\s)>]+)>?[^)]*\)"#).ok());
static TAG: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?i)<img\b[^>]*>").ok());
static SOURCE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?i)\bsrc\s*=\s*["']([^"']+)["']"#).ok());
static NAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?i)\balt\s*=\s*["']([^"']+)["']"#).ok());

/// The formatted text.
pub fn formatted(id: impl Into<ElementId>, text: &str) -> AnyElement {
    TextView::markdown(id, pictures_as_links(text, &t!("app.markdown.picture")))
        .style(TextViewStyle {
            paragraph_gap: rems(0.6),
            ..TextViewStyle::default()
        })
        .selectable(true)
        // What a text still brings along must not be fetched either
        .image_source(|_| {
            gpui_kit::ImageSource::from(|_: &mut Window, _: &mut App| {
                Some(Err(gpui_kit::ImageCacheError::Asset("not loaded".into())))
            })
        })
        .link_tooltip(|url, window, cx| Tooltip::new(url.clone()).build(window, cx))
        .on_link_click(|url, _, _, cx| hosting::open(url, cx))
        .text_sm()
        .into_any_element()
}

/// Changes between the formatted text and what was typed.
pub fn source_button(
    id: &'static str,
    source: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let label = if source {
        t!("app.markdown.show_formatted")
    } else {
        t!("app.markdown.show_source")
    };
    common::icon_button(id, IconName::CodeXml, label)
        .xsmall()
        .selected(source)
        .on_click(on_click)
}

/// Whether a file is written in Markdown, going by its name.
pub fn is_markdown(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    [".md", ".markdown", ".mdown", ".mkd"]
        .iter()
        .any(|end| name.ends_with(end))
}

/// Puts a link in the place of every picture, except in code.
fn pictures_as_links(text: &str, unnamed: &str) -> SharedString {
    if !text.contains("![") && !text.to_ascii_lowercase().contains("<img") {
        return text.to_owned().into();
    }
    let mut result = String::with_capacity(text.len());
    let mut fence: Option<&str> = None;
    for line in text.split_inclusive('\n') {
        let start = line.trim_start();
        let mark = ["```", "~~~"].into_iter().find(|mark| start.starts_with(mark));
        match (fence, mark) {
            (None, Some(mark)) => fence = Some(mark),
            (Some(open), Some(mark)) if open == mark => fence = None,
            (None, None) if !line.starts_with("    ") && !line.starts_with('\t') => {
                // Every other part is between backticks
                for (ix, part) in line.split('`').enumerate() {
                    if ix > 0 {
                        result.push('`');
                    }
                    if ix % 2 == 0 {
                        result.push_str(&linked(part, unnamed));
                    } else {
                        result.push_str(part);
                    }
                }
                continue;
            }
            _ => {}
        }
        result.push_str(line);
    }
    result.into()
}

fn linked(text: &str, unnamed: &str) -> String {
    let (Some(picture), Some(tag), Some(source), Some(name)) = (&*PICTURE, &*TAG, &*SOURCE, &*NAME) else {
        return text.to_owned();
    };
    let named = |name: &str| {
        let name = name.trim();
        if name.is_empty() { unnamed } else { name }.to_owned()
    };
    let text = picture.replace_all(text, |found: &regex::Captures| {
        let label = named(&found[2]);
        // A link cannot be within another one
        match found.get(1) {
            Some(_) => format!("[{label}"),
            None => format!("[{label}]({})", &found[3]),
        }
    });
    let text = tag.replace_all(&text, |found: &regex::Captures| {
        let Some(address) = source.captures(&found[0]) else {
            return String::new();
        };
        let label = name
            .captures(&found[0])
            .map_or_else(|| named(""), |name| named(&name[1]));
        format!("[{label}]({})", &address[1])
    });
    text.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_become_links() {
        for (text, expected) in [
            ("a ![shot](https://x/y.png) b", "a [shot](https://x/y.png) b"),
            ("![](https://x/y.png \"title\")", "[Picture](https://x/y.png)"),
            ("[![CI](https://x/b.svg)](https://ci)", "[CI](https://ci)"),
            (
                "<img width=\"9\" alt=\"Shot\" src=\"https://x/y.png\" />",
                "[Shot](https://x/y.png)",
            ),
            ("<IMG src='https://x/y.png'>", "[Picture](https://x/y.png)"),
            ("no picture", "no picture"),
        ] {
            assert_eq!(pictures_as_links(text, "Picture"), expected, "{text}");
        }
    }

    #[test]
    fn code_is_left_alone() {
        for text in [
            "`![a](b)`\n",
            "```md\n![a](b)\n```\n",
            "~~~\n```\n![a](b)\n~~~\n",
            "    ![a](b)\n",
        ] {
            assert_eq!(pictures_as_links(text, "Picture"), text);
        }
        let mixed = "```\n![a](b)\n```\n![a](b)";
        assert_eq!(pictures_as_links(mixed, "Picture"), "```\n![a](b)\n```\n[a](b)");
    }

    #[test]
    fn files_are_told_by_their_names() {
        assert!(is_markdown("docs/README.md") && is_markdown("a.Markdown"));
        assert!(!is_markdown("md") && !is_markdown("notes.md.txt") && !is_markdown("x.md/file"));
    }
}
