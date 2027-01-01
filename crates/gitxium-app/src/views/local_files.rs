//! Files whose changes are kept on this computer only, with what is different in each; changes nobody can see; and the
//! quiet lines below the list of changes that lead to both.

use std::sync::Arc;

use gitxium_core::{
    local_files::{LocalFile, LocalState},
    model::DiffOptions,
    phantom::PhantomKind,
    view::FileView,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        diff::{Diff, DiffState},
        h_flex, v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{common, halves};
use crate::{
    actions::{LIST_CONTEXT, SelectNext, SelectPrevious},
    commands,
    icons::IconName,
    scrolling::Scrolls as _,
    settings::settings,
    state::{Load, RepoState, patch::PreparedDiff},
};

/// Longer diffs are cut; the file itself can be opened from the list.
const MAX_LINES: usize = 20_000;
const ROW_HEIGHT: f32 = 1.87;

/// How often a file was read.
#[cfg(test)]
#[derive(Default)]
pub struct Reads(pub usize);

#[cfg(test)]
impl gpui_kit::Global for Reads {}

struct LocalFilesView {
    repo: Entity<RepoState>,
    files: Arc<Vec<LocalFile>>,
    current: Option<String>,
    diff: Entity<DiffState>,
    content: Load<Arc<PreparedDiff>>,
    /// The status the shown file was read for.
    revision: u64,
    focus: FocusHandle,
}

pub fn open(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    let view = cx.new(|cx| {
        cx.observe(&repo, |this: &mut LocalFilesView, _, cx| this.follow(cx))
            .detach();
        let mut view = LocalFilesView {
            files: Arc::default(),
            repo,
            current: None,
            diff: cx.new(|cx| DiffState::new([], cx)),
            content: Load::default(),
            revision: 0,
            focus: cx.focus_handle().tab_stop(true),
        };
        view.follow(cx);
        view
    });
    let focus = view.read(cx).focus.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(60.).to_pixels(window.rem_size()))
            .title(t!("local.title"))
            .child(view.clone())
    });
    window.defer(cx, move |window, cx| focus.focus(window, cx));
}

fn state_name(state: LocalState) -> String {
    match state {
        LocalState::Kept => t!("local.state.kept"),
        LocalState::Deleted => t!("local.state.deleted"),
        LocalState::Overlaps => t!("local.state.overlaps"),
        LocalState::WaitingForConflict | LocalState::WaitingForFile | LocalState::WaitingForChanges => {
            t!("local.state.waiting")
        }
    }
}

/// What there is to know or to do, for states that are not self-explanatory.
fn state_hint(state: LocalState) -> Option<String> {
    Some(match state {
        LocalState::Kept | LocalState::Deleted => return None,
        LocalState::Overlaps => t!("local.hint.overlaps"),
        LocalState::WaitingForConflict => t!("local.hint.conflict"),
        LocalState::WaitingForFile => t!("local.hint.no_file"),
        LocalState::WaitingForChanges => t!("local.hint.changes"),
    })
}

impl LocalFilesView {
    fn follow(&mut self, cx: &mut Context<Self>) {
        let files = self.repo.read(cx).local_files.value.clone().unwrap_or_default();
        // Any change on disk leads here as well, so the shown file is read again
        let status = self.repo.read(cx).status_revision;
        let known = |path: &String| files.iter().any(|file| file.path == *path);
        let current = self
            .current
            .clone()
            .filter(known)
            .or_else(|| files.first().map(|file| file.path.clone()));
        let is_new = files != self.files || self.revision != status;
        self.files = files;
        self.revision = status;
        if self.current != current {
            self.show(current, cx);
        } else if is_new {
            self.load(cx);
        }
        cx.notify();
    }

    fn select(&mut self, path: String, cx: &mut Context<Self>) {
        self.show(Some(path), cx);
    }

