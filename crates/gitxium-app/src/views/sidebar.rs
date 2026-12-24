//! Professional mode's sidebar: pages, branches, remotes, tags, stashes and worktrees.

use std::{collections::HashSet, rc::Rc};

use gitxium_core::{
    integrate::MergeMode,
    model::{RefInfo, RefKind, Remote, Stash, Worktree},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex,
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
        scroll::Scrollbar,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{common, compare::compare_items};
use crate::{
    commands::{self, CompareEnd},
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

    fn add_label(self) -> String {
        match self {
            Self::Branches => t!("app.command.branch"),
            Self::Remotes => t!("app.command.add_remote"),
            Self::Tags => t!("app.command.tag"),
            Self::Stashes => t!("app.command.stash"),
            Self::Worktrees => t!("app.command.add_worktree"),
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
    /// Open another worktree in its own tab.
    OpenPath(std::path::PathBuf),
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
        let selected = self.page == page;
        let (icon, label) = match page {
            Page::Changes => (IconName::FileDiff, t!("app.nav.changes")),
            Page::History => (IconName::GitCommitHorizontal, t!("app.nav.history")),
            Page::Journal => (IconName::Clock, t!("app.nav.journal")),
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
        let repo = self.repo.clone();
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
                common::icon_button("add", IconName::Plus, section.add_label())
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        match section {
                            Section::Branches => commands::create_branch(&repo, None, window, cx),
                            Section::Remotes => commands::add_remote(&repo, false, window, cx),
                            Section::Tags => commands::create_tag(&repo, None, window, cx),
                            Section::Stashes => commands::stash(&repo, window, cx),
                            Section::Worktrees => commands::add_worktree(&repo, window, cx),
                        }
                    }),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(section, cx)))
            .into_any_element()
    }

    fn render_ref(&self, info: &RefInfo, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (repo, menu_info, target) = (self.repo.clone(), info.clone(), info.target.clone());
        let click_repo = self.repo.clone();
        let click_info = info.clone();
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
            .on_click(cx.listener(move |_, event: &gpui_kit::ClickEvent, _, cx| {
                // One click looks, two clicks switch: switching rewrites the working tree
                if event.click_count() == 2 {
                    if click_info.kind != RefKind::Tag && !click_info.is_head {
                        commands::switch_to(&click_repo, click_info.name.clone(), cx);
                    }
                } else {
                    cx.emit(SidebarEvent::Reveal(target.clone()));
                }
            }))
            .context_menu(move |menu, _, cx| ref_menu(menu, &repo, &menu_info, cx))
            .into_any_element()
    }

    fn render_remote(&self, remote: &Remote, cx: &mut Context<Self>) -> AnyElement {
        let (repo, menu_remote) = (self.repo.clone(), remote.clone());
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
        .context_menu(move |menu, _, _| {
            let (edit, remove, fetch) = (repo.clone(), repo.clone(), repo.clone());
            let (edited, removed) = (menu_remote.clone(), menu_remote.name.clone());
            let url = menu_remote.fetch_url.clone();
            let fetched = menu_remote.name.clone();
            menu.item(
                PopupMenuItem::new(t!("app.remote.fetch", name = fetched)).on_click(move |_, window, cx| {
                    commands::fetch(&fetch, Some(fetched.clone()), window, cx);
                }),
            )
            .item(
                PopupMenuItem::new(t!("app.remote.edit")).on_click(move |_, window, cx| {
                    commands::edit_remote(&edit, edited.name.clone(), edited.fetch_url.clone(), window, cx);
                }),
            )
            .item(copy_item(t!("app.remote.copy_url"), url))
            .separator()
            .item(
                PopupMenuItem::new(t!("app.common.remove"))
                    .danger()
                    .on_click(move |_, window, cx| {
                        commands::remove_remote(&remove, removed.clone(), window, cx);
                    }),
            )
        })
        .into_any_element()
    }

    fn render_stash(&self, stash: &Stash, cx: &mut Context<Self>) -> AnyElement {
        let (repo, stash) = (self.repo.clone(), stash.clone());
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
        .context_menu(move |menu, _, _| {
            let item = |label: String, run: fn(&Entity<RepoState>, &Stash, &mut App)| {
                let (repo, stash) = (repo.clone(), stash.clone());
                PopupMenuItem::new(label).on_click(move |_, _, cx| run(&repo, &stash, cx))
            };
            menu.item(item(t!("app.command.preview"), commands::preview_stash))
                .separator()
                .item(item(t!("app.stash.pop"), |repo, stash, cx| {
                    commands::apply_stash(repo, stash, true, cx);
                }))
                .item(item(t!("app.stash.apply"), |repo, stash, cx| {
                    commands::apply_stash(repo, stash, false, cx);
                }))
                .separator()
                .item(item(t!("app.stash.drop"), commands::drop_stash).danger())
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
        let (repo, menu_worktree, path) = (self.repo.clone(), worktree.clone(), worktree.path.clone());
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
                this.on_click(cx.listener(move |_, event: &gpui_kit::ClickEvent, _, cx| {
                    if event.click_count() == 2 {
                        cx.emit(SidebarEvent::OpenPath(path.clone()));
                    }
                }))
            })
            .context_menu({
                let owner = cx.entity().downgrade();
                move |menu, _, _| {
                    let (repo, worktree, owner) = (repo.clone(), menu_worktree.clone(), owner.clone());
                    let (open, reveal) = (worktree.path.clone(), worktree.path.clone());
                    menu.item(
                        PopupMenuItem::new(t!("app.worktree.open"))
                            .disabled(here)
                            .on_click(move |_, _, cx| {
                                let _ =
                                    owner.update(cx, |_, cx| cx.emit(SidebarEvent::OpenPath(open.clone())));
                            }),
                    )
                    .item(
                        PopupMenuItem::new(t!("app.file.reveal"))
                            .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(t!("app.common.remove"))
                            .danger()
                            .disabled(here || worktree.is_main)
                            .on_click(move |_, window, cx| {
                                commands::remove_worktree(&repo, &worktree, window, cx);
                            }),
                    )
                }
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

fn copy_item(label: String, text: String) -> PopupMenuItem {
    PopupMenuItem::new(label).on_click(move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
    })
}

fn ref_menu(menu: PopupMenu, repo: &Entity<RepoState>, info: &RefInfo, cx: &App) -> PopupMenu {
    let item = |label: String, run: fn(&Entity<RepoState>, &RefInfo, &mut Window, &mut App)| {
        let (repo, info) = (repo.clone(), info.clone());
        PopupMenuItem::new(label).on_click(move |_, window, cx| run(&repo, &info, window, cx))
    };
    let current = repo
        .read(cx)
        .status()
        .and_then(|status| status.branch.clone())
        .unwrap_or_default();
    let menu = menu.item(item(t!("app.command.preview"), |repo, info, _, cx| {
        commands::preview_commit(repo, info.target.clone(), cx);
    }));
    let menu = compare_items(menu, repo, CompareEnd::reference(info), cx);
    let branch = info.kind != RefKind::Tag;
    let menu = if branch {
        menu.item(
            item(t!("app.branch.switch"), |repo, info, _, cx| {
                commands::switch_to(repo, info.name.clone(), cx);
            })
            .disabled(info.is_head),
        )
    } else {
        menu.item(item(t!("app.history.checkout"), |repo, info, _, cx| {
            commands::checkout_commit(repo, info.target.clone(), cx);
        }))
    };
    let menu = menu
        .item(item(t!("app.history.branch_here"), |repo, info, window, cx| {
            commands::create_branch(repo, Some(info.name.clone()), window, cx);
        }))
        .separator()
        .item(
            item(
                t!("app.branch.merge_into", name = current),
                |repo, info, _, cx| {
                    commands::merge(repo, info.name.clone(), MergeMode::Auto, cx);
                },
            )
            .disabled(info.is_head),
        )
        .item(
            item(
                t!("app.branch.squash_into", name = current),
                |repo, info, _, cx| {
                    commands::merge(repo, info.name.clone(), MergeMode::Squash, cx);
                },
            )
            .disabled(info.is_head),
        )
        .item(
            item(
                t!("app.branch.rebase_onto", name = info.name),
                |repo, info, _, cx| {
                    commands::rebase(repo, info.name.clone(), cx);
                },
            )
            .disabled(info.is_head),
        )
        .separator();
    let menu = match info.kind {
        RefKind::LocalBranch => menu
            .item(item(t!("app.branch.rename"), |repo, info, window, cx| {
                commands::rename_branch(repo, info.name.clone(), window, cx);
            }))
            .item(item(t!("app.branch.set_upstream"), commands::set_upstream)),
        RefKind::Tag => push_tag_items(menu, repo, info, cx),
        RefKind::RemoteBranch => menu,
    };
    menu.item(copy_item(t!("app.branch.copy_name"), info.name.clone()))
        .separator()
        .item(
            item(t!("app.common.delete"), commands::delete_ref)
                .danger()
                .disabled(info.is_head),
        )
}

/// One entry per remote, so that the destination is always visible before the click.
fn push_tag_items(menu: PopupMenu, repo: &Entity<RepoState>, info: &RefInfo, cx: &App) -> PopupMenu {
    let remotes = repo.read(cx).remotes.value.clone().unwrap_or_default();
    if remotes.is_empty() {
        let repo = repo.clone();
        return menu.item(
            PopupMenuItem::new(t!("app.tag.push_one"))
                .on_click(move |_, window, cx| commands::add_remote(&repo, false, window, cx)),
        );
    }
    remotes.iter().fold(menu, |menu, remote| {
        let (repo, tag, remote) = (repo.clone(), info.name.clone(), remote.name.clone());
        menu.item(
            PopupMenuItem::new(t!("app.tag.push_to", name = remote)).on_click(move |_, window, cx| {
                commands::push_tag(&repo, tag.clone(), remote.clone(), window, cx);
            }),
        )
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
