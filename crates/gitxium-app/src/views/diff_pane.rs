//! Diff of one file with staging by file, hunk and line.

use std::{ops::Range, sync::Arc};

use gitxium_core::model::{DiffLine, DiffOptions, DiffSource, LineKind, LineSelection};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        diff::{
            Diff, DiffEvent, DiffGutterMarker, DiffLinePosition, DiffMode, DiffSide, DiffSpanHighlight,
            DiffState,
        },
        h_flex,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};

use super::{
    common,
    find::{self, FindBar, FindEvent, Finder},
};
use crate::{
    actions::{
        item,
        registry::{self, Command},
        target::{FileSource, Files, Object, Target},
    },
    commands,
    icons::IconName,
    settings::{settings, update_settings},
    state::{
        Load, Op, RepoState,
        patch::{PreparedDiff, select_lines},
        repo::SLOW_AFTER,
    },
};

/// Beyond this, a file is cut: nobody reviews such a diff line by line, and it protects memory.
const MAX_LINES: usize = 200_000;
/// More hunks than this lose their inline buttons; selecting lines still works.
const MAX_MARKERS: usize = 1_000;

#[derive(Debug, Clone, PartialEq)]
pub struct DiffTarget {
    pub source: DiffSource,
    pub path: String,
}

pub struct DiffPane {
    repo: Entity<RepoState>,
    target: Option<DiffTarget>,
    content: Load<Arc<PreparedDiff>>,
    diff: Entity<DiffState>,
    ignore_whitespace: bool,
    /// Simple mode shows the diff without staging and history commands.
    readonly: bool,
    /// Keeps the keyboard here while there is no text to give it to.
    focus: FocusHandle,
    find: Finder,
    /// The match on show.
    found: Option<(DiffLinePosition, Range<usize>)>,
    _subscriptions: Vec<Subscription>,
}

impl DiffPane {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        let mode = diff_mode(cx);
        let diff = cx.new(|cx| DiffState::new([], cx).with_mode(mode));
        let subscriptions = vec![
            cx.subscribe(&diff, |_, _, event: &DiffEvent, cx| {
                if matches!(event, DiffEvent::SelectionChanged(_)) {
                    cx.notify();
                }
            }),
            cx.observe_global::<crate::settings::AppSettings>(|this, cx| {
                let mode = diff_mode(cx);
                if this.diff.read(cx).mode() != mode {
                    this.diff.update(cx, |diff, cx| diff.set_mode(mode, cx));
                }
                cx.notify();
            }),
        ];
        Self {
            repo,
            target: None,
            content: Load::default(),
            diff,
            ignore_whitespace: false,
            readonly: false,
            focus: cx.focus_handle(),
            find: None,
            found: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn readonly(mut self) -> Self {
        self.readonly = true;
        self
    }

    pub fn target(&self) -> Option<&DiffTarget> {
        self.target.as_ref()
    }

    /// Shows another file, or nothing.
    pub fn show(&mut self, target: Option<DiffTarget>, cx: &mut Context<Self>) {
        if self.target == target {
            return;
        }
        self.target = target;
        self.found = None;
        self.content.clear();
        self.diff.update(cx, |diff, cx| diff.set_files([], cx));
        self.load(cx);
        cx.notify();
    }

    /// Reads the same file again, keeping the scroll position. An unchanged diff is left alone.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.target.clone() else {
            return;
        };
        let generation = self.content.begin();
        let repo = self.repo.read(cx).repo.clone();
        let options = DiffOptions {
            ignore_whitespace: self.ignore_whitespace,
            max_lines: MAX_LINES,
            ..DiffOptions::default()
        };
        let shown = self.content.value.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let file = repo.file_diff(&target.source, &target.path, options)?;
                    match shown {
                        Some(shown) if shown.file == file => Ok(shown),
                        _ => PreparedDiff::new(file),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| this.install(generation, result, cx));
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

    fn install(
        &mut self,
        generation: u64,
        result: gitxium_core::Result<Arc<PreparedDiff>>,
        cx: &mut Context<Self>,
    ) {
        let before = self.content.value.clone();
        if !self.content.finish(generation, result) {
            return;
        }
        cx.notify();
        let Some(after) = self.content.value.clone() else {
            return;
        };
        if before.as_ref().is_some_and(|before| Arc::ptr_eq(before, &after)) {
            return;
        }
        if let Some((bar, _)) = &self.find {
            self.found = None;
            bar.update(cx, |bar, cx| bar.refresh(cx));
        }
        self.diff.update(cx, |diff, cx| {
            let line = before.and_then(|_| diff.top_visible_line(DiffSide::Modified));
            diff.set_files(after.view.clone(), cx);
            if let Some(line) = line.filter(|line| line.line() > 1 && diff.has_line(line)) {
                diff.scroll_to_line(line, cx);
            }
        });
    }

