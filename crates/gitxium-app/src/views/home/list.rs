//! The repositories of the home page: favorites, groups and the recent ones that are not arranged.

use std::path::{Path, PathBuf};

use gitxium_core::projects::Glance;
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::Button,
        h_flex,
        input::Input,
        menu::{ContextMenuExt as _, PopupMenuItem},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{Home, HomeEvent, home_relative};
use crate::{
    actions::{
        item, perform, registry,
        target::{Object, Target},
    },
    commands::{arrange, folder_name, rename_group},
    icons::IconName,
    library::{Entry, Library},
    settings::{RecentRepo, settings},
    views::common,
};

/// What is being dragged.
#[derive(Clone)]
struct DraggedProject(PathBuf);

#[derive(Clone)]
struct DraggedGroup(String);

/// Follows the mouse.
struct Shadow(SharedString);

impl Render for Shadow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_3()
            .py_1()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.drag_border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .text_sm()
            .child(self.0.clone())
    }
}

/// Where a row is, which decides what dropping something on it means.
#[derive(Clone, PartialEq, Eq)]
enum Section {
    Favorites,
    Group(String),
    Recent,
}

impl Section {
    fn key(&self) -> String {
        match self {
            Self::Favorites => "favorite".into(),
            Self::Group(name) => format!("group:{name}"),
            Self::Recent => "recent".into(),
        }
    }

    /// Puts a repository in front of another one of this section, or at its end.
    fn take(&self, library: &mut Library, path: &Path, before: Option<&Path>) {
        match self {
            Self::Group(name) => library.place(path, Some(name), before),
            Self::Favorites => {
                library.set_favorite(path, true);
                let group = library.find(path).and_then(|entry| entry.group.clone());
                library.place(path, group.as_deref(), before);
            }
            // The order there is that of last use
            Self::Recent => {}
        }
    }
}

struct Row {
    entry: Entry,
    /// From the last time it was open, until something newer is known.
    branch: Option<String>,
    dirty: bool,
}

impl Row {
    fn name(&self) -> String {
        let alias = self.entry.alias.clone();
        alias.unwrap_or_else(|| folder_name(&self.entry.path))
    }

    fn matches(&self, words: &[String]) -> bool {
        let text = format!(
            "{} {} {} {}",
            self.name(),
            self.entry.path.display(),
            self.entry.note.as_deref().unwrap_or_default(),
            self.entry.group.as_deref().unwrap_or_default()
        )
        .to_lowercase();
        words.iter().all(|word| text.contains(word.as_str()))
    }
}

/// All sections with their rows. A favorite that is in a group is in both places.
fn sections(library: &Library, recent: &[RecentRepo]) -> Vec<(Section, Vec<Row>)> {
    let row = |entry: &Entry| {
        let last = recent.iter().find(|recent| recent.path == entry.path);
        Row {
            entry: entry.clone(),
            branch: last.and_then(|last| last.branch.clone()),
            dirty: last.is_some_and(|last| last.dirty),
        }
    };
    let favorites = library.entries.iter().filter(|entry| entry.favorite);
    let mut all = vec![(Section::Favorites, favorites.map(row).collect())];
    all.extend(library.groups.iter().map(|group| {
        let rows = library.of_group(Some(&group.name)).map(row).collect();
        (Section::Group(group.name.clone()), rows)
    }));
    let is_arranged = |entry: &Entry| entry.favorite || entry.group.is_some();
    let mut rest: Vec<Row> = recent
        .iter()
        .map(|recent| {
            let entry = library.find(&recent.path).cloned();
            row(&entry.unwrap_or_else(|| Entry {
                path: recent.path.clone(),
                ..Entry::default()
            }))
        })
        .filter(|row| !is_arranged(&row.entry))
        .collect();
    // Named or annotated, but not opened for a long time
    let forgotten = library
        .entries
        .iter()
        .filter(|entry| !is_arranged(entry) && recent.iter().all(|recent| recent.path != entry.path));
    rest.extend(forgotten.map(row));
    all.push((Section::Recent, rest));
    all
}

impl Home {
    fn paths(&self, cx: &App) -> Vec<PathBuf> {
        let settings = settings(cx);
        let mut paths = Vec::new();
        for (_, rows) in sections(&settings.desktop.library, &settings.recent) {
            for row in rows {
                if !paths.contains(&row.entry.path) {
                    paths.push(row.entry.path);
                }
            }
        }
        paths
    }

