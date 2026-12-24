//! Command palette: every command, plus branches to switch to and recent repositories to open.

use std::{cell::Cell, path::PathBuf, rc::Rc};

use gitxium_core::model::RefKind;
use gitxium_i18n::t;
use gpui_kit::{
    Action, App, AppContext as _, Entity, Focusable as _, KeyContext, ParentElement as _, SharedString,
    Styled as _, Window,
    component::{
        ActiveTheme as _, Icon, WindowExt as _,
        command::{Command, CommandGroup, CommandItem, CommandState},
        h_flex,
        kbd::Kbd,
    },
    div, rems,
};

use crate::{actions::*, commands, icons::IconName, settings::settings, state::RepoState};

/// Enough to search in; rendering is virtualized but building items is not.
const MAX_BRANCHES: usize = 2_000;

struct Entry {
    label: String,
    icon: IconName,
    /// English name, so commands are found whatever the interface language is.
    keywords: &'static str,
    action: Box<dyn Action>,
}

fn entry(label: String, icon: IconName, keywords: &'static str, action: impl Action) -> Entry {
    Entry {
        label,
        icon,
        keywords,
        action: Box::new(action),
    }
}

fn general() -> Vec<Entry> {
    vec![
        entry(
            t!("app.command.open"),
            IconName::FolderOpen,
            "open",
            OpenRepository,
        ),
        entry(
            t!("app.command.clone"),
            IconName::CloudDownload,
            "clone",
            CloneRepository,
        ),
        entry(
            t!("app.command.create"),
            IconName::FolderPlus,
            "init new",
            CreateRepository,
        ),
        entry(
            t!("app.command.settings"),
            IconName::Settings,
            "settings preferences",
            OpenSettings,
        ),
        entry(
            t!("app.command.toggle_mode"),
            IconName::LayoutDashboard,
            "simple professional mode",
            ToggleMode,
        ),
        entry(
            t!("app.command.toggle_appearance"),
            IconName::Palette,
            "theme dark light",
            ToggleAppearance,
        ),
    ]
}

fn repository() -> Vec<Entry> {
    vec![
        entry(t!("app.command.sync"), IconName::ArrowDownUp, "sync", Sync),
        entry(t!("app.command.commit"), IconName::Check, "commit save", Commit),
        entry(t!("app.common.undo"), IconName::Undo2, "undo", UndoOperation),
        entry(t!("app.common.redo"), IconName::Redo2, "redo", RedoOperation),
        entry(
            t!("app.nav.changes"),
            IconName::FileDiff,
            "changes status",
            ShowChanges,
        ),
        entry(
            t!("app.nav.history"),
            IconName::GitCommitHorizontal,
            "history log",
            ShowHistory,
        ),
        entry(
            t!("app.nav.journal"),
            IconName::Clock,
            "journal operations",
            ShowJournal,
        ),
        entry(
            t!("app.command.rescue"),
            IconName::ArchiveRestore,
            "rescue recover lost reflog",
            ShowRescue,
        ),
        entry(
            t!("app.command.bisect"),
            IconName::Search,
            "bisect find bad commit",
            ShowBisect,
        ),
        entry(
            t!("app.command.worktrees"),
            IconName::FolderTree,
            "worktrees overview",
            ShowWorktrees,
        ),
        entry(
            t!("app.command.storage"),
            IconName::Archive,
            "snapshot storage clean",
            ShowStorage,
        ),
        entry(t!("app.command.fetch"), IconName::CloudDownload, "fetch", Fetch),
        entry(t!("app.command.pull"), IconName::ArrowDownToLine, "pull", Pull),
        entry(t!("app.command.push"), IconName::ArrowUpToLine, "push", Push),
        entry(t!("app.command.stash"), IconName::Archive, "stash", StashChanges),
        entry(
            t!("app.command.branch"),
            IconName::GitBranch,
            "branch create",
            CreateBranch,
        ),
        entry(t!("app.command.tag"), IconName::Tag, "tag create", CreateTag),
        entry(
            t!("app.command.checkpoint"),
            IconName::Save,
            "checkpoint snapshot",
            CreateCheckpoint,
        ),
        entry(
            t!("app.command.add_remote"),
            IconName::Globe,
            "remote add",
            AddRemote,
        ),
        entry(
            t!("app.command.add_worktree"),
            IconName::FolderTree,
            "worktree add",
            AddWorktree,
        ),
        entry(
            t!("app.command.refresh"),
            IconName::RefreshCw,
            "refresh reload",
            Refresh,
        ),
    ]
}