    fn is_staged(&self) -> Option<bool> {
        match self.target.as_ref()?.source {
            DiffSource::Unstaged => Some(false),
            DiffSource::Staged => Some(true),
            _ => None,
        }
    }

    /// Core's line indices are only valid for the default diff options.
    fn allows_partial(&self) -> bool {
        !self.readonly
            && !self.ignore_whitespace
            && self
                .content
                .value
                .as_ref()
                .is_some_and(|content| !content.file.lossy && !content.file.truncated)
    }

    fn selection(&self, cx: &App) -> Option<LineSelection> {
        let content = self.content.value.as_ref()?;
        let range = self.diff.read(cx).selected_lines()?;
        let selection = select_lines(&content.file.hunks, &range);
        match &selection {
            LineSelection::Lines(lines) if lines.is_empty() => None,
            _ => Some(selection),
        }
    }

    fn apply(&mut self, action: Partial, selection: LineSelection, cx: &mut Context<Self>) {
        // While a newer diff is loading, the indices on screen may no longer match the file
        if self.content.is_loading() {
            return;
        }
        let Some(target) = &self.target else {
            return;
        };
        let path = target.path.clone();
        self.diff.update(cx, |diff, cx| diff.set_selected_lines(None, cx));
        let (op, repo) = match action {
            Partial::Stage => (Op::quiet("stage.lines"), &self.repo),
            Partial::Unstage => (Op::quiet("unstage.lines"), &self.repo),
            Partial::Discard => (Op::new("discard.lines"), &self.repo),
        };
        commands::run(repo, op, cx, move |repo| match action {
            Partial::Stage => repo.stage_lines(&path, &selection),
            Partial::Unstage => repo.unstage_lines(&path, &selection),
            Partial::Discard => repo.discard_lines(&path, &selection),
        });
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.has_text() {
            self.diff.read(cx).focus_handle(cx).focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    fn has_text(&self) -> bool {
        let content = self.content.value.as_ref();
        content.is_some_and(|content| content.view.is_some())
    }

    /// Finds text in the shown diff.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        find::show(|this: &mut Self| &mut this.find, self, Self::on_find, window, cx);
    }

    fn on_find(
        &mut self,
        bar: Entity<FindBar>,
        event: &FindEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FindEvent::Query(query) => {
                let Some(content) = self.content.value.clone() else {
                    return;
                };
                let query = query.clone();
                let work = move || {
                    lines(&content)
                        .enumerate()
                        .filter(|(_, line)| find::contains(&line.text, &query))
                        .map(|(ix, _)| ix)
                        .collect()
                };
                bar.update(cx, |bar, cx| bar.search(0, work, cx));
            }
            FindEvent::Go(ix) => {
                let query = bar.read(cx).query(cx);
                let found = self.content.value.as_ref().and_then(|content| {
                    let line = lines(content).nth(*ix)?;
                    Some((position(content, line)?, span(&line.text, &query)))
                });
                if let Some((line, _)) = &found {
                    self.diff
                        .update(cx, |diff, cx| diff.scroll_to_line(line.clone(), cx));
                }
                self.found = found;
            }
            FindEvent::Close => {
                self.found = None;
                self.focus(window, cx);
            }
        }
    }