    /// Asks how the listed repositories stand. For when the page comes into view.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        let paths = self.paths(cx);
        self.overviews
            .update(cx, |overviews, cx| overviews.refresh(paths, cx));
    }

    pub(super) fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let all = {
            let settings = settings(cx);
            sections(&settings.desktop.library, &settings.recent)
        };
        let query = self.filter.read(cx).value().to_lowercase();
        let words: Vec<String> = query.split_whitespace().map(str::to_owned).collect();
        let is_empty = all.iter().all(|(_, rows)| rows.is_empty());
        let mut parts = Vec::new();
        for (section, rows) in all {
            let total = rows.len();
            let rows: Vec<Row> = rows.into_iter().filter(|row| row.matches(&words)).collect();
            let hidden = match section {
                // An empty group is still a place to drop something on
                Section::Group(_) => !words.is_empty() && rows.is_empty(),
                Section::Favorites => rows.is_empty(),
                Section::Recent => rows.is_empty() && !is_empty,
            };
            if !hidden {
                parts.push(self.render_section(section, rows, total, !words.is_empty(), cx));
            }
        }
        let is_running = self.updating.is_running();
        v_flex()
            // The rows carry their own padding for the hover color
            .mx(rems(-0.75))
            .gap_4()
            .child(
                h_flex()
                    .px_3()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.filter)
                                .id("home-filter")
                                .aria_label(t!("desktop.home.filter"))
                                .small()
                                .cleanable(true),
                        ),
                    )
                    .child(
                        Button::new("home-scan")
                            .small()
                            .icon(Icon::new(IconName::FolderSearch))
                            .label(t!("desktop.home.scan_short"))
                            .on_click(|_, window, cx| perform(&registry::SCAN_FOLDER, None, window, cx)),
                    )
                    .child(
                        Button::new("home-new-group")
                            .small()
                            .icon(Icon::new(IconName::FolderPlus))
                            .label(t!("desktop.home.new_group_short"))
                            .on_click(|_, window, cx| perform(&registry::NEW_GROUP, None, window, cx)),
                    )
                    .when(is_running, |this| {
                        this.child(
                            Button::new("stop-updating")
                                .small()
                                .label(t!("desktop.update.stop"))
                                .on_click(cx.listener(|this, _, _, cx| this.stop_updating(cx))),
                        )
                    }),
            )
            .children(parts)
            .into_any_element()
    }

    fn render_section(
        &self,
        section: Section,
        rows: Vec<Row>,
        total: usize,
        filtered: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let collapsed = !filtered
            && match &section {
                Section::Group(name) => {
                    let groups = &settings(cx).desktop.library.groups;
                    groups.iter().any(|group| group.name == *name && group.collapsed)
                }
                _ => false,
            };
        let head = self.render_head(&section, &rows, total, collapsed, cx);
        let is_empty = rows.is_empty();
        let rows: Vec<AnyElement> = if collapsed {
            Vec::new()
        } else {
            rows.iter()
                .enumerate()
                .map(|(ix, row)| self.render_row(&section, ix, row, cx))
                .collect()
        };
        let hint = match &section {
            Section::Group(_) => t!("desktop.home.empty_group"),
            _ if filtered => t!("desktop.home.nothing_found"),
            _ => t!("app.home.no_recent"),
        };
        v_flex()
            .gap_1()
            .child(head)
            .when(is_empty && !collapsed, |this| {
                this.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(hint),
                )
            })
            .children(rows)
            .into_any_element()
    }

    fn render_head(
        &self,
        section: &Section,
        rows: &[Row],
        total: usize,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let title: SharedString = match section {
            Section::Favorites => t!("desktop.home.favorites").into(),
            Section::Group(name) => name.clone().into(),
            Section::Recent => t!("app.home.recent").into(),
        };
        let highlight = theme.drop_target;
        let head = h_flex()
            .id(SharedString::from(format!("head:{}", section.key())))
            .test_support()
            .aria_label(title.clone())
            .group("section-head")
            .h_7()
            .px_3()
            .gap_2()
            .rounded(theme.radius)
            .text_sm()
            .font_semibold()
            .text_color(theme.muted_foreground);
        let update = (*section != Section::Recent && !rows.is_empty()).then(|| {
            let paths: Vec<PathBuf> = rows.iter().map(|row| row.entry.path.clone()).collect();
            common::icon_button(
                "update-group",
                IconName::ArrowDownToLine,
                t!("desktop.home.update_group"),
            )
            .xsmall()
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.update_these(paths.clone(), window, cx);
            }))
        });
        let count = div().text_xs().font_normal().child(total.to_string());
        let Section::Group(name) = section else {
            return head
                .child(title)
                .child(count)
                .child(div().flex_1())
                .children(update)
                .into_any_element();
        };
        let (toggled, dropped, moved, menu) = (name.clone(), name.clone(), name.clone(), name.clone());
        let shadow = title.clone();
        head.hover(|this| this.bg(cx.theme().list_hover))
            .child(
                Icon::new(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .xsmall(),
            )
            .child(div().min_w_0().truncate().child(title))
            .child(count)
            .child(div().flex_1())
            .children(update)
            .on_click(move |_, _, cx| arrange(cx, |library| library.toggle_group(&toggled)))
            .on_drag(DraggedGroup(name.clone()), move |_, _, _, cx| {
                cx.new(|_| Shadow(shadow.clone()))
            })
            .drag_over::<DraggedProject>(move |style, _, _, _| style.bg(highlight))
            .drag_over::<DraggedGroup>(move |style, _, _, _| style.bg(highlight))
            .on_drop(move |dragged: &DraggedProject, _, cx| {
                arrange(cx, |library| library.place(&dragged.0, Some(&dropped), None));
            })
            .on_drop(move |dragged: &DraggedGroup, _, cx| {
                arrange(cx, |library| library.move_group(&dragged.0, Some(&moved)));
            })
            .context_menu(move |popup, _, _| {
                let (renamed, removed) = (menu.clone(), menu.clone());
                let entry = |label: String| PopupMenuItem::new(label);
                popup
                    .item(
                        entry(t!("desktop.home.rename_group")).on_click(move |_, window, cx| {
                            rename_group(renamed.clone(), window, cx);
                        }),
                    )
                    .item(entry(t!("desktop.home.remove_group")).on_click(move |_, _, cx| {
                        arrange(cx, |library| library.remove_group(&removed));
                    }))
            })
            .into_any_element()
    }

    fn render_row(&self, section: &Section, ix: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let path = row.entry.path.clone();
        let target = Target::outside(Object::Project(path.clone()));
        let known = self.overviews.read(cx).of(&path);
        let glance = known.flatten();
        let missing = matches!(known, Some(None));
        let branch = match glance {
            Some(glance) => glance.branch.clone(),
            None => row.branch.clone(),
        };
        let outcome = self
            .updating
            .of(&path)
            .map(|outcome| (outcome.text(), outcome.needs_attention()));
        let name: SharedString = row.name().into();
        let second: SharedString = match (&row.entry.note, &outcome) {
            (_, Some((text, _))) => text.clone().into(),
            (Some(note), None) => note.clone().into(),
            (None, None) => home_relative(&path),
        };
        let attention = outcome.is_some_and(|(_, attention)| attention);
        let (favorite, arranged) = (row.entry.favorite, *section != Section::Recent);
        let (star, forget, shadow) = (target.clone(), target.clone(), name.clone());
        let highlight = theme.drop_target;
        let (into, before) = (section.clone(), path.clone());
        // Rows of the recent list keep the names they always had
        let id = match section {
            Section::Recent => ("recent", ix).into(),
            _ => gpui_kit::ElementId::from(SharedString::from(format!(
                "{}:{}",
                section.key(),
                path.display()
            ))),
        };
        let mut badges = Vec::new();
        if missing {
            badges.push(badge(t!("desktop.home.missing"), theme.danger));
        }
        match glance {
            Some(glance) => badges.extend(self.render_badges(glance, cx)),
            None if row.dirty => badges.push(badge(t!("app.home.unsaved"), theme.warning)),
            None => {}
        }
        h_flex()
            .id(id)
            .test_support()
            .role(gpui_kit::Role::Button)
            .aria_label(name.clone())
            .px_3()
            .py_2()
            .gap_3()
            .rounded(theme.radius)
            .hover(|this| this.bg(theme.list_hover))
            .child(Icon::new(IconName::FolderGit2).text_color(theme.muted_foreground))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .child(div().min_w_0().truncate().font_medium().child(name))
                            .when_some(branch, |this, branch| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(branch),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("second-line")
                            .test_support()
                            .aria_label(second.clone())
                            .truncate()
                            .text_xs()
                            .text_color(if attention {
                                theme.warning
                            } else {
                                theme.muted_foreground
                            })
                            .child(second),
                    ),
            )
            .children(badges)
            .child(
                common::icon_button(
                    "favorite",
                    if favorite {
                        IconName::StarFill
                    } else {
                        IconName::Star
                    },
                    t!("desktop.home.favorite"),
                )
                .xsmall()
                .when(favorite, |this| this.text_color(theme.warning))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    perform(&registry::FAVORITE_PROJECT, Some(star.clone()), window, cx);
                }),
            )
            // Taking an arranged one off the page loses more, so that is only in its menu
            .when(!arranged, |this| {
                this.child(
                    common::icon_button("forget", IconName::Close, t!("app.home.forget"))
                        .xsmall()
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            perform(&registry::FORGET_PROJECT, Some(forget.clone()), window, cx);
                        }),
                )
            })
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(HomeEvent::Open(path.clone()))))
            .on_drag(DraggedProject(row.entry.path.clone()), move |_, _, _, cx| {
                cx.new(|_| Shadow(shadow.clone()))
            })
            .when(arranged, |this| {
                this.drag_over::<DraggedProject>(move |style, _, _, _| style.bg(highlight))
                    .on_drop(move |dragged: &DraggedProject, _, cx| {
                        arrange(cx, |library| into.take(library, &dragged.0, Some(&before)));
                    })
            })
            .context_menu(move |menu, _, cx| {
                let groups: [&[&'static registry::Command]; 3] = [
                    &[
                        &registry::OPEN_PROJECT,
                        &registry::PROJECT_TERMINAL,
                        &registry::OPEN_IN_NEW_WINDOW,
                    ],
                    &[
                        &registry::FAVORITE_PROJECT,
                        &registry::DESCRIBE_PROJECT,
                        &registry::GROUP_PROJECT,
                    ],
                    &[
                        &registry::OPEN_TERMINAL,
                        &registry::REVEAL_PROJECT,
                        &registry::COPY_PROJECT_PATH,
                    ],
                ];
                let mut menu = menu;
                for (ix, commands) in groups.into_iter().enumerate() {
                    for command in commands {
                        menu = menu.item(item(command, &target, cx));
                    }
                    if ix == 1 && arranged {
                        menu = menu.item(item(&registry::RAISE_PROJECT, &target, cx)).item(item(
                            &registry::LOWER_PROJECT,
                            &target,
                            cx,
                        ));
                    }
                    menu = menu.separator();
                }
                menu.item(item(&registry::FORGET_PROJECT, &target, cx))
            })
            .into_any_element()
    }

    fn render_badges(&self, glance: &Glance, cx: &App) -> Vec<AnyElement> {
        let theme = cx.theme();
        let mut badges = Vec::new();
        if glance.conflicts > 0 {
            badges.push(badge(
                t!("desktop.home.conflicts", count = glance.conflicts),
                theme.danger,
            ));
        } else if glance.ongoing.is_some() {
            badges.push(badge(t!("desktop.home.ongoing"), theme.warning));
        }
        if glance.changes > 0 {
            badges.push(badge(
                t!("desktop.home.changes", count = glance.changes),
                theme.warning,
            ));
        }
        if glance.ahead > 0 {
            badges.push(badge(
                t!("desktop.home.ahead", count = glance.ahead),
                theme.primary,
            ));
        }
        if glance.behind > 0 {
            badges.push(badge(
                t!("desktop.home.behind", count = glance.behind),
                theme.primary,
            ));
        }
        badges
    }
}

fn badge(text: String, color: gpui_kit::Hsla) -> AnyElement {
    div()
        .flex_none()
        .px_1p5()
        .rounded_full()
        .bg(color.opacity(0.12))
        .text_xs()
        .text_color(color)
        .child(text)
        .into_any_element()
}
