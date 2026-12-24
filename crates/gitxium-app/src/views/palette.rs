//! Command palette: every command, plus branches to switch to and recent repositories to open.

use std::{cell::Cell, path::PathBuf, rc::Rc};

use gitxium_core::model::{RefInfo, RefKind};
use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Entity, Focusable as _, KeyContext, ParentElement as _, SharedString, Styled as _,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, WindowExt as _,
        command::{Command, CommandGroup, CommandItem, CommandState},
        h_flex,
        kbd::Kbd,
    },
    div, rems,
};

use crate::{
    actions::{
        APP_CONTEXT, perform,
        registry::{self, Command as Registered, Scope},
        scene::Scene,
        target::{Kind, Object, Target},
    },
    icons::IconName,
    settings::settings,
    state::RepoState,
};

/// Enough to search in; rendering is virtualized but building items is not.
const MAX_BRANCHES: usize = 2_000;

pub struct Entry {
    command: &'static Registered,
    /// Taken when the palette opened: what is selected later is not what the entry named.
    object: Option<Object>,
    label: String,
    /// Why it cannot run now.
    reason: Option<String>,
}

impl Entry {
    fn target(&self, repo: Option<&Entity<RepoState>>) -> Option<Target> {
        let object = self.object.clone()?;
        Some(match (repo, object.kind()) {
            (Some(repo), kind) if kind != Kind::Project => Target::new(repo, object),
            _ => Target::outside(object),
        })
    }
}

fn entries(scope: Scope, scene: &Scene, selection: impl Fn(Kind) -> Option<Object>) -> Vec<Entry> {
    registry::ALL
        .iter()
        .filter(|command| command.scope == scope && !command.menu_only && command.id != registry::PALETTE.id)
        .filter_map(|command| {
            let object = command.wants.and_then(&selection);
            // Commands for an object that is not selected would only fill the list
            if command.wants.is_some() && object.is_none() {
                return None;
            }
            Some(Entry {
                command,
                label: command.label_for(object.as_ref(), scene),
                reason: command.check(scene, object.as_ref()).err(),
                object,
            })
        })
        .collect()
}

/// The commands on offer, with those for the repository first.
pub fn commands(scene: &Scene, selection: impl Fn(Kind) -> Option<Object>) -> Vec<Vec<Entry>> {
    let mut groups = Vec::new();
    if scene.repo.is_some() {
        groups.push(entries(Scope::Repository, scene, &selection));
    }
    groups.push(entries(Scope::App, scene, selection));
    groups
}

fn command_items(entries: &[Entry]) -> impl Iterator<Item = CommandItem> {
    entries.iter().map(|entry| {
        let (label, icon) = (SharedString::from(entry.label.clone()), entry.command.icon);
        let reason = entry.reason.clone();
        let action = entry.command.action();
        // The palette is a dialog outside the shell, so the shortcut must be looked up in the shell's context
        CommandItem::new()
            .label(entry.label.clone())
            .keywords([entry.command.search_text()])
            .disabled(reason.is_some())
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
                    .children(reason.clone().map(|reason| {
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(reason)
                    }))
                    .children(key)
            })
    })
}

/// `open_path` opens a recent repository.
pub fn open(
    commands: Vec<Vec<Entry>>,
    repo: Option<Entity<RepoState>>,
    window: &mut Window,
    cx: &mut App,
    open_path: impl Fn(PathBuf, &mut Window, &mut App) + 'static,
) {
    let state = cx.new(|cx| CommandState::new(window, cx));
    let branches: Rc<[RefInfo]> = repo
        .as_ref()
        .and_then(|repo| repo.read(cx).refs.value.clone())
        .map(|refs| {
            let names = refs
                .of_kind(RefKind::LocalBranch)
                .chain(refs.of_kind(RefKind::RemoteBranch));
            names
                .filter(|info| !info.is_head && registry::is_selectable(info))
                .take(MAX_BRANCHES)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let recent: Rc<[_]> = settings(cx).recent.clone().into();
    let open_path = Rc::new(open_path);
    let commands: Rc<[Vec<Entry>]> = commands.into();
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
                    command = command.group(CommandGroup::new().label(t!("app.palette.branches")).items(
                        branches.iter().map(|info| {
                            CommandItem::new()
                                .label(info.name.clone())
                                .icon(IconName::GitBranch)
                        }),
                    ));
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
                        perform(entry.command, entry.target(repo.as_ref()), window, cx);
                    } else if index.section == branch_section {
                        if let (Some(repo), Some(info)) = (&repo, branches.get(index.row)) {
                            let target = Target::new(repo, Object::of_ref(info));
                            perform(&registry::SWITCH, Some(target), window, cx);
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
