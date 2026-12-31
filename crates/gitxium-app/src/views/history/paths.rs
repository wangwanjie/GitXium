//! The field for the path the history is about. It shows and changes the path among the conditions of the search, and
//! offers paths that exist while one is typed.

use std::{collections::BTreeSet, sync::Arc};

use gitxium_core::{Repository, runner::Cancel};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, anchored,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    deferred, div,
    prelude::FluentBuilder as _,
    px, rems,
};

use super::HistoryView;
use crate::icons::IconName;

/// How many paths are offered at once.
const OFFERED: usize = 8;

pub(super) struct Paths {
    pub input: Entity<InputState>,
    /// The condition the field was last brought in line with.
    synced: String,
    /// Files and folders, the latter with a slash at the end, in order.
    known: Arc<Vec<String>>,
    offered: Vec<String>,
    /// The offered one the keyboard is on.
    at: Option<usize>,
    generation: u64,
    is_focused: bool,
}

/// Files with all the folders they are in.
fn with_folders(files: Vec<String>) -> Vec<String> {
    let mut folders = BTreeSet::new();
    for file in &files {
        for (slash, _) in file.match_indices('/') {
            if !folders.contains(&file[..=slash]) {
                folders.insert(file[..=slash].to_owned());
            }
        }
    }
    let mut all: Vec<String> = folders.into_iter().chain(files).collect();
    all.sort_unstable();
    all
}

/// What `text` may become: first what comes next where it ends, folders before files, then whatever contains it.
fn complete(known: &[String], text: &str) -> Vec<String> {
    let text = text.to_lowercase();
    if text.is_empty() {
        return Vec::new();
    }
    let (mut next, mut others): (Vec<&String>, Vec<&String>) = (Vec::new(), Vec::new());
    for path in known {
        let lower = path.to_lowercase();
        match lower.strip_prefix(&text) {
            Some("") => {}
            Some(rest) if !rest.trim_end_matches('/').contains('/') => next.push(path),
            _ if lower.contains(&text) => others.push(path),
            _ => {}
        }
    }
    next.sort_by_key(|path| !path.ends_with('/'));
    others.sort_by_key(|path| path.len());
    next.into_iter().chain(others).take(OFFERED).cloned().collect()
}

fn read(repo: &Repository) -> Vec<String> {
    let cancel = Cancel::new();
    let files = if repo.is_bare() {
        let tree = repo.list_tree("HEAD", &cancel);
        tree.map(|tree| tree.files.into_iter().map(|file| file.path).collect())
    } else {
        repo.worktree_files(&cancel)
    };
    // Without them the path can still be typed
    with_folders(files.unwrap_or_default())
}

impl Paths {
    pub fn new(window: &mut Window, cx: &mut Context<HistoryView>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("history_bar.path.hint")));
        cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Focus => {
                    this.paths.is_focused = true;
                    this.read_paths(cx);
                }
                InputEvent::Blur => {
                    this.paths.is_focused = false;
                    this.paths.close();
                    cx.notify();
                }
                InputEvent::Change => this.path_typed(window, cx),
                InputEvent::PressEnter { .. } => {
                    let paths = &this.paths;
                    let chosen = paths.at.and_then(|ix| paths.offered.get(ix)).cloned();
                    let text = chosen.unwrap_or_else(|| paths.input.read(cx).value().to_string());
                    this.set_path(&text, window, cx);
                }
            },
        )
        .detach();
        Self {
            input,
            synced: String::new(),
            known: Arc::default(),
            offered: Vec::new(),
            at: None,
            generation: 0,
            is_focused: false,
        }
    }

    fn close(&mut self) {
        self.generation += 1;
        self.offered.clear();
        self.at = None;
    }
}

impl HistoryView {
    /// The path in the conditions, wherever it was set.
    fn path_condition(&self) -> String {
        let form = self.search.form.path.trim();
        if form.is_empty() {
            self.search.typed_paths().join("; ")
        } else {
            form.to_owned()
        }
    }

