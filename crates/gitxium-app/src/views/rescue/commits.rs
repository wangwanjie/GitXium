//! Lost commits from the reflog, the journal and the checkpoints.

use std::sync::Arc;

use gitxium_core::rescue::{RescueCandidate, RescueCandidates, RescueSource};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, UniformListScrollHandle,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
        button::Button,
        checkbox::Checkbox,
        h_flex,
        scroll::Scrollbar,
        tab::{Tab, TabBar},
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};
use serde::{Deserialize, Serialize};

use super::{load, pending};
use crate::{
    commands, format,
    icons::IconName,
    settings::{AppSettings, settings},
    state::{Load, RepoState},
    views::{common, glide::Glide},
};

const SOURCES: [Option<RescueSource>; 4] = [
    None,
    Some(RescueSource::Reflog),
    Some(RescueSource::Journal),
    Some(RescueSource::Checkpoint),
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitsLook {
    source: Option<RescueSource>,
    lost_only: bool,
}

impl Default for CommitsLook {
    fn default() -> Self {
        Self {
            source: None,
            lost_only: true,
        }
    }
}

pub struct CommitsView {
    repo: Entity<RepoState>,
    found: Load<RescueCandidates>,
    source: Option<RescueSource>,
    lost_only: bool,
    /// What the filters leave, worked out when they or the data change.
    shown: Arc<Vec<RescueCandidate>>,
    scroll: UniformListScrollHandle,
    glide: Glide,
}

impl CommitsView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        cx.observe_global::<AppSettings>(|this, cx| this.filter(cx))
            .detach();
        Self {
            repo,
            found: Load::default(),
            source: None,
            lost_only: true,
            shown: Arc::default(),
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
        }
    }

    pub fn look(&self) -> CommitsLook {
        CommitsLook {
            source: self.source,
            lost_only: self.lost_only,
        }
    }

    pub fn unpack(&mut self, look: &CommitsLook, cx: &mut Context<Self>) {
        self.source = look.source;
        self.lost_only = look.lost_only;
        self.filter(cx);
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let repo = self.repo.read(cx).repo.clone();
        load(
            self,
            |this| &mut this.found,
            repo,
            |repo| repo.rescue_candidates(),
            Self::filter,
            cx,
        );
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let simple = settings(cx).simple;
        let shown = self
            .found
            .value
            .iter()
            .flat_map(|found| &found.candidates)
            .filter(|candidate| {
                let checkpoint = candidate.source == RescueSource::Checkpoint;
                if simple {
                    // Checkpoints have their own button on the page before, which also brings back unsaved files
                    return !checkpoint && candidate.exists && !candidate.reachable;
                }
                // A checkpoint was named on purpose, so it is worth showing whether or not its commit is lost
                self.source.is_none_or(|source| source == candidate.source)
                    && (checkpoint || !self.lost_only || !candidate.reachable)
            });
        let mut shown: Vec<_> = shown.cloned().collect();
        if simple {
            // Where a version was recorded means nothing here, so the same one must not appear twice
            let mut seen = std::collections::HashSet::new();
            shown.retain(|candidate| seen.insert(candidate.id.clone()));
        }
        self.shown = Arc::new(shown);
        cx.notify();
    }

    fn render_filters(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let labels = [
            t!("app.rescue.source.all"),
            t!("app.rescue.source.reflog"),
            t!("app.rescue.source.journal"),
            t!("app.rescue.source.checkpoint"),
        ];
        h_flex()
            .gap_4()
            .child(
                TabBar::new("rescue-sources")
                    .segmented()
                    .min_w_0()
                    .small()
                    .selected_index(
                        SOURCES
                            .iter()
                            .position(|source| *source == self.source)
                            .unwrap_or(0),
                    )
                    .children(labels.map(|label| Tab::new().label(label)))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.source = SOURCES.get(*ix).copied().flatten();
                        this.filter(cx);
                    })),
            )
            .child(
                Checkbox::new("rescue-lost-only")
                    .label(t!("app.rescue.lost_only"))
                    .checked(self.lost_only)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.lost_only = *checked;
                        this.filter(cx);
                    })),
            )
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.found.value.is_none() {
            let view = cx.entity();
            return pending(
                "rescue-error",
                &self.found,
                move |_, cx| view.update(cx, |this, cx| this.reload(cx)),
                window,
                cx,
            );
        }
        if self.shown.is_empty() {
            return common::empty(
                IconName::Check,
                t!("app.rescue.empty_title"),
                t!("app.rescue.empty_hint"),
                cx,
            );
        }
        let (shown, repo) = (self.shown.clone(), self.repo.clone());
        let glide = self.glide.clone();
        let list = uniform_list("rescue-list", shown.len(), move |range, _, cx| {
            range
                .filter_map(|ix| Some((ix, shown.get(ix)?)))
                .map(|(ix, candidate)| render_candidate(ix, candidate, &repo, &glide, cx))
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(&self.scroll);
        self.glide.behind(list, px(0.), cx).into_any_element()
    }
}

