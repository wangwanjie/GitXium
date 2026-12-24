//! Shown without an open repository: open, clone, create, and the recent list.

use std::{path::PathBuf, rc::Rc};

use gitxium_core::{
    ErrorCode, GitError,
    hosting::{Account, GitLogin},
    remote::Progress as CloneProgress,
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, EventEmitter, ExternalPaths, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, button::Button, h_flex,
        menu::ContextMenuExt as _, progress::Progress, scroll::ScrollableElement as _, v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::common;
use crate::{
    actions::{
        item, perform, registry,
        target::{Object, Target},
    },
    closing::Work,
    commands::pick_folder,
    dialogs::{self, Field, Prompt, prompt},
    icons::IconName,
    settings::{RecentRepo, settings},
};

pub enum HomeEvent {
    Open(PathBuf),
}

struct Cloning {
    name: String,
    progress: Option<CloneProgress>,
    cancel: Cancel,
    _task: Task<()>,
}

#[derive(Default)]
pub struct Home {
    cloning: Option<Cloning>,
}

impl EventEmitter<HomeEvent> for Home {}

impl Home {
    pub fn at_stake(&self) -> Option<Work> {
        let cloning = self.cloning.as_ref()?;
        let cancel = cloning.cancel.clone();
        Some(Work::running(
            t!("app.clone.running", name = cloning.name),
            Some(Rc::new(move |_| cancel.cancel())),
        ))
    }

    pub fn is_cloning(&self) -> bool {
        self.cloning.is_some()
    }

    /// Asks for the address, then for the folder to put the copy into.
    pub fn clone_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cloning.is_some() {
            return;
        }
        let owner = cx.entity().downgrade();
        prompt(
            Prompt {
                title: t!("app.clone.title"),
                note: Some(t!("app.clone.note")),
                fields: vec![
                    Field::new(t!("app.remote.url")).placeholder("https://example.com/team/project.git"),
                ],
                toggles: Vec::new(),
                submit: t!("app.clone.choose_folder"),
            },
            window,
            cx,
            move |answers, window, cx| {
                let (owner, url) = (owner.clone(), answers.text(0).to_owned());
                window
                    .spawn(cx, async move |cx| {
                        let Some(folder) = pick_folder(t!("app.clone.choose_folder"), cx).await else {
                            return;
                        };
                        let _ = owner.update_in(cx, |this, window, cx| {
                            this.start_clone(url, None, folder, window, cx)
                        });
                    })
                    .detach();
            },
        );
    }

    /// Clones what was picked from the repositories of an account; only the folder is asked for.
    pub fn clone_from(&mut self, url: String, account: Account, window: &mut Window, cx: &mut Context<Self>) {
        if self.cloning.is_some() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let Some(folder) = pick_folder(t!("app.clone.choose_folder"), cx).await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.start_clone(url, Some(account), folder, window, cx);
            });
        })
        .detach();
    }

    fn start_clone(
        &mut self,
        url: String,
        account: Option<Account>,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = repository_name(&url);
        let path = folder.join(&name);
        let cancel = Cancel::new();
        let (sender, mut receiver) = futures::channel::mpsc::unbounded::<CloneProgress>();
        let (stop, target) = (cancel.clone(), path.clone());
        let work = cx.background_spawn(async move {
            let login = match &account {
                Some(account) => Some(GitLogin::new(account, account.token(crate::hosting::keys())?)),
                None => None,
            };
            gitxium_core::remote::clone_with(&url, &target, login.as_ref(), &stop, &mut |progress| {
                let _ = sender.unbounded_send(progress);
            })
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(mut progress) = receiver.next().await {
                // Only the newest of a burst is worth drawing
                while let Ok(newer) = receiver.try_recv() {
                    progress = newer;
                }
                let _ = this.update(cx, |this, cx| {
                    if let Some(cloning) = &mut this.cloning {
                        cloning.progress = Some(progress);
                        cx.notify();
                    }
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(60))
                    .await;
            }
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.cloning = None;
                cx.notify();
                match result {
                    Ok(repo) => cx.emit(HomeEvent::Open(repo.root().to_path_buf())),
                    Err(error) if error.code == ErrorCode::Cancelled => {}
                    Err(error) => dialogs::show_error(error, window, cx),
                }
            });
        });
        self.cloning = Some(Cloning {
            name,
            progress: None,
            cancel,
            _task: task,
        });
        cx.notify();
    }

    fn render_cloning(&self, cloning: &Cloning, cx: &mut Context<Self>) -> AnyElement {
        let percent = cloning.progress.as_ref().and_then(|progress| progress.percent);
        let stage = cloning
            .progress
            .as_ref()
            .map(|progress| progress.stage.clone())
            .unwrap_or_default();
        let title = t!("app.clone.running", name = cloning.name);
        v_flex()
            .p_4()
            .gap_3()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_3()
                    .child(div().flex_1().min_w_0().font_medium().child(title.clone()))
                    .child(
                        Button::new("cancel-clone")
                            .small()
                            .label(t!("app.common.cancel"))
                            .on_click(cx.listener(|this, _, _, _| {
                                if let Some(cloning) = &this.cloning {
                                    cloning.cancel.cancel();
                                }
                            })),
                    ),
            )
            .child(
                Progress::new("clone-progress")
                    .loading(percent.is_none())
                    .value(percent.map_or(0., f32::from))
                    .accessibility_label(title),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(stage),
            )
            .into_any_element()
    }

    fn render_recent(&self, ix: usize, recent: &RecentRepo, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let path = recent.path.clone();
        let target = Target::outside(Object::Project(path.clone()));
        let forget = target.clone();
        h_flex()
            .id(("recent", ix))
            .test_support()
            .role(gpui_kit::Role::Button)
            .aria_label(recent.name())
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
                            .child(div().min_w_0().truncate().font_medium().child(recent.name()))
                            .when_some(recent.branch.clone(), |this, branch| {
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
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(home_relative(&recent.path)),
                    ),
            )
            .when(recent.dirty, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme.warning)
                        .child(t!("app.home.unsaved")),
                )
            })
            .child(
                common::icon_button("forget", IconName::Close, t!("app.home.forget"))
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        perform(&registry::FORGET_PROJECT, Some(forget.clone()), window, cx);
                    }),
            )
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(HomeEvent::Open(path.clone()))))
            .context_menu(move |menu, _, cx| {
                [
                    &registry::OPEN_PROJECT,
                    &registry::OPEN_IN_NEW_WINDOW,
                    &registry::REVEAL_PROJECT,
                    &registry::COPY_PROJECT_PATH,
                    &registry::FORGET_PROJECT,
                ]
                .into_iter()
                .fold(menu, |menu, command| menu.item(item(command, &target, cx)))
            })
            .into_any_element()
    }
}

