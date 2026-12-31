//! What the change of a submodule means: the commits it pointed to before and after, and those in between.

use std::sync::Arc;

use gitxium_core::{
    model::{DiffSource, Oid},
    publish::PushCommit,
    submodule::{PointerChange, Submodule},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};

use super::{DiffTarget, Reader};
use crate::{
    actions::{perform, registry, target::Target},
    commands::submodule_target,
    format,
    icons::IconName,
    settings::settings,
    state::{Load, RepoState, repo::SLOW_AFTER},
    views::common,
};

struct Shown {
    ends: [Option<Oid>; 2],
    change: PointerChange,
}

pub struct SubmoduleView {
    repo: Entity<RepoState>,
    target: Option<DiffTarget>,
    content: Load<Shown>,
    /// The submodules as they were when this was read. A download brings commits that were missing.
    seen: Option<Arc<Vec<Submodule>>>,
    /// Asks the owner to read again.
    stale: Box<dyn Fn(&mut App)>,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl SubmoduleView {
    pub fn new(repo: Entity<RepoState>, stale: impl Fn(&mut App) + 'static, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&repo, |this, repo, cx| {
            let now = repo.read(cx).submodules.value.clone();
            let same = match (&this.seen, &now) {
                (Some(seen), Some(now)) => Arc::ptr_eq(seen, now),
                (seen, now) => seen.is_none() && now.is_none(),
            };
            if !same {
                this.seen = now;
                (this.stale)(cx);
            }
            cx.notify();
        });
        Self {
            seen: repo.read(cx).submodules.value.clone(),
            repo,
            target: None,
            content: Load::default(),
            stale: Box::new(stale),
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }

