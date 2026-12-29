//! Taking over repositories and accounts from SourceTree: read, show what would be added, then add it in one step.
//! Doing it again changes nothing, because what is on the page already stays as it is.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use gitxium_core::{
    ErrorCode,
    hosting::{Account, Accounts},
    runner::Cancel,
    sourcetree::{self, BookmarkState, Found, FoundAccount, Support},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, UniformListScrollHandle,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        notification::Notification,
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    relative, rems, uniform_list,
};

use super::{Home, home_relative};
use crate::{
    commands::{arrange, folder_name},
    dialogs, hosting,
    library::{Entry, Library},
    settings::settings,
    views::connections,
};

/// Repositories outside any folder come into a group of this name, since only arranged ones stay on the page.
const LOOSE: &str = "SourceTree";

/// Where SourceTree keeps its lists. Tests must not read those of whoever runs them.
fn folder() -> Option<PathBuf> {
    if cfg!(test) { None } else { sourcetree::folder() }
}

/// Whether SourceTree exists for this system at all.
pub(super) fn is_offered() -> bool {
    cfg!(any(target_os = "macos", windows))
}

enum What {
    Repository(Entry),
    Account(Account),
}

struct Item {
    what: What,
    chosen: bool,
}

impl Item {
    fn name(&self) -> String {
        match &self.what {
            What::Repository(entry) => entry.alias.clone().unwrap_or_else(|| folder_name(&entry.path)),
            What::Account(account) => account.login.clone(),
        }
    }

    fn note(&self) -> String {
        match &self.what {
            What::Repository(entry) => home_relative(&entry.path).into(),
            What::Account(account) => format!("{} · {}", account.platform.name(), account.host()),
        }
    }
}

/// What the dialog lists, a line each.
enum Line {
    /// With the items below it.
    Heading(String, std::ops::Range<usize>),
    Item(usize),
    /// Something that is not added, and why.
    Left {
        name: String,
        note: String,
        reason: String,
    },
}

#[derive(Default)]
struct Plan {
    items: Vec<Item>,
    lines: Vec<Line>,
}

impl Plan {
    fn new(found: Found, library: &Library, signed_in: &[Account]) -> Self {
        let mut plan = Self::default();
        let known: HashSet<&PathBuf> = library.entries.iter().map(|entry| &entry.path).collect();
        let mut groups: Vec<(String, Vec<Item>)> = Vec::new();
        let mut places: HashMap<String, usize> = HashMap::new();
        let (mut missing, mut left) = (Vec::new(), Vec::new());
        for bookmark in found.bookmarks {
            let is_known = known.contains(&bookmark.path);
            let group = bookmark.group.unwrap_or_else(|| LOOSE.into());
            let item = Item {
                what: What::Repository(Entry {
                    group: Some(group.clone()),
                    alias: bookmark.alias,
                    ..Entry::at(&bookmark.path)
                }),
                chosen: bookmark.state == BookmarkState::Ready,
            };
            let reason = match bookmark.state {
                _ if is_known => t!("import.known"),
                BookmarkState::NotGit => t!("import.not_git"),
                BookmarkState::Missing => {
                    missing.push(item);
                    continue;
                }
                BookmarkState::Ready => {
                    let place = *places.entry(group.clone()).or_insert(groups.len());
                    if place == groups.len() {
                        groups.push((group, Vec::new()));
                    }
                    groups[place].1.push(item);
                    continue;
                }
            };
            left.push(Line::Left {
                name: item.name(),
                note: item.note(),
                reason,
            });
        }
        let mut accounts = Vec::new();
        for account in found.accounts {
            match suggestion(account, signed_in) {
                Ok(account) => accounts.push(Item {
                    what: What::Account(account),
                    chosen: true,
                }),
                Err(line) => left.push(line),
            }
        }
        for (name, items) in groups {
            plan.section(name, items);
        }
        plan.section(t!("import.missing", count = missing.len()), missing);
        plan.section(t!("import.accounts"), accounts);
        if found.repeated > 0 {
            left.push(Line::Left {
                name: t!("import.repeated", count = found.repeated),
                note: String::new(),
                reason: t!("import.repeated_reason"),
            });
        }
        left.extend(found.unreadable.into_iter().map(|name| Line::Left {
            name,
            note: String::new(),
            reason: t!("import.unreadable"),
        }));
        if !left.is_empty() {
            let end = plan.items.len();
            plan.lines
                .push(Line::Heading(t!("import.left", count = left.len()), end..end));
            plan.lines.extend(left);
        }
        plan
    }

    fn section(&mut self, title: String, items: Vec<Item>) {
        if items.is_empty() {
            return;
        }
        let range = self.items.len()..self.items.len() + items.len();
        self.lines.push(Line::Heading(title, range.clone()));
        self.lines.extend(range.map(Line::Item));
        self.items.extend(items);
    }

    /// The chosen repositories and accounts.
    fn chosen(&self) -> (Vec<Entry>, Vec<Account>) {
        let (mut entries, mut accounts) = (Vec::new(), Vec::new());
        for item in self.items.iter().filter(|item| item.chosen) {
            match &item.what {
                What::Repository(entry) => entries.push(entry.clone()),
                What::Account(account) => accounts.push(account.clone()),
            }
        }
        (entries, accounts)
    }

    fn count(&self) -> (usize, usize) {
        let chosen = self.items.iter().filter(|item| item.chosen);
        let accounts = chosen
            .clone()
            .filter(|item| matches!(item.what, What::Account(_)))
            .count();
        (chosen.count() - accounts, accounts)
    }
}

