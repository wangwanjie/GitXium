//! Professional mode's sidebar: pages, branches, remotes, tags, stashes, worktrees and submodules. Names with slashes
//! form folders, a filter narrows everything down, and several branches or tags can be chosen for one command.

use std::{collections::HashSet, rc::Rc};

use gitxium_core::{
    model::{RefInfo, RefKind, Remote, Stash, Worktree},
    submodule::{Submodule, SubmoduleState},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex,
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenu, ShowContextMenu},
        scroll::Scrollbar,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};
use serde::{Deserialize, Serialize};

use super::{
    common,
    history_row::compare_menu,
    list::{self, RowAnchor},
    ref_tree::{self, Node},
};
use crate::{
    actions::{
        Activate, LIST_CONTEXT, QuickPreview, SelectNext, SelectPrevious, item, perform, plain_item,
        registry::{self, Command},
        target::{Object, Target},
    },
    commands::custom_items,
    icons::IconName,
    state::{RepoEvent, RepoState},
};

/// Branch names longer than this may be cut off at the default width.
const LONG_NAME: usize = 20;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    #[default]
    Changes,
    History,
    Journal,
    /// Reached from the operations page, so it has no row of its own.
    Rescue,
    /// Pull requests and issues.
    Hosting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Section {
    Recent,
    Branches,
    Remotes,
    Tags,
    Stashes,
    Worktrees,
    Submodules,
}

impl Section {
    fn title(self) -> String {
        match self {
            Self::Recent => t!("repo.sidebar.recent"),
            Self::Branches => t!("app.sidebar.branches"),
            Self::Remotes => t!("app.sidebar.remotes"),
            Self::Tags => t!("app.sidebar.tags"),
            Self::Stashes => t!("app.sidebar.stashes"),
            Self::Worktrees => t!("app.sidebar.worktrees"),
            Self::Submodules => t!("repo.submodule.title"),
        }
    }

    /// The button next to the title.
    fn command(self) -> Option<&'static Command> {
        Some(match self {
            Self::Recent => return None,
            Self::Submodules => &registry::UPDATE_SUBMODULES,
            Self::Branches => &registry::CREATE_BRANCH,
            Self::Remotes => &registry::ADD_REMOTE,
            Self::Tags => &registry::CREATE_TAG,
            Self::Stashes => &registry::STASH,
            Self::Worktrees => &registry::ADD_WORKTREE,
        })
    }

    /// Commands for everything in the section, in groups.
    fn menu(self) -> &'static [&'static [&'static Command]] {
        match self {
            Self::Branches => BRANCHES_MENU,
            _ => &[],
        }
    }
}

const BRANCHES_MENU: &[&[&Command]] = &[
    &[&registry::CREATE_BRANCH],
    &[&registry::PULL_BRANCHES],
    &[&registry::TIDY_BRANCHES, &registry::DELETE_GONE],
];

enum Row {
    Page(Page),
    Section(Section, usize),
    Ref {
        info: RefInfo,
        /// The name below its folder.
        label: String,
        depth: usize,
        /// Listed as recently used, in addition to its place in the tree.
        recent: bool,
    },
    Folder {
        /// Tells folders of branches, remotes and tags apart.
        key: String,
        label: String,
        depth: usize,
        open: bool,
        /// Everything inside, for commands on all of it.
        refs: Rc<Vec<RefInfo>>,
    },
    Remote(Remote),
    Stash(Stash),
    Worktree(Worktree),
    Submodule(Submodule),
}

impl Row {
    /// Names the row across rebuilds; also its element id.
    fn key(&self) -> SharedString {
        match self {
            Self::Page(page) => format!("page:{page:?}").into(),
            Self::Section(section, _) => format!("section:{section:?}").into(),
            Self::Ref {
                info, recent: true, ..
            } => format!("recent:{}", info.full_name).into(),
            Self::Ref { info, .. } => info.full_name.clone().into(),
            Self::Folder { key, .. } => format!("folder:{key}").into(),
            Self::Remote(remote) => format!("remote:{}", remote.name).into(),
            Self::Stash(stash) => format!("stash:{}", stash.id).into(),
            Self::Worktree(worktree) => format!("worktree:{}", worktree.path.display()).into(),
            Self::Submodule(module) => format!("submodule:{}", module.path).into(),
        }
    }