fn command_items(entries: &[Entry]) -> impl Iterator<Item = CommandItem> {
    entries.iter().map(|entry| {
        let (label, icon) = (SharedString::from(entry.label.clone()), entry.icon);
        let action = entry.action.boxed_clone();
        // The palette is a dialog outside the shell, so the shortcut must be looked up in the shell's context
        CommandItem::new()
            .label(entry.label.clone())
            .keywords(entry.keywords.split(' '))
            .child(move |window, cx| {
                let binding = KeyContext::parse(APP_CONTEXT).ok().and_then(|context| {
                    window.highest_precedence_binding_for_action_in_context(&*action, context)
                });
                let key = binding.and_then(|binding| {
                    let key = binding.keystrokes().first()?;
                    Some(Kbd::new(key.inner().clone()))
                });
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(Icon::new(icon).text_color(cx.theme().muted_foreground))
                    .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                    .children(key)
            })
    })
}

/// `open_path` opens a recent repository.
pub fn open(
    repo: Option<Entity<RepoState>>,
    window: &mut Window,
    cx: &mut App,
    open_path: impl Fn(PathBuf, &mut Window, &mut App) + 'static,
) {
    let state = cx.new(|cx| CommandState::new(window, cx));
    let branches: Rc<[String]> = repo
        .as_ref()
        .and_then(|repo| repo.read(cx).refs.value.clone())
        .map(|refs| {
            let names = refs
                .of_kind(RefKind::LocalBranch)
                .chain(refs.of_kind(RefKind::RemoteBranch));
            names
                .filter(|info| !info.is_head && !info.name.ends_with("/HEAD"))
                .take(MAX_BRANCHES)
                .map(|info| info.name.clone())
                .collect()
        })
        .unwrap_or_default();
    let recent: Rc<[_]> = settings(cx).recent.clone().into();
    let open_path = Rc::new(open_path);
    let commands: Rc<[Vec<Entry>]> = if repo.is_some() {
        Rc::new([repository(), general()])
    } else {
        Rc::new([general()])
    };
    let focus_once = Rc::new(Cell::new(true));
    window.open_dialog(cx, move |dialog, window, _| {
        let (state, repo, branches, recent) = (state.clone(), repo.clone(), branches.clone(), recent.clone());
        let (open_path, focus_once, commands) = (open_path.clone(), focus_once.clone(), commands.clone());
        dialog
            .close_button(false)
            .p_0()
            .w(rems(38.).to_pixels(window.rem_size()))
            .content(move |content, window, cx| {
                if focus_once.replace(false) {
                    let state = state.clone();
                    window.defer(cx, move |window, cx| {
                        state.read(cx).focus_handle(cx).focus(window, cx);
                    });
                }
                let first_section = commands.len();
                let (branch_section, recent_section) = if branches.is_empty() {
                    (usize::MAX, first_section)
                } else {
                    (first_section, first_section + 1)
                };
                let mut command = Command::new(&state)
                    .bordered(false)
                    .rounded(cx.theme().radius_lg)
                    .placeholder(t!("app.palette.placeholder"))
                    .max_h(rems(24.));
                for (ix, entries) in commands.iter().enumerate() {
                    let label = if ix + 1 == commands.len() {
                        t!("app.palette.general")
                    } else {
                        t!("app.palette.repository")
                    };
                    command = command.group(CommandGroup::new().label(label).items(command_items(entries)));
                }
                if !branches.is_empty() {
                    command = command.group(
                        CommandGroup::new().label(t!("app.palette.branches")).items(
                            branches
                                .iter()
                                .map(|name| CommandItem::new().label(name.clone()).icon(IconName::GitBranch)),
                        ),
                    );
                }
                if !recent.is_empty() {
                    command =
                        command.group(CommandGroup::new().label(t!("app.home.recent")).items(
                            recent.iter().map(|recent| {
                                CommandItem::new().label(recent.name()).icon(IconName::FolderGit2)
                            }),
                        ));
                }
                let (repo, branches, recent) = (repo.clone(), branches.clone(), recent.clone());
                let (open_path, entries) = (open_path.clone(), commands.clone());
                content.child(command.on_confirm(move |index, window, cx| {
                    window.close_dialog(cx);
                    if let Some(entry) = entries.get(index.section).and_then(|group| group.get(index.row)) {
                        // Closing gives the focus back to the shell, which has to receive the action
                        let action = entry.action.boxed_clone();
                        window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
                    } else if index.section == branch_section {
                        if let (Some(repo), Some(name)) = (&repo, branches.get(index.row)) {
                            commands::switch_to(repo, name.clone(), cx);
                        }
                    } else if index.section == recent_section
                        && let Some(recent) = recent.get(index.row)
                    {
                        open_path(recent.path.clone(), window, cx);
                    }
                }))
            })
    });
}
