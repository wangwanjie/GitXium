//! What is above the diff: the file, going from change to change, how the diff is shown, and what has to be known.

use gitxium_core::encoding::ENCODINGS;
use gpui_kit::component::Disableable as _;

use gpui_kit::StatefulInteractiveElement as _;

use super::*;
use crate::actions::{item, perform, registry::Command};

const WHITESPACE: [(Whitespace, &str); 4] = [
    (Whitespace::Exact, "diff.whitespace.exact"),
    (Whitespace::AtLineEnd, "diff.whitespace.line_end"),
    (Whitespace::Amount, "diff.whitespace.amount"),
    (Whitespace::All, "diff.whitespace.all"),
];

const EMPHASIS: [(Emphasis, &str); 3] = [
    (Emphasis::Line, "diff.emphasis.line"),
    (Emphasis::Word, "diff.emphasis.word"),
    (Emphasis::Character, "diff.emphasis.character"),
];

fn label(key: &str) -> String {
    gitxium_i18n::translate(key, &[])
}

impl DiffPane {
    /// Why the unchanged lines cannot be shown.
    fn unfold_check(&self) -> Result<(), String> {
        match &self.content.value {
            Some(content) if content.read.whole.is_some() || content.read.rest == Rest::Unread => Ok(()),
            Some(content) if content.read.rest == Rest::TooLarge => Err(t!("diff.unfold_too_large")),
            Some(_) => Err(t!("diff.unfold_nothing")),
            None => Err(t!("app.reason.loading")),
        }
    }

    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let path = match (&self.target, &self.pair) {
            (Some(target), _) => target.path.clone(),
            (None, Some(pair)) => pair.name.clone(),
            (None, None) => return div().into_any_element(),
        };
        let content = self.content.value.as_ref();
        let change = content.map(|content| content.file().change.clone());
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
            .child(common::path_label(&path, cx))
            .when_some(change.as_ref(), |this, change| {
                this.child(common::line_counts(change, cx))
            })
            .map(|this| {
                if self.edited(cx).is_some() {
                    this.child(self.render_edit_buttons(cx))
                } else {
                    this.child(self.render_buttons(cx))
                }
            })
            .into_any_element()
    }

    /// Which change was gone to, out of how many.
    fn render_place(&self, cx: &App) -> Option<AnyElement> {
        let count = self.content.value.as_ref()?.changes.len();
        let text: SharedString = match self.at_change {
            Some(at) => format!("{}/{count}", at + 1),
            None => count.to_string(),
        }
        .into();
        (count > 0).then(|| {
            div()
                .id("diff-place")
                .test_support()
                .aria_label(text.clone())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(text)
                .into_any_element()
        })
    }

    fn render_buttons(&self, cx: &mut Context<Self>) -> AnyElement {
        let split = settings(cx).split_diff;
        let unread = self.has_unread();
        let unfolded = self.is_unfolded(cx) && !unread;
        let unfold = self.unfold_check();
        let has_text = self.has_text();
        let step = |id: &'static str, icon: IconName, label: String, forward: bool| {
            common::icon_button(id, icon, label)
                .on_click(cx.listener(move |this, _, _, cx| this.step_change(forward, cx)))
        };
        let (previous, next) = (
            step("diff-previous", IconName::ArrowUp, t!("app.diff.previous"), false),
            step("diff-next", IconName::ArrowDown, t!("app.diff.next"), true),
        );
        h_flex()
            .flex_none()
            .gap_1()
            .children(self.render_encoding(cx))
            .child(previous)
            .children(self.render_place(cx))
            .child(next)
            .when(has_text, |this| {
                this.child(
                    common::icon_button(
                        "diff-unfold",
                        if unfolded {
                            IconName::FoldVertical
                        } else {
                            IconName::UnfoldVertical
                        },
                        match &unfold {
                            Err(reason) => {
                                t!("app.menu.unavailable", name = t!("diff.unfold"), reason = reason)
                            }
                            Ok(()) if unfolded => t!("diff.fold"),
                            Ok(()) => t!("diff.unfold"),
                        },
                    )
                    .disabled(unfold.is_err())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_unfolded(!unfolded, cx);
                        if unread {
                            this.read_rest(cx);
                        }
                    })),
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
            })
            .children(self.render_edit_button(cx))
            .when(self.can_fill, |this| {
                this.child(
                    common::icon_button(
                        "diff-full",
                        if self.full {
                            IconName::Minimize2
                        } else {
                            IconName::Maximize2
                        },
                        if self.full {
                            t!("diff.leave_full")
                        } else {
                            registry::FULL_DIFF.label()
                        },
                    )
                    .on_click(|_, window, cx| perform(&registry::FULL_DIFF, None, window, cx)),
                )
            })
            .children(
                self.repo
                    .as_ref()
                    .and_then(|repo| crate::views::annotations::button(repo, cx)),
            )
            .child(self.render_more(cx))
            .into_any_element()
    }

    /// Only shown for text that is not plain UTF-8, where it matters.
    fn render_encoding(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let content = self.content.value.as_ref()?;
        let name = content.read.encoding?;
        let (owner, chosen) = (cx.entity().downgrade(), self.chosen_encoding(cx));
        let text = if content.read.guessed {
            t!("diff.encoding.guessed", name = name)
        } else {
            t!("diff.encoding.chosen", name = name)
        };
        Some(
            Button::new("diff-encoding")
                .xsmall()
                .ghost()
                .label(name)
                .accessibility_label(text.clone())
                .tooltip(text)
                .dropdown_menu(move |menu, _, _| encoding_menu(menu, &owner, chosen.as_deref()))
                .into_any_element(),
        )
    }

    fn render_more(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.entity().downgrade();
        let target = self.file_target();
        let (wrap, overview, emphasis) = {
            let settings = settings(cx);
            (settings.wrap_diff, settings.diff_overview, settings.diff_emphasis)
        };
        let (whitespace, readonly) = (self.whitespace, self.readonly);
        let chosen = self.chosen_encoding(cx);
        common::icon_button("diff-more", IconName::Ellipsis, t!("app.common.more")).dropdown_menu_with_anchor(
            gpui_kit::Anchor::TopRight,
            move |menu, window, cx| {
                let toggle = owner.clone();
                let mut menu = menu
                    .item(
                        PopupMenuItem::new(t!("app.diff.wrap"))
                            .checked(wrap)
                            .on_click(|_, _, cx| update_settings(cx, |settings| settings.wrap_diff ^= true)),
                    )
                    .submenu(t!("app.diff.ignore_whitespace"), window, cx, move |menu, _, _| {
                        WHITESPACE.iter().fold(menu, |menu, (value, key)| {
                            let toggle = toggle.clone();
                            menu.item(
                                PopupMenuItem::new(label(key))
                                    .checked(*value == whitespace)
                                    .on_click(move |_, _, cx| {
                                        let _ = toggle.update(cx, |this, cx| this.set_whitespace(*value, cx));
                                    }),
                            )
                        })
                    })
                    .separator();
                if let Some(target) = &target {
                    let add = |menu: PopupMenu, commands: &[&'static Command]| {
                        commands
                            .iter()
                            .fold(menu, |menu, command| menu.item(item(command, target, cx)))
                    };
                    if !readonly {
                        menu = add(menu, &[&registry::BLAME, &registry::FILE_HISTORY]).separator();
                    }
                    menu = add(
                        menu,
                        &[
                            &registry::EXPLAIN_FILES,
                            &registry::COPY_PATH,
                            &registry::OPEN_FILE,
                            &registry::REVEAL_FILE,
                            &registry::WEB_FILE,
                        ],
                    )
                    .separator();
                    menu = add(
                        menu,
                        &[&registry::COMPARE_FILE_WITH, &registry::COMPARE_FILE_CLIPBOARD],
                    )
                    .separator();
                }
                let (encoding, chosen) = (owner.clone(), chosen.clone());
                menu.submenu(t!("diff.emphasis.title"), window, cx, move |menu, _, _| {
                    EMPHASIS.iter().fold(menu, |menu, (value, key)| {
                        menu.item(
                            PopupMenuItem::new(label(key))
                                .checked(*value == emphasis)
                                .on_click(move |_, _, cx| {
                                    update_settings(cx, |settings| settings.diff_emphasis = *value);
                                }),
                        )
                    })
                })
                .submenu(t!("diff.encoding.title"), window, cx, move |menu, _, _| {
                    encoding_menu(menu, &encoding, chosen.as_deref())
                })
                .item(
                    PopupMenuItem::new(t!("diff.overview"))
                        .checked(overview)
                        .on_click(|_, _, cx| {
                            update_settings(cx, |settings| settings.diff_overview ^= true);
                        }),
                )
            },
        )
    }

    /// Why the diff has less to offer than usual.
    pub(super) fn render_notices(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(content) = &self.content.value else {
            return vec![];
        };
        let file = content.file();
        let staged = self.is_staged().is_some() && !self.readonly;
        let mut notices = vec![];
        if file.truncated {
            notices.push(notice(
                "diff-truncated",
                t!("app.diff.truncated", count = MAX_LINES),
                None,
                cx,
            ));
        }
        if self.has_unread() {
            let read = Button::new("read-rest")
                .xsmall()
                .label(t!("diff.read_rest"))
                .loading(self.content.is_loading())
                .on_click(cx.listener(|this, _, _, cx| this.read_rest(cx)));
            notices.push(notice("diff-unread", t!("diff.unread"), Some(read), cx));
        }
        if self.whitespace != Whitespace::Exact {
            let text = if staged {
                t!("diff.whitespace.no_staging")
            } else {
                t!("diff.whitespace.hidden")
            };
            let show = Button::new("show-whitespace")
                .xsmall()
                .label(t!("diff.whitespace.show"))
                .on_click(cx.listener(|this, _, _, cx| this.set_whitespace(Whitespace::Exact, cx)));
            notices.push(notice("diff-whitespace", text, Some(show), cx));
        }
        if staged && file.lossy && !file.binary {
            let text = match content.read.encoding {
                Some(name) => t!("diff.encoding.no_staging", name = name),
                None => t!("diff.encoding.unknown"),
            };
            notices.push(notice("diff-lossy", text, None, cx));
        }
        notices
    }

    pub(super) fn same_hint(&self) -> String {
        if self.whitespace == Whitespace::Exact {
            t!("diff.same_hint")
        } else {
            t!("diff.same_but_whitespace")
        }
    }
}

pub(super) fn notice(id: &'static str, text: String, button: Option<Button>, cx: &App) -> AnyElement {
    h_flex()
        .id(id)
        .test_support()
        .role(gpui_kit::Role::Status)
        .aria_label(text.clone())
        .flex_none()
        .px_3()
        .py_1()
        .gap_2()
        .text_xs()
        .bg(cx.theme().muted)
        .text_color(cx.theme().muted_foreground)
        .child(div().flex_1().min_w_0().child(text))
        .children(button)
        .into_any_element()
}

fn encoding_menu(menu: PopupMenu, owner: &WeakEntity<DiffPane>, chosen: Option<&str>) -> PopupMenu {
    let entry = |label: String, value: Option<&'static str>| {
        let owner = owner.clone();
        PopupMenuItem::new(label)
            .checked(chosen == value)
            .on_click(move |_, _, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.choose_encoding(value.map(str::to_owned), cx);
                });
            })
    };
    let menu = menu.item(entry(t!("diff.encoding.automatic"), None)).separator();
    ENCODINGS.iter().fold(menu, |menu, name| {
        let label = if *name == "gb18030" {
            "GB 18030 (GBK)"
        } else {
            name
        };
        menu.item(entry(label.to_owned(), Some(name)))
    })
}