    /// Whether a right click on it opens a menu.
    fn has_menu(&self) -> bool {
        match self {
            Self::Page(_) => false,
            Self::Section(section, _) => !section.menu().is_empty(),
            _ => true,
        }
    }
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
    /// Closed folders by key.
    closed: HashSet<String>,
    /// Full names of the branches and tags chosen for one command.
    chosen: HashSet<String>,
    /// Where a range starts.
    pivot: Option<SharedString>,
    /// Created with the first frame, which has a window.
    filter: Option<Entity<InputState>>,
    query: String,
    rows: Rc<Vec<Row>>,
    /// The row the keyboard is on.
    current: Option<SharedString>,
    anchor: RowAnchor,
    focus: FocusHandle,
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
            closed: HashSet::new(),
            chosen: HashSet::new(),
            pivot: None,
            filter: None,
            query: String::new(),
            rows: Rc::default(),
            current: None,
            anchor: RowAnchor::default(),
            focus: cx.focus_handle().tab_stop(true),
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
            Row::Page(Page::Hosting),
        ];
        let refs = state.refs.value.clone().unwrap_or_default();
        let words: Vec<String> = self.query.split_whitespace().map(str::to_lowercase).collect();
        let found = |name: &str| {
            let name = name.to_lowercase();
            words.iter().all(|word| name.contains(word))
        };
        let searching = !words.is_empty();
        // A search looks everywhere, and shows only where it found something
        let mut add =
            |section: Section, count: usize, optional: bool, entries: &mut dyn FnMut(&mut Vec<Row>)| {
                if count == 0 && (searching || optional) {
                    return;
                }
                rows.push(Row::Section(section, count));
                if searching || !self.collapsed.contains(&section) {
                    entries(&mut rows);
                }
            };

        if !searching {
            let names = state.recent.value.clone().unwrap_or_default();
            let recent: Vec<&RefInfo> = names
                .iter()
                .filter_map(|name| {
                    refs.of_kind(RefKind::LocalBranch)
                        .find(|info| info.name == *name && !info.is_head)
                })
                .collect();
            add(Section::Recent, recent.len(), true, &mut |rows| {
                rows.extend(recent.iter().map(|info| Row::Ref {
                    info: (*info).clone(),
                    label: info.name.clone(),
                    depth: 0,
                    recent: true,
                }));
            });
        }

        let of = |kind: RefKind| -> Vec<&RefInfo> {
            refs.of_kind(kind).filter(|info| found(&info.name)).collect()
        };
        let branches = of(RefKind::LocalBranch);
        add(Section::Branches, branches.len(), false, &mut |rows| {
            self.add_tree(rows, "heads", "", &branches, 0);
        });

        let remotes = state.remotes.value.clone().unwrap_or_default();
        let remote_branches = of(RefKind::RemoteBranch);
        let listed: Vec<(&Remote, Vec<&RefInfo>)> = remotes
            .iter()
            .map(|remote| {
                let prefix = format!("{}/", remote.name);
                let own = remote_branches.iter().copied();
                let own = own.filter(|info| info.name.starts_with(&prefix) && !info.name.ends_with("/HEAD"));
                (remote, own.collect::<Vec<_>>())
            })
            .filter(|(remote, own)| !searching || !own.is_empty() || found(&remote.name))
            .collect();
        add(Section::Remotes, listed.len(), false, &mut |rows| {
            for (remote, own) in &listed {
                rows.push(Row::Remote((*remote).clone()));
                // The remote's own row right above already says which remote this is
                self.add_tree(rows, "remotes", &format!("{}/", remote.name), own, 1);
            }
        });

        let tags = of(RefKind::Tag);
        add(Section::Tags, tags.len(), false, &mut |rows| {
            self.add_tree(rows, "tags", "", &tags, 0);
        });

        let stashes = state.stashes.value.clone().unwrap_or_default();
        let stashes: Vec<&Stash> = stashes.iter().filter(|stash| found(&stash.message)).collect();
        add(Section::Stashes, stashes.len(), false, &mut |rows| {
            rows.extend(stashes.iter().map(|stash| Row::Stash((*stash).clone())));
        });

        let worktrees = state.worktrees.value.clone().unwrap_or_default();
        let worktrees: Vec<&Worktree> = worktrees
            .iter()
            .filter(|worktree| {
                found(&worktree.path.to_string_lossy()) || worktree.branch.as_deref().is_some_and(&found)
            })
            .collect();
        add(Section::Worktrees, worktrees.len(), false, &mut |rows| {
            rows.extend(
                worktrees
                    .iter()
                    .map(|worktree| Row::Worktree((*worktree).clone())),
            );
        });

        let modules = state.submodules.value.clone().unwrap_or_default();
        let modules: Vec<&Submodule> = modules.iter().filter(|module| found(&module.path)).collect();
        add(Section::Submodules, modules.len(), true, &mut |rows| {
            rows.extend(modules.iter().map(|module| Row::Submodule((*module).clone())));
        });

        // What is gone cannot stay chosen
        if !self.chosen.is_empty() {
            let known: HashSet<&str> = refs.refs.iter().map(|info| info.full_name.as_str()).collect();
            self.chosen.retain(|name| known.contains(name.as_str()));
        }
        self.rows = Rc::new(rows);
        cx.notify();
    }

    /// Adds branches or tags with their folders. Results of a search are listed as they are.
    fn add_tree(&self, rows: &mut Vec<Row>, kind: &str, prefix: &str, refs: &[&RefInfo], depth: usize) {
        let names: Vec<&str> = refs
            .iter()
            .map(|info| info.name.strip_prefix(prefix).unwrap_or(&info.name))
            .collect();
        if !self.query.trim().is_empty() {
            rows.extend(refs.iter().zip(names).map(|(info, name)| Row::Ref {
                info: (*info).clone(),
                label: name.to_owned(),
                depth,
                recent: false,
            }));
            return;
        }
        let key = |path: &str| format!("{kind}:{prefix}{path}");
        let nodes = ref_tree::build(&names, &|path| self.closed.contains(&key(path)));
        rows.extend(nodes.into_iter().map(|node| {
            match node {
                Node::Leaf {
                    ix,
                    label,
                    depth: below,
                } => Row::Ref {
                    info: refs[ix].clone(),
                    label,
                    depth: depth + below,
                    recent: false,
                },
                Node::Folder {
                    path,
                    label,
                    depth: below,
                    open,
                    ..
                } => Row::Folder {
                    key: key(&path),
                    label,
                    depth: depth + below,
                    open,
                    refs: Rc::new(
                        names
                            .iter()
                            .zip(refs)
                            .filter(|(name, _)| name.starts_with(&path))
                            .map(|(_, info)| (*info).clone())
                            .collect(),
                    ),
                },
            }
        }));
    }

    fn toggle_folder(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.closed.remove(key) {
            self.closed.insert(key.to_owned());
        }
        self.rebuild(cx);
    }

    fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.query != query {
            self.query = query.to_owned();
            self.rebuild(cx);
        }
    }

    /// Adds a branch or tag to the chosen ones, or takes it out again.
    fn choose(&mut self, key: SharedString, info: &RefInfo, cx: &mut Context<Self>) {
        if !self.chosen.remove(&info.full_name) {
            self.chosen.insert(info.full_name.clone());
        }
        self.pivot = Some(key);
        cx.notify();
    }

    /// Chooses everything from the last chosen row to this one.
    fn choose_range(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        let place = |wanted: &SharedString| self.rows.iter().position(|row| row.key() == *wanted);
        let Some(end) = place(key) else {
            return;
        };
        let start = self
            .pivot
            .as_ref()
            .or(self.current.as_ref())
            .and_then(place)
            .unwrap_or(end);
        self.chosen = self.rows[start.min(end)..=start.max(end)]
            .iter()
            .filter_map(|row| match row {
                Row::Ref { info, .. } => Some(info.full_name.clone()),
                _ => None,
            })
            .collect();
        cx.notify();
    }

    /// The chosen branches and tags in the order they are listed.
    fn chosen_refs(&self, cx: &App) -> Vec<RefInfo> {
        let refs = self.repo.read(cx).refs.value.clone().unwrap_or_default();
        let chosen = refs
            .refs
            .iter()
            .filter(|info| self.chosen.contains(&info.full_name));
        chosen.cloned().collect()
    }

    fn toggle(&mut self, section: Section, cx: &mut Context<Self>) {
        if !self.collapsed.remove(&section) {
            self.collapsed.insert(section);
        }
        self.rebuild(cx);
    }

    /// Without a row of its own yet, the keyboard starts at the open page.
    fn current_ix(&self) -> usize {
        let rows = self.rows.iter();
        let current = self.current.as_ref();
        current
            .and_then(|key| rows.clone().position(|row| row.key() == *key))
            .or_else(|| {
                rows.clone()
                    .position(|row| matches!(row, Row::Page(page) if *page == self.page))
            })
            .unwrap_or(0)
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let ix = self.current_ix();
        let ix = if forward { ix + 1 } else { ix.saturating_sub(1) };
        if let Some(row) = self.rows.get(ix) {
            self.current = Some(row.key());
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn open_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.current_ix();
        if self.rows.get(ix).is_some_and(Row::has_menu) {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            self.anchor.open_menu(window, cx);
        }
    }

    /// Does what a click does; rows without a click of their own offer their menu.
    fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows.clone();
        match rows.get(self.current_ix()) {
            Some(Row::Page(page)) => cx.emit(SidebarEvent::Open(*page)),
            Some(Row::Section(section, _)) => {
                self.current = Some(Row::Section(*section, 0).key());
                self.toggle(*section, cx);
            }
            Some(Row::Folder { key, .. }) => self.toggle_folder(key, cx),
            Some(Row::Ref { info, .. }) => cx.emit(SidebarEvent::Reveal(info.target.clone())),
            Some(_) => self.open_menu(window, cx),
            None => {}
        }
    }

    /// The row the keyboard is on, with a visible ring, and the place where its menu opens.
    fn render_current(&self, element: AnyElement, cx: &App) -> AnyElement {
        div()
            .relative()
            .w_full()
            .child(element)
            .child(self.anchor.mark())
            .child(
                div()
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().ring),
            )
            .into_any_element()
    }

    /// A press moves the keyboard to the row, so that it is still there after a menu has closed.
    fn render_other(&self, row: &Row, element: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let key = row.key();
        div()
            .w_full()
            .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.current = Some(key.clone());
                cx.notify();
            }))
            .child(element)
            .into_any_element()
    }

    fn render_page(&self, page: Page, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let selected = self.page == page || (page == Page::Journal && self.page == Page::Rescue);
        let (icon, label) = match page {
            Page::Changes => (IconName::FileDiff, t!("app.nav.changes")),
            Page::History => (IconName::GitCommitHorizontal, t!("app.nav.history")),
            Page::Journal => (IconName::Clock, t!("app.nav.journal")),
            Page::Rescue => (IconName::ArchiveRestore, t!("app.rescue.title")),
            Page::Hosting => (IconName::GitMerge, t!("hosting.title")),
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
        let header = h_flex()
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
            .children(section.command().map(|command| {
                let icon = if section == Section::Submodules {
                    IconName::CloudDownload
                } else {
                    IconName::Plus
                };
                common::icon_button("add", icon, command.label())
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        perform(command, None, window, cx);
                    })
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(section, cx)));
        if section.menu().is_empty() {
            return header.into_any_element();
        }
        header
            .context_menu(move |menu, _, cx| {
                let groups = section.menu().iter().enumerate();
                groups.fold(menu.label(section.title()), |menu, (ix, group)| {
                    let menu = if ix > 0 { menu.separator() } else { menu };
                    group
                        .iter()
                        .copied()
                        .fold(menu, |menu, command| menu.item(plain_item(command, &repo, cx)))
                })
            })
            .into_any_element()
    }

    fn render_ref(&self, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let Row::Ref {
            info, label, depth, ..
        } = row
        else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (key, view) = (row.key(), cx.entity());
        let (menu_info, clicked, commit) = (info.clone(), info.clone(), info.target.clone());
        let switchable = (info.kind != RefKind::Tag && !info.is_head)
            .then(|| Target::new(&self.repo, Object::of_ref(info)));
        let icon = if info.is_head {
            Icon::new(IconName::Check).text_color(theme.primary)
        } else {
            Icon::new(common::ref_icon(info.kind)).text_color(muted)
        };
        let tracking = match (info.ahead, info.behind) {
            _ if info.upstream_gone => t!("app.branch.gone"),
            (0, 0) => String::new(),
            (ahead, 0) => format!("↑{ahead}"),
            (0, behind) => format!("↓{behind}"),
            (ahead, behind) => format!("↑{ahead} ↓{behind}"),
        };
        let tooltip: SharedString = info.name.clone().into();
        // The menu key right-clicks as well, so the row under it decides what the menu is about
        row_base(
            key.clone(),
            info.name.clone(),
            self.chosen.contains(&info.full_name),
            cx,
        )
        .pl(indent(*depth))
        .child(icon.xsmall())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(info.is_head, |this| this.font_semibold())
                .child(label.clone()),
        )
        .when(!tracking.is_empty(), |this| {
            this.child(div().flex_none().text_xs().text_color(muted).child(tracking))
        })
        // Short names are fully visible, and a tooltip would cover the row's menu
        .when(tooltip.chars().count() > LONG_NAME, |this| {
            this.tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        })
        .on_click(
            cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                let modifiers = event.modifiers();
                if modifiers.secondary(cx) {
                    this.choose(key.clone(), &clicked, cx);
                    return;
                }
                if modifiers.shift {
                    this.choose_range(&key, cx);
                    return;
                }
                this.chosen.clear();
                this.pivot = Some(key.clone());
                cx.notify();
                // One click looks, two clicks switch: switching rewrites the working tree
                if event.click_count() == 2 {
                    if let Some(target) = &switchable {
                        perform(&registry::SWITCH, Some(target.clone()), window, cx);
                    }
                } else {
                    cx.emit(SidebarEvent::Reveal(commit.clone()));
                }
            }),
        )
        .context_menu(move |menu, window, cx| {
            let this = view.read(cx);
            let repo = this.repo.clone();
            let several = this.chosen.len() > 1 && this.chosen.contains(&menu_info.full_name);
            if several {
                let refs = this.chosen_refs(cx);
                return refs_menu(menu, &repo, refs, cx);
            }
            ref_menu(menu, &repo, &menu_info, window, cx)
        })
        .into_any_element()
    }

    fn render_folder(&self, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let Row::Folder {
            key,
            label,
            depth,
            open,
            refs,
        } = row
        else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let (repo, refs, key) = (self.repo.clone(), refs.clone(), key.clone());
        row_base(row.key(), label.clone(), false, cx)
            .aria_expanded(*open)
            .pl(indent(*depth))
            .child(
                Icon::new(if *open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .xsmall()
                .text_color(muted),
            )
            .child(div().flex_1().min_w_0().truncate().child(label.clone()))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(muted)
                    .child(refs.len().to_string()),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_folder(&key, cx)))
            .context_menu(move |menu, _, cx| refs_menu(menu, &repo, refs.to_vec(), cx))
            .into_any_element()
    }

    fn render_submodule(&self, module: &Submodule, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let target = Target::new(&self.repo, Object::Submodule(module.clone()));
        let open = target.clone();
        let tooltip: SharedString = module.url.clone().into();
        let (state, color) = match module.state {
            SubmoduleState::Conflict => (t!("app.source.conflicts"), theme.danger),
            SubmoduleState::NotInitialized => (t!("repo.submodule.not_initialized"), theme.muted_foreground),
            SubmoduleState::Moved => (t!("repo.submodule.moved"), theme.warning),
            SubmoduleState::UpToDate if module.dirty => (t!("repo.submodule.dirty"), theme.warning),
            SubmoduleState::UpToDate => (String::new(), theme.muted_foreground),
        };
        row_base(
            format!("submodule:{}", module.path).into(),
            module.path.clone(),
            false,
            cx,
        )
        .pl_5()
        .child(
            Icon::new(IconName::FolderGit2)
                .xsmall()
                .text_color(theme.muted_foreground),
        )
        .child(div().flex_1().min_w_0().truncate().child(module.path.clone()))
        .when(!state.is_empty(), |this| {
            this.child(div().flex_none().text_xs().text_color(color).child(state))
        })
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_click(move |event, window, cx| {
            if event.click_count() == 2 {
                perform(&registry::OPEN_SUBMODULE, Some(open.clone()), window, cx);
            }
        })
        .context_menu(move |menu, _, cx| {
            let menu = add(
                menu.label(target.object.name()),
                &target,
                &[&registry::OPEN_SUBMODULE, &registry::SUBMODULE_COMMITS],
                cx,
            );
            add(
                menu.separator(),
                &target,
                &[
                    &registry::UPDATE_SUBMODULE,
                    &registry::INIT_SUBMODULE,
                    &registry::SYNC_SUBMODULE,
                ],
                cx,
            )
        })
        .into_any_element()
    }

    /// The filter above the list. Escape clears it.
    fn render_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let label = t!("repo.sidebar.filter");
        let input = self.filter.get_or_insert_with(|| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(label.clone()));
            cx.subscribe(&input, |this: &mut Self, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let query = input.read(cx).value().to_string();
                    this.set_query(&query, cx);
                }
            })
            .detach();
            input
        });
        div()
            .flex_none()
            .px_2()
            .pt_2()
            .child(
                Input::new(input)
                    .id("sidebar-filter")
                    .small()
                    .cleanable(true)
                    .aria_label(label),
            )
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
                menu.label(target.object.name()),
                &target,
                &[
                    &registry::FETCH_REMOTE,
                    &registry::EDIT_REMOTE,
                    &registry::COPY_REMOTE,
                    &registry::WEB_REMOTE,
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
            let menu = menu.label(stash_title(&target.object.name()));
            let menu = add(menu, &target, &[&registry::PREVIEW_STASH], cx).separator();
            let menu = add(
                menu,
                &target,
                &[
                    &registry::POP_STASH,
                    &registry::APPLY_STASH,
                    &registry::TAKE_FROM_STASH,
                    &registry::BRANCH_FROM_STASH,
                    &registry::COPY_STASH,
                ],
                cx,
            );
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
                    menu.label(target.object.name()),
                    &target,
                    &[
                        &registry::OPEN_WORKTREE,
                        &registry::REVEAL_WORKTREE,
                        &registry::COPY_WORKTREE_PATH,
                    ],
                    cx,
                );
                let lock = match &target.object {
                    Object::Worktree(worktree) if worktree.locked => &registry::UNLOCK_WORKTREE,
                    _ => &registry::LOCK_WORKTREE,
                };
                let menu = add(
                    menu.separator(),
                    &target,
                    &[&registry::MOVE_WORKTREE, lock, &registry::DETACH_WORKTREE],
                    cx,
                );
                add(menu.separator(), &target, &[&registry::REMOVE_WORKTREE], cx)
            })
            .into_any_element()
    }
}

