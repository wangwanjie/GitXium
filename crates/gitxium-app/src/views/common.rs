//! Small pieces shared by the views: list states, badges and headings.

use gitxium_core::{
    GitError,
    model::{ChangeKind, FileChange, RefInfo, RefKind},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Rems, Render, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        resizable::ResizableState,
        skeleton::Skeleton,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use crate::{
    dialogs::git_output,
    format,
    icons::IconName,
    settings::{settings, update_settings},
    surface,
};

/// The split views whose sizes are only kept in the settings, each under a name of its own.
#[derive(Debug, Clone, Copy)]
pub enum Split {
    /// The column on the left of the home page.
    Home,
    Lines,
    Pair,
    Compare,
    Browse,
    Version,
    VersionCompare,
    /// Both versions above the result.
    Conflict,
    /// Both versions beside the result.
    ConflictColumns,
    Merge,
    /// The left side of every comparison of two versions, as a share of the width.
    Diff,
    /// The same for both versions in the merge window.
    MergeColumns,
    Tasks,
    Pulls,
    PullFiles,
}

impl Split {
    fn name(self, part: usize) -> String {
        format!("{self:?}:{part}")
    }

    /// The size of the first part, where the user has changed it.
    pub fn chosen(self, cx: &App) -> Option<Pixels> {
        self.chosen_part(0, cx)
    }

    pub fn chosen_part(self, part: usize, cx: &App) -> Option<Pixels> {
        let size = settings(cx).splits.get(&self.name(part)).copied()?;
        (size.is_finite() && size > 0.).then(|| px(size))
    }

    pub fn size(self, usual: Pixels, cx: &App) -> Pixels {
        self.chosen(cx).unwrap_or(usual)
    }

    /// The share of the left side, for a split that keeps that instead of a width.
    pub fn share(self, cx: &App) -> f32 {
        let share = settings(cx).splits.get(&self.name(0)).copied();
        share.filter(|share| *share > 0. && *share < 1.).unwrap_or(0.5)
    }

    pub fn keep_share(self, share: f32, cx: &mut App) {
        update_settings(cx, |settings| {
            if share == 0.5 {
                settings.splits.remove(&self.name(0));
            } else {
                settings.splits.insert(self.name(0), share);
            }
        });
    }

    /// Remembers the sizes once a divider was dragged. The last part takes what is left, so it has none of its own.
    pub fn keep(self) -> impl Fn(&Entity<ResizableState>, &mut Window, &mut App) + 'static {
        move |state, _, cx| {
            let sizes = state.read(cx).sizes().clone();
            let count = sizes.len().saturating_sub(1);
            update_settings(cx, |settings| {
                for (part, size) in sizes.into_iter().take(count).enumerate() {
                    settings.splits.insert(self.name(part), f32::from(size));
                }
            });
        }
    }
}

/// How wide a button with a name of any length may get: `least` in a small window, and this share of a larger one.
pub fn name_limit(least: Rems, share: f32, window: &Window) -> Pixels {
    least
        .to_pixels(window.rem_size())
        .max(window.viewport_size().width * share)
}

/// What a title bar holds. The bar grows with its content instead of cutting it off, which would push whatever is at the
/// end out of the window. This takes the room there is and none besides.
pub fn title_content(content: impl IntoElement) -> impl IntoElement {
    div()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .child(div().absolute().inset_0().child(content))
}

/// Placeholder rows for a load that takes noticeably long.
pub fn loading_rows(cx: &App) -> AnyElement {
    let widths = [0.7, 0.5, 0.82, 0.6, 0.75, 0.45];
    v_flex()
        .size_full()
        .p_4()
        .gap_3()
        .children(widths.map(|width| {
            Skeleton::new()
                .h(rems(0.9))
                .w(gpui_kit::relative(width))
                .rounded(cx.theme().radius)
        }))
        .into_any_element()
}

/// An empty list, saying why it is empty and what to do next.
pub fn empty(
    icon: IconName,
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    cx: &App,
) -> AnyElement {
    empty_with(icon, title, hint, None, cx)
}

