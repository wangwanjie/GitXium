//! Professional mode's sidebar: pages, branches, remotes, tags, stashes and worktrees.

use std::{collections::HashSet, rc::Rc};

use gitxium_core::model::{RefInfo, RefKind, Remote, Stash, Worktree};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex,
        menu::{ContextMenuExt as _, PopupMenu},
        scroll::Scrollbar,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::common;
use crate::{
    actions::{
        item, perform,
        registry::{self, Command},
        target::{Object, Target},
    },
    icons::IconName,
    state::{RepoEvent, RepoState},
};

/// Branch names longer than this may be cut off at the default width.
const LONG_NAME: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Changes,
    History,
    Journal,
    /// Reached from the operations page, so it has no row of its own.
    Rescue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Section {
    Branches,
    Remotes,
    Tags,
    Stashes,
    Worktrees,
}

impl Section {
    fn title(self) -> String {
        match self {
            Self::Branches => t!("app.sidebar.branches"),
            Self::Remotes => t!("app.sidebar.remotes"),
            Self::Tags => t!("app.sidebar.tags"),
            Self::Stashes => t!("app.sidebar.stashes"),
            Self::Worktrees => t!("app.sidebar.worktrees"),
        }
    }

    fn add_command(self) -> &'static Command {
        match self {
            Self::Branches => &registry::CREATE_BRANCH,
            Self::Remotes => &registry::ADD_REMOTE,
            Self::Tags => &registry::CREATE_TAG,
            Self::Stashes => &registry::STASH,
            Self::Worktrees => &registry::ADD_WORKTREE,
        }
    }
}

enum Row {
    Page(Page),
    Section(Section, usize),
    Ref(RefInfo),
    Remote(Remote),
    Stash(Stash),
    Worktree(Worktree),
}

pub enum SidebarEvent {
    Open(Page),
    /// Show a commit in the history.
    Reveal(String),
}