/// Entries of a section are set in a little, those in folders further.
fn indent(depth: usize) -> gpui_kit::Rems {
    // Beyond this, narrow sidebars would only show the space
    rems(1.25 + 0.75 * depth.min(6) as f32)
}

/// Commands for several branches or tags at once.
fn refs_menu(menu: PopupMenu, repo: &Entity<RepoState>, refs: Vec<RefInfo>, cx: &App) -> PopupMenu {
    let target = Target::new(repo, Object::Refs(refs));
    let menu = menu.label(target.object.name());
    let menu = add(
        menu,
        &target,
        &[&registry::REFS_PULL, &registry::REFS_PUSH, &registry::REFS_FETCH],
        cx,
    );
    add(menu.separator(), &target, &[&registry::REFS_DELETE], cx)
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

fn ref_menu(
    menu: PopupMenu,
    repo: &Entity<RepoState>,
    info: &RefInfo,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let target = Target::new(repo, Object::of_ref(info));
    let checkout = if info.kind == RefKind::Tag {
        &registry::CHECKOUT_TAG
    } else {
        &registry::SWITCH
    };
    let look = &[&registry::PREVIEW_REF, &registry::SHOW_REF, &registry::BROWSE_REF];
    let compare = [
        &registry::COMPARE_BASE_REF,
        &registry::COMPARE_REF,
        &registry::COMPARE_REF_FOLDER,
    ];
    let menu = menu.label(info.name.clone());
    let menu = add(menu, &target, look, cx);
    let menu = compare_menu(menu, compare, &target, window, cx).separator();
    let menu = add(menu, &target, &[checkout, &registry::REF_BRANCH], cx).separator();
    let menu = add(menu, &target, &[&registry::INTEGRATE], cx).separator();
    let menu = match info.kind {
        RefKind::LocalBranch => add(
            menu,
            &target,
            &[&registry::RENAME_BRANCH, &registry::SET_UPSTREAM],
            cx,
        )
        .when(is_flow_branch(repo, info, cx), |menu| {
            add(menu, &target, &[&registry::FLOW_FINISH], cx)
        }),
        RefKind::Tag => on_each_remote(menu, repo, info, &registry::PUSH_TAG, cx),
        RefKind::RemoteBranch => menu,
    };
    let menu = add(
        menu,
        &target,
        &[
            &registry::COPY_REF,
            &registry::COPY_REF_COMMIT,
            &registry::WEB_REF,
        ],
        cx,
    )
    .separator();
    let menu = add(menu, &target, &[&registry::DELETE_REF], cx);
    let menu = if info.kind == RefKind::Tag {
        on_each_remote(menu, repo, info, &registry::DELETE_REMOTE_TAG, cx)
    } else {
        menu
    };
    custom_items(menu, &target, cx)
}

fn is_flow_branch(repo: &Entity<RepoState>, info: &RefInfo, cx: &App) -> bool {
    let flow = repo.read(cx).flow.value.as_ref();
    let config = flow.and_then(|flow| flow.config.as_ref());
    config.is_some_and(|config| config.parse(&info.name).is_some())
}

/// One entry per remote, so that the destination is always visible before the click.
fn on_each_remote(
    menu: PopupMenu,
    repo: &Entity<RepoState>,
    info: &RefInfo,
    command: &'static Command,
    cx: &App,
) -> PopupMenu {
    let remotes = repo.read(cx).remotes.value.clone().unwrap_or_default();
    if remotes.is_empty() {
        let target = Target::new(repo, Object::of_ref(info));
        return menu.item(item(command, &target, cx));
    }
    remotes.iter().fold(menu, |menu, remote| {
        let object = Object::Ref {
            info: info.clone(),
            remote: Some(remote.name.clone()),
        };
        menu.item(item(command, &Target::new(repo, object), cx))
    })
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        self.anchor.clear();
        let current = self
            .focus
            .contains_focused(window, cx)
            .then(|| self.rows.get(self.current_ix()).map(Row::key))
            .flatten();
        let filter = self.render_filter(window, cx);
        let list = v_flex()
            .id("sidebar")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .relative()
            .key_context(LIST_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                // Away from a button in some row, which would keep Space and Enter
                this.focus.focus(window, cx);
                this.step(true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                // Away from a button in some row, which would keep Space and Enter
                this.focus.focus(window, cx);
                this.step(false, cx);
            }))
            .on_action(cx.listener(|this, _: &Activate, window, cx| {
                if list::owns_key(&this.focus, window, cx) {
                    this.activate(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &QuickPreview, window, cx| {
                let (command, object) = match this.rows.get(this.current_ix()) {
                    Some(Row::Ref { info, .. }) => (&registry::PREVIEW_REF, Object::of_ref(info)),
                    Some(Row::Stash(stash)) => (&registry::PREVIEW_STASH, Object::Stash(stash.clone())),
                    _ => return,
                };
                let target = Target::new(&this.repo, object);
                list::preview(command, Some(target), &this.focus, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                this.focus.focus(window, cx);
                this.open_menu(window, cx);
            }))
            .child(
                uniform_list("sidebar-rows", self.rows.len(), move |range, _, cx| {
                    view.update(cx, |this, cx| {
                        let rows = this.rows.clone();
                        range
                            .filter_map(|ix| rows.get(ix))
                            .map(|row| {
                                let element = match row {
                                    Row::Page(page) => this.render_page(*page, cx),
                                    Row::Section(section, count) => this.render_section(*section, *count, cx),
                                    Row::Ref { .. } => this.render_ref(row, cx),
                                    Row::Folder { .. } => this.render_folder(row, cx),
                                    Row::Remote(remote) => this.render_remote(remote, cx),
                                    Row::Stash(stash) => this.render_stash(stash, cx),
                                    Row::Worktree(worktree) => this.render_worktree(worktree, cx),
                                    Row::Submodule(module) => this.render_submodule(module, cx),
                                };
                                if current.as_ref() == Some(&row.key()) {
                                    this.render_current(element, cx)
                                } else {
                                    this.render_other(row, element, cx)
                                }
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .size_full()
                .p_2()
                .track_scroll(&self.scroll),
            )
            .child(Scrollbar::vertical(&self.scroll));
        // Outside the list, whose keys would otherwise take letters away from the text
        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .child(filter)
            .child(list)
    }
}

/// Git prefixes messages with "On main: ", which only repeats what the tooltip shows.
fn stash_title(message: &str) -> String {
    match message.split_once(": ") {
        Some((prefix, rest)) if prefix.starts_with("On ") => rest.to_owned(),
        _ => message.to_owned(),
    }
}
