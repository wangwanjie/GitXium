//! What the snapshots for undo take up.

use gitxium_core::{runner::Cancel, storage::SnapshotStorage};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, button::Button, h_flex,
        scroll::ScrollableElement as _, v_flex,
    },
    div, rems,
};

use super::{load, pending};
use crate::{
    actions::{perform, registry},
    commands, format,
    state::{Load, RepoState},
};

pub struct StorageView {
    repo: Entity<RepoState>,
    storage: Load<SnapshotStorage>,
}

impl StorageView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        // The button waits for running operations
        cx.observe(&repo, |_, _, cx| cx.notify()).detach();
        Self {
            repo,
            storage: Load::default(),
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let repo = self.repo.read(cx).repo.clone();
        load(
            self,
            |this| &mut this.storage,
            repo,
            |repo| repo.snapshot_storage(&Cancel::new()),
            |_, _| {},
            cx,
        );
    }
}

fn line(label: String, value: String, note: Option<String>, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .items_start()
        .gap_3()
        .text_sm()
        .child(div().w(rems(12.)).flex_none().text_color(muted).child(label))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().font_medium().child(value))
                .children(note.map(|note| div().text_xs().text_color(muted).child(note))),
        )
        .into_any_element()
}

impl Render for StorageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(storage) = self.storage.value.clone() else {
            let view = cx.entity();
            return pending(
                "storage-error",
                &self.storage,
                move |_, cx| view.update(cx, |this, cx| this.reload(cx)),
                window,
                cx,
            );
        };
        let size = storage
            .size
            .map_or_else(|| t!("app.storage.size_unknown"), format::bytes);
        let lines = [
            line(
                t!("app.storage.operations"),
                storage.operations.to_string(),
                Some(t!(
                    "app.storage.policy",
                    limit = storage.limit,
                    kept = storage.kept_when_full
                )),
                cx,
            ),
            line(
                t!("app.storage.checkpoints"),
                storage.checkpoints.to_string(),
                Some(t!("app.storage.checkpoints_note")),
                cx,
            ),
            line(
                t!("app.storage.oldest"),
                storage.oldest.map_or_else(|| "–".to_owned(), format::date_time),
                None,
                cx,
            ),
            line(
                t!("app.storage.size"),
                size,
                Some(t!("app.storage.size_note")),
                cx,
            ),
            line(
                t!("app.storage.removed_worktrees"),
                format!(
                    "{} · {}",
                    storage.removed_worktrees,
                    format::bytes(storage.removed_worktrees_size)
                ),
                Some(t!(
                    "app.storage.removed_worktrees_note",
                    count = storage.removed_worktrees_limit
                )),
                cx,
            ),
        ];
        let (repo, operations) = (self.repo.clone(), storage.operations);
        let busy = !self.repo.read(cx).running.is_empty();
        v_flex()
            .id("snapshot-storage")
            .test_support()
            .size_full()
            .child(
                v_flex().size_full().overflow_y_scrollbar().child(
                    v_flex()
                        .p_4()
                        .gap_4()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("app.storage.intro")),
                        )
                        .children(lines)
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("maintenance")
                                        .small()
                                        .label(t!("repo.maintenance.title"))
                                        .disabled(busy)
                                        .on_click(|_, window, cx| {
                                            perform(&registry::MAINTENANCE, None, window, cx);
                                        }),
                                )
                                .child(
                                    Button::new("clean-snapshots")
                                        .small()
                                        .label(t!("app.storage.clean_prompt"))
                                        .disabled(busy || operations == 0)
                                        .on_click(move |_, window, cx| {
                                            commands::clean_snapshots(&repo, operations, window, cx);
                                        }),
                                ),
                        ),
                ),
            )
            .into_any_element()
    }
}