/// The same with a button for what to do next, right below the hint.
pub fn empty_with(
    icon: IconName,
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    action: Option<Button>,
    cx: &App,
) -> AnyElement {
    let hint: SharedString = hint.into();
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .text_center()
        .child(Icon::new(icon).size_8().text_color(cx.theme().muted_foreground))
        .child(div().font_medium().child(title.into()))
        .when(!hint.is_empty(), |this| {
            this.child(
                div()
                    .max_w(rems(26.))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint),
            )
        })
        .children(action.map(|action| div().pt_2().child(action)))
        .into_any_element()
}

/// A failed load: localized explanation, advice, retry and Git's own words on demand.
pub fn error(
    id: &'static str,
    error: &GitError,
    retry: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let expanded = window.use_keyed_state(id, cx, |_, _| false);
    let open = *expanded.read(cx);
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .child(
            Icon::new(IconName::CircleAlert)
                .size_8()
                .text_color(cx.theme().danger),
        )
        .child(div().font_medium().child(format::error_title(error)))
        .child(
            div()
                .max_w(rems(28.))
                .text_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(format::error_hint(error)),
        )
        .child(
            h_flex()
                .pt_2()
                .gap_2()
                .child(
                    Button::new((id, 0usize))
                        .small()
                        .primary()
                        .label(t!("app.common.retry"))
                        .on_click(move |_, window, cx| retry(window, cx)),
                )
                .child(
                    Button::new((id, 1usize))
                        .small()
                        .ghost()
                        .label(if open {
                            t!("app.common.hide_details")
                        } else {
                            t!("app.common.show_details")
                        })
                        .on_click(move |_, _, cx| {
                            expanded.update(cx, |open, cx| {
                                *open = !*open;
                                cx.notify();
                            });
                        }),
                ),
        )
        .when(open, |this| {
            this.child(
                div()
                    .w_full()
                    .max_w(rems(40.))
                    .child(git_output(format::error_details(error).into(), cx)),
            )
        })
        .into_any_element()
}

/// The second click of two on the same row. Held keys mean that rows are being selected.
pub fn is_double_click(event: &gpui_kit::ClickEvent) -> bool {
    event.click_count() == 2 && !event.modifiers().modified()
}

/// Background of the selected row. The theme's own list color is limited to a faint tint.
pub fn selection(cx: &App) -> Hsla {
    cx.theme().sidebar_accent
}

/// Color of a change kind; the letter next to it carries the same meaning.
pub fn change_color(kind: ChangeKind, cx: &App) -> Hsla {
    let theme = cx.theme();
    match kind {
        ChangeKind::Added | ChangeKind::Untracked | ChangeKind::Copied => theme.success,
        ChangeKind::Modified | ChangeKind::Renamed | ChangeKind::TypeChanged => theme.warning,
        ChangeKind::Deleted | ChangeKind::Conflicted => theme.danger,
    }
}

/// Fixed-width letter, so file names line up.
pub fn change_badge(kind: ChangeKind, cx: &App) -> impl IntoElement {
    div()
        .w(rems(1.))
        .flex_none()
        .text_center()
        .text_xs()
        .font_semibold()
        .font_family(cx.theme().mono_font_family.clone())
        .text_color(change_color(kind, cx))
        .child(format::change_letter(kind))
}

/// `+12 −3`, omitted for binary files.
pub fn line_counts(change: &FileChange, cx: &App) -> impl IntoElement {
    counts(change.additions.unwrap_or(0), change.deletions.unwrap_or(0), cx)
}

pub fn counts(additions: u32, deletions: u32, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    h_flex()
        .flex_none()
        .gap_1()
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .when(additions > 0, |this| {
            this.child(div().text_color(theme.success).child(format!("+{additions}")))
        })
        .when(deletions > 0, |this| {
            this.child(div().text_color(theme.danger).child(format!("−{deletions}")))
        })
}

/// File name first and the folder after it in a quiet color: the name survives when space is short.
pub fn path_label(path: &str, cx: &App) -> impl IntoElement + use<> {
    let (folder, name) = format::split_path(path);
    h_flex()
        .flex_1()
        .min_w_0()
        .gap_2()
        .child(div().min_w_0().truncate().child(name.to_owned()))
        .when(!folder.is_empty(), |this| {
            this.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(folder.trim_end_matches('/').to_owned()),
            )
        })
}

/// The branch that is checked out has a check mark instead.
pub fn marked_icon(info: &RefInfo) -> IconName {
    if info.is_head {
        IconName::Check
    } else {
        ref_icon(info.kind)
    }
}

