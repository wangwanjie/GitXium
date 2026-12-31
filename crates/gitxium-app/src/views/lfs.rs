//! What Git LFS takes care of: rules, files with what is missing here, and locks on the server.

use std::sync::Arc;

use gitxium_core::{
    lfs::{LfsFile, LfsLock, LfsOverview, LfsRule},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{common, sheet::without_dots};
use crate::{
    commands, format,
    state::{Load, RepoEvent, RepoState},
};

const HOME_PAGE: &str = "https://git-lfs.com";
/// Files shown one by one, missing ones first; the rest is counted.
const MAX_FILES: usize = 200;

struct LfsView {
    repo: Entity<RepoState>,
    overview: Load<Arc<LfsOverview>>,
    /// Only asked for on request, because it needs the server.
    locks: Load<Arc<Vec<LfsLock>>>,
    cancel: Cancel,
}

impl Drop for LfsView {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub fn open(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    let view = cx.new(|cx| {
        cx.subscribe(&repo, |this: &mut LfsView, _, event: &RepoEvent, cx| {
            // The rules are files that can be edited elsewhere
            if matches!(event, RepoEvent::Status) {
                this.load(cx);
            }
            if let RepoEvent::Finished(done) = event {
                this.load(cx);
                if done.op.name.starts_with("lfs.") && done.error.is_none() && this.locks.value.is_some() {
                    this.load_locks(cx);
                }
            }
        })
        .detach();
        cx.observe(&repo, |_, _, cx| cx.notify()).detach();
        let mut view = LfsView {
            repo,
            overview: Load::default(),
            locks: Load::default(),
            cancel: Cancel::new(),
        };
        view.load(cx);
        view
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(44.).to_pixels(window.rem_size()))
            .title(without_dots(t!("repo.lfs.title")))
            .child(view.clone())
    });
}

impl LfsView {
    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(generation) = self.overview.begin_or_queue() else {
            return;
        };
        let (repo, cancel) = (self.repo.read(cx).repo.clone(), self.cancel.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.lfs_overview(&cancel).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.overview.finish(generation, result) {
                    cx.notify();
                    if this.overview.take_again() {
                        this.load(cx);
                    }
                }
            });
        })
        .detach();
    }

    fn load_locks(&mut self, cx: &mut Context<Self>) {
        let Some(generation) = self.locks.begin_or_queue() else {
            return;
        };
        let (repo, cancel) = (self.repo.read(cx).repo.clone(), self.cancel.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.lfs_locks(&cancel).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.locks.finish(generation, result) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn render_rule(&self, ix: usize, rule: &LfsRule, usable: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let topmost = rule.source == ".gitattributes";
        let mut detail = rule.source.clone();
        if rule.lockable {
            detail = format!("{detail} · {}", t!("repo.lfs.lockable"));
        }
        let (repo, pattern) = (self.repo.clone(), rule.pattern.clone());
        h_flex()
            .gap_2()
            .child(div().min_w_0().truncate().child(rule.pattern.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(muted)
                    .child(detail),
            )
            // Rules elsewhere have to be edited in their own file
            .when(topmost, |this| {
                this.child(
                    Button::new(("lfs-untrack", ix))
                        .xsmall()
                        .ghost()
                        .label(t!("app.common.remove"))
                        .disabled(!usable)
                        .on_click(move |_, _, cx| commands::untrack_lfs(&repo, pattern.clone(), cx)),
                )
            })
            .into_any_element()
    }

    fn render_file(&self, file: &LfsFile, usable: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (state, color) = if file.downloaded {
            (t!("repo.lfs.here"), theme.muted_foreground)
        } else {
            (t!("repo.lfs.missing"), theme.warning)
        };
        let (repo, path) = (self.repo.clone(), file.path.clone());
        h_flex()
            .id(SharedString::from(format!("lfs:{}", file.path)))
            .test_support()
            .aria_label(state.clone())
            .gap_2()
            .child(div().flex_1().min_w_0().truncate().child(file.path.clone()))
            .child(div().flex_none().text_xs().child(format::bytes(file.size)))
            .child(div().flex_none().text_xs().text_color(color).child(state))
            .child(
                Button::new("lfs-lock")
                    .xsmall()
                    .ghost()
                    .label(t!("repo.lfs.lock"))
                    .disabled(!usable)
                    .on_click(move |_, _, cx| commands::lock_lfs(&repo, path.clone(), cx)),
            )
            .into_any_element()
    }

    fn render_locks(&self, usable: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut body = v_flex().gap_1();
        if let Some(error) = &self.locks.error {
            body = body.child(div().text_color(cx.theme().danger).child(format!(
                "{} {}",
                format::error_title(error),
                error.message
            )));
        } else if let Some(locks) = &self.locks.value {
            if locks.is_empty() {
                body = body.child(div().text_color(muted).child(t!("repo.lfs.no_locks")));
            }
            body = body.children(locks.iter().enumerate().map(|(ix, lock)| {
                let (repo, own) = (self.repo.clone(), lock.clone());
                let owner = if lock.ours == Some(true) {
                    t!("app.actor.user")
                } else {
                    lock.owner.clone()
                };
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().child(lock.path.clone()))
                    .child(div().flex_none().text_xs().text_color(muted).child(owner))
                    .child(
                        Button::new(("lfs-unlock", ix))
                            .xsmall()
                            .ghost()
                            .label(t!("repo.lfs.unlock"))
                            .on_click(move |_, window, cx| commands::unlock_lfs(&repo, &own, window, cx)),
                    )
            }));
        }
        v_flex()
            .gap_1()
            .child(
                heading(t!("repo.lfs.locks"), None).child(
                    Button::new("lfs-locks")
                        .xsmall()
                        .label(t!("repo.lfs.ask_locks"))
                        .loading(self.locks.is_loading())
                        .disabled(!usable)
                        .on_click(cx.listener(|this, _, _, cx| this.load_locks(cx))),
                ),
            )
            .child(body)
            .into_any_element()
    }
}

fn heading(text: String, count: Option<usize>) -> gpui_kit::Div {
    let text = count.map_or(text.clone(), |count| format!("{text} ({count})"));
    h_flex().gap_2().child(div().flex_1().font_medium().child(text))
}

/// Without the program, files can be looked at but not fetched.
fn guide(cx: &App) -> AnyElement {
    v_flex()
        .id("lfs-guide")
        .test_support()
        .p_3()
        .gap_2()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().warning)
        .child(div().font_medium().child(t!("repo.lfs.not_installed")))
        .child(div().child(t!("repo.lfs.install_hint")))
        .child(
            h_flex().child(
                Button::new("lfs-install")
                    .small()
                    .label(HOME_PAGE)
                    .on_click(|_, _, cx| cx.open_url(HOME_PAGE)),
            ),
        )
        .into_any_element()
}

