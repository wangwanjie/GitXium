//! Says which changes a merge or rebase would leave out, because a revert took them back before.

use gitxium_core::taken_back::TakenBackSearch;
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex},
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{format, icons::IconName};

/// Commits named for each revert before the rest is only counted.
const MAX_LISTED: usize = 5;

/// `rebase_onto` names the other branch when this one is rebased.
pub fn render(search: &TakenBackSearch, rebase_onto: Option<&str>, cx: &App) -> Option<AnyElement> {
    let theme = cx.theme();
    if search.found.is_empty() {
        return search.incomplete.then(|| {
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t!("merge_traps.taken.incomplete"))
                .into_any_element()
        });
    }
    let count = search.commit_count();
    let title = match rebase_onto {
        Some(source) => t!("merge_traps.taken.warning_rebase", count = count, source = source),
        None => t!("merge_traps.taken.warning", count = count),
    };
    let line = |id: &str, subject: &str| format!("{} {subject}", format::short_id(id));
    let names = search.found.iter().flat_map(|found| &found.commits);
    let names: Vec<_> = names.map(|title| title.subject.clone()).collect();
    Some(
        v_flex()
            .id("taken-back")
            .test_support()
            .role(gpui_kit::Role::Status)
            .aria_label(format!("{title} {}", names.join(", ")))
            .max_h(rems(14.))
            .overflow_y_scroll()
            .gap_1()
            .child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .small()
                            .text_color(theme.warning),
                    )
                    .child(div().flex_1().min_w_0().child(title)),
            )
            .children(search.found.iter().map(|found| {
                let more = found.count.saturating_sub(MAX_LISTED);
                v_flex()
                    .pl_6()
                    .text_color(theme.muted_foreground)
                    .children(
                        found
                            .commits
                            .iter()
                            .take(MAX_LISTED)
                            .map(|title| div().truncate().child(line(&title.id, &title.subject))),
                    )
                    .when(more > 0, |this| this.child(t!("app.publish.more", count = more)))
                    .child(div().text_xs().truncate().child(t!(
                        "merge_traps.taken.by",
                        name = line(&found.revert.id, &found.revert.subject)
                    )))
            }))
            .when(search.incomplete, |this| {
                this.child(div().pl_6().text_xs().child(t!("merge_traps.taken.incomplete")))
            })
            .into_any_element(),
    )
}
