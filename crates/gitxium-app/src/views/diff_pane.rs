//! Diff of one file with staging by file, hunk and line.

use std::{cell::RefCell, ops::Range, path::PathBuf, rc::Rc, sync::Arc};

use gitxium_core::{
    Repository,
    content::is_missing_object,
    index::LineEdit,
    model::{DiffLine, DiffOptions, DiffSource, LineKind, LineSelection},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, TestSupportExt as _, WeakEntity, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        diff::{
            Diff, DiffEvent, DiffGutterMarker, DiffLinePosition, DiffLineRange, DiffMode, DiffSide,
            DiffSpanHighlight, DiffState,
        },
        h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        notification::Notification,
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
        item, items, own_item,
        registry::{self, Command},
        target::{FileSource, Files, Object, Target},
    },
    commands,
    icons::IconName,
    settings::{settings, update_settings},
    state::{
        Load, Op, RepoState,
        patch::{PreparedDiff, copy_lines, select_lines},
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

/// Takes over blocks or lines of the diff that was on screen when they were chosen.
pub type TakePart = Rc<dyn Fn(LineSelection, Arc<PreparedDiff>, &mut Window, &mut App)>;

/// For a file that does not belong to the folder of the repository, or whose blocks go somewhere else.
#[derive(Clone)]
pub struct Elsewhere {
    /// The worktree to read from; `None` reads from the repository itself.
    pub folder: Option<PathBuf>,
    /// `None` only shows the changes.
    pub take: Option<TakePart>,
}

pub struct DiffPane {
    repo: Entity<RepoState>,
    target: Option<DiffTarget>,
    content: Load<Arc<PreparedDiff>>,
    diff: Entity<DiffState>,
    ignore_whitespace: bool,
    /// Simple mode shows the diff without staging and history commands.
    readonly: bool,
    elsewhere: Option<Elsewhere>,
    /// Reports missing objects instead of downloading them.
    offline: bool,
    /// Keeps the keyboard here while there is no text to give it to.
    focus: FocusHandle,
    find: Finder,
    /// The match on show.
    found: Option<(DiffLinePosition, Range<usize>)>,
    /// The line under the pointer.
    hovered: Rc<RefCell<Option<DiffLinePosition>>>,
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
            elsewhere: None,
            offline: false,
            focus: cx.focus_handle(),
            find: None,
            found: None,
            hovered: Rc::default(),
            _subscriptions: subscriptions,
        }
    }

    pub fn readonly(mut self) -> Self {
        self.readonly = true;
        self
    }

    /// Never downloads what a partial clone left out.
    pub fn offline(mut self) -> Self {
        self.offline = true;
        self
    }

    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.diff.read(cx).focus_handle(cx).contains_focused(window, cx)
    }

    pub fn target(&self) -> Option<&DiffTarget> {
        self.target.as_ref()
    }

    /// What is highlighted, without the unchanged lines around it.
    #[cfg(test)]
    pub fn changed_lines(&self) -> Vec<String> {
        let content = self.content.value.iter();
        content
            .flat_map(|content| &content.file.hunks)
            .flat_map(|hunk| &hunk.lines)
            .filter(|line| line.kind != LineKind::Context)
            .map(|line| line.text.clone())
            .collect()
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

    /// Shows a file of another folder, whose blocks can be taken over.
    pub fn show_elsewhere(&mut self, elsewhere: Elsewhere, target: DiffTarget, cx: &mut Context<Self>) {
        let folder = self.elsewhere.as_ref().map(|elsewhere| &elsewhere.folder);
        let same = folder == Some(&elsewhere.folder) && self.target.as_ref() == Some(&target);
        self.elsewhere = Some(elsewhere);
        if same {
            self.reload(cx);
        } else {
            self.target = None;
            self.show(Some(target), cx);
        }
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
        let offline = self.offline;
        let options = DiffOptions {
            ignore_whitespace: self.ignore_whitespace,
            max_lines: MAX_LINES,
            ..DiffOptions::default()
        };
        let shown = self.content.value.clone();
        let folder = self
            .elsewhere
            .as_ref()
            .and_then(|elsewhere| elsewhere.folder.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let repo = match folder {
                        Some(folder) => Repository::open(folder)?,
                        None => repo,
                    };
                    let repo = if offline { repo.offline() } else { repo };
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

    /// Takes parts of this file over; `None` while its lines are not what core counts.
    fn take(&self) -> Option<TakePart> {
        let content = self.content.value.as_ref()?;
        let take = self.elsewhere.as_ref()?.take.clone()?;
        (!self.ignore_whitespace && !content.file.truncated).then_some(take)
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
        // Another action may still be waiting for the repository, so what is on screen goes along
        let Some(seen) = self.content.value.clone() else {
            return;
        };
        self.diff.update(cx, |diff, cx| diff.set_selected_lines(None, cx));
        let (op, edit) = match action {
            Partial::Stage => (Op::quiet("stage.lines"), LineEdit::Stage),
            Partial::Unstage => (Op::quiet("unstage.lines"), LineEdit::Unstage),
            Partial::Discard => (Op::new("discard.lines"), LineEdit::Discard),
            Partial::Stash => {
                commands::run(&self.repo, Op::new("stash.lines"), cx, move |repo| {
                    repo.stash_lines(&path, &selection, &seen.file.hunks, None)
                });
                return;
            }
        };
        commands::run(&self.repo, op, cx, move |repo| {
            repo.edit_seen_lines(edit, &path, &selection, &seen.file.hunks)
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
        // Commands would look for the file in this folder
        if self
            .elsewhere
            .as_ref()
            .is_some_and(|elsewhere| elsewhere.folder.is_some())
        {
            return None;
        }
        let source = match &self.target.as_ref()?.source {
            DiffSource::Unstaged | DiffSource::Local { commit: None, .. } => FileSource::Unstaged,
            DiffSource::Staged => FileSource::Staged,
            DiffSource::Worktree => FileSource::Worktree,
            DiffSource::Commit { id }
            | DiffSource::Range { to: id, .. }
            | DiffSource::Restoring { id }
            | DiffSource::Local { commit: Some(id), .. } => FileSource::Commit(id.clone()),
        };
        let files = vec![self.content.value.as_ref()?.file.change.clone()];
        Some(Target::new(&self.repo, Object::Files(Files::new(source, files))))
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

    /// Why lines cannot be staged and so on right now.
    fn partial_check(&self, cx: &App) -> Result<(), String> {
        let content = self.content.value.as_ref();
        let content = content.ok_or_else(|| t!("app.reason.loading"))?;
        if self.content.is_loading() {
            Err(t!("app.reason.loading"))
        } else if self.ignore_whitespace {
            Err(t!("app.reason.whitespace_ignored"))
        } else if content.file.lossy {
            Err(t!("app.reason.not_utf8"))
        } else if content.file.truncated {
            Err(t!("app.reason.truncated"))
        } else if self.selection(cx).is_none() {
            Err(t!("app.reason.no_lines"))
        } else {
            Ok(())
        }
    }

    /// A right click on another line is about that line, inside the selection about all of it.
    fn point_at(&self, cx: &mut Context<Self>) {
        let Some(line) = self.hovered.borrow().clone() else {
            return;
        };
        self.diff.update(cx, |diff, cx| {
            let single = DiffLineRange::new(line.path().clone(), line.side(), line.line(), line.line());
            let covers = diff.selected_lines().is_some_and(|range| {
                let (low, high) = (range.start().min(range.end()), range.start().max(range.end()));
                range.side() != range.end_side()
                    || range.side() == line.side() && (low..=high).contains(&line.line())
            });
            // Text picked within a line is a selection of its own
            let has_text = diff.selected_lines().is_none() && !diff.selected_text(cx).is_empty();
            if !covers && !has_text {
                diff.set_selected_lines(Some(single), cx);
            }
        });
    }

    fn line_menu(&self, menu: PopupMenu, owner: &WeakEntity<Self>, cx: &App) -> PopupMenu {
        let Some(content) = self.content.value.clone() else {
            return menu;
        };
        let range = self.diff.read(cx).selected_lines();
        let picked = self.diff.read(cx).selected_text(cx);
        let has_lines = if range.is_some() {
            Ok(())
        } else {
            Err(t!("app.reason.no_lines"))
        };
        let count = self.selection(cx).map_or(0, |selection| match selection {
            LineSelection::Lines(lines) => lines.len(),
            _ => 0,
        });
        let mut menu = menu;
        if count > 0 {
            menu = menu.label(t!("app.diff.selected", count = count));
        }
        if let Some(staged) = self.is_staged().filter(|_| !self.readonly) {
            let check = self.partial_check(cx);
            // A click on the entry may already clear the selection, so the menu keeps the lines it is about.
            // They are indices into this very diff and mean nothing in a newer one.
            let lines = self.selection(cx);
            let run = |action: Partial| {
                let (owner, lines, content) = (owner.clone(), lines.clone(), content.clone());
                move |window: &mut Window, cx: &mut App| {
                    let _ = owner.update(cx, |this, cx| {
                        let current = this.content.value.as_ref();
                        let same = current.is_some_and(|current| Arc::ptr_eq(current, &content));
                        if let Some(lines) = lines.clone().filter(|_| same && !this.content.is_loading()) {
                            this.apply(action, lines, cx);
                        } else {
                            window.push_notification(Notification::warning(t!("app.reason.changed")), cx);
                        }
                    });
                }
            };
            menu = if staged {
                menu.item(own_item(
                    t!("app.diff.unstage_lines"),
                    &check,
                    run(Partial::Unstage),
                ))
            } else {
                menu.item(own_item(t!("app.diff.stage_lines"), &check, run(Partial::Stage)))
                    .item(own_item(t!("repo.stash.lines"), &check, run(Partial::Stash)))
                    .item(own_item(
                        t!("app.diff.discard_lines"),
                        &check,
                        run(Partial::Discard),
                    ))
            }
            .separator();
        } else if let Some(take) = self.take()
            && let Some(lines) = self.selection(cx)
        {
            let content = content.clone();
            menu = menu
                .item(
                    PopupMenuItem::new(t!("app.handover.take_lines"))
                        .on_click(move |_, window, cx| take(lines.clone(), content.clone(), window, cx)),
                )
                .separator();
        }
        let text = if picked.is_empty() {
            range
                .as_ref()
                .map(|range| copy_lines(&content.file, range, false))
                .unwrap_or_default()
        } else {
            picked
        };
        let has_text = if text.is_empty() {
            has_lines.clone()
        } else {
            Ok(())
        };
        let numbered = range
            .as_ref()
            .map(|range| copy_lines(&content.file, range, true))
            .unwrap_or_default();
        let write = |text: String| {
            move |_: &mut Window, cx: &mut App| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            }
        };
        let menu = menu
            .item(own_item(t!("app.diff.copy"), &has_text, write(text)))
            .item(own_item(
                t!("app.diff.copy_numbered"),
                &has_lines,
                write(numbered),
            ));
        let Some(mut target) = self.file_target().filter(|_| !self.readonly) else {
            return menu;
        };
        if let Object::Files(files) = &mut target.object {
            // Line numbers of the index or of a commit do not hold for the file on disk
            let on_disk = matches!(files.source, FileSource::Unstaged | FileSource::Worktree);
            files.line = range
                .filter(|range| on_disk && range.side() == DiffSide::Modified)
                .and_then(|range| u32::try_from(range.start().min(range.end())).ok());
        }
        items(
            menu.separator(),
            &[
                &registry::BLAME_LINE,
                &registry::OPEN_FILE,
                &registry::REVEAL_FILE,
            ],
            &target,
            cx,
        )
    }

    /// Commands for the selected lines, shown only while there is a selection.
    fn render_selection_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let take = self.take();
        let staged = self.is_staged().filter(|_| self.allows_partial());
        if take.is_none() && staged.is_none() {
            return None;
        }
        let LineSelection::Lines(lines) = self.selection(cx)? else {
            return None;
        };
        let bar = h_flex()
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
            );
        if let Some(take) = take {
            let button = Button::new("take-lines")
                .small()
                .primary()
                .label(t!("app.handover.take_lines"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let (Some(lines), Some(content)) = (this.selection(cx), this.content.value.clone()) {
                        take(lines, content, window, cx);
                    }
                }));
            return Some(bar.child(button).into_any_element());
        }
        let staged = staged?;
        let primary = if staged { Partial::Unstage } else { Partial::Stage };
        Some(
            bar.child(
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

    fn render_text(&self, content: &Arc<PreparedDiff>, cx: &mut Context<Self>) -> AnyElement {
        let hovered = self.hovered.clone();
        let diff = Diff::new(&self.diff)
            .on_line_hover(move |line, _, _| *hovered.borrow_mut() = line.cloned())
            .header_visible(false)
            .soft_wrap(settings(cx).wrap_diff)
            .span_highlights(
                self.found
                    .clone()
                    .map(|(line, span)| DiffSpanHighlight::new(line, span)),
            );
        let take = self.take();
        let staged = self.is_staged().filter(|_| self.allows_partial());
        if staged.is_none() && take.is_none() {
            return diff.into_any_element();
        }
        let staged = staged.unwrap_or(false);
        if content.anchors.len() > MAX_MARKERS {
            return diff.into_any_element();
        }
        let owner = cx.entity().downgrade();
        let markers = content.anchors.iter().enumerate().map(|(ix, position)| {
            DiffGutterMarker::new(("hunk", ix), position.clone()).with_label(t!("app.diff.hunk_actions"))
        });
        let positions: Arc<[_]> = content.anchors.clone().into();
        let shown = content.clone();
        diff.gutter_markers(markers)
            .render_gutter_marker(move |marker, _, _| {
                let ix = positions
                    .iter()
                    .position(|position| position == marker.position())
                    .unwrap_or(0);
                let (owner, take, shown) = (owner.clone(), take.clone(), shown.clone());
                Button::new(("hunk-actions", ix))
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(Icon::new(if staged { IconName::Minus } else { IconName::Plus }))
                    .accessibility_label(marker.label().clone())
                    .tooltip(marker.label().clone())
                    .dropdown_menu(move |menu, _, _| {
                        if let Some(take) = take.clone() {
                            let shown = shown.clone();
                            return menu.item(PopupMenuItem::new(t!("app.handover.take_block")).on_click(
                                move |_, window, cx| {
                                    take(LineSelection::Hunks(vec![ix]), shown.clone(), window, cx);
                                },
                            ));
                        }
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
                                .item(item(t!("repo.stash.hunk"), Partial::Stash))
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
            if is_missing_object(error) {
                return super::content_pane::missing(cx);
            }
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
    Stash,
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
        let owner = cx.entity().downgrade();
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
            .child(
                // The bar appears with the selection a right click makes. The click has to stay inside this element,
                // or its menu would not show
                v_flex()
                    .id("diff-lines")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        if event.button == MouseButton::Right {
                            this.point_at(cx);
                        }
                    }))
                    .children(self.render_selection_bar(cx))
                    .child(div().flex_1().min_h_0().child(self.render_body(window, cx)))
                    .context_menu(move |menu, _, cx| match owner.upgrade() {
                        Some(view) => view.read(cx).line_menu(menu, &owner, cx),
                        None => menu,
                    }),
            )
    }
}