pub fn ref_icon(kind: RefKind) -> IconName {
    match kind {
        RefKind::LocalBranch => IconName::GitBranch,
        RefKind::RemoteBranch => IconName::Globe,
        RefKind::Tag => IconName::Tag,
    }
}

/// Says in words that a row is the current one, for lists where filling the row would look like a selection.
pub fn current_mark(cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    div()
        .flex_none()
        .px_1p5()
        .rounded_full()
        .bg(theme.primary)
        .text_color(theme.primary_foreground)
        .text_xs()
        .font_semibold()
        .child(t!("repo.sidebar.current"))
}

/// A thick line at the start of a row that leads to the current one. The row must be positioned.
pub fn current_bar(cx: &App) -> impl IntoElement + use<> {
    div()
        .absolute()
        .left_0()
        .top(rems(0.2))
        .bottom(rems(0.2))
        .w(rems(0.25))
        .rounded_full()
        .bg(cx.theme().primary)
}

/// Branch or tag marker in the history. The checked-out branch is filled and has a check mark. Other branches take the
/// color of their `lane`, so that the eye finds the line that belongs to a name.
pub fn ref_badge(info: &RefInfo, lane: Option<Hsla>, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let color = match info.kind {
        RefKind::LocalBranch => lane.unwrap_or(theme.primary),
        RefKind::RemoteBranch => theme.muted_foreground,
        RefKind::Tag => theme.warning,
    };
    let name: SharedString = info.name.clone().into();
    h_flex()
        .id(SharedString::from(format!("badge:{}", info.full_name)))
        .test_support()
        // Shortens its name where space is short, but keeps the icon and its border
        .flex_shrink(1.)
        .min_w(rems(1.7))
        .max_w(rems(20.))
        .h(rems(1.2))
        .px_1p5()
        .gap_1()
        .rounded_full()
        .text_xs()
        .map(|this| {
            if info.is_head {
                this.bg(surface::lit(theme.primary, cx))
                    .text_color(theme.primary_foreground)
                    .font_semibold()
            } else {
                // A stronger tone than the tint behind it, which keeps small letters readable
                this.bg(color.opacity(0.13))
                    .when(!theme.shadow, |this| this.border_1().border_color(color))
                    .text_color(surface::blend(color, theme.foreground, 0.25))
            }
        })
        .child(Icon::new(marked_icon(info)).size_3().flex_none())
        .child(div().min_w_0().truncate().child(name.clone()))
        .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
}

/// One of the colors of the theme, always the same for a name.
pub fn name_color(name: &str, cx: &App) -> Hsla {
    let theme = cx.theme();
    let colors = [
        theme.chart_1,
        theme.chart_2,
        theme.chart_3,
        theme.chart_4,
        theme.chart_5,
    ];
    // FNV-1a. The upper half goes in as well, because the lower bits alone put most short names on two or three colors
    let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    colors[(hash ^ (hash >> 16)) as usize % colors.len()]
}

/// What is written on a color of the theme. Those colors are made to stand out from the background, so it does as well.
pub fn on_color(cx: &App) -> Hsla {
    cx.theme().primary_foreground
}

/// Circle with the author's initial; the color is stable per author.
pub fn avatar(name: &str, cx: &App) -> impl IntoElement + use<> {
    let color = name_color(name, cx);
    let initial = name
        .chars()
        .next()
        .map_or_else(|| "?".to_owned(), |first| first.to_uppercase().to_string());
    h_flex()
        .size_7()
        .flex_none()
        .justify_center()
        .rounded_full()
        .bg(surface::lit(color, cx))
        .text_color(on_color(cx))
        .text_sm()
        .font_semibold()
        .child(initial)
}

/// A quiet square button with an icon; the label is its tooltip and accessible name.
pub fn icon_button(
    id: impl Into<gpui_kit::ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
) -> Button {
    let label: SharedString = label.into();
    Button::new(id)
        .ghost()
        .small()
        .icon(Icon::new(icon))
        .accessibility_label(label.clone())
        .tooltip(label)
}

/// The name of what is being dragged, below the pointer.
pub struct DragImage(pub SharedString);

impl Render for DragImage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .max_w(rems(14.))
            .px_3()
            .py_1()
            .truncate()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.drag_border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .text_sm()
            .child(self.0.clone())
    }
}
