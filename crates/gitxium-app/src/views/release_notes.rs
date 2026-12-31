//! What is new in a version: the commits between two tags, sorted into features, fixes and so on, ready to be copied.

use gitxium_core::{
    model::RefKind,
    recap::{
        release::{ReleaseNotes, short_name},
        text::{self, Format, Style},
    },
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::markdown;
use crate::{
    dialogs::git_output,
    format,
    state::{Load, RepoState},
    views::home::labels,
};

/// Tags offered in a menu, latest first. Older versions are compared by picking them in the sidebar.
const OFFERED: usize = 100;
const HEAD: &str = "HEAD";

struct NotesView {
    repo: Entity<RepoState>,
    /// Full names. The inner `None` means from the beginning, the outer one that the previous tag is looked for.
    from: Option<Option<String>>,
    to: String,
    notes: Load<ReleaseNotes>,
    /// What `notes` are about. While others are read, `to` names another version already.
    written_to: String,
    /// The report as Markdown, written again only when something changes.
    text: Option<SharedString>,
    ids: bool,
    authors: bool,
    merges: bool,
    cancel: Cancel,
}

impl Drop for NotesView {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// `from` and `to` are full names of refs or commits; the previous tag and HEAD without them.
pub fn open(
    repo: &Entity<RepoState>,
    from: Option<String>,
    to: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| {
        let mut view = NotesView {
            repo: repo.clone(),
            from: from.map(Some),
            to: to.unwrap_or_else(|| HEAD.into()),
            notes: Load::default(),
            written_to: String::new(),
            text: None,
            ids: false,
            authors: false,
            merges: false,
            cancel: Cancel::new(),
        };
        view.load(cx);
        view
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(44.).to_pixels(window.rem_size()))
            .title(t!("recap.release.title"))
            .child(view.clone())
    });
}

/// How a version is called: a tag or branch by its name, a commit by its short ID.
fn name_of(revision: &str) -> String {
    let is_id = revision.len() >= 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit());
    match revision {
        HEAD => t!("recap.release.head"),
        id if is_id => format::short_id(id).to_owned(),
        name => short_name(name).to_owned(),
    }
}

