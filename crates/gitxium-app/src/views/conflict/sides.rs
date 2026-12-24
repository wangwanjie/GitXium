//! Names for the two sides of a conflict. "Mine" and "theirs" would be wrong half of the time: during a rebase the
//! user's own commit is the incoming side.

use gitxium_core::conflict::{ConflictCause, ConflictDetails, ConflictOrigin, ConflictSource, SideVersion};
use gitxium_i18n::t;
use gpui_kit::{
    App, InteractiveElement as _, IntoElement, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _,
    component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex},
    div, px,
};

use crate::format;

/// What our and their side are in this operation.
pub fn names(cause: ConflictCause) -> (String, String) {
    match cause {
        ConflictCause::Merge | ConflictCause::Squash => {
            (t!("app.conflict.side.branch"), t!("app.conflict.side.merged"))
        }
        ConflictCause::Rebase => (t!("app.conflict.side.new_base"), t!("app.conflict.side.replayed")),
        ConflictCause::CherryPick => (t!("app.conflict.side.branch"), t!("app.conflict.side.picked")),
        ConflictCause::Revert => (t!("app.conflict.side.branch"), t!("app.conflict.side.reverted")),
        ConflictCause::Stash => (t!("app.conflict.side.files"), t!("app.conflict.side.stash")),
        ConflictCause::Unknown => (t!("app.conflict.ours"), t!("app.conflict.theirs")),
    }
}

/// The shortest name a person would use.
fn short(source: &ConflictSource) -> String {
    match (&source.name, &source.commit) {
        (Some(name), _) => name.clone(),
        (None, Some(commit)) => format::short_id(&commit.id).to_owned(),
        (None, None) => "HEAD".into(),
    }
}

/// One sentence about what Git was doing.
pub fn operation(origin: &ConflictOrigin) -> String {
    let branch = origin.branch.clone().unwrap_or_else(|| "HEAD".into());
    let (from, onto) = (short(&origin.theirs), short(&origin.ours));
    match origin.cause {
        ConflictCause::Merge => t!("app.conflict.doing.merge", source = from, name = branch),
        ConflictCause::Squash => t!("app.conflict.doing.squash", source = from, name = branch),
        ConflictCause::Rebase => t!("app.conflict.doing.rebase", name = branch, target = onto),
        ConflictCause::CherryPick => t!("app.conflict.doing.pick", source = from, name = branch),
        ConflictCause::Revert => t!("app.conflict.doing.revert", source = from, name = branch),
        ConflictCause::Stash => t!("app.conflict.doing.stash", name = branch),
        ConflictCause::Unknown => t!("app.conflict.doing.unknown"),
    }
}

/// Branch, commit and earlier file name, as far as known. Everyday mode does without IDs.
pub fn describe(source: &ConflictSource, side: Option<&SideVersion>, simple: bool) -> String {
    let mut parts = vec![];
    parts.extend(source.name.clone());
    if let Some(commit) = &source.commit {
        parts.push(if simple {
            commit.subject.clone()
        } else {
            format!("{} {}", format::short_id(&commit.id), commit.subject)
        });
    }
    if let Some(from) = side.and_then(|side| side.renamed_from.as_ref()) {
        parts.push(t!("app.conflict.renamed_from", name = from));
    }
    parts.join(" · ")
}

/// Our side; a rebase may have put more on top of its new base already.
pub fn describe_ours(details: &ConflictDetails, simple: bool) -> String {
    let text = describe(&details.origin.ours, details.ours.as_ref(), simple);
    match details.origin.replayed {
        0 => text,
        count => format!("{text} · {}", t!("app.conflict.replayed", count = count)),
    }
}

pub fn describe_base(details: &ConflictDetails, simple: bool) -> String {
    let source = ConflictSource {
        name: None,
        commit: details.origin.base.clone(),
    };
    describe(&source, None, simple)
}

/// Where both sides and their common ancestor come from.
pub fn sources(details: &ConflictDetails, simple: bool, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let (ours, theirs) = names(details.origin.cause);
    let mut lines = vec![
        ("source-ours", theme.chart_1, ours, describe_ours(details, simple)),
        (
            "source-theirs",
            theme.chart_2,
            theirs,
            describe(&details.origin.theirs, details.theirs.as_ref(), simple),
        ),
    ];
    if details.origin.base.is_some() && !simple {
        lines.push((
            "source-base",
            theme.muted_foreground,
            t!("app.conflict.base"),
            describe_base(details, simple),
        ));
    }
    v_flex()
        .w_full()
        .gap_1()
        .text_xs()
        .children(lines.into_iter().map(|(id, color, name, source)| {
            h_flex()
                .id(id)
                .test_support()
                .aria_label(format!("{name}: {source}"))
                .gap_2()
                .child(div().flex_none().size(px(8.)).rounded_full().bg(color))
                .child(div().flex_none().font_semibold().child(name))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(source),
                )
        }))
}
