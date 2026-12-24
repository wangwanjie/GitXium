//! Conflicts that are not about lines of text: deleted, renamed and binary files, links and submodules. Each way out is
//! a card that says what it means, with its own button.

use gitxium_core::conflict::{
    ConflictDetails, ConflictKind, OnDisk, RenameChoice, RenameConflict, Resolution, SideVersion,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, button::Button, h_flex,
        scroll::ScrollableElement as _, v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use super::{ConflictView, sides};
use crate::{format, settings::settings};

struct Card {
    title: String,
    source: String,
    fact: String,
    action: Option<(&'static str, String, Decision)>,
}

#[derive(Clone)]
enum Decision {
    File(Resolution),
    Rename(RenameConflict, RenameChoice),
}

fn hint(details: &ConflictDetails) -> String {
    if details.rename.is_some() {
        return t!("app.conflict.hint_rename");
    }
    match (details.kind, &details.base, &details.ours, &details.theirs) {
        (_, _, None, None) => t!("app.conflict.hint_both_gone"),
        (_, Some(_), None, _) | (_, Some(_), _, None) => t!("app.conflict.deleted_hint"),
        (_, None, None, _) | (_, None, _, None) => t!("app.conflict.hint_one_side"),
        (ConflictKind::Submodule, ..) => t!("app.conflict.hint_submodule"),
        (ConflictKind::Link, ..) => t!("app.conflict.hint_link"),
        _ => t!("app.conflict.binary_hint"),
    }
}

/// What the file is on one side.
fn fact(side: Option<&SideVersion>, had_base: bool) -> String {
    let Some(side) = side else {
        return if had_base {
            t!("app.conflict.fact_deleted")
        } else {
            t!("app.conflict.fact_absent")
        };
    };
    if let Some(commit) = &side.commit {
        let id = format::short_id(&commit.id);
        return if commit.subject.is_empty() {
            t!("app.conflict.fact_commit_missing", id = id)
        } else {
            t!("app.conflict.fact_commit", id = id, name = commit.subject)
        };
    }
    match &side.link {
        Some(target) => t!("app.conflict.fact_link", name = target),
        None => format::bytes(side.size),
    }
}

fn cards(details: &ConflictDetails, simple: bool) -> Vec<Card> {
    let (ours_name, theirs_name) = sides::names(details.origin.cause);
    let ours_source = sides::describe_ours(details, simple);
    let theirs_source = sides::describe(&details.origin.theirs, details.theirs.as_ref(), simple);
    if let Some(rename) = &details.rename {
        let name = |title: String, source: String, path: &str, id: &'static str, choice: RenameChoice| Card {
            title,
            source,
            fact: t!("app.conflict.fact_renamed", name = path),
            action: Some((
                id,
                t!("app.conflict.use_name", name = format::split_path(path).1),
                Decision::Rename(rename.clone(), choice),
            )),
        };
        return vec![
            name(
                ours_name,
                ours_source,
                &rename.ours,
                "rename-ours",
                RenameChoice::Ours,
            ),
            name(
                theirs_name,
                theirs_source,
                &rename.theirs,
                "rename-theirs",
                RenameChoice::Theirs,
            ),
            Card {
                title: t!("app.conflict.both_names"),
                source: String::new(),
                fact: t!("app.conflict.fact_both_names"),
                action: Some((
                    "rename-both",
                    t!("app.conflict.use_both_names"),
                    Decision::Rename(rename.clone(), RenameChoice::Both),
                )),
            },
        ];
    }
    let had_base = details.base.is_some();
    let (ours, theirs) = (details.ours.as_ref(), details.theirs.as_ref());
    let button = |side: Option<&SideVersion>, other: Option<&SideVersion>| match (side, other) {
        (None, _) => t!("app.conflict.delete_file"),
        (Some(_), None) => t!("app.conflict.keep_file"),
        (Some(_), Some(_)) => t!("app.conflict.use_version"),
    };
    let mut cards = vec![Card {
        title: ours_name,
        source: ours_source,
        fact: fact(ours, had_base),
        action: Some((
            "take-ours",
            button(ours, theirs),
            Decision::File(Resolution::Ours),
        )),
    }];
    cards.push(Card {
        title: theirs_name,
        source: theirs_source,
        fact: fact(theirs, had_base),
        // When both are gone there is only one thing to do
        action: (ours.is_some() || theirs.is_some()).then(|| {
            (
                "take-theirs",
                button(theirs, ours),
                Decision::File(Resolution::Theirs),
            )
        }),
    });
    let on_disk = match (&details.on_disk, &details.checked_out) {
        (OnDisk::AsGitLeftIt, _) => None,
        (OnDisk::Changed(_), Some(commit)) => Some(t!(
            "app.conflict.fact_commit",
            id = format::short_id(&commit.id),
            name = commit.subject
        )),
        (OnDisk::Changed(_), None) => Some(t!("app.conflict.fact_edited")),
        (OnDisk::Deleted, _) => Some(t!("app.conflict.outside_deleted")),
    };
    if let Some(fact) = on_disk {
        cards.push(Card {
            title: t!("app.conflict.on_disk"),
            source: String::new(),
            fact,
            action: Some((
                "take-disk",
                t!("app.conflict.take_disk"),
                Decision::File(Resolution::Worktree),
            )),
        });
    }
    if had_base {
        cards.push(Card {
            title: t!("app.conflict.base"),
            source: sides::describe_base(details, simple),
            fact: fact(details.base.as_ref(), true),
            action: None,
        });
    }
    cards
}

impl ConflictView {
    fn carry_out(&mut self, decision: Decision, cx: &mut Context<Self>) {
        match decision {
            Decision::File(resolution) => self.resolve(resolution, cx),
            Decision::Rename(rename, choice) => {
                let Some(draft) = self.draft.clone() else {
                    return;
                };
                let version = draft.read(cx).version().to_owned();
                self.decide(
                    draft,
                    move |repo| repo.resolve_rename(&rename, choice, &version),
                    cx,
                );
            }
        }
    }

    pub(super) fn render_decision(&self, details: &ConflictDetails, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let simple = settings(cx).simple;
        let cards =
            cards(details, simple).into_iter().map(|card| {
                h_flex()
                    .p_3()
                    .gap_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .text_sm()
                            .child(div().font_semibold().child(card.title))
                            .when(!card.source.is_empty(), |this| {
                                this.child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(card.source),
                                )
                            })
                            .child(card.fact),
                    )
                    .when_some(card.action, |this, (id, label, decision)| {
                        this.child(Button::new(id).small().label(label).disabled(self.busy).on_click(
                            cx.listener(move |this, _, _, cx| this.carry_out(decision.clone(), cx)),
                        ))
                    })
            });
        let change = details.change.as_ref().map(|change| {
            let title = if details.base.is_some() {
                t!("app.conflict.change")
            } else {
                t!("app.conflict.content")
            };
            v_flex()
                .gap_1()
                .child(div().text_sm().font_semibold().child(title))
                .child(
                    v_flex()
                        .py_2()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .children(change.lines().map(|line| {
                            let color = match line.as_bytes().first() {
                                Some(b'+') => Some(theme.success),
                                Some(b'-') => Some(theme.danger),
                                _ => None,
                            };
                            div()
                                .px_3()
                                .min_h(px(16.))
                                .when_some(color, |this, color| this.bg(color.opacity(0.12)))
                                .child(line.replace('\t', "    "))
                        })),
                )
        });
        div()
            .flex_1()
            .min_h_0()
            .child(
                div().size_full().overflow_y_scrollbar().child(
                    v_flex()
                        .id("conflict-decision")
                        .test_support()
                        .p_3()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child(hint(details)),
                        )
                        .when(
                            details.rename.is_some() && details.on_disk != OnDisk::AsGitLeftIt,
                            |this| {
                                this.child(
                                    div()
                                        .id("rename-edited")
                                        .test_support()
                                        .text_sm()
                                        .text_color(theme.warning)
                                        .child(t!("app.conflict.rename_edited")),
                                )
                            },
                        )
                        .children(cards)
                        .children(change),
                ),
            )
            .into_any_element()
    }
}