pub struct Sidebar {
    repo: Entity<RepoState>,
    page: Page,
    collapsed: HashSet<Section>,
    rows: Rc<Vec<Row>>,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&repo, |this, _, cx| this.rebuild(cx)).detach();
        cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
            if matches!(event, RepoEvent::Refs) {
                this.rebuild(cx);
            }
        })
        .detach();
        let mut this = Self {
            repo,
            page: Page::Changes,
            collapsed: HashSet::from([Section::Tags]),
            rows: Rc::default(),
            scroll: UniformListScrollHandle::new(),
        };
        this.rebuild(cx);
        this
    }

    pub fn set_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        cx.notify();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let state = self.repo.read(cx);
        let mut rows = vec![
            Row::Page(Page::Changes),
            Row::Page(Page::History),
            Row::Page(Page::Journal),
        ];
        let open = |section| !self.collapsed.contains(&section);
        let refs = state.refs.value.clone().unwrap_or_default();
        let branches: Vec<_> = refs.of_kind(RefKind::LocalBranch).cloned().collect();
        rows.push(Row::Section(Section::Branches, branches.len()));
        if open(Section::Branches) {
            rows.extend(branches.into_iter().map(Row::Ref));
        }
        let remotes = state.remotes.value.clone().unwrap_or_default();
        rows.push(Row::Section(Section::Remotes, remotes.len()));
        if open(Section::Remotes) {
            for remote in remotes.iter() {
                let prefix = format!("{}/", remote.name);
                rows.push(Row::Remote(remote.clone()));
                rows.extend(
                    refs.of_kind(RefKind::RemoteBranch)
                        .filter(|info| info.name.starts_with(&prefix) && !info.name.ends_with("/HEAD"))
                        .cloned()
                        .map(Row::Ref),
                );
            }
        }
        let tags: Vec<_> = refs.of_kind(RefKind::Tag).cloned().collect();
        rows.push(Row::Section(Section::Tags, tags.len()));
        if open(Section::Tags) {
            rows.extend(tags.into_iter().map(Row::Ref));
        }
        let stashes = state.stashes.value.clone().unwrap_or_default();
        rows.push(Row::Section(Section::Stashes, stashes.len()));
        if open(Section::Stashes) {
            rows.extend(stashes.iter().cloned().map(Row::Stash));
        }
        let worktrees = state.worktrees.value.clone().unwrap_or_default();
        rows.push(Row::Section(Section::Worktrees, worktrees.len()));
        if open(Section::Worktrees) {
            rows.extend(worktrees.iter().cloned().map(Row::Worktree));
        }
        self.rows = Rc::new(rows);
        cx.notify();
    }

    fn toggle(&mut self, section: Section, cx: &mut Context<Self>) {
        if !self.collapsed.remove(&section) {
            self.collapsed.insert(section);
        }
        self.rebuild(cx);
    }

    fn render_page(&self, page: Page, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let selected = self.page == page || (page == Page::Journal && self.page == Page::Rescue);
        let (icon, label) = match page {
            Page::Changes => (IconName::FileDiff, t!("app.nav.changes")),
            Page::History => (IconName::GitCommitHorizontal, t!("app.nav.history")),
            Page::Journal => (IconName::Clock, t!("app.nav.journal")),
            Page::Rescue => (IconName::ArchiveRestore, t!("app.rescue.title")),
        };
        let count = match page {
            Page::Changes => self.repo.read(cx).change_count(),
            _ => 0,
        };
        row_base(
            SharedString::from(format!("page:{page:?}")),
            label.clone(),
            selected,
            cx,
        )
        .role(gpui_kit::Role::Tab)
        .child(Icon::new(icon).small())
        .child(div().flex_1().min_w_0().truncate().child(label))
        .when(count > 0, |this| {
            this.child(
                div()
                    .px_1p5()
                    .rounded_full()
                    .bg(theme.primary)
                    .text_color(theme.primary_foreground)
                    .text_xs()
                    .child(count.to_string()),
            )
        })
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(SidebarEvent::Open(page))))
        .into_any_element()
    }

    fn render_section(&self, section: Section, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let open = !self.collapsed.contains(&section);
        h_flex()
            .id(SharedString::from(format!("section:{section:?}")))
            .test_support()
            .role(gpui_kit::Role::Button)
            .aria_label(section.title())
            .aria_expanded(open)
            .h(rems(1.87))
            .w_full()
            .mt_1()
            .px_2()
            .gap_1()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .xsmall(),
            )
            .child(div().font_semibold().truncate().child(section.title()))
            .child(div().flex_1().child(count.to_string()))
            .child(
                common::icon_button("add", IconName::Plus, section.add_command().label())
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        perform(section.add_command(), None, window, cx);
                    }),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(section, cx)))
            .into_any_element()
    }

    fn render_ref(&self, info: &RefInfo, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (repo, menu_info, commit) = (self.repo.clone(), info.clone(), info.target.clone());
        let switchable = (info.kind != RefKind::Tag && !info.is_head)
            .then(|| Target::new(&self.repo, Object::of_ref(info)));
        let icon = if info.is_head {
            Icon::new(IconName::Check).text_color(theme.primary)
        } else {
            Icon::new(common::ref_icon(info.kind)).text_color(muted)
        };
        let name = match info.kind {
            // The remote's own row right above already says which remote this is
            RefKind::RemoteBranch => info
                .name
                .split_once('/')
                .map_or(info.name.as_str(), |(_, rest)| rest),
            _ => info.name.as_str(),
        };
        let tracking = match (info.ahead, info.behind) {
            _ if info.upstream_gone => t!("app.branch.gone"),
            (0, 0) => String::new(),
            (ahead, 0) => format!("↑{ahead}"),
            (0, behind) => format!("↓{behind}"),
            (ahead, behind) => format!("↑{ahead} ↓{behind}"),
        };
        let tooltip: SharedString = info.name.clone().into();
        row_base(info.full_name.clone().into(), info.name.clone(), false, cx)
            .when(info.kind == RefKind::RemoteBranch, |this| this.pl_8())
            .when(info.kind != RefKind::RemoteBranch, |this| this.pl_5())
            .child(icon.xsmall())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(info.is_head, |this| this.font_semibold())
                    .child(name.to_owned()),
            )
            .when(!tracking.is_empty(), |this| {
                this.child(div().flex_none().text_xs().text_color(muted).child(tracking))
            })
            // Short names are fully visible, and a tooltip would cover the row's menu
            .when(tooltip.chars().count() > LONG_NAME, |this| {
                this.tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            })
            .on_click(cx.listener(move |_, event: &gpui_kit::ClickEvent, window, cx| {
                // One click looks, two clicks switch: switching rewrites the working tree
                if event.click_count() == 2 {
                    if let Some(target) = &switchable {
                        perform(&registry::SWITCH, Some(target.clone()), window, cx);
                    }
                } else {
                    cx.emit(SidebarEvent::Reveal(commit.clone()));
                }
            }))
            .context_menu(move |menu, _, cx| ref_menu(menu, &repo, &menu_info, cx))
            .into_any_element()
    }

    fn render_remote(&self, remote: &Remote, cx: &mut Context<Self>) -> AnyElement {
        let target = Target::new(&self.repo, Object::Remote(remote.clone()));
        let tooltip: SharedString = remote.fetch_url.clone().into();
        row_base(
            format!("remote:{}", remote.name).into(),
            remote.name.clone(),
            false,
            cx,
        )
        .pl_5()
        .child(
            Icon::new(IconName::Globe)
                .xsmall()
                .text_color(cx.theme().muted_foreground),
        )
        .child(div().flex_1().min_w_0().truncate().child(remote.name.clone()))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .context_menu(move |menu, _, cx| {
            let menu = add(
                menu,
                &target,
                &[
                    &registry::FETCH_REMOTE,
                    &registry::EDIT_REMOTE,
                    &registry::COPY_REMOTE,
                ],
                cx,
            );
            add(menu.separator(), &target, &[&registry::REMOVE_REMOTE], cx)
        })
        .into_any_element()
    }

    fn render_stash(&self, stash: &Stash, cx: &mut Context<Self>) -> AnyElement {
        let target = Target::new(&self.repo, Object::Stash(stash.clone()));
        let tooltip: SharedString =
            format!("{} · {}", stash.message, crate::format::date_time(stash.time)).into();
        row_base(
            format!("stash:{}", stash.id).into(),
            stash.message.clone(),
            false,
            cx,
        )
        .pl_5()
        .child(
            Icon::new(IconName::Archive)
                .xsmall()
                .text_color(cx.theme().muted_foreground),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(stash_title(&stash.message)),
        )
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .context_menu(move |menu, _, cx| {
            let menu = add(menu, &target, &[&registry::PREVIEW_STASH], cx).separator();
            let menu = add(menu, &target, &[&registry::POP_STASH, &registry::APPLY_STASH], cx);
            add(menu.separator(), &target, &[&registry::DROP_STASH], cx)
        })
        .into_any_element()
    }

    fn render_worktree(&self, worktree: &Worktree, cx: &mut Context<Self>) -> AnyElement {
        let here = worktree.path == self.repo.read(cx).path();
        let name = worktree.branch.clone().unwrap_or_else(|| {
            worktree
                .path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
        });
        let target = Target::new(&self.repo, Object::Worktree(worktree.clone()));
        let open = target.clone();
        let tooltip: SharedString = worktree.path.display().to_string().into();
        row_base(format!("worktree:{tooltip}").into(), name.clone(), false, cx)
            .pl_5()
            .child(
                Icon::new(if here {
                    IconName::Check
                } else {
                    IconName::FolderTree
                })
                .xsmall()
                .text_color(cx.theme().muted_foreground),
            )
            .child(div().flex_1().min_w_0().truncate().child(name))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .when(!here, |this| {
                this.on_click(move |event, window, cx| {
                    if event.click_count() == 2 {
                        perform(&registry::OPEN_WORKTREE, Some(open.clone()), window, cx);
                    }
                })
            })
            .context_menu(move |menu, _, cx| {
                let menu = add(
                    menu,
                    &target,
                    &[&registry::OPEN_WORKTREE, &registry::REVEAL_WORKTREE],
                    cx,
                );
                add(menu.separator(), &target, &[&registry::REMOVE_WORKTREE], cx)
            })
            .into_any_element()
    }
}