    pub fn load(&mut self, reader: Reader, cx: &mut Context<Self>) {
        let Reader::Repo(open, target) = reader else {
            return;
        };
        if self.target.as_ref() != Some(&target) {
            self.content.clear();
            self.target = Some(target.clone());
        }
        let generation = self.content.begin();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let repo = open()?;
                    let ends = repo.submodule_pointers(&target.source, &target.path)?;
                    let change =
                        repo.submodule_commits(&target.path, ends[0].as_deref(), ends[1].as_deref())?;
                    Ok(Shown { ends, change })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.content.finish(generation, result) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.content.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Only the folder itself can have changes inside, not a commit.
    fn is_about_folder(&self) -> bool {
        let source = self.target.as_ref().map(|target| &target.source);
        matches!(source, Some(DiffSource::Unstaged | DiffSource::Worktree))
    }

    fn render_shown(&self, shown: &Shown, module: Option<Target>, dirty: bool, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();
        let muted = theme.muted_foreground;
        let end = |id: &Option<Oid>| {
            id.as_ref()
                .map_or_else(|| "–".to_owned(), |id| format::short_id(id).to_owned())
        };
        let ends = [end(&shown.ends[0]), end(&shown.ends[1])].join(" → ");
        let path = self.target.as_ref().map(|target| target.path.clone());
        let head = h_flex()
            .flex_wrap()
            .gap_2()
            .child(Icon::new(IconName::FolderGit2).small().text_color(muted))
            .child(div().font_medium().child(t!("app.diff.submodule_title")))
            .child(
                div()
                    .id("submodule-ends")
                    .test_support()
                    .role(gpui_kit::Role::Label)
                    .aria_label(ends.clone())
                    .font_family(mono)
                    .child(ends),
            )
            .when(dirty, |this| {
                this.child(
                    div()
                        .px_1p5()
                        .rounded(theme.radius)
                        .bg(theme.warning.opacity(0.15))
                        .text_xs()
                        .child(t!("repo.submodule.changed_inside")),
                )
            });
        let same = shown.ends[0] == shown.ends[1];
        let change = &shown.change;
        let actions = module.filter(|_| !settings(cx).simple).map(|module| {
            let update = module.clone();
            h_flex()
                .gap_2()
                .child(
                    Button::new("submodule-open")
                        .small()
                        .label(t!("repo.submodule.open_it"))
                        .disabled(change.missing && !self.is_downloaded(path.as_deref(), cx))
                        .on_click(move |_, window, cx| {
                            perform(&registry::OPEN_SUBMODULE, Some(module.clone()), window, cx);
                        }),
                )
                .when(change.missing, |this| {
                    let command = if self.is_downloaded(path.as_deref(), cx) {
                        &registry::UPDATE_SUBMODULE
                    } else {
                        &registry::INIT_SUBMODULE
                    };
                    this.child(
                        Button::new("submodule-get")
                            .small()
                            .primary()
                            .label(command.label())
                            .disabled(self.repo.read(cx).is_busy())
                            .on_click(move |_, window, cx| {
                                perform(command, Some(update.clone()), window, cx);
                            }),
                    )
                })
        });
        v_flex()
            .p_4()
            .gap_3()
            .text_sm()
            .child(head)
            .when(change.missing, |this| {
                this.child(div().text_color(muted).child(t!("repo.submodule.missing")))
            })
            .when(same && dirty, |this| {
                this.child(div().text_color(muted).child(t!("repo.submodule.only_inside")))
            })
            .children(actions)
            .children(commits(
                "submodule-added",
                t!("repo.submodule.added", count = change.added_count),
                &change.added,
                change.added_count,
                theme.success,
                cx,
            ))
            .children(commits(
                "submodule-removed",
                t!("repo.submodule.removed", count = change.removed_count),
                &change.removed,
                change.removed_count,
                theme.danger,
                cx,
            ))
            .into_any_element()
    }

    fn known(&self, path: Option<&str>, cx: &App) -> Option<Submodule> {
        let modules = self.repo.read(cx).submodules.value.as_ref()?;
        modules
            .iter()
            .find(|module| Some(module.path.as_str()) == path)
            .cloned()
    }

    fn is_downloaded(&self, path: Option<&str>, cx: &App) -> bool {
        self.known(path, cx).is_some_and(|module| module.is_downloaded())
    }
}

fn commits(
    id: &'static str,
    title: String,
    listed: &[PushCommit],
    count: usize,
    color: Hsla,
    cx: &App,
) -> Option<AnyElement> {
    if count == 0 {
        return None;
    }
    let theme = cx.theme();
    let more = count.saturating_sub(listed.len());
    let names: Vec<&str> = listed.iter().map(|commit| commit.subject.as_str()).collect();
    Some(
        v_flex()
            .id(id)
            .test_support()
            .role(gpui_kit::Role::List)
            .aria_label(format!("{title}: {}", names.join(", ")))
            .gap_1()
            .child(div().font_medium().child(title))
            .children(listed.iter().map(|commit| {
                h_flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_none()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(color)
                            .child(format::short_id(&commit.id).to_owned()),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(commit.subject.clone()))
            }))
            .when(more > 0, |this| {
                this.child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(t!("app.publish.more", count = more)),
                )
            })
            .into_any_element(),
    )
}

impl Render for SubmoduleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let path = self.target.as_ref().map(|target| target.path.clone());
        let module = path
            .as_deref()
            .and_then(|path| submodule_target(&self.repo, path, cx));
        let known = self.known(path.as_deref(), cx);
        let dirty = self.is_about_folder() && known.is_some_and(|module| module.dirty);
        let body = if let Some(shown) = &self.content.value {
            self.render_shown(shown, module, dirty, cx)
        } else if let Some(error) = &self.content.error {
            let owner = cx.entity().downgrade();
            common::error(
                "submodule-error",
                error,
                move |_, cx| {
                    let _ = owner.update(cx, |this, cx| (this.stale)(cx));
                },
                window,
                cx,
            )
        } else if self.content.is_slow() {
            common::loading_rows(cx)
        } else {
            div().into_any_element()
        };
        div()
            .id("submodule-change")
            .test_support()
            .relative()
            .size_full()
            .child(
                div()
                    .id("submodule-change-page")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body),
            )
            .child(Scrollbar::vertical(&self.scroll))
    }
}
