//! What can be different about one commit: hooks, author, signature and checks; and help with the first line.

use gitxium_core::{
    commit::Author,
    convention::{self, EMOJIS, Prefix, TYPES},
    safety::CheckOptions,
    signing::{Sign, SigningKey},
};
use gitxium_i18n::translate;
use gpui_kit::component::menu::PopupMenu;

use super::*;
use crate::{
    dialogs::{Field, Prompt, prompt},
    settings::update_settings,
};

/// Choices for the next commit only. They go back to normal once it is made, so that none is forgotten.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct OneTime {
    pub skip_hooks: bool,
    pub author: Option<Author>,
    pub sign: Sign,
}

type Owner = gpui_kit::WeakEntity<CommitBox>;

fn type_label(kind: &str) -> String {
    format!("{kind}  {}", translate(&format!("commit.type.{kind}"), &[]))
}

impl CommitBox {
    /// Reads the keys once. This starts `gpg`, so it waits until somebody is about to open the menu.
    pub(super) fn read_keys(&mut self, cx: &mut Context<Self>) {
        if self.keys.is_some() || std::mem::replace(&mut self.reading_keys, true) {
            return;
        }
        let repo = self.repo.read(cx).repo.clone();
        let keys = cx.background_spawn(async move { repo.signing_keys() });
        cx.spawn(async move |this, cx| {
            let keys = keys.await;
            let _ = this.update(cx, |this, cx| {
                this.keys = Some(keys);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn change_message(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&str) -> String,
    ) {
        let text = change(&self.message.read(cx).value());
        self.message
            .update(cx, |message, cx| message.set_value(text, window, cx));
        self.focus(window, cx);
        cx.notify();
    }

    /// Replaces the text by an earlier message; going forward past the latest brings back what was written.
    pub(super) fn browse_messages(
        &mut self,
        older: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let recent = self.help.recent();
        let at = match (self.browsing.as_ref().map(|(ix, _)| *ix), older) {
            (None, true) => Some(0),
            (None, false) => return false,
            (Some(ix), true) => Some((ix + 1).min(recent.len().saturating_sub(1))),
            (Some(ix), false) => ix.checked_sub(1),
        };
        let written = match self.browsing.take() {
            Some((_, written)) => written,
            None => self.message.read(cx).value().to_string(),
        };
        let text = match at.and_then(|ix| recent.get(ix)) {
            Some(text) => {
                self.browsing = at.map(|ix| (ix, written));
                text.clone()
            }
            None => written,
        };
        self.shown_message = Some(text.clone());
        self.message
            .update(cx, |message, cx| message.set_value(text, window, cx));
        cx.notify();
        true
    }

    /// Asks for someone else as the author of the next commit.
    fn ask_author(owner: &Owner, current: Option<&Author>, window: &mut Window, cx: &mut App) {
        let owner = owner.clone();
        let value =
            |read: fn(&Author) -> &String| current.map(|author| read(author).clone()).unwrap_or_default();
        prompt(
            Prompt {
                title: t!("commit.author_title"),
                note: Some(t!("commit.author_note")),
                fields: vec![
                    Field::new(t!("app.identity.name")).value(value(|author| &author.name)),
                    Field::new(t!("app.identity.email"))
                        .value(value(|author| &author.email))
                        .placeholder("name@example.com"),
                ],
                toggles: vec![],
                submit: t!("commit.author_use"),
            },
            window,
            cx,
            move |answers, window, cx| {
                let author = Author::parse(&format!("{} <{}>", answers.text(0), answers.text(1)));
                match author {
                    Ok(author) => {
                        let _ = owner.update(cx, |this, cx| {
                            this.once.author = Some(author);
                            cx.notify();
                        });
                    }
                    Err(error) => dialogs::show_error(error, window, cx),
                }
            },
        );
    }

    fn set_signing(&mut self, key: Option<SigningKey>, cx: &mut Context<Self>) {
        let work = self.repo.update(cx, |state, cx| {
            state.run(Op::new("signing.set"), cx, move |repo, _, _| {
                repo.set_signing(key.as_ref())
            })
        });
        cx.spawn(async move |this, cx| {
            work.await;
            let _ = this.update(cx, |this, cx| {
                this.once.sign = Sign::AsConfigured;
                this.read_author(cx);
            });
        })
        .detach();
    }

    /// Entries of the options menu that change the next commit.
    pub(super) fn option_items(
        &self,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
        let owner = cx.entity().downgrade();
        let (once, keys) = (self.once.clone(), self.keys.clone());
        let configured = self.author.as_ref().is_some_and(|info| info.signing.is_some());
        move |menu, window, cx| {
            let toggle = {
                let owner = owner.clone();
                move |label: String, checked: bool, change: Rc<dyn Fn(&mut Self)>| {
                    let owner = owner.clone();
                    PopupMenuItem::new(label)
                        .checked(checked)
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                change(this);
                                cx.notify();
                            });
                        })
                }
            };
            let menu = menu.item(toggle(
                t!("commit.skip_hooks"),
                once.skip_hooks,
                Rc::new(|this| this.once.skip_hooks = !this.once.skip_hooks),
            ));
            let (ask, current) = (owner.clone(), once.author.clone());
            let mut menu = menu.item(
                PopupMenuItem::new(t!("commit.author"))
                    .checked(once.author.is_some())
                    .on_click(move |_, window, cx| Self::ask_author(&ask, current.as_ref(), window, cx)),
            );
            if once.author.is_some() {
                menu = menu.item(toggle(
                    t!("commit.author_self"),
                    false,
                    Rc::new(|this| this.once.author = None),
                ));
            }
            let (sign, keys, own) = (once.sign.clone(), keys.clone(), owner.clone());
            let menu = menu.submenu(t!("commit.signature"), window, cx, move |menu, _, _| {
                let as_set = if configured {
                    t!("commit.sign_configured")
                } else {
                    t!("commit.sign_configured_off")
                };
                let mut menu = menu
                    .item(toggle(
                        as_set,
                        sign == Sign::AsConfigured,
                        Rc::new(|this| this.once.sign = Sign::AsConfigured),
                    ))
                    .item(toggle(
                        t!("commit.sign_never"),
                        sign == Sign::Never,
                        Rc::new(|this| this.once.sign = Sign::Never),
                    ))
                    .separator();
                match keys.as_deref() {
                    None => menu = menu.label(t!("commit.reading_keys")),
                    Some([]) => menu = menu.label(t!("commit.no_keys")),
                    Some(_) => {}
                }
                let keys = keys.as_deref().unwrap_or_default();
                for key in keys {
                    let name = format!("{}  {}", key.kind.format(), key.label);
                    let once = Sign::With(key.clone());
                    menu = menu.item(toggle(
                        t!("commit.sign_with", name = name),
                        sign == once,
                        Rc::new(move |this| this.once.sign = once.clone()),
                    ));
                }
                menu = menu.separator().label(t!("commit.sign_repository"));
                for key in keys.iter().cloned().map(Some).chain([None]) {
                    let label = match &key {
                        Some(key) => t!("commit.sign_always", name = key.label),
                        None => t!("commit.sign_off_always"),
                    };
                    let own = own.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        let key = key.clone();
                        let _ = own.update(cx, |this, cx| this.set_signing(key, cx));
                    }));
                }
                menu
            });
            menu.submenu(t!("commit.checks"), window, cx, |menu, _, cx| {
                let current = settings(cx).checks;
                let entry = |label: String, checked: bool, change: fn(&mut CheckOptions)| {
                    PopupMenuItem::new(label)
                        .checked(checked)
                        .on_click(move |_, _, cx| {
                            update_settings(cx, |settings| change(&mut settings.checks))
                        })
                };
                menu.label(t!("commit.checks_always"))
                    .item(entry(
                        t!("app.safety.conflict_marker"),
                        current.conflict_markers,
                        |checks| checks.conflict_markers = !checks.conflict_markers,
                    ))
                    .item(entry(t!("commit.check_large"), current.large_files, |checks| {
                        checks.large_files = !checks.large_files;
                    }))
                    .item(entry(t!("commit.whitespace"), current.whitespace, |checks| {
                        checks.whitespace = !checks.whitespace;
                    }))
                    .item(entry(t!("commit.todo"), current.todos, |checks| {
                        checks.todos = !checks.todos;
                    }))
            })
        }
    }

    /// Choosing the type and the symbol the first line begins with.
    pub(super) fn render_conventions(&self, cx: &mut Context<Self>) -> AnyElement {
        let text = self.message.read(cx).value();
        let (prefix, emoji) = (convention::prefix(&text), convention::emoji(&text));
        let kind = prefix.as_ref().map(|prefix| prefix.kind.clone());
        let owner = cx.entity().downgrade();
        let types = Button::new("commit-type")
            .xsmall()
            .ghost()
            .label(kind.clone().unwrap_or_else(|| t!("commit.type")))
            .dropdown_caret(true)
            .tooltip(t!("commit.type_hint"))
            .dropdown_menu(move |mut menu, _, _| {
                let set = |label: String, checked: bool, next: Option<Prefix>| {
                    let owner = owner.clone();
                    PopupMenuItem::new(label)
                        .checked(checked)
                        .on_click(move |_, window, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                this.change_message(window, cx, |text| {
                                    convention::with_prefix(text, next.as_ref())
                                });
                            });
                        })
                };
                for name in TYPES {
                    let next = Prefix {
                        kind: name.to_owned(),
                        ..prefix.clone().unwrap_or_default()
                    };
                    menu = menu.item(set(type_label(name), kind.as_deref() == Some(name), Some(next)));
                }
                let Some(prefix) = prefix.clone() else {
                    return menu;
                };
                let breaking = Prefix {
                    breaking: !prefix.breaking,
                    ..prefix.clone()
                };
                let (owner, asked) = (owner.clone(), prefix.clone());
                menu.separator()
                    .item(set(t!("commit.breaking"), prefix.breaking, Some(breaking)))
                    .item(
                        PopupMenuItem::new(t!("commit.scope"))
                            .checked(prefix.scope.is_some())
                            .on_click(move |_, window, cx| ask_scope(&owner, &asked, window, cx)),
                    )
                    .item(set(t!("commit.no_type"), false, None))
            });
        let owner = cx.entity().downgrade();
        let symbols = Button::new("commit-emoji")
            .xsmall()
            .ghost()
            .label(emoji.map_or_else(|| t!("commit.emoji"), |emoji| emoji.symbol.to_owned()))
            .dropdown_caret(true)
            .tooltip(t!("commit.emoji_hint"))
            .dropdown_menu(move |menu, _, _| {
                let set = |label: String, checked: bool, next: Option<convention::Emoji>| {
                    let owner = owner.clone();
                    PopupMenuItem::new(label)
                        .checked(checked)
                        .on_click(move |_, window, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                this.change_message(window, cx, |text| convention::with_emoji(text, next));
                            });
                        })
                };
                let menu = EMOJIS.iter().fold(menu.scrollable(true), |menu, next| {
                    let name = translate(&format!("commit.emoji.{}", next.name), &[]);
                    menu.item(set(
                        format!("{}  {name}", next.symbol),
                        emoji == Some(*next),
                        Some(*next),
                    ))
                });
                if emoji.is_none() {
                    return menu;
                }
                menu.separator().item(set(t!("commit.no_emoji"), false, None))
            });
        h_flex()
            .id("commit-conventions")
            .test_support()
            .gap_1()
            .child(types)
            .child(symbols)
            .into_any_element()
    }

    /// What is different about the next commit, so that nothing set in a menu goes unnoticed.
    pub(super) fn once_hints(&self) -> Vec<String> {
        let mut hints = vec![];
        if self.once.skip_hooks {
            hints.push(t!("commit.hooks_skipped"));
        }
        if let Some(author) = &self.once.author {
            hints.push(t!(
                "commit.author_is",
                name = format!("{} <{}>", author.name, author.email)
            ));
        }
        match &self.once.sign {
            Sign::AsConfigured => {}
            Sign::Never => hints.push(t!("commit.not_signed")),
            Sign::With(key) => hints.push(t!("commit.signed_with", name = key.label)),
        }
        hints
    }
}

fn ask_scope(owner: &Owner, prefix: &Prefix, window: &mut Window, cx: &mut App) {
    let (owner, prefix) = (owner.clone(), prefix.clone());
    prompt(
        Prompt {
            title: t!("commit.scope_title"),
            note: Some(t!("commit.scope_note")),
            fields: vec![
                Field::new(t!("commit.scope_name"))
                    .value(prefix.scope.clone().unwrap_or_default())
                    .optional(),
            ],
            toggles: vec![],
            submit: t!("app.common.save"),
        },
        window,
        cx,
        move |answers, window, cx| {
            // Brackets would end the scope early
            let scope = answers.text(0).replace(['(', ')', ':', '\n'], "");
            let next = Prefix {
                scope: Some(scope).filter(|scope| !scope.is_empty()),
                ..prefix.clone()
            };
            let _ = owner.update(cx, |this, cx| {
                this.change_message(window, cx, |text| convention::with_prefix(text, Some(&next)));
            });
        },
    );
}