/// An account to sign in to, or why it is left out.
fn suggestion(found: FoundAccount, signed_in: &[Account]) -> Result<Account, Line> {
    let reason = match found.support {
        Support::Ready { platform, base } => {
            let account = Account {
                platform,
                base,
                login: found.login.clone(),
            };
            if !signed_in.iter().any(|known| known.is_same(&account)) {
                return Ok(account);
            }
            t!("import.signed_in")
        }
        Support::WebOnly(platform) => t!("import.web_only", name = platform.name()),
        Support::UnknownPlatform => t!("import.unknown_platform"),
        Support::BadAddress(_) => t!("import.bad_address"),
    };
    Err(Line::Left {
        name: found.login,
        note: found.address,
        reason,
    })
}

struct Preview {
    plan: Plan,
    scroll: UniformListScrollHandle,
}

impl Home {
    pub fn import_sourcetree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match folder() {
            Some(folder) => self.import_from(folder, window, cx),
            None => window.push_notification(t!("import.nothing"), cx),
        }
    }

    pub fn import_from(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let dir = hosting::config_dir(cx);
        let work = cx.background_spawn(async move {
            let found = sourcetree::read(&folder, &Cancel::new())?;
            Ok((found, Accounts::load(&dir)?.accounts))
        });
        cx.spawn_in(window, async move |_, cx| {
            let result: gitxium_core::Result<_> = work.await;
            let _ = cx.update(|window, cx| match result {
                Ok((found, accounts)) => {
                    let plan = Plan::new(found, &settings(cx).desktop.library, &accounts);
                    show(plan, window, cx);
                }
                Err(error) if error.code == ErrorCode::NotFound => {
                    window.push_notification(t!("import.nothing"), cx);
                }
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
    }
}

fn show(plan: Plan, window: &mut Window, cx: &mut App) {
    let preview = cx.new(|_| Preview {
        plan,
        scroll: UniformListScrollHandle::new(),
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .w(rems(46.).to_pixels(window.rem_size()))
            .title(t!("import.title"))
            .child(preview.clone())
    });
}

impl Preview {
    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (entries, accounts) = self.plan.chosen();
        window.defer(cx, move |window, cx| {
            window.close_dialog(cx);
            let mut added = 0;
            if !entries.is_empty() {
                arrange(cx, |library| added = library.adopt(entries));
                window.push_notification(Notification::success(t!("import.done", count = added)), cx);
            }
            if !accounts.is_empty() {
                connections::suggest(accounts, window, cx);
            }
        });
    }

    fn render_line(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let row = h_flex().h(rems(1.75)).w_full().gap_2();
        let texts = |name: String, note: String| {
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(div().max_w(relative(0.7)).truncate().child(name))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(quiet)
                        .child(note),
                )
        };
        match &self.plan.lines[ix] {
            Line::Heading(title, items) if items.is_empty() => {
                row.font_semibold().child(title.clone()).into_any_element()
            }
            Line::Heading(title, items) => {
                let items = items.clone();
                let all = self.plan.items[items.clone()].iter().all(|item| item.chosen);
                row.font_semibold()
                    .child(
                        Checkbox::new(("import-section", ix))
                            .checked(all)
                            .label(title.clone())
                            .on_click(cx.listener(move |this, chosen: &bool, _, cx| {
                                for item in &mut this.plan.items[items.clone()] {
                                    item.chosen = *chosen;
                                }
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            }
            Line::Item(item) => {
                let item_ix = *item;
                let item = &self.plan.items[item_ix];
                let (name, note) = (item.name(), item.note());
                row.pl_4()
                    .child(
                        Checkbox::new(("import-item", item_ix))
                            .checked(item.chosen)
                            .aria_label(format!("{name}, {note}"))
                            .on_click(cx.listener(move |this, chosen: &bool, _, cx| {
                                this.plan.items[item_ix].chosen = *chosen;
                                cx.notify();
                            })),
                    )
                    .child(texts(name, note))
                    .into_any_element()
            }
            Line::Left { name, note, reason } => row
                .pl_4()
                .child(texts(name.clone(), note.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(quiet)
                        .child(reason.clone()),
                )
                .into_any_element(),
        }
    }
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (repositories, accounts) = self.plan.count();
        let quiet = cx.theme().muted_foreground;
        let view = cx.entity();
        let lines = uniform_list("import-lines", self.plan.lines.len(), move |range, _, cx| {
            view.update(cx, |this, cx| {
                range.map(|ix| this.render_line(ix, cx)).collect::<Vec<_>>()
            })
        });
        v_flex()
            .id("import-preview")
            .test_support()
            .gap_3()
            .text_sm()
            .child(div().text_color(quiet).child(t!("import.note")))
            .child(
                div()
                    .relative()
                    .h(rems(24.))
                    .child(lines.size_full().track_scroll(&self.scroll))
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .when(accounts > 0, |this| {
                this.child(div().text_color(quiet).child(t!("import.token_note")))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(t!(
                        "import.summary",
                        repositories = repositories,
                        accounts = accounts
                    )))
                    .child(
                        Button::new("import-cancel")
                            .label(t!("app.common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("import-add")
                            .primary()
                            .label(t!("import.add"))
                            .disabled(repositories + accounts == 0)
                            .on_click(cx.listener(|this, _, window, cx| this.import(window, cx))),
                    ),
            )
    }
}