/// Opens a folder chosen by the user; the caller decides what to do when it is not a repository yet.
pub fn choose_folder(title: String, window: &mut Window, cx: &mut Context<Home>) {
    cx.spawn_in(window, async move |this, cx| {
        if let Some(path) = pick_folder(title, cx).await {
            let _ = this.update(cx, |_, cx| cx.emit(HomeEvent::Open(path)));
        }
    })
    .detach();
}

/// Folder name Git itself would choose for an address.
fn repository_name(url: &str) -> String {
    let trimmed = url.trim_end_matches('/').trim_end_matches(".git");
    let name = trimmed.rsplit(['/', ':', '\\']).next().unwrap_or_default();
    if name.is_empty() || name == "." || name == ".." {
        "repository".into()
    } else {
        name.into()
    }
}

/// `~/Projects/app`, which is shorter and does not repeat the account name.
fn home_relative(path: &std::path::Path) -> SharedString {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    match home.and_then(|home| {
        path.strip_prefix(home)
            .ok()
            .map(|rest| rest.display().to_string())
    }) {
        Some(rest) => format!("~{}{rest}", std::path::MAIN_SEPARATOR).into(),
        None => path.display().to_string().into(),
    }
}

fn card(
    id: &'static str,
    icon: IconName,
    title: String,
    text: String,
    cx: &App,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .id(id)
        .test_support()
        .role(gpui_kit::Role::Button)
        .aria_label(title.clone())
        .flex_1()
        .min_w_0()
        .p_4()
        .gap_2()
        .rounded(theme.radius_lg)
        .border_1()
        .border_color(theme.border)
        .hover(|this| this.bg(theme.list_hover).border_color(theme.primary))
        .child(Icon::new(icon).size_6().text_color(theme.primary))
        .child(div().pt_1().font_medium().child(title))
        .child(div().text_sm().text_color(theme.muted_foreground).child(text))
        .on_click(move |_, window, cx| on_click(window, cx))
        .into_any_element()
}