    /// The file on show, as an object for menus.
    pub fn file_target(&self) -> Option<Target> {
        let source = match &self.target.as_ref()?.source {
            DiffSource::Unstaged => FileSource::Unstaged,
            DiffSource::Staged => FileSource::Staged,
            DiffSource::Worktree => FileSource::Worktree,
            DiffSource::Commit { id } | DiffSource::Range { to: id, .. } | DiffSource::Restoring { id } => {
                FileSource::Commit(id.clone())
            }
        };
        let files = vec![self.content.value.as_ref()?.file.change.clone()];
        Some(Target::new(&self.repo, Object::Files(Files { source, files })))
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(target) = &self.target else {
            return div().into_any_element();
        };
        let change = self
            .content
            .value
            .as_ref()
            .map(|content| content.file.change.clone());
        let split = settings(cx).split_diff;
        h_flex()
            .h_10()
            .flex_none()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .when_some(change.as_ref(), |this, change| {
                this.child(common::change_badge(change.kind, cx))
            })
            .child(common::path_label(&target.path, cx))
            .when_some(change.as_ref(), |this, change| {
                this.child(common::line_counts(change, cx))
            })
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .child(
                        common::icon_button("diff-previous", IconName::ArrowUp, t!("app.diff.previous"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.diff.update(cx, |diff, cx| diff.previous_change(cx));
                            })),
                    )
                    .child(
                        common::icon_button("diff-next", IconName::ArrowDown, t!("app.diff.next")).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.diff.update(cx, |diff, cx| diff.next_change(cx));
                            }),
                        ),
                    )
                    .child(
                        common::icon_button(
                            "diff-mode",
                            if split {
                                IconName::Rows2
                            } else {
                                IconName::Columns2
                            },
                            if split {
                                t!("app.diff.unified")
                            } else {
                                t!("app.diff.split")
                            },
                        )
                        .on_click(|_, _, cx| update_settings(cx, |settings| settings.split_diff ^= true)),
                    )
                    .child(self.render_more(cx)),
            )
            .into_any_element()
    }

    fn render_more(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.entity().downgrade();
        let target = self.file_target();
        let (wrap, ignore, readonly) = (settings(cx).wrap_diff, self.ignore_whitespace, self.readonly);
        common::icon_button("diff-more", IconName::Ellipsis, t!("app.common.more")).dropdown_menu_with_anchor(
            gpui_kit::Anchor::TopRight,
            move |menu, _, cx| {
                let toggle = owner.clone();
                let menu = menu
                    .item(
                        PopupMenuItem::new(t!("app.diff.wrap"))
                            .checked(wrap)
                            .on_click(|_, _, cx| update_settings(cx, |settings| settings.wrap_diff ^= true)),
                    )
                    .item(
                        PopupMenuItem::new(t!("app.diff.ignore_whitespace"))
                            .checked(ignore)
                            .on_click(move |_, _, cx| {
                                let _ = toggle.update(cx, |this, cx| {
                                    this.ignore_whitespace ^= true;
                                    this.reload(cx);
                                });
                            }),
                    )
                    .separator();
                let Some(target) = &target else {
                    return menu;
                };
                let add = |menu: PopupMenu, commands: &[&'static Command]| {
                    commands
                        .iter()
                        .fold(menu, |menu, command| menu.item(item(command, target, cx)))
                };
                let menu = if readonly {
                    menu
                } else {
                    add(menu, &[&registry::BLAME, &registry::FILE_HISTORY]).separator()
                };
                add(
                    menu,
                    &[&registry::COPY_PATH, &registry::OPEN_FILE, &registry::REVEAL_FILE],
                )
            },
        )
    }

    /// Commands for the selected lines, shown only while there is a selection.
    fn render_selection_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let staged = self.is_staged()?;
        if !self.allows_partial() {
            return None;
        }
        let LineSelection::Lines(lines) = self.selection(cx)? else {
            return None;
        };
        let primary = if staged { Partial::Unstage } else { Partial::Stage };
        Some(
            h_flex()
                .h_10()
                .flex_none()
                .px_3()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(common::selection(cx))
                .text_sm()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(t!("app.diff.selected", count = lines.len())),
                )
                .child(
                    Button::new("stage-lines")
                        .small()
                        .primary()
                        .label(if staged {
                            t!("app.diff.unstage_lines")
                        } else {
                            t!("app.diff.stage_lines")
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(selection) = this.selection(cx) {
                                this.apply(primary, selection, cx);
                            }
                        })),
                )
                .when(!staged, |this| {
                    this.child(
                        Button::new("discard-lines")
                            .small()
                            .label(t!("app.diff.discard_lines"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(selection) = this.selection(cx) {
                                    this.apply(Partial::Discard, selection, cx);
                                }
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_text(&self, content: &PreparedDiff, cx: &mut Context<Self>) -> AnyElement {
        let diff = Diff::new(&self.diff)
            .header_visible(false)
            .soft_wrap(settings(cx).wrap_diff)
            .span_highlights(
                self.found
                    .clone()
                    .map(|(line, span)| DiffSpanHighlight::new(line, span)),
            );
        let Some(staged) = self.is_staged().filter(|_| self.allows_partial()) else {
            return diff.into_any_element();
        };
        if content.anchors.len() > MAX_MARKERS {
            return diff.into_any_element();
        }
        let owner = cx.entity().downgrade();
        let markers = content.anchors.iter().enumerate().map(|(ix, position)| {
            DiffGutterMarker::new(("hunk", ix), position.clone()).with_label(t!("app.diff.hunk_actions"))
        });
        let positions: Arc<[_]> = content.anchors.clone().into();
        diff.gutter_markers(markers)
            .render_gutter_marker(move |marker, _, _| {
                let ix = positions
                    .iter()
                    .position(|position| position == marker.position())
                    .unwrap_or(0);
                let owner = owner.clone();
                Button::new(("hunk-actions", ix))
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(Icon::new(if staged { IconName::Minus } else { IconName::Plus }))
                    .accessibility_label(marker.label().clone())
                    .tooltip(marker.label().clone())
                    .dropdown_menu(move |menu, _, _| {
                        let item = |label: String, action: Partial| {
                            let owner = owner.clone();
                            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.apply(action, LineSelection::Hunks(vec![ix]), cx);
                                });
                            })
                        };
                        if staged {
                            menu.item(item(t!("app.diff.unstage_hunk"), Partial::Unstage))
                        } else {
                            menu.item(item(t!("app.diff.stage_hunk"), Partial::Stage))
                                .item(item(t!("app.diff.discard_hunk"), Partial::Discard).danger())
                        }
                    })
            })
            .into_any_element()
    }

    fn render_body(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.target.is_none() {
            return common::empty(
                IconName::FileDiff,
                t!("app.diff.none_title"),
                t!("app.diff.none_hint"),
                cx,
            );
        }
        if let Some(content) = &self.content.value {
            if content.view.is_some() {
                return self.render_text(content, cx);
            }
            let (title, hint) = if content.file.change.is_submodule {
                (t!("app.diff.submodule_title"), t!("app.diff.submodule_hint"))
            } else if content.file.binary {
                (t!("app.diff.binary_title"), t!("app.diff.binary_hint"))
            } else {
                (t!("app.diff.no_text_title"), t!("app.diff.no_text_hint"))
            };
            return common::empty(IconName::File, title, hint, cx);
        }
        if let Some(error) = &self.content.error {
            let owner = cx.entity().downgrade();
            return common::error(
                "diff-error",
                error,
                move |_, cx| {
                    let _ = owner.update(cx, |this, cx| this.reload(cx));
                },
                window,
                cx,
            );
        }
        if self.content.is_slow() {
            return common::loading_rows(cx);
        }
        div().into_any_element()
    }
}