impl Render for LfsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(overview) = self.overview.value.clone() else {
            let view = cx.entity();
            return match &self.overview.error {
                Some(error) => common::error(
                    "lfs-error",
                    error,
                    move |_, cx| view.update(cx, |this, cx| this.load(cx)),
                    window,
                    cx,
                ),
                None => div()
                    .h(rems(8.))
                    .child(common::loading_rows(cx))
                    .into_any_element(),
            };
        };
        let muted = cx.theme().muted_foreground;
        let busy = !self.repo.read(cx).running.is_empty();
        let usable = overview.program.is_some() && !busy;
        let missing = overview.missing().count();
        let mut files: Vec<&LfsFile> = overview.files.iter().collect();
        files.sort_by_key(|file| file.downloaded);
        let rules: Vec<_> = overview
            .rules
            .iter()
            .enumerate()
            .map(|(ix, rule)| self.render_rule(ix, rule, usable, cx))
            .collect();
        let shown: Vec<_> = files
            .iter()
            .take(MAX_FILES)
            .map(|file| self.render_file(file, usable, cx))
            .collect();
        let more = files.len().saturating_sub(MAX_FILES);
        let locks = self.render_locks(usable, cx);
        let (add, pull) = (self.repo.clone(), self.repo.clone());
        let note = |text: String| div().text_color(muted).child(text);
        v_flex()
            .id("lfs")
            .test_support()
            .gap_3()
            .text_sm()
            .when(overview.program.is_none(), |this| this.child(guide(cx)))
            .child(
                div().max_h(rems(32.)).overflow_y_scrollbar().child(
                    v_flex()
                        .gap_4()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    heading(t!("repo.lfs.rules"), Some(rules.len())).child(
                                        Button::new("lfs-track")
                                            .xsmall()
                                            .label(t!("repo.lfs.track"))
                                            .disabled(!usable)
                                            .on_click(move |_, window, cx| {
                                                commands::track_lfs(&add, window, cx);
                                            }),
                                    ),
                                )
                                .when(rules.is_empty(), |this| this.child(note(t!("repo.lfs.no_rules"))))
                                .children(rules),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(heading(t!("repo.lfs.files"), Some(files.len())).when(
                                    missing > 0,
                                    |this| {
                                        this.child(
                                            Button::new("lfs-pull")
                                                .xsmall()
                                                .primary()
                                                .label(t!("repo.lfs.download", count = missing))
                                                .disabled(!usable)
                                                .on_click(move |_, _, cx| commands::pull_lfs(&pull, cx)),
                                        )
                                    },
                                ))
                                .children(shown)
                                .when(more > 0, |this| {
                                    this.child(note(t!("app.publish.more", count = more)))
                                }),
                        )
                        .when(!overview.unconverted.is_empty(), |this| {
                            let count = overview.unconverted.len();
                            this.child(
                                v_flex()
                                    .gap_1()
                                    .child(heading(t!("repo.lfs.unconverted"), Some(count)))
                                    .child(note(t!("repo.lfs.unconverted_hint")))
                                    .children(crate::impact::listed(
                                        overview.unconverted.iter().cloned(),
                                        count,
                                    )),
                            )
                        })
                        .child(locks),
                ),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("lfs-close")
                        .label(t!("app.common.close"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
            .into_any_element()
    }
}