/// Localized reason a folder could not be opened, or `None` when it just is not a repository yet.
pub fn open_failure(error: GitError) -> Option<GitError> {
    Some(error).filter(|error| error.code != ErrorCode::NotARepository)
}

impl Render for Home {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let recent = settings(cx).recent.clone();
        let rows: Vec<_> = recent
            .iter()
            .enumerate()
            .map(|(ix, recent)| self.render_recent(ix, recent, cx))
            .collect();
        let cloning = self
            .cloning
            .as_ref()
            .map(|cloning| self.render_cloning(cloning, cx));
        let theme = cx.theme();
        let highlight = theme.primary.opacity(0.08);
        div()
            .id("home")
            .size_full()
            .bg(theme.background)
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(highlight))
            .on_drop(cx.listener(|_, paths: &ExternalPaths, _, cx| {
                for path in paths.paths() {
                    cx.emit(HomeEvent::Open(path.clone()));
                }
            }))
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .w_full()
                    .max_w(rems(52.))
                    .mx_auto()
                    .px_6()
                    .py_10()
                    .gap_6()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().text_2xl().font_semibold().child(t!("app.home.title")))
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("app.home.subtitle")),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_stretch()
                            .gap_3()
                            .child(card(
                                "home-open",
                                IconName::FolderOpen,
                                t!("app.home.open"),
                                t!("app.home.open_hint"),
                                cx,
                                |window, cx| perform(&registry::OPEN, None, window, cx),
                            ))
                            .child(card(
                                "home-clone",
                                IconName::CloudDownload,
                                t!("app.home.clone"),
                                t!("app.home.clone_hint"),
                                cx,
                                |window, cx| perform(&registry::CLONE, None, window, cx),
                            ))
                            .child(card(
                                "home-create",
                                IconName::FolderPlus,
                                t!("app.home.create"),
                                t!("app.home.create_hint"),
                                cx,
                                |window, cx| perform(&registry::CREATE, None, window, cx),
                            )),
                    )
                    .child(
                        h_flex().child(
                            Button::new("home-accounts")
                                .small()
                                .label(t!("hosting.home"))
                                .on_click(|_, window, cx| perform(&registry::ACCOUNTS, None, window, cx)),
                        ),
                    )
                    .children(cloning)
                    .child(
                        v_flex()
                            // The rows carry their own padding for the hover color
                            .mx(rems(-0.75))
                            .gap_1()
                            .child(
                                div()
                                    .px_3()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("app.home.recent")),
                            )
                            .when(rows.is_empty(), |this| {
                                this.child(
                                    div()
                                        .px_3()
                                        .py_2()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(t!("app.home.no_recent")),
                                )
                            })
                            .children(rows),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_address() {
        assert_eq!(repository_name("https://example.com/team/app.git"), "app");
        assert_eq!(repository_name("git@example.com:app.git/"), "app");
        assert_eq!(repository_name(".."), "repository");
    }
}