fn row_base(
    id: SharedString,
    label: impl Into<SharedString>,
    selected: bool,
    cx: &App,
) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    let theme = cx.theme();
    h_flex()
        .id(id)
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(label.into())
        .aria_selected(selected)
        .h(rems(1.87))
        .w_full()
        .px_3()
        .gap_2()
        .rounded(theme.radius)
        .text_sm()
        .when(selected, |this| {
            this.bg(theme.sidebar_accent)
                .text_color(theme.sidebar_accent_foreground)
                .font_medium()
        })
        .when(!selected, |this| {
            this.hover(|this| this.bg(theme.sidebar_accent.opacity(0.6)))
        })
}

fn add(menu: PopupMenu, target: &Target, commands: &[&'static Command], cx: &App) -> PopupMenu {
    commands
        .iter()
        .fold(menu, |menu, command| menu.item(item(command, target, cx)))
}

fn ref_menu(menu: PopupMenu, repo: &Entity<RepoState>, info: &RefInfo, cx: &App) -> PopupMenu {
    let target = Target::new(repo, Object::of_ref(info));
    let checkout = if info.kind == RefKind::Tag {
        &registry::CHECKOUT_TAG
    } else {
        &registry::SWITCH
    };
    let look = &[
        &registry::PREVIEW_REF,
        &registry::BROWSE_REF,
        &registry::COMPARE_BASE_REF,
        &registry::COMPARE_REF,
        &registry::COMPARE_REF_FOLDER,
    ];
    let menu = add(menu, &target, look, cx).separator();
    let menu = add(menu, &target, &[checkout, &registry::REF_BRANCH], cx).separator();
    let menu = add(
        menu,
        &target,
        &[&registry::MERGE, &registry::MERGE_SQUASH, &registry::REBASE],
        cx,
    )
    .separator();
    let menu = match info.kind {
        RefKind::LocalBranch => add(
            menu,
            &target,
            &[&registry::RENAME_BRANCH, &registry::SET_UPSTREAM],
            cx,
        ),
        RefKind::Tag => push_tag_items(menu, repo, info, cx),
        RefKind::RemoteBranch => menu,
    };
    let menu = add(menu, &target, &[&registry::COPY_REF], cx).separator();
    add(menu, &target, &[&registry::DELETE_REF], cx)
}

/// One entry per remote, so that the destination is always visible before the click.
fn push_tag_items(menu: PopupMenu, repo: &Entity<RepoState>, info: &RefInfo, cx: &App) -> PopupMenu {
    let remotes = repo.read(cx).remotes.value.clone().unwrap_or_default();
    if remotes.is_empty() {
        let target = Target::new(repo, Object::of_ref(info));
        return menu.item(item(&registry::PUSH_TAG, &target, cx));
    }
    remotes.iter().fold(menu, |menu, remote| {
        let object = Object::Ref {
            info: info.clone(),
            remote: Some(remote.name.clone()),
        };
        menu.item(item(&registry::PUSH_TAG, &Target::new(repo, object), cx))
    })
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        v_flex()
            .id("sidebar")
            .test_support()
            .size_full()
            .relative()
            .bg(cx.theme().sidebar)
            .child(
                uniform_list("sidebar-rows", self.rows.len(), move |range, _, cx| {
                    view.update(cx, |this, cx| {
                        let rows = this.rows.clone();
                        range
                            .filter_map(|ix| rows.get(ix))
                            .map(|row| match row {
                                Row::Page(page) => this.render_page(*page, cx),
                                Row::Section(section, count) => this.render_section(*section, *count, cx),
                                Row::Ref(info) => this.render_ref(info, cx),
                                Row::Remote(remote) => this.render_remote(remote, cx),
                                Row::Stash(stash) => this.render_stash(stash, cx),
                                Row::Worktree(worktree) => this.render_worktree(worktree, cx),
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .size_full()
                .p_2()
                .track_scroll(&self.scroll),
            )
            .child(Scrollbar::vertical(&self.scroll))
    }
}

/// Git prefixes messages with "On main: ", which only repeats what the tooltip shows.
fn stash_title(message: &str) -> String {
    match message.split_once(": ") {
        Some((prefix, rest)) if prefix.starts_with("On ") => rest.to_owned(),
        _ => message.to_owned(),
    }
}