    /// Goes to another file. What is known of the one before is dropped, with what is still being read about it.
    fn show(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.current != path {
            self.current = path;
            self.content.clear();
            self.diff.update(cx, |diff, cx| diff.set_files([], cx));
            self.load(cx);
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let at = self
            .files
            .iter()
            .position(|file| Some(&file.path) == self.current.as_ref());
        let next = match (at, forward) {
            (Some(at), true) => at + 1,
            (Some(at), false) => at.saturating_sub(1),
            (None, _) => 0,
        };
        if let Some(file) = self.files.get(next) {
            self.select(file.path.clone(), cx);
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.current.clone() else {
            return;
        };
        // Once at a time; whatever changes meanwhile is read afterwards
        let Some(generation) = self.content.begin_or_queue() else {
            return;
        };
        #[cfg(test)]
        {
            cx.default_global::<Reads>().0 += 1;
        }
        let core = self.repo.read(cx).repo.clone();
        let work = cx.background_spawn(async move {
            let options = DiffOptions {
                max_lines: MAX_LINES,
                ..DiffOptions::default()
            };
            PreparedDiff::new(FileView::plain(core.local_diff(&path, options)?))
        });
        cx.spawn(async move |this, cx| {
            let content = work.await;
            let _ = this.update(cx, |this, cx| {
                let view = content.as_ref().ok().and_then(|content| content.view.clone());
                // Another file may have been chosen meanwhile
                if !this.content.finish(generation, content) {
                    return;
                }
                this.diff.update(cx, |diff, cx| diff.set_files(view, cx));
                if this.content.take_again() {
                    this.load(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_row(&self, file: &LocalFile, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.current.as_ref() == Some(&file.path);
        let theme = cx.theme();
        let color = if file.state == LocalState::Kept || file.state == LocalState::Deleted {
            theme.muted_foreground
        } else {
            theme.warning
        };
        let (hover, active) = (theme.list_hover, common::selection(cx));
        let path = file.path.clone();
        h_flex()
            .id(SharedString::from(format!("local:{path}")))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(format!("{path}, {}", state_name(file.state)))
            .aria_selected(selected)
            .h(rems(ROW_HEIGHT))
            .px_2()
            .gap_2()
            .rounded(theme.radius)
            .when(selected, |this| this.bg(active))
            .when(!selected, |this| this.hover(|this| this.bg(hover)))
            .child(common::path_label(&file.path, cx))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(color)
                    .child(state_name(file.state)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.select(path.clone(), cx);
            }))
            .into_any_element()
    }

    /// What can be done with the selected file.
    fn render_actions(&self, file: &LocalFile, cx: &App) -> AnyElement {
        let busy = !self.repo.read(cx).running.is_empty();
        let button = |id: &'static str, label: String, run: fn(&Entity<RepoState>, String, &mut App)| {
            let (repo, path) = (self.repo.clone(), file.path.clone());
            Button::new(id)
                .small()
                .label(label)
                .disabled(busy)
                .on_click(move |_, _, cx| run(&repo, path.clone(), cx))
        };
        h_flex()
            .gap_2()
            .items_start()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(cx.theme().muted_foreground)
                    .children(state_hint(file.state)),
            )
            .map(|this| match file.state {
                LocalState::Kept | LocalState::Deleted => this,
                LocalState::Overlaps => {
                    this.child(button("local-confirm", t!("local.confirm"), |repo, path, cx| {
                        commands::keep_local(repo, vec![path], cx);
                    }))
                }
                LocalState::WaitingForConflict => this,
                LocalState::WaitingForFile | LocalState::WaitingForChanges => this.child(button(
                    "local-put-back",
                    t!("local.put_back"),
                    commands::put_back_local,
                )),
            })
            .when(!file.state.is_waiting(), |this| {
                this.child(button("local-track", t!("local.track"), commands::track_again))
            })
            .into_any_element()
    }

    fn render_diff(&self, cx: &App) -> AnyElement {
        match (&self.content.error, &self.content.value) {
            (None, None) => common::loading_rows(cx),
            (Some(error), _) if error.code == gitxium_core::ErrorCode::NotFound => {
                common::empty(IconName::Check, t!("local.same_title"), t!("local.same_hint"), cx)
            }
            (Some(error), _) => common::empty(
                IconName::TriangleAlert,
                crate::format::error_title(error),
                error.message.clone(),
                cx,
            ),
            (None, Some(content)) if content.view.is_none() => {
                common::empty(IconName::File, t!("app.diff.no_text_title"), "", cx)
            }
            (None, Some(_)) => {
                let diff = Diff::new(&self.diff)
                    .header_visible(false)
                    .soft_wrap(settings(cx).wrap_diff);
                halves::diff(diff, &self.diff, cx)
            }
        }
    }
}

impl Render for LocalFilesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let files = self.files.clone();
        let current = files
            .iter()
            .find(|file| Some(&file.path) == self.current.as_ref());
        let muted = cx.theme().muted_foreground;
        let rows: Vec<_> = files.iter().map(|file| self.render_row(file, cx)).collect();
        v_flex()
            .id("local-files")
            .test_support()
            .gap_3()
            .text_sm()
            .child(div().text_color(muted).child(t!("local.note")))
            .when(files.is_empty(), |this| {
                this.child(div().py_4().child(t!("local.none")))
            })
            .when_some(current, |this, file| {
                this.child(
                    div()
                        .id("local-list")
                        .test_support()
                        .track_focus(&self.focus)
                        .key_context(LIST_CONTEXT)
                        .role(gpui_kit::Role::List)
                        .aria_label(t!("local.title"))
                        .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
                        .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
                        // As tall as its rows, up to six of them
                        .h(rems(files.len().min(6) as f32 * ROW_HEIGHT))
                        .scrolls_y()
                        .children(rows),
                )
                .child(self.render_actions(file, cx))
                .child(
                    div()
                        .h(rems(18.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .rounded(cx.theme().radius)
                        .overflow_hidden()
                        .child(self.render_diff(cx)),
                )
            })
            .child(close_row())
    }
}

fn close_row() -> impl IntoElement {
    h_flex().justify_end().child(
        Button::new("local-close")
            .label(t!("app.common.close"))
            .on_click(|_, window, cx| window.close_dialog(cx)),
    )
}

// ---- Changes nobody can see ----

struct PhantomsView {
    repo: Entity<RepoState>,
}

pub fn open_phantoms(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    let view = cx.new(|cx| {
        cx.observe(&repo, |_, _, cx| cx.notify()).detach();
        PhantomsView { repo }
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(38.).to_pixels(window.rem_size()))
            .title(t!("local.phantom.title"))
            .child(view.clone())
    });
}

/// A short label for a file in the list of changes.
pub fn phantom_label(kind: PhantomKind) -> String {
    match kind {
        PhantomKind::LineEndings => t!("local.phantom.line_endings"),
        PhantomKind::Conversion => t!("local.phantom.conversion"),
        PhantomKind::Mode => t!("local.phantom.mode"),
    }
}

/// Marks a file whose change nobody can see.
pub fn phantom_mark(repo: &RepoState, path: &str, cx: &App) -> Option<AnyElement> {
    let label = phantom_label(repo.phantom(path)?);
    Some(
        div()
            .flex_none()
            .px_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().muted)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(label)
            .into_any_element(),
    )
}

impl Render for PhantomsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.repo.read(cx);
        let busy = !state.running.is_empty();
        let phantoms = state.phantoms.value.clone().unwrap_or_default();
        let muted = cx.theme().muted_foreground;
        let sections = [
            PhantomKind::LineEndings,
            PhantomKind::Mode,
            PhantomKind::Conversion,
        ]
        .into_iter()
        .map(|kind| (kind, phantoms.of(kind)))
        .filter(|(_, files)| !files.is_empty())
        .map(|(kind, files)| {
            let (cause, count) = (
                match kind {
                    PhantomKind::LineEndings => t!("local.phantom.line_endings_cause"),
                    PhantomKind::Mode => t!("local.phantom.mode_cause"),
                    PhantomKind::Conversion => t!("local.phantom.conversion_cause"),
                },
                files.len(),
            );
            let repo = self.repo.clone();
            let names = crate::impact::listed(files.iter().cloned(), count);
            let fix = match kind {
                PhantomKind::LineEndings => Some(
                    Button::new("restore-line-endings")
                        .label(t!("local.phantom.restore", count = count))
                        .on_click(move |_, _, cx| {
                            commands::restore_line_endings(&repo, files.clone(), cx);
                        }),
                ),
                PhantomKind::Mode => Some(
                    Button::new("ignore-file-mode")
                        .label(t!("local.phantom.ignore_mode"))
                        .on_click(move |_, _, cx| commands::ignore_file_mode(&repo, cx)),
                ),
                PhantomKind::Conversion => None,
            };
            v_flex()
                .gap_2()
                .child(
                    div()
                        .font_medium()
                        .child(format!("{} ({count})", phantom_label(kind))),
                )
                .child(div().text_color(muted).child(cause))
                .children(names.into_iter().map(|name| div().truncate().child(name)))
                .children(fix.map(|fix| h_flex().child(fix.small().disabled(busy))))
        })
        .collect::<Vec<_>>();
        v_flex()
            .id("phantoms")
            .test_support()
            .gap_4()
            .text_sm()
            .when(sections.is_empty(), |this| {
                this.child(div().child(t!("local.phantom.none")))
            })
            .children(sections)
            .when(phantoms.limited, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(t!("local.phantom.limited")),
                )
            })
            .child(close_row())
    }
}