    /// Lets the field follow the conditions. What is being typed stays until they change.
    pub(super) fn sync_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let condition = self.path_condition();
        if condition == self.paths.synced {
            return;
        }
        self.paths.synced.clone_from(&condition);
        self.paths.close();
        self.paths
            .input
            .update(cx, |input, cx| input.set_value(condition, window, cx));
    }

    pub(super) fn set_path(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let own = |path: &str| {
            let path = path.trim();
            let path = path.strip_prefix("./").unwrap_or(path);
            path.trim_start_matches('/').to_owned()
        };
        let parts: Vec<String> = text.split([';', '；']).map(own).collect();
        let parts: Vec<String> = parts.into_iter().filter(|path| !path.is_empty()).collect();
        self.search.form.path = parts.join("; ");
        self.drop_typed(&["path", "file"], window, cx);
        self.paths.close();
        self.run_search(true, cx);
        // Also where only the way it was written has changed
        let path = self.search.form.path.clone();
        self.paths.synced.clone_from(&path);
        self.paths
            .input
            .update(cx, |input, cx| input.set_value(path, window, cx));
    }

    fn path_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.paths.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            self.paths.close();
            if !self.path_condition().is_empty() {
                // An empty field that still filters would be a riddle
                self.set_path("", window, cx);
            }
            cx.notify();
        } else if self.paths.is_focused && text != self.paths.synced {
            self.offer_paths(cx);
        }
    }

    fn read_paths(&mut self, cx: &mut Context<Self>) {
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let known = cx.background_spawn(async move { read(&repo) }).await;
            let _ = this.update(cx, |this, cx| {
                this.paths.known = Arc::new(known);
                let text = this.paths.input.read(cx).value().to_string();
                if this.paths.is_focused && text != this.paths.synced {
                    this.offer_paths(cx);
                }
            });
        })
        .detach();
    }

    fn offer_paths(&mut self, cx: &mut Context<Self>) {
        self.paths.generation += 1;
        let generation = self.paths.generation;
        let (known, text) = (
            self.paths.known.clone(),
            self.paths.input.read(cx).value().to_string(),
        );
        cx.spawn(async move |this, cx| {
            let offered = cx
                .background_spawn(async move { complete(&known, text.trim_start()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.paths.generation == generation {
                    this.paths.offered = offered;
                    this.paths.at = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn step_path(&mut self, forward: bool, cx: &mut Context<Self>) {
        let last = self.paths.offered.len() - 1;
        self.paths.at = match self.paths.at {
            Some(ix) if forward => Some((ix + 1).min(last)),
            Some(0) => None,
            Some(ix) => Some(ix - 1),
            None => forward.then_some(0),
        };
        cx.notify();
    }

    pub(super) fn render_path(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let is_set = !self.path_condition().is_empty();
        div()
            .relative()
            .flex_none()
            .w(rems(width))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let key = &event.keystroke;
                if this.paths.offered.is_empty() || key.modifiers.modified() {
                    return;
                }
                match key.key.as_str() {
                    "down" => this.step_path(true, cx),
                    "up" => this.step_path(false, cx),
                    "escape" => {
                        this.paths.close();
                        cx.notify();
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                Input::new(&self.paths.input)
                    .id("history-path")
                    .small()
                    .cleanable(true)
                    .aria_label(t!("history_bar.path.label"))
                    .prefix(Icon::new(IconName::Folder).small().text_color(if is_set {
                        cx.theme().primary
                    } else {
                        cx.theme().muted_foreground
                    })),
            )
            .when(!self.paths.offered.is_empty(), |this| {
                this.child(self.render_offered(cx))
            })
            .into_any_element()
    }

    fn render_offered(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let rows = self.paths.offered.iter().enumerate().map(|(ix, path)| {
            let chosen = path.clone();
            let icon = if path.ends_with('/') {
                IconName::Folder
            } else {
                IconName::File
            };
            gpui_kit::component::h_flex()
                .id(SharedString::from(format!("path:{path}")))
                .test_support()
                .aria_label(path.clone())
                .aria_selected(self.paths.at == Some(ix))
                .px_2()
                .py_1()
                .gap_2()
                .rounded(theme.radius)
                .text_sm()
                .cursor_pointer()
                .when(self.paths.at == Some(ix), |this| this.bg(theme.accent))
                .hover(|this| this.bg(theme.accent))
                .child(Icon::new(icon).xsmall().text_color(theme.muted_foreground))
                .child(div().min_w_0().truncate().child(path.clone()))
                // Before the field loses the keyboard, which closes the list
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        this.set_path(&chosen, window, cx);
                    }),
                )
        });
        let rows: Vec<_> = rows.collect();
        div()
            .absolute()
            .top_full()
            .left_0()
            .child(deferred(
                anchored().snap_to_window_with_margin(px(8.)).child(
                    v_flex()
                        .id("path-offers")
                        .occlude()
                        .mt_1()
                        .p_1()
                        .w(rems(24.))
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .text_color(theme.popover_foreground)
                        .shadow_md()
                        .children(rows),
                ),
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> Vec<String> {
        let files = [
            "README.md",
            "src/graph/lane.rs",
            "src/graph.rs",
            "src/main.rs",
            "docs/src.md",
        ];
        with_folders(files.map(str::to_owned).into())
    }

    #[test]
    fn folders_are_known_from_their_files() {
        let folders: Vec<String> = known().into_iter().filter(|path| path.ends_with('/')).collect();
        assert_eq!(folders, ["docs/", "src/", "src/graph/"]);
    }

    #[test]
    fn what_comes_next_is_offered_before_what_only_contains_it() {
        let offered = |text: &str| complete(&known(), text);
        assert_eq!(offered("sr")[0], "src/");
        assert_eq!(
            offered("src/"),
            ["src/graph/", "src/graph.rs", "src/main.rs", "src/graph/lane.rs"]
        );
        assert_eq!(offered("SRC/gr")[..2], ["src/graph/", "src/graph.rs"]);
        assert_eq!(offered("lane"), ["src/graph/lane.rs"]);
        assert!(offered("").is_empty() && offered("nothing").is_empty());
        // What is there already need not be offered
        assert!(offered("README.md").is_empty());
    }
}