/// Where a candidate comes from and what happened to it there.
fn origin(candidate: &RescueCandidate, cx: &App) -> String {
    match candidate.source {
        RescueSource::Reflog => {
            let event = candidate.event.clone().unwrap_or_default();
            format!("{} {event}", candidate.name)
        }
        RescueSource::Journal => {
            let event = match &candidate.event {
                Some(action) => format::action(action, cx),
                None => t!("app.rescue.outside"),
            };
            format!("{} {event}", candidate.name)
        }
        RescueSource::Checkpoint => candidate.name.clone(),
    }
}

fn source_label(source: RescueSource) -> (IconName, String) {
    match source {
        RescueSource::Reflog => (IconName::GitCommitHorizontal, t!("app.rescue.source.reflog")),
        RescueSource::Journal => (IconName::Clock, t!("app.rescue.source.journal")),
        RescueSource::Checkpoint => (IconName::Save, t!("app.rescue.source.checkpoint")),
    }
}

fn render_candidate(
    ix: usize,
    candidate: &RescueCandidate,
    repo: &Entity<RepoState>,
    glide: &Glide,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let simple = settings(cx).simple;
    let (icon, source) = source_label(candidate.source);
    let subject = match candidate.subject.as_str() {
        "" if candidate.exists => t!("app.history.no_subject"),
        "" => format::short_id(&candidate.id).to_owned(),
        subject => subject.to_owned(),
    };
    let (state, color) = if !candidate.exists {
        (t!("app.rescue.gone"), theme.danger)
    } else if candidate.reachable {
        (t!("app.rescue.reachable"), theme.muted_foreground)
    } else {
        (t!("app.rescue.lost"), theme.warning)
    };
    let exact_time: SharedString = format::date_time(candidate.time).into();
    let (repo, clicked) = (repo.clone(), candidate.clone());
    h_flex()
        // One commit may come from several sources, and several checkpoints may share a commit
        .id(SharedString::from(format!(
            "rescue:{:?}:{}:{}:{}",
            candidate.source, candidate.id, candidate.time, candidate.name
        )))
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(format!("{subject} {state}"))
        .h(rems(3.4))
        .w_full()
        .px_4()
        .gap_3()
        .border_b_1()
        .border_color(theme.border.opacity(0.6))
        .relative()
        .child(glide.row(ix.into()))
        .child(Icon::new(icon).text_color(theme.muted_foreground))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(div().min_w_0().truncate().font_medium().child(subject))
                        .when(!simple, |this| {
                            this.child(div().flex_none().text_xs().text_color(color).child(state))
                        }),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(
                            div()
                                .id("time")
                                .flex_none()
                                .child(format::relative(candidate.time))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(exact_time.clone()).build(window, cx)
                                }),
                        )
                        .when(!candidate.author.is_empty(), |this| {
                            this.child("·")
                                .child(div().flex_none().child(candidate.author.clone()))
                        })
                        .when(!simple, |this| {
                            this.child("·")
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family(theme.mono_font_family.clone())
                                        .child(format::short_id(&candidate.id).to_owned()),
                                )
                                .child("·")
                                .child(div().flex_none().child(source))
                                .child("·")
                                .child(div().min_w_0().truncate().child(origin(candidate, cx)))
                        }),
                ),
        )
        .child(
            Button::new("rescue-branch")
                .small()
                .icon(IconName::GitBranch)
                .label(if simple {
                    t!("app.rescue.recover")
                } else {
                    t!("app.rescue.branch_here")
                })
                .disabled(!candidate.exists)
                .on_click(move |_, window, cx| commands::rescue_branch(&repo, &clicked, window, cx)),
        )
        .into_any_element()
}

impl Render for CommitsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let simple = settings(cx).simple;
        let truncated = self.found.value.as_ref().is_some_and(|found| found.truncated);
        let mut intro = if simple {
            t!("app.rescue.intro_simple")
        } else {
            t!("app.rescue.intro")
        };
        if truncated {
            intro = format!("{intro} {}", t!("app.rescue.truncated"));
        }
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .flex_none()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(intro),
                    )
                    .when(!simple, |this| this.child(self.render_filters(cx))),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_list(window, cx))
                    .child(Scrollbar::vertical(&self.scroll)),
            )
    }
}
