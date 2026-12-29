//! Who last changed each line of a file.

use std::sync::Arc;

use gitxium_core::model::BlameLine;
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ListHorizontalSizingBehavior, ParentElement as _, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, UniformListScrollHandle,
    WeakEntity, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, h_flex, scroll::Scrollbar, tooltip::Tooltip, v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::common;
use crate::{
    actions::keymap::list_end,
    format,
    icons::IconName,
    settings::settings,
    state::{Load, RepoEvent, RepoState, repo::SLOW_AFTER},
};

pub enum BlameEvent {
    SelectCommit(String),
    /// Show the lines of the version that a commit replaced.
    Before {
        commit: String,
        path: String,
        line: u32,
    },
}

struct Lines {
    lines: Vec<BlameLine>,
    /// Longest line, which decides how far the list scrolls sideways.
    widest: usize,
}

pub struct BlameView {
    repo: Entity<RepoState>,
    path: String,
    /// `None` is the file on disk.
    revision: Option<String>,
    /// The line that was asked about.
    line: Option<u32>,
    content: Load<Arc<Lines>>,
    /// The file on disk may have changed. Read again when it is drawn, which never happens for one kept for going back.
    outdated: bool,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
}

impl EventEmitter<BlameEvent> for BlameView {}

impl BlameView {
    /// `None` for the revision is the file on disk. With a line, shows and marks it.
    pub fn new(
        repo: Entity<RepoState>,
        path: String,
        revision: Option<String>,
        line: Option<u32>,
        cx: &mut Context<Self>,
    ) -> Self {
        if revision.is_none() {
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
                if matches!(event, RepoEvent::Status) {
                    this.outdated = true;
                    cx.notify();
                }
            })
            .detach();
        }
        let mut this = Self {
            repo,
            path,
            revision,
            line,
            content: Load::default(),
            outdated: false,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
        };
        this.load(cx);
        this
    }

    pub fn revision(&self) -> Option<&str> {
        self.revision.as_deref()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        // Later the user may have scrolled elsewhere
        let is_first = self.content.value.is_none();
        let generation = self.content.begin();
        let repo = self.repo.read(cx).repo.clone();
        let (path, revision) = (self.path.clone(), self.revision.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut lines = repo.blame(&path, revision.as_deref())?;
                    for line in &mut lines {
                        line.text = line.text.replace('\t', "    ");
                    }
                    let widest = lines
                        .iter()
                        .enumerate()
                        .max_by_key(|(_, line)| line.text.len())
                        .map_or(0, |(ix, _)| ix);
                    Ok(Arc::new(Lines { lines, widest }))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.content.finish(generation, result) {
                    if let (Some(line), Some(content), true) = (this.line, &this.content.value, is_first) {
                        // The file may have been shorter before
                        let ix = (line.max(1) as usize - 1).min(content.lines.len().saturating_sub(1));
                        this.scroll.scroll_to_item_strict(ix, ScrollStrategy::Center);
                    }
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

    /// The lines have no selection to move, so the keys to the ends only scroll.
    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let count = self
            .content
            .value
            .as_ref()
            .map_or(0, |content| content.lines.len());
        if let Some(last) = list_end(&event.keystroke, settings(cx))
            && count > 0
        {
            let ix = if last { count - 1 } else { 0 };
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn render_lines(&self, content: Arc<Lines>, cx: &mut Context<Self>) -> AnyElement {
        if content.lines.is_empty() {
            return common::empty(IconName::File, t!("app.blame.empty"), "", cx);
        }
        let owner = cx.entity().downgrade();
        let widest = content.widest;
        let marked = self.line;
        let mark = common::selection(cx);
        div()
            .relative()
            .size_full()
            .child(
                uniform_list("blame", content.lines.len(), move |range, _, cx| {
                    range
                        .map(|ix| {
                            let line = &content.lines[ix];
                            // Repeating the same commit on every line would only add noise
                            let first = ix == 0 || content.lines[ix - 1].commit != line.commit;
                            let owner = owner.clone();
                            render_line(line, first, &owner, cx)
                                .when(marked == Some(line.line), |this| this.bg(mark))
                                .when(!is_uncommitted(line), |this| {
                                    let id = line.commit.clone();
                                    this.on_click(move |_, _, cx| {
                                        let _ = owner.update(cx, |_, cx| {
                                            cx.emit(BlameEvent::SelectCommit(id.clone()))
                                        });
                                    })
                                })
                        })
                        .collect::<Vec<_>>()
                })
                .size_full()
                .with_width_from_item(Some(widest))
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .track_scroll(&self.scroll),
            )
            .child(Scrollbar::vertical(&self.scroll))
            .into_any_element()
    }
}

/// Lines not committed yet are attributed to an all-zero ID.
fn is_uncommitted(line: &BlameLine) -> bool {
    line.commit.bytes().all(|byte| byte == b'0')
}

/// Leads to the version before the commit, so a line can be followed past an unimportant change.
fn before_button(line: &BlameLine, owner: &WeakEntity<BlameView>) -> impl IntoElement + use<> {
    let (owner, target, number) = (owner.clone(), line.previous.clone(), line.original_line);
    common::icon_button(
        ("blame-before", line.line as usize),
        IconName::ArrowLeft,
        if target.is_some() {
            t!("app.blame.before")
        } else {
            t!("app.blame.no_before")
        },
    )
    .xsmall()
    .disabled(target.is_none())
    .on_click(move |_, _, cx| {
        // The line itself opens the commit
        cx.stop_propagation();
        if let Some((commit, path)) = target.clone() {
            let _ = owner.update(cx, |_, cx| {
                cx.emit(BlameEvent::Before {
                    commit,
                    path,
                    line: number,
                });
            });
        }
    })
}

fn render_line(
    line: &BlameLine,
    first: bool,
    owner: &WeakEntity<BlameView>,
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let theme = cx.theme();
    let uncommitted = is_uncommitted(line);
    let summary: SharedString = if uncommitted {
        t!("app.blame.uncommitted").into()
    } else {
        format!(
            "{} · {} · {}",
            line.summary,
            line.author,
            format::date_time(line.time)
        )
        .into()
    };
    h_flex()
        .id(("blame-line", line.line as usize))
        .h(rems(1.35))
        .min_w_full()
        .text_xs()
        .when(first && line.line > 1, |this| {
            this.border_t_1().border_color(theme.border.opacity(0.6))
        })
        .hover(|this| this.bg(theme.list_hover))
        .child(
            h_flex()
                .w(rems(17.))
                .h_full()
                .flex_none()
                .pl_3()
                .pr_1()
                .gap_2()
                .bg(theme.sidebar)
                .text_color(theme.muted_foreground)
                .when(first, |this| {
                    this.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.foreground)
                            .child(if uncommitted {
                                t!("app.blame.uncommitted")
                            } else {
                                line.summary.clone()
                            }),
                    )
                    .when(!uncommitted, |this| {
                        this.child(div().max_w(rems(5.)).truncate().child(line.author.clone()))
                    })
                    .child(before_button(line, owner))
                }),
        )
        .child(
            div()
                .w(rems(3.6))
                .flex_none()
                .pr_3()
                .text_right()
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.muted_foreground)
                .child(line.line.to_string()),
        )
        .child(
            div()
                .flex_none()
                .pr_4()
                .whitespace_nowrap()
                .font_family(theme.mono_font_family.clone())
                .child(line.text.clone()),
        )
        .tooltip(move |window, cx| Tooltip::new(summary.clone()).build(window, cx))
}

impl Render for BlameView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // One after the other, so that a folder that keeps changing does not hold up the lines
        if self.outdated && !self.content.is_loading() {
            self.outdated = false;
            self.load(cx);
        }
        let body = if let Some(content) = self.content.value.clone() {
            self.render_lines(content, cx)
        } else if let Some(error) = self.content.error.clone() {
            let owner = cx.entity().downgrade();
            common::error(
                "blame-error",
                &error,
                move |_, cx| {
                    let _ = owner.update(cx, |this, cx| this.load(cx));
                },
                window,
                cx,
            )
        } else if self.content.is_slow() {
            common::loading_rows(cx)
        } else {
            div().into_any_element()
        };
        v_flex()
            .id("blame")
            .test_support()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .child(body)
    }
}