#[derive(Debug, Clone, Copy)]
enum Partial {
    Stage,
    Unstage,
    Discard,
}

fn lines(content: &PreparedDiff) -> impl Iterator<Item = &DiffLine> {
    content.file.hunks.iter().flat_map(|hunk| &hunk.lines)
}

fn position(content: &PreparedDiff, line: &DiffLine) -> Option<DiffLinePosition> {
    let (side, number) = match line.kind {
        LineKind::Removed => (DiffSide::Original, line.old_line?),
        _ => (DiffSide::Modified, line.new_line?),
    };
    let path = content.view.as_ref()?.path().clone();
    Some(DiffLinePosition::new(path, side, number as usize))
}

/// Where the text is in the line; the whole line when upper and lower case differ in length.
fn span(text: &str, query: &str) -> Range<usize> {
    let lower = text.to_lowercase();
    match lower.find(query) {
        Some(start) if lower.len() == text.len() && text.is_char_boundary(start) => {
            start..(start + query.len()).min(text.len())
        }
        _ => 0..text.len(),
    }
}

fn diff_mode(cx: &App) -> DiffMode {
    if settings(cx).split_diff {
        DiffMode::Split
    } else {
        DiffMode::Unified
    }
}

impl Render for DiffPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus.is_focused(window) && self.has_text() {
            // The text has arrived, and with it the keys to scroll and select
            let text = self.diff.read(cx).focus_handle(cx);
            window.defer(cx, move |window, cx| text.focus(window, cx));
        }
        let truncated = self
            .content
            .value
            .as_ref()
            .is_some_and(|content| content.file.truncated);
        let notice: Option<SharedString> =
            truncated.then(|| t!("app.diff.truncated", count = MAX_LINES).into());
        v_flex()
            .id("diff-pane")
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .child(self.render_header(cx))
            .children(self.find.as_ref().map(|(bar, _)| bar.clone()))
            .children(self.render_selection_bar(cx))
            .when_some(notice, |this, notice| {
                this.child(
                    div()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .bg(cx.theme().muted)
                        .text_color(cx.theme().muted_foreground)
                        .child(notice),
                )
            })
            .child(div().flex_1().min_h_0().child(self.render_body(window, cx)))
    }
}
