//! Starting points for the message and options of the commit, in one menu next to the editor.

use gitxium_core::{Repository, message::FixupTarget};

use gpui_kit::StatefulInteractiveElement as _;

use super::*;

/// Entries per group; more would only hide the ones that matter.
const LISTED: usize = 8;
/// Characters of a message shown in the menu.
const SHOWN: usize = 60;

#[derive(Default)]
pub(super) struct MessageHelp {
    template: Option<String>,
    recent: Vec<String>,
    fixups: Vec<FixupTarget>,
}

impl MessageHelp {
    /// Earlier messages, latest first.
    pub(super) fn recent(&self) -> &[String] {
        &self.recent
    }

    /// Every part is only a convenience, so one that cannot be read is simply missing.
    fn read(repo: &Repository) -> Self {
        Self {
            template: repo.commit_template().unwrap_or_default(),
            recent: repo.recent_messages(LISTED).unwrap_or_default(),
            fixups: repo.fixup_targets(LISTED).unwrap_or_default(),
        }
    }
}

fn shorten(message: &str) -> String {
    let subject = message.lines().next().unwrap_or_default();
    if subject.chars().count() <= SHOWN {
        return subject.to_owned();
    }
    let start: String = subject.chars().take(SHOWN).collect();
    format!("{start}…")
}

impl CommitBox {
    pub(super) fn read_help(&mut self, cx: &mut Context<Self>) {
        let repo = self.repo.read(cx).repo.clone();
        let help = cx.background_spawn(async move { MessageHelp::read(&repo) });
        // Replacing the task drops the answer for an older state
        self.reading_help = Some(cx.spawn(async move |this, cx| {
            let help = help.await;
            let _ = this.update(cx, |this, cx| {
                this.help = help;
                cx.notify();
            });
        }));
    }

    /// Fills the editor. Text the user has written becomes a proposal instead of being replaced.
    fn suggest(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.receive_draft(text, true, window, cx);
        self.focus(window, cx);
        cx.notify();
    }

    pub(super) fn render_message_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let entry = move |label: String, text: String| {
            let owner = owner.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let text = text.clone();
                let _ = owner.update(cx, |this, cx| this.suggest(text, window, cx));
            })
        };
        let owner = cx.entity().downgrade();
        let (template, recent, fixups) = (
            self.help.template.clone(),
            self.help.recent.clone(),
            self.help.fixups.clone(),
        );
        let sign_off = self.sign_off;
        let options = self.option_items(cx);
        let button = Button::new("message-menu")
            .ghost()
            .icon(IconName::Ellipsis)
            .accessibility_label(t!("app.commit.help"))
            .tooltip(t!("app.commit.help"))
            .dropdown_menu(move |mut menu, window, cx| {
                let owner = owner.clone();
                menu = menu.item(
                    PopupMenuItem::new(t!("app.commit.sign_off"))
                        .checked(sign_off)
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                this.sign_off = !this.sign_off;
                                cx.notify();
                            });
                        }),
                );
                menu = options(menu, window, cx);
                if let Some(template) = template.clone() {
                    menu = menu
                        .separator()
                        .item(entry(t!("app.commit.use_template"), template));
                }
                if !fixups.is_empty() {
                    menu = menu.separator().label(t!("app.commit.fixup"));
                    for target in &fixups {
                        let label = format!("{}  {}", format::short_id(&target.id), shorten(&target.subject));
                        menu = menu.item(entry(label, target.message()));
                    }
                }
                if !recent.is_empty() {
                    menu = menu.separator().label(t!("commit.recent"));
                    for message in &recent {
                        menu = menu.item(entry(shorten(message), message.clone()));
                    }
                }
                menu
            });
        div()
            .id("message-options")
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if *hovered {
                    this.read_keys(cx);
                }
            }))
            .on_key_down(cx.listener(|this, _, _, cx| this.read_keys(cx)))
            .child(button)
            .into_any_element()
    }
}
