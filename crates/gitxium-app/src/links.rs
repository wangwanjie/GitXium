//! Opening what other programs ask for: folders from file managers and `gitxium://` links. A link may come from
//! any web page, so it never does more than show something, and a repository the user has not used here is only
//! opened after a question.

use std::path::{Path, PathBuf};

use gitxium_core::link::Link;
use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Context, IntoElement as _, ParentElement as _, SharedString, Styled as _, Task,
    Window,
    component::{ActiveTheme as _, WindowExt as _, v_flex},
    div, rems,
};

use crate::{
    commands,
    instance::Request,
    settings::{arrange_for_others, settings},
    shell::Shell,
    windows::{self, worktree_key},
};

/// Opens what another process or the system asks for. An empty request only brings the application to the front.
pub fn handle(request: Request, cx: &mut App) -> Task<()> {
    // Changes to the list of repositories bring nothing to the front
    let is_quiet = !request.shows && !request.arrangements.is_empty();
    for arrangement in request.arrangements {
        match arrange_for_others(cx, &arrangement.edits) {
            Ok((shelf, saved)) => cx
                .background_spawn(async move {
                    saved.await;
                    arrangement.answer(Ok(shelf));
                })
                .detach(),
            Err(error) => arrangement.answer(Err(error)),
        }
    }
    let only_links = request.folders.is_empty() && !request.links.is_empty();
    let opened = if only_links || is_quiet && request.folders.is_empty() {
        Task::ready(())
    } else {
        windows::open_requested(request.folders, cx)
    };
    follow_all(request.links, cx);
    opened
}

pub fn follow_all(links: Vec<String>, cx: &mut App) {
    if links.is_empty() {
        return;
    }
    cx.activate(true);
    in_front(cx, move |_, window, cx| {
        windows::activate(window, cx);
        for text in links {
            follow(&text, window, cx);
        }
    });
}

/// Runs in the window in front, or in a new one when none is open.
fn in_front(cx: &mut App, run: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static) {
    let front = cx.active_window().map(|window| window.window_id());
    let known = windows::all(cx)
        .iter()
        .find(|window| Some(window.id()) == front)
        .or_else(|| windows::all(cx).last())
        .map(windows::OpenWindow::id);
    match known {
        Some(id) => windows::later(id, cx, run),
        None => windows::open_new(cx, run),
    }
}

/// Whether the user has worked with a repository here before.
fn is_known(path: &Path, cx: &App) -> bool {
    let settings = settings(cx);
    settings.recent.iter().any(|recent| recent.path == path)
        || settings.desktop.library.find(path).is_some()
        || windows::all(cx)
            .iter()
            .flat_map(|window| &window.tabs)
            .any(|tab| tab.path == path || tab.key == path)
}

fn follow(text: &str, window: &mut Window, cx: &mut Context<Shell>) {
    let link = match Link::parse(text) {
        Ok(link) => link,
        Err(_) => {
            windows::refuse(t!("desktop.link.invalid"), window, cx);
            return;
        }
    };
    if is_known(&link.path, cx) {
        open(link, window, cx);
        return;
    }
    let owner = cx.entity().downgrade();
    let path: SharedString = link.path.display().to_string().into();
    window.open_alert_dialog(cx, move |alert, window, cx| {
        let (owner, link) = (owner.clone(), link.clone());
        let body = v_flex()
            .gap_2()
            .text_sm()
            .child(t!("desktop.link.unknown"))
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(path.clone()),
            )
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("desktop.link.unknown_note")),
            );
        alert
            .entrance(crate::motion::DIALOG)
            .confirm()
            .width(rems(32.).to_pixels(window.rem_size()))
            .title(t!("desktop.link.title"))
            .child(body.into_any_element())
            .ok_text(t!("desktop.link.open"))
            .cancel_text(t!("app.common.cancel"))
            .on_ok(move |_, window, cx| {
                let _ = owner.update(cx, |_, cx| open(link.clone(), window, cx));
                true
            })
    });
}

/// Opens a repository of the user's list at one of its commits.
pub fn open_commit(path: PathBuf, id: String, window: &mut Window, cx: &mut Context<Shell>) {
    let commit = Some(id);
    open(Link { path, commit }, window, cx);
}

/// Opens the repository, and shows the commit once it is there.
fn open(link: Link, window: &mut Window, cx: &mut Context<Shell>) {
    let folder = link.path.clone();
    cx.spawn_in(window, async move |this, cx| {
        let commit = link.commit.clone();
        let found = cx
            .background_spawn(async move {
                let repo = gitxium_core::Repository::open(&folder)?;
                let key = worktree_key(repo.root());
                Ok::<_, gitxium_core::GitError>((commit.map(|id| repo.resolve(&id)), key))
            })
            .await;
        let _ = this.update_in(cx, |shell, window, cx| {
            // Opening explains by itself why a folder cannot be opened, and never offers to create anything here
            let (commit, key) = match found {
                Ok(found) => found,
                Err(error) => {
                    crate::dialogs::show_error(error, window, cx);
                    return;
                }
            };
            shell.open(link.path.clone(), window, cx);
            match commit {
                Some(Ok(id)) => reveal_when_open(key, id, cx),
                Some(Err(_)) => windows::refuse(t!("desktop.link.no_commit"), window, cx),
                None => {}
            }
        });
    })
    .detach();
}

/// Opening takes a moment, and may end in another window that has the repository already.
fn reveal_when_open(key: PathBuf, id: String, cx: &mut App) {
    const STEP: std::time::Duration = std::time::Duration::from_millis(50);
    const TRIES: usize = 200;
    cx.spawn(async move |cx| {
        for _ in 0..TRIES {
            let done = cx.update(|cx| {
                let workspace = windows::all(cx).iter().find_map(|window| {
                    let shell = windows::shell_of(window.id(), cx)?;
                    shell.read(cx).workspace_at(&key)
                });
                let Some(workspace) = workspace else {
                    return false;
                };
                let repo = workspace.read(cx).state.clone();
                let id = id.clone();
                windows::in_window_of(&repo.clone(), cx, move |window, cx| {
                    if settings(cx).simple {
                        // Simple mode has no list to find the commit in
                        commands::preview_commit(&repo, id, cx);
                    } else {
                        workspace.update(cx, |workspace, cx| workspace.reveal(&id, window, cx));
                    }
                });
                true
            });
            if done {
                return;
            }
            cx.background_executor().timer(STEP).await;
        }
    })
    .detach();
}
