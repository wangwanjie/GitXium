//! Everything a connection depends on: accounts on hosting platforms, SSH keys and proxies.

use gitxium_core::{
    GitError, Result,
    hosting::{Account, Accounts, Client, Platform, RemoteRepo, address::token_page},
    proxy::Proxy,
    runner::Cancel,
    ssh::{Ssh, SshKey, SshTest},
};
use gitxium_i18n::{t, translate};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, WeakEntity, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        scroll::ScrollableElement as _,
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::common;
use crate::{
    commands,
    dialogs::{self, Confirmation, Field, Prompt, confirm, prompt},
    hosting::{self, Connections},
    icons::IconName,
    shell::Shell,
    state::{Load, Op, RepoState},
    windows,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Accounts,
    Ssh,
    Network,
}

impl Section {
    const ALL: [Self; 3] = [Self::Accounts, Self::Ssh, Self::Network];

    fn title(self) -> String {
        match self {
            Self::Accounts => t!("hosting.account.title"),
            Self::Ssh => t!("hosting.ssh.title"),
            Self::Network => t!("hosting.proxy.title"),
        }
    }
}

/// Repositories of one account.
struct Listing {
    account: Account,
    items: Vec<RemoteRepo>,
    next: Option<u32>,
}

struct ConnectionsView {
    section: Section,
    /// The repository in front when the dialog was opened; proxies belong to its remotes.
    repo: Option<Entity<RepoState>>,
    shell: WeakEntity<Shell>,
    accounts: Load<Vec<Account>>,
    /// Taken over from another program, without a token yet.
    suggested: Vec<Account>,
    listing: Load<Listing>,
    keys: Load<Vec<SshKey>>,
    tested: Load<SshTest>,
    proxies: Load<Vec<(String, Proxy)>>,
    /// Something is sent or made right now.
    busy: bool,
}

/// Opens the dialog. Must not be called while the shell is in use.
pub fn open(section: Section, window: &mut Window, cx: &mut App) {
    open_with(section, Vec::new(), window, cx);
}

/// Opens the dialog with accounts that only need a token.
pub fn suggest(accounts: Vec<Account>, window: &mut Window, cx: &mut App) {
    open_with(Section::Accounts, accounts, window, cx);
}

fn open_with(section: Section, suggested: Vec<Account>, window: &mut Window, cx: &mut App) {
    let Some(shell) = windows::shell_of(window.window_handle().window_id(), cx) else {
        return;
    };
    let repo = shell
        .read(cx)
        .workspace()
        .map(|workspace| workspace.read(cx).state.clone());
    let view = cx.new(|cx| {
        let mut view = ConnectionsView {
            section,
            repo,
            shell: shell.downgrade(),
            accounts: Load::default(),
            suggested,
            listing: Load::default(),
            keys: Load::default(),
            tested: Load::default(),
            proxies: Load::default(),
            busy: false,
        };
        view.reload(cx);
        view
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(42.).to_pixels(window.rem_size()))
            .title(t!("hosting.connections"))
            .child(view.clone())
    });
}

fn ssh() -> Result<Ssh> {
    // Tests must not look at the keys of whoever runs them
    #[cfg(test)]
    return Err(GitError::invalid("no SSH in tests"));
    #[cfg(not(test))]
    Ssh::of_user()
}