// ---- Below the list of changes ----

/// One quiet line for each, only while there is something to say.
pub fn bars(repo: &Entity<RepoState>, cx: &App) -> Vec<AnyElement> {
    let state = repo.read(cx);
    let mut bars = vec![];
    let unseen = state
        .phantoms
        .value
        .as_ref()
        .map_or(0, |phantoms| phantoms.files.len());
    if unseen > 0 {
        let shown = repo.clone();
        bars.push(bar(
            "phantom-bar",
            IconName::Info,
            t!("local.phantom.bar", count = unseen),
            t!("local.phantom.fix"),
            false,
            move |window, cx| commands::show_phantoms(&shown, window, cx),
            cx,
        ));
    }
    let files = state.local_files();
    if !files.is_empty() {
        let open = commands::local_files_to_look_at(files);
        let shown = repo.clone();
        bars.push(bar(
            "local-bar",
            IconName::EyeOff,
            if open > 0 {
                t!("local.bar.look", count = open)
            } else {
                t!("local.bar.kept", count = files.len())
            },
            t!("local.show"),
            open > 0,
            move |window, cx| commands::show_local_files(&shown, window, cx),
            cx,
        ));
    }
    bars
}

fn bar(
    id: &'static str,
    icon: IconName,
    text: String,
    action: String,
    warns: bool,
    run: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let color = if warns {
        theme.warning
    } else {
        theme.muted_foreground
    };
    h_flex()
        .flex_none()
        .px_3()
        .py_1()
        .gap_2()
        .border_t_1()
        .border_color(theme.border)
        .text_xs()
        .text_color(color)
        .child(Icon::new(icon).size_3p5().flex_none())
        .child(div().flex_1().min_w_0().truncate().child(text))
        .child(
            Button::new(id)
                .xsmall()
                .ghost()
                .label(action)
                .on_click(move |_, window, cx| run(window, cx)),
        )
        .into_any_element()
}
