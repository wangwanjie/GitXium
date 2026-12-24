//! What is known about conflicts before an operation begins.

use gitxium_core::prediction::{Prediction, Unpredictable};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex},
    div,
    prelude::FluentBuilder as _,
};

use crate::{format, icons::IconName};

/// Files listed before the rest is only counted.
const MAX_LISTED: usize = 6;

fn explain(reason: Unpredictable) -> String {
    match reason {
        Unpredictable::OldGit(major, minor) => {
            t!("merge.unknown_git", version = format!("{major}.{minor}"))
        }
        Unpredictable::TooManyCommits => t!("merge.unknown_many"),
        Unpredictable::Merges => t!("merge.unknown_merges"),
        Unpredictable::NoBase => t!("merge.unknown_base"),
    }
}

/// `None` while it is being worked out.
pub fn render(prediction: Option<&Prediction>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (icon, color, title) = match prediction {
        None => (IconName::Search, theme.muted_foreground, t!("merge.predicting")),
        Some(Prediction::Clean) => (IconName::Check, theme.success, t!("merge.no_conflicts")),
        Some(Prediction::Conflicts { files, at: None }) => (
            IconName::TriangleAlert,
            theme.warning,
            t!("merge.conflicts", count = files.len()),
        ),
        Some(Prediction::Conflicts { files, at: Some(at) }) => (
            IconName::TriangleAlert,
            theme.warning,
            t!(
                "merge.conflicts_at",
                count = files.len(),
                name = format!("{} {}", format::short_id(&at.id), at.subject)
            ),
        ),
        Some(Prediction::Unknown(reason)) => {
            (IconName::CircleAlert, theme.muted_foreground, explain(*reason))
        }
    };
    let files = match prediction {
        Some(Prediction::Conflicts { files, .. }) => files.as_slice(),
        _ => &[],
    };
    let more = files.len().saturating_sub(MAX_LISTED);
    v_flex()
        .id("prediction")
        .test_support()
        .role(gpui_kit::Role::Status)
        .aria_label(format!("{title} {}", files.join(", ")))
        .gap_1()
        .child(
            h_flex()
                .gap_2()
                .child(Icon::new(icon).small().text_color(color))
                .child(div().flex_1().min_w_0().child(title)),
        )
        .children(files.iter().take(MAX_LISTED).map(|file| {
            div()
                .pl_6()
                .truncate()
                .text_color(theme.muted_foreground)
                .child(file.clone())
        }))
        .when(more > 0, |this| {
            this.child(div().pl_6().child(t!("app.publish.more", count = more)))
        })
        .into_any_element()
}