impl ConnectionsView {
    /// Reads something in the background and keeps the latest answer.
    fn load<T: Send + 'static>(
        &mut self,
        slot: fn(&mut Self) -> &mut Load<T>,
        read: impl FnOnce() -> Result<T> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let generation = slot(self).begin();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { read() }).await;
            let _ = this.update(cx, |this, cx| {
                if slot(this).finish(generation, result) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        match self.section {
            Section::Accounts => {
                let dir = hosting::config_dir(cx);
                self.load(
                    |this| &mut this.accounts,
                    move || Ok(Accounts::load(&dir)?.accounts),
                    cx,
                );
            }
            Section::Ssh => self.load(|this| &mut this.keys, || ssh()?.keys(), cx),
            Section::Network => {
                let Some(repo) = self.repo.as_ref().map(|repo| repo.read(cx).repo.clone()) else {
                    return;
                };
                self.load(
                    |this| &mut this.proxies,
                    move || {
                        let remotes = repo.remotes()?;
                        remotes
                            .into_iter()
                            .map(|remote| Ok((remote.name.clone(), repo.remote_proxy(&remote.name)?)))
                            .collect()
                    },
                    cx,
                );
            }
        }
    }

    fn list_repositories(&mut self, account: Account, page: u32, cx: &mut Context<Self>) {
        let dir_account = account.clone();
        let mut items = match &self.listing.value {
            Some(listing) if page > 1 && listing.account == account => listing.items.clone(),
            _ => vec![],
        };
        if page == 1 {
            self.listing.clear();
        }
        self.load(
            |this| &mut this.listing,
            move || {
                let client = Client::for_account(&dir_account, hosting::keys(), Proxy::Inherit)?;
                let found = client.repositories(page, &Cancel::new())?;
                items.extend(found.items);
                Ok(Listing {
                    account,
                    items,
                    next: found.next,
                })
            },
            cx,
        );
    }

    /// Runs something that changes what is listed, then reads the list again.
    fn act<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<T> + Send + 'static,
        done: impl FnOnce(T, &mut Window, &mut App) + 'static,
    ) {
        self.act_then(window, cx, work, |_| {}, done);
    }

    /// The same for accounts: connections with the old ones end, even if this dialog is closed by then.
    fn act_on_accounts<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<T> + Send + 'static,
        done: impl FnOnce(T, &mut Window, &mut App) + 'static,
    ) {
        self.act_then(window, cx, work, Connections::changed, done);
    }

    fn act_then<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<T> + Send + 'static,
        always: impl FnOnce(&mut App) + 'static,
        done: impl FnOnce(T, &mut Window, &mut App) + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let work = cx.background_spawn(async move { work() });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // Even after a failure, because half of it may have happened
            let _ = cx.update(|_, cx| always(cx));
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.reload(cx);
                cx.notify();
                match result {
                    Ok(value) => window.defer(cx, move |window, cx| done(value, window, cx)),
                    Err(error) => dialogs::show_error(error, window, cx),
                }
            });
        })
        .detach();
    }

    /// Asks for a token, and for the address unless the account is known from somewhere else.
    fn sign_in(
        &mut self,
        platform: Platform,
        known: Option<&Account>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let public = platform.public_host().map(|host| format!("https://{host}"));
        let base = known.map(|account| account.base.clone()).or(public);
        let title = match known {
            Some(account) => t!("import.sign_in_as", login = account.login, name = platform.name()),
            None => t!("hosting.account.sign_in_title", name = platform.name()),
        };
        let address = Field::new(t!("hosting.account.address"))
            .value(base.unwrap_or_default())
            .placeholder("https://git.example.com");
        prompt(
            Prompt {
                title,
                note: Some(match platform {
                    Platform::GitHub => t!("hosting.account.scope_github"),
                    Platform::GitLab => t!("hosting.account.scope_gitlab"),
                    Platform::Gitee => t!("hosting.account.scope_gitee"),
                    _ => t!("hosting.account.scope_gitea"),
                }),
                fields: vec![address, Field::new(t!("hosting.account.token")).secret()],
                toggles: Vec::new(),
                submit: t!("hosting.account.sign_in"),
            },
            window,
            cx,
            move |answers, window, cx| {
                let (address, token) = (answers.text(0).to_owned(), answers.text(1).to_owned());
                let dir = hosting::config_dir(cx);
                let _ = owner.update(cx, |this, cx| {
                    this.act_on_accounts(
                        window,
                        cx,
                        move || hosting::sign_in(&dir, platform, &address, &token),
                        |account, window, cx| {
                            let text = t!(
                                "hosting.account.signed_in",
                                name = account.login,
                                host = account.host()
                            );
                            window.push_notification(Notification::success(text), cx);
                        },
                    );
                });
            },
        );
    }

    fn sign_out(&mut self, account: Account, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        confirm(
            Confirmation {
                title: t!("hosting.account.sign_out_title", name = account.login),
                effect: t!("hosting.account.sign_out_effect"),
                scope: account.host().to_owned(),
                undo: t!("hosting.account.sign_out_undo"),
                confirm: t!("hosting.account.sign_out"),
            },
            window,
            cx,
            move |window, cx| {
                let (dir, account) = (hosting::config_dir(cx), account.clone());
                let _ = owner.update(cx, |this, cx| {
                    this.listing.clear();
                    this.act_on_accounts(
                        window,
                        cx,
                        move || Accounts::remove(&dir, hosting::keys(), &account),
                        |(), _, _| {},
                    );
                });
            },
        );
    }

    fn clone_repository(&self, account: &Account, url: String, window: &mut Window, cx: &mut App) {
        let (shell, account) = (self.shell.clone(), account.clone());
        window.close_dialog(cx);
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| shell.clone_from(url, account, window, cx));
        });
    }

    fn generate_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let mut fields = vec![
            Field::new(t!("hosting.ssh.name")).value("id_ed25519_gitxium"),
            Field::new(t!("hosting.ssh.comment")).optional(),
        ];
        if !cfg!(windows) {
            fields.push(Field::new(t!("hosting.ssh.passphrase")).secret().optional());
        }
        prompt(
            Prompt {
                title: t!("hosting.ssh.generate"),
                note: Some(t!("hosting.ssh.generate_note")),
                fields,
                toggles: Vec::new(),
                submit: t!("app.common.create"),
            },
            window,
            cx,
            move |answers, window, cx| {
                let text = |ix| answers.text(ix).to_owned();
                let (name, comment, passphrase) = (text(0), text(1), text(2));
                let _ = owner.update(cx, |this, cx| {
                    this.act(
                        window,
                        cx,
                        move || ssh()?.generate(&name, &comment, &passphrase),
                        |key, window, cx| {
                            window.push_notification(
                                Notification::success(t!("hosting.ssh.made", name = key.name)),
                                cx,
                            );
                        },
                    );
                });
            },
        );
    }

    fn ask_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        prompt(
            Prompt {
                title: t!("hosting.ssh.test"),
                note: Some(t!("hosting.ssh.test_note")),
                fields: vec![Field::new(t!("hosting.account.address")).value("git@github.com")],
                toggles: Vec::new(),
                submit: t!("hosting.ssh.connect"),
            },
            window,
            cx,
            move |answers, _, cx| {
                let address = answers.text(0).to_owned();
                let _ = owner.update(cx, |this, cx| this.test(address, cx));
            },
        );
    }

    fn test(&mut self, address: String, cx: &mut Context<Self>) {
        self.tested.clear();
        self.load(
            |this| &mut this.tested,
            move || ssh()?.test(&address, &Cancel::new()),
            cx,
        );
    }

    /// Stores the key of the server that was tested, if it still shows the one on screen.
    fn trust(&mut self, seen: SshTest, cx: &mut Context<Self>) {
        self.tested.clear();
        self.load(
            |this| &mut this.tested,
            move || ssh()?.trust(&seen, &Cancel::new()),
            cx,
        );
    }

    fn set_proxy(&mut self, remote: String, proxy: Proxy, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let done = repo.update(cx, |state, cx| {
            state.run(Op::new("remote.set_proxy"), cx, move |repo, _, _| {
                repo.set_remote_proxy(&remote, &proxy)
            })
        });
        cx.spawn(async move |this, cx| {
            let _ = done.await;
            cx.update(Connections::changed);
            let _ = this.update(cx, |this, cx| this.reload(cx));
        })
        .detach();
    }

    fn ask_for_proxy(
        &mut self,
        remote: String,
        current: &Proxy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let current = current.clone();
        let note = if current.has_login() {
            t!("hosting.proxy.login_note")
        } else {
            t!("hosting.proxy.custom_note")
        };
        prompt(
            Prompt {
                title: t!("hosting.proxy.custom_title", name = remote),
                note: Some(note),
                fields: vec![
                    Field::new(t!("hosting.account.address"))
                        .value(current.without_login().unwrap_or_default())
                        .placeholder("http://127.0.0.1:7890"),
                ],
                toggles: Vec::new(),
                submit: t!("app.common.save"),
            },
            window,
            cx,
            move |answers, window, cx| match entered(&current, answers.text(0)) {
                Ok(None) => {}
                Ok(Some(proxy)) => {
                    let remote = remote.clone();
                    let _ = owner.update(cx, |this, cx| this.set_proxy(remote, proxy, cx));
                }
                Err(error) => dialogs::show_error(error, window, cx),
            },
        );
    }

    // ---- Rendering ----

    fn render_accounts(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.listing.value.is_some() || self.listing.is_loading() || self.listing.error.is_some() {
            return self.render_repositories(window, cx);
        }
        let accounts = self.accounts.value.clone().unwrap_or_default();
        let rows: Vec<_> = accounts
            .iter()
            .enumerate()
            .map(|(ix, account)| {
                let (listed, signed_out) = (account.clone(), account.clone());
                let page = token_page(account.platform, &account.base);
                row(cx)
                    .id(SharedString::from(format!(
                        "account:{}@{}",
                        account.login,
                        account.host()
                    )))
                    .test_support()
                    .aria_label(account.login.clone())
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().font_medium().child(account.login.clone()))
                            .child(quiet(
                                format!("{} · {}", account.platform.name(), account.host()),
                                cx,
                            )),
                    )
                    .child(
                        Button::new(("account-repositories", ix))
                            .small()
                            .label(t!("hosting.account.repositories"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.list_repositories(listed.clone(), 1, cx);
                            })),
                    )
                    .when_some(page, |this, page| {
                        this.child(
                            common::icon_button(
                                ("account-tokens", ix),
                                IconName::ExternalLink,
                                t!("hosting.account.manage_tokens"),
                            )
                            .on_click(move |_, _, cx| hosting::open(&page, cx)),
                        )
                    })
                    .child(
                        Button::new(("account-sign-out", ix))
                            .small()
                            .label(t!("hosting.account.sign_out"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.sign_out(signed_out.clone(), window, cx);
                            })),
                    )
            })
            .collect();
        let suggested: Vec<_> = self
            .suggested
            .iter()
            .filter(|account| !accounts.iter().any(|known| known.is_same(account)))
            .enumerate()
            .map(|(ix, account)| {
                let known = account.clone();
                row(cx)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().font_medium().child(account.login.clone()))
                            .child(quiet(
                                t!(
                                    "import.needs_token",
                                    name = account.platform.name(),
                                    host = account.host()
                                ),
                                cx,
                            )),
                    )
                    .child(
                        Button::new(("account-suggested", ix))
                            .small()
                            .primary()
                            .label(t!("import.enter_token"))
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.sign_in(known.platform, Some(&known), window, cx);
                            })),
                    )
            })
            .collect();
        let owner = cx.entity().downgrade();
        v_flex()
            .gap_3()
            .child(quiet(
                if accounts.is_empty() {
                    t!("hosting.account.none")
                } else {
                    t!("hosting.account.note")
                },
                cx,
            ))
            .children(self.accounts.error.as_ref().map(|error| problem(error, cx)))
            .children(rows)
            .children(suggested)
            .child(
                h_flex().child(
                    Button::new("account-add")
                        .primary()
                        .label(t!("hosting.account.add"))
                        .dropdown_caret(true)
                        .disabled(self.busy)
                        .dropdown_menu(move |menu, _, _| {
                            Platform::ALL
                                .into_iter()
                                .filter(|platform| platform.has_api())
                                .fold(menu, |menu, platform| {
                                    let owner = owner.clone();
                                    menu.item(PopupMenuItem::new(platform.name()).on_click(
                                        move |_, window, cx| {
                                            let _ = owner.update(cx, |this, cx| {
                                                this.sign_in(platform, None, window, cx)
                                            });
                                        },
                                    ))
                                })
                        }),
                ),
            )
            .into_any_element()
    }

    fn render_repositories(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let back = Button::new("repositories-back")
            .small()
            .ghost()
            .icon(IconName::ArrowLeft)
            .label(t!("app.common.back"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.listing.clear();
                cx.notify();
            }));
        let body = match (&self.listing.value, &self.listing.error) {
            (Some(listing), _) => {
                let rows = listing.items.iter().enumerate().map(|(ix, repository)| {
                    let mut marks = vec![];
                    if repository.private {
                        marks.push(t!("hosting.repository.private"));
                    }
                    if repository.fork {
                        marks.push(t!("hosting.repository.fork"));
                    }
                    if repository.archived {
                        marks.push(t!("hosting.repository.archived"));
                    }
                    marks.push(repository.description.clone());
                    marks.retain(|mark| !mark.is_empty());
                    let clone = |id: &'static str,
                                 label: &'static str,
                                 url: &Option<String>,
                                 cx: &mut Context<Self>| {
                        let (url, account) = (url.clone()?, listing.account.clone());
                        // An address of any other form would let the platform start something else than a download
                        gitxium_core::hosting::address::RemoteAddress::parse(&url)?;
                        Some(
                            Button::new((id, ix))
                                .small()
                                .label(label)
                                .tooltip(t!("hosting.repository.clone", url = url))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.clone_repository(&account, url.clone(), window, cx);
                                })),
                        )
                    };
                    let https = clone("clone-https", "HTTPS", &repository.https_url, cx);
                    let ssh = clone("clone-ssh", "SSH", &repository.ssh_url, cx);
                    row(cx)
                        .id(SharedString::from(format!("repository:{}", repository.path)))
                        .test_support()
                        .aria_label(repository.path.clone())
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().text_sm().child(repository.path.clone()))
                                .child(quiet(marks.join(" · "), cx)),
                        )
                        .children(https)
                        .children(ssh)
                });
                let rows: Vec<_> = rows.collect();
                let (next, account) = (listing.next, listing.account.clone());
                v_flex()
                    .max_h(rems(26.))
                    .overflow_y_scrollbar()
                    .when(rows.is_empty(), |this| {
                        this.child(quiet(t!("hosting.repository.none"), cx))
                    })
                    .children(self.listing.error.as_ref().map(|error| problem(error, cx)))
                    .children(rows)
                    .when_some(next, |this, next| {
                        this.child(
                            h_flex().py_2().justify_center().child(
                                Button::new("repositories-more")
                                    .small()
                                    .label(t!("hosting.more"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.list_repositories(account.clone(), next, cx);
                                    })),
                            ),
                        )
                    })
                    .into_any_element()
            }
            (None, Some(error)) => div()
                .h(rems(18.))
                .child(common::error(
                    "repositories-error",
                    error,
                    {
                        let owner = cx.entity().downgrade();
                        move |_, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                this.listing.clear();
                                cx.notify();
                            });
                        }
                    },
                    window,
                    cx,
                ))
                .into_any_element(),
            _ => div()
                .h(rems(12.))
                .child(common::loading_rows(cx))
                .into_any_element(),
        };
        v_flex()
            .gap_2()
            .child(h_flex().child(back))
            .child(body)
            .into_any_element()
    }

    fn render_ssh(&self, cx: &mut Context<Self>) -> AnyElement {
        let keys = self.keys.value.clone().unwrap_or_default();
        let rows = keys.iter().enumerate().map(|(ix, key)| {
            let public = key.public.clone();
            let mut about = vec![key.kind.clone(), key.fingerprint.clone(), key.comment.clone()];
            if key.private_missing {
                about.push(t!("hosting.ssh.private_missing"));
            }
            about.retain(|part| !part.is_empty());
            row(cx)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().font_medium().child(key.name.clone()))
                        .child(quiet(about.join(" · "), cx)),
                )
                .child(
                    Button::new(("ssh-copy", ix))
                        .small()
                        .label(t!("hosting.ssh.copy_public"))
                        .on_click(move |_, window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(public.clone()));
                            hosting::copied(window, cx);
                        }),
                )
        });
        let rows: Vec<_> = rows.collect();
        v_flex()
            .gap_3()
            .child(quiet(
                if rows.is_empty() {
                    t!("hosting.ssh.none")
                } else {
                    t!("hosting.ssh.note")
                },
                cx,
            ))
            .children(self.keys.error.as_ref().map(|error| problem(error, cx)))
            .child(v_flex().max_h(rems(18.)).overflow_y_scrollbar().children(rows))
            .children(self.render_test(cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("ssh-generate")
                            .label(t!("hosting.ssh.generate"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.generate_key(window, cx))),
                    )
                    .child(
                        Button::new("ssh-test")
                            .label(t!("hosting.ssh.test"))
                            .loading(self.tested.is_loading())
                            .on_click(cx.listener(|this, _, window, cx| this.ask_for_test(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_test(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(error) = &self.tested.error {
            return Some(problem(error, cx));
        }
        let test = self.tested.value.as_ref()?;
        let theme = cx.theme();
        let (color, title) = if test.accepted {
            (theme.success, t!("hosting.ssh.accepted", name = test.host))
        } else {
            let reason = test
                .cause
                .map(|cause| translate(&format!("hosting.cause.{}", cause.id()), &[]));
            (
                theme.danger,
                reason.unwrap_or_else(|| t!("hosting.ssh.refused", name = test.host)),
            )
        };
        let unknown = test.cause == Some(gitxium_core::diagnose::Cause::HostKeyUnknown);
        let seen = test.clone();
        Some(
            v_flex()
                .gap_1()
                .p_3()
                .rounded(theme.radius)
                .bg(theme.muted)
                .child(div().text_sm().text_color(color).child(title))
                .child(quiet(test.message.clone(), cx))
                .when_some(test.host_key.clone().filter(|_| unknown), |this, key| {
                    this.child(div().text_sm().child(t!("hosting.ssh.host_key", key = key)))
                        .child(
                            h_flex().pt_1().child(
                                Button::new("ssh-trust")
                                    .small()
                                    .label(t!("hosting.ssh.trust"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.trust(seen.clone(), cx);
                                    })),
                            ),
                        )
                })
                .into_any_element(),
        )
    }

    fn render_network(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.repo.is_none() {
            return quiet(t!("app.reason.no_repository"), cx).into_any_element();
        }
        let proxies = self.proxies.value.clone().unwrap_or_default();
        let none = proxies.is_empty();
        let rows = proxies.into_iter().enumerate().map(|(ix, (remote, proxy))| {
            let owner = cx.entity().downgrade();
            let label = match &proxy {
                Proxy::Inherit => t!("hosting.proxy.inherit"),
                Proxy::Direct => t!("hosting.proxy.direct"),
                Proxy::Custom(_) => proxy.address().unwrap_or_default(),
            };
            let name = remote.clone();
            row(cx)
                .child(div().flex_1().min_w_0().truncate().text_sm().child(remote))
                .child(
                    Button::new(("proxy", ix))
                        .small()
                        .label(label)
                        .dropdown_caret(true)
                        .dropdown_menu(move |menu, _, _| {
                            let choice = |label: String, value: Proxy| {
                                let (owner, name) = (owner.clone(), name.clone());
                                PopupMenuItem::new(label)
                                    .checked(proxy == value)
                                    .on_click(move |_, _, cx| {
                                        let (name, value) = (name.clone(), value.clone());
                                        let _ = owner.update(cx, |this, cx| this.set_proxy(name, value, cx));
                                    })
                            };
                            let (owner, name, current) = (owner.clone(), name.clone(), proxy.clone());
                            menu.item(choice(t!("hosting.proxy.inherit"), Proxy::Inherit))
                                .item(choice(t!("hosting.proxy.direct"), Proxy::Direct))
                                .item(
                                    PopupMenuItem::new(t!("hosting.proxy.custom"))
                                        .checked(matches!(current, Proxy::Custom(_)))
                                        .on_click(move |_, window, cx| {
                                            let _ = owner.update(cx, |this, cx| {
                                                this.ask_for_proxy(name.clone(), &current, window, cx);
                                            });
                                        }),
                                )
                        }),
                )
        });
        let rows: Vec<_> = rows.collect();
        v_flex()
            .gap_3()
            .child(quiet(t!("hosting.proxy.note"), cx))
            .children(self.proxies.error.as_ref().map(|error| problem(error, cx)))
            .when(none && !self.proxies.is_loading(), |this| {
                this.child(
                    h_flex().child(
                        Button::new("proxy-add-remote")
                            .label(t!("app.command.add_remote"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let Some(repo) = this.repo.clone() else {
                                    return;
                                };
                                window.close_dialog(cx);
                                window.defer(cx, move |window, cx| {
                                    commands::add_remote(&repo, false, window, cx)
                                });
                            })),
                    ),
                )
            })
            .children(rows)
            .into_any_element()
    }
}

/// The proxy to store. `None` when the address is the one that was offered: its login was left out there and must not
/// get lost by that.
fn entered(current: &Proxy, text: &str) -> Result<Option<Proxy>> {
    if current
        .without_login()
        .is_some_and(|offered| offered == text.trim())
    {
        return Ok(None);
    }
    Proxy::parse(text).map(Some)
}

fn row(cx: &App) -> gpui_kit::Div {
    h_flex()
        .py_2()
        .gap_2()
        .border_b_1()
        .border_color(cx.theme().border.opacity(0.6))
}

fn quiet(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    div()
        .min_w_0()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn problem(error: &GitError, cx: &App) -> AnyElement {
    v_flex()
        .text_sm()
        .text_color(cx.theme().danger)
        .child(crate::format::error_title(error))
        .child(quiet(error.message.clone(), cx))
        .into_any_element()
}

impl Render for ConnectionsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.section {
            Section::Accounts => self.render_accounts(window, cx),
            Section::Ssh => self.render_ssh(cx),
            Section::Network => self.render_network(cx),
        };
        v_flex()
            .id("connections")
            .test_support()
            .gap_4()
            .child(
                h_flex().child(
                    TabBar::new("connection-sections")
                        .segmented()
                        .min_w_0()
                        .small()
                        .selected_index(
                            Section::ALL
                                .iter()
                                .position(|section| *section == self.section)
                                .unwrap_or(0),
                        )
                        .children(Section::ALL.map(|section| Tab::new().label(section.title())))
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            if let Some(section) = Section::ALL.get(*ix) {
                                this.section = *section;
                                this.reload(cx);
                                cx.notify();
                            }
                        })),
                ),
            )
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_of_a_proxy_survives_when_nothing_was_changed() {
        let current = Proxy::Custom("http://me:pw@h:1".into());
        assert_eq!(current.without_login().as_deref(), Some("http://h:1"));
        assert_eq!(entered(&current, " http://h:1 ").unwrap(), None);
        assert_eq!(
            entered(&current, "http://h:2").unwrap(),
            Some(Proxy::Custom("http://h:2".into()))
        );
        assert_eq!(
            entered(&Proxy::Inherit, "h:1").unwrap(),
            Some(Proxy::Custom("http://h:1".into()))
        );
        assert!(entered(&Proxy::Inherit, "").is_err());
    }
}