impl NotesView {
    fn load(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.cancel = Cancel::new();
        let generation = self.notes.begin();
        let repo = self.repo.read(cx).repo.clone();
        let (from, to, merges, cancel) = (
            self.from.clone(),
            self.to.clone(),
            self.merges,
            self.cancel.clone(),
        );
        let asked = to.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let from = match from {
                        Some(from) => from,
                        None => repo.previous_tag(&to)?.map(|tag| format!("refs/tags/{tag}")),
                    };
                    repo.release_notes(from.as_deref(), &to, merges, &cancel)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.notes.finish(generation, result) {
                    this.written_to = asked;
                    if this.notes.error.is_some() {
                        // The commits of another version under this name would mislead
                        this.notes.value = None;
                    }
                    this.write_again(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn write_again(&mut self, cx: &mut Context<Self>) {
        self.text = self.written(Format::Markdown).map(Into::into);
        cx.notify();
    }

    fn written(&self, format: Format) -> Option<String> {
        let style = Style {
            ids: self.ids,
            authors: self.authors,
            ..Style::new(format)
        };
        let mut notes = self.notes.value.clone()?;
        if self.written_to != HEAD {
            notes.to.name = name_of(&self.written_to);
        }
        Some(text::release(&notes, &labels(), style))
    }

    fn copy(&self, format: Format, window: &mut Window, cx: &mut App) {
        if let Some(text) = self.written(format) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            window.push_notification(Notification::success(t!("recap.copied")), cx);
        }
    }

    /// The menu of one end. `first` is what stands above the tags.
    fn render_end(
        &self,
        id: &'static str,
        label: String,
        shown: String,
        first: (String, fn(&mut Self)),
        pick: fn(&mut Self, String),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let refs = self.repo.read(cx).refs.value.clone();
        let owner = cx.entity().downgrade();
        let first_name = first.0;
        let choose_first = first.1;
        let button = Button::new(id)
            .small()
            .label(shown)
            .accessibility_label(label.clone())
            .dropdown_caret(true)
            .dropdown_menu(move |menu, window, _| {
                let mut tags: Vec<_> = refs.iter().flat_map(|refs| refs.of_kind(RefKind::Tag)).collect();
                tags.sort_by(|one, two| two.time.cmp(&one.time).then_with(|| two.name.cmp(&one.name)));
                let on = |edit: Box<dyn Fn(&mut Self)>, name: String| {
                    let owner = owner.clone();
                    PopupMenuItem::new(name).on_click(move |_, _, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            edit(this);
                            this.load(cx);
                        });
                    })
                };
                let menu = menu
                    .max_h(rems(20.).to_pixels(window.rem_size()))
                    .scrollable(true)
                    .item(on(Box::new(choose_first), first_name.clone()))
                    .separator();
                tags.into_iter().take(OFFERED).fold(menu, |menu, tag| {
                    let full = tag.full_name.clone();
                    menu.item(on(
                        Box::new(move |this| pick(this, full.clone())),
                        tag.name.clone(),
                    ))
                })
            });
        h_flex()
            .gap_1p5()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(button)
            .into_any_element()
    }

    fn render_ends(&self, cx: &mut Context<Self>) -> AnyElement {
        let from = match (&self.from, &self.notes.value) {
            (Some(Some(from)), _) => name_of(from),
            (Some(None), _) => t!("recap.release.beginning"),
            (None, Some(notes)) => match &notes.from {
                Some(from) => from.name.clone(),
                None => t!("recap.release.beginning"),
            },
            (None, None) => "…".into(),
        };
        h_flex()
            .flex_wrap()
            .gap_4()
            .child(self.render_end(
                "notes-from",
                t!("recap.release.from"),
                from,
                (t!("recap.release.beginning"), |this| this.from = Some(None)),
                |this, tag| this.from = Some(Some(tag)),
                cx,
            ))
            .child(self.render_end(
                "notes-to",
                t!("recap.release.to"),
                name_of(&self.to),
                (t!("recap.release.head"), |this| {
                    this.to = HEAD.into();
                    this.from = None;
                }),
                |this, tag| {
                    this.to = tag;
                    // Another version has another one before it
                    this.from = None;
                },
                cx,
            ))
            .when(self.notes.is_loading(), |this| this.child(Spinner::new().small()))
            .into_any_element()
    }

    fn render_note(&self, notes: &ReleaseNotes) -> String {
        let mut parts = vec![t!("recap.release.count", count = notes.commits.len())];
        if notes.already_there > 0 {
            parts.push(t!("recap.release.already", count = notes.already_there));
        }
        if notes.truncated {
            parts.push(t!("recap.release.truncated"));
        }
        parts.join(" · ")
    }
}

impl Render for NotesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match (&self.text, &self.notes.error) {
            (Some(text), _) => div()
                .id("notes-text")
                .test_support()
                .aria_label(text.clone())
                .p_3()
                .child(markdown::formatted("notes-markdown", text))
                .into_any_element(),
            (None, Some(error)) => v_flex()
                .gap_2()
                .text_sm()
                .child(format::error_title(error))
                .child(git_output(format::error_details(error).into(), cx))
                .into_any_element(),
            (None, None) => div().into_any_element(),
        };
        let note = self.notes.value.as_ref().map(|notes| self.render_note(notes));
        let is_loading = self.notes.is_loading();
        let nothing = self
            .notes
            .value
            .as_ref()
            .is_none_or(|notes| notes.commits.is_empty());
        let ends = self.render_ends(cx);
        v_flex()
            .gap_3()
            .child(ends)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_4()
                    .text_sm()
                    .child(
                        Checkbox::new("notes-ids")
                            .label(t!("recap.release.ids"))
                            .checked(self.ids)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.ids = *on;
                                this.write_again(cx);
                            })),
                    )
                    .child(
                        Checkbox::new("notes-authors")
                            .label(t!("recap.release.authors"))
                            .checked(self.authors)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.authors = *on;
                                this.write_again(cx);
                            })),
                    )
                    .child(
                        Checkbox::new("notes-merges")
                            .label(t!("recap.with_merges"))
                            .checked(self.merges)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.merges = *on;
                                this.load(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .h(rems(24.))
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_y_scrollbar()
                    .child(body),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .children(note),
                    )
                    .child(
                        Button::new("notes-copy-text")
                            .label(t!("recap.copy_text"))
                            .disabled(nothing || is_loading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.copy(Format::Plain, window, cx);
                            })),
                    )
                    .child(
                        Button::new("notes-copy-markdown")
                            .primary()
                            .label(t!("recap.copy_markdown"))
                            .disabled(nothing || is_loading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.copy(Format::Markdown, window, cx);
                            })),
                    ),
            )
    }
}
