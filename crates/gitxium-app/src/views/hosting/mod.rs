//! Pull requests and issues of the project on its hosting platform. Everything shown here was written by others, see
//! `views::markdown` for how it is formatted; everything sent is shown in full and confirmed first.

pub mod compose;
mod detail;
mod patch;
mod send;

use std::sync::Arc;

use gitxium_core::{
    ErrorCode, GitError, Result,
    annotate::Origin,
    hosting::{
        Check, Client, Filter, Hosted, Issue, Pull, PullCommit, PullDetail, PullFile, PullState, Remark,
        WebPage,
    },
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        resizable::{h_resizable, resizable_panel},
        scroll::ScrollableElement as _,
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

pub use self::patch::PatchView;
use serde::{Deserialize, Serialize};

use super::{common, connections, glide::Glide};
use crate::{
    format,
    hosting::{self, Connections},
    icons::IconName,
    state::{Load, RepoEvent, RepoState, repo::SLOW_AFTER},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Pulls,
    Issues,
}

/// What one list shows and where it goes on.
struct Listing {
    pulls: Vec<Pull>,
    issues: Vec<Issue>,
    next: Option<u32>,
}

/// One pull request with everything that is read at once.
struct OpenPull {
    detail: PullDetail,
    checks: Result<Vec<Check>>,
    remarks: Vec<Remark>,
    more_remarks: Option<u32>,
    commits: Vec<PullCommit>,
    more_commits: Option<u32>,
    files: Vec<PullFile>,
    more_files: Option<u32>,
}

struct OpenIssue {
    issue: Issue,
    remarks: Vec<Remark>,
    more_remarks: Option<u32>,
}

enum Opened {
    Pull(Box<OpenPull>),
    Issue(OpenIssue),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Chosen {
    Pull(u64),
    Issue(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Part {
    #[default]
    Talk,
    Commits,
    Files,
}

/// What is listed, and what is open next to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostingLook {
    kind: Kind,
    /// `None` lists all states.
    state: Option<PullState>,
    search: String,
    remote: Option<String>,
    chosen: Option<Chosen>,
    part: Part,
    source: bool,
}

impl Default for HostingLook {
    fn default() -> Self {
        Self {
            kind: Kind::default(),
            state: Some(PullState::Open),
            search: String::new(),
            remote: None,
            chosen: None,
            part: Part::default(),
            source: false,
        }
    }
}

pub struct HostingView {
    list_glide: Glide,
    file_glide: Glide,
    repo: Entity<RepoState>,
    focus: FocusHandle,
    active: bool,
    kind: Kind,
    state: Option<PullState>,
    search: Entity<InputState>,
    /// The projects of the remotes; the first one is the default.
    places: Load<Vec<Hosted>>,
    remote: Option<String>,
    /// Kept between requests, because opening it may ask for the keychain.
    client: Option<Arc<Client>>,
    list: Load<Listing>,
    listing: Cancel,
    chosen: Option<Chosen>,
    /// What is chosen comes from the last session and has to be read once the project is known.
    returning: bool,
    open: Load<Opened>,
    opening: Cancel,
    part: Part,
    patch: Entity<PatchView>,
    /// Texts as they were typed instead of formatted.
    source: bool,
    /// Something is being sent; a second click must not send it again.
    sending: bool,
    _subscriptions: Vec<Subscription>,
}

impl HostingView {
    pub fn new(
        repo: Entity<RepoState>,
        look: &HostingLook,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("hosting.search"))
                .default_value(look.search.clone())
                .clean_on_escape()
        });
        let subscriptions = vec![
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                // Every search is a request, so it waits for Enter
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.load_list(1, cx);
                }
            }),
            cx.observe_global::<Connections>(|this, cx| this.reconnect(cx)),
            // Taking back or repeating a change may bring another proxy
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
                if matches!(event, RepoEvent::Finished(done) if matches!(done.op.name, "undo" | "redo")) {
                    this.client = None;
                    cx.notify();
                }
            }),
        ];
        let patch = cx.new(|cx| PatchView::new(repo.clone(), cx));
        Self {
            repo,
            list_glide: Glide::default(),
            file_glide: Glide::default(),
            focus: cx.focus_handle(),
            active: false,
            kind: look.kind,
            state: look.state,
            search,
            places: Load::default(),
            remote: look.remote.clone(),
            client: None,
            list: Load::default(),
            listing: Cancel::new(),
            returning: look.chosen.is_some(),
            chosen: look.chosen.clone(),
            open: Load::default(),
            opening: Cancel::new(),
            part: look.part,
            patch,
            source: look.source,
            sending: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn look(&self, cx: &App) -> HostingLook {
        HostingLook {
            kind: self.kind,
            state: self.state,
            search: self.search.read(cx).value().to_string(),
            remote: self.remote.clone(),
            chosen: self.chosen.clone(),
            part: self.part,
            source: self.source,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn search(&self, window: &mut Window, cx: &mut App) {
        use gpui_kit::Focusable as _;
        self.search.read(cx).focus_handle(cx).focus(window, cx);
    }

    /// Asks the platform only while the page is on screen.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        let opened = active && !self.active;
        self.active = active;
        if opened {
            self.reload(cx);
        } else if !active {
            self.listing.cancel();
            self.opening.cancel();
        }
    }

    pub fn show(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        if kind == Kind::Issues && self.state == Some(PullState::Merged) {
            self.state = Some(PullState::Closed);
        }
        self.forget_open();
        self.list.clear();
        if self.active {
            self.load_list(1, cx);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn show_files(&mut self, cx: &mut Context<Self>) {
        self.show_part(Part::Files, cx);
    }

    #[cfg(test)]
    pub fn is_connected(&self) -> bool {
        self.client.is_some()
    }

    #[cfg(test)]
    pub fn patch_view(&self) -> Entity<PatchView> {
        self.patch.clone()
    }

    fn forget_open(&mut self) {
        self.opening.cancel();
        self.chosen = None;
        self.returning = false;
        self.open.clear();
    }

    /// An account or a proxy changed, maybe in another window: nothing may go on with the old token.
    fn reconnect(&mut self, cx: &mut Context<Self>) {
        self.client = None;
        self.listing.cancel();
        self.opening.cancel();
        if self.active {
            self.reload(cx);
        }
    }

    /// Looks at the remotes and accounts again, then at the list.
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.client = None;
        let generation = self.places.begin();
        let (repo, dir) = (self.repo.read(cx).repo.clone(), hosting::config_dir(cx));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.find_hosted(&dir, None, &Cancel::new()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.places.finish(generation, result) {
                    return;
                }
                cx.notify();
                if this.place().is_some() {
                    this.load_list(1, cx);
                    if std::mem::take(&mut this.returning) {
                        this.load_open(cx);
                    }
                }
            });
        })
        .detach();
    }

    fn place(&self) -> Option<&Hosted> {
        let places = self.places.value.as_ref()?;
        let named = places
            .iter()
            .find(|place| Some(&place.remote) == self.remote.as_ref());
        named.or(places.first())
    }

    /// What a remark on the open pull request belongs to.
    fn origin(&self, open: &OpenPull) -> Option<Origin> {
        let project = &self.place()?.project;
        Some(Origin {
            base: project.base.clone(),
            project: project.path.clone(),
            head: open.detail.pull.head.clone(),
        })
    }

    fn page(&self, page: &WebPage) -> Option<String> {
        self.place()?.project.page(page)
    }

    /// Runs a request with the client of the chosen project, which is made on first use.
    fn request<T: Send + 'static>(
        &self,
        cancel: Cancel,
        work: impl FnOnce(&Client, &Cancel) -> Result<T> + Send + 'static,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<T>, &mut Context<Self>) + 'static,
    ) {
        let Some(place) = self.place().cloned() else {
            return;
        };
        let (repo, dir, known) = (
            self.repo.read(cx).repo.clone(),
            hosting::config_dir(cx),
            self.client.clone(),
        );
        let made_for = (place.clone(), Connections::current(cx));
        let work = cx.background_spawn(async move {
            let client = match known {
                Some(client) => client,
                None => match Client::for_remote(&repo, &place, &dir, hosting::keys()) {
                    Ok(client) => Arc::new(client),
                    Err(error) => return (None, Err(error)),
                },
            };
            let result = work(&client, &cancel);
            (Some(client), result)
        });
        cx.spawn(async move |this, cx| {
            let (client, result) = work.await;
            let _ = this.update(cx, |this, cx| {
                let (place, connections) = &made_for;
                let current = this.place() == Some(place) && Connections::current(cx) == *connections;
                if this.client.is_none() && current {
                    this.client = client;
                }
                done(this, result, cx);
            });
        })
        .detach();
    }

    fn load_list(&mut self, page: u32, cx: &mut Context<Self>) {
        self.listing.cancel();
        self.listing = Cancel::new();
        if page == 1 {
            self.list.clear();
        }
        let generation = self.list.begin();
        let (kind, search) = (self.kind, self.search.read(cx).value().to_string());
        let filter = Filter {
            state: self.state,
            author: None,
            text: Some(search),
        };
        self.request(
            self.listing.clone(),
            move |client, cancel| match kind {
                Kind::Pulls => client.pulls(&filter, page, cancel).map(|found| Listing {
                    pulls: found.items,
                    issues: vec![],
                    next: found.next,
                }),
                Kind::Issues => client.issues(&filter, page, cancel).map(|found| Listing {
                    pulls: vec![],
                    issues: found.items,
                    next: found.next,
                }),
            },
            cx,
            move |this, result, cx| {
                let earlier = this.list.value.take();
                let result = match (result, earlier) {
                    (Ok(mut found), Some(mut earlier)) => {
                        // Something may have moved to the next page while the first one was read
                        found
                            .pulls
                            .retain(|pull| earlier.pulls.iter().all(|known| known.number != pull.number));
                        found
                            .issues
                            .retain(|issue| earlier.issues.iter().all(|known| known.id != issue.id));
                        earlier.pulls.extend(found.pulls);
                        earlier.issues.extend(found.issues);
                        earlier.next = found.next;
                        Ok(earlier)
                    }
                    (Ok(found), None) => Ok(found),
                    (Err(error), earlier) => {
                        this.list.value = earlier;
                        Err(error)
                    }
                };
                if this.list.finish(generation, result) {
                    cx.notify();
                }
            },
        );
        self.mark_slow_later(move |this| this.list.mark_slow(generation), cx);
        cx.notify();
    }

    fn mark_slow_later(&self, mark: impl Fn(&mut Self) -> bool + 'static, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if mark(this) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose(&mut self, chosen: Chosen, cx: &mut Context<Self>) {
        if self.chosen.as_ref() == Some(&chosen) && self.open.error.is_none() {
            return;
        }
        self.part = Part::default();
        self.returning = false;
        self.open.clear();
        self.patch.update(cx, |patch, cx| patch.show(None, cx));
        self.chosen = Some(chosen);
        self.load_open(cx);
    }

    /// Reads what is chosen again; what is on screen stays until the answer is there.
    fn load_open(&mut self, cx: &mut Context<Self>) {
        let Some(chosen) = self.chosen.clone() else {
            return;
        };
        self.opening.cancel();
        self.opening = Cancel::new();
        let generation = self.open.begin();
        self.request(
            self.opening.clone(),
            move |client, cancel| match chosen {
                Chosen::Pull(number) => {
                    read_pull(client, number, cancel).map(|pull| Opened::Pull(Box::new(pull)))
                }
                Chosen::Issue(id) => {
                    let issue = client.issue(&id, cancel)?;
                    let remarks = client.issue_remarks(&id, 1, cancel)?;
                    Ok(Opened::Issue(OpenIssue {
                        issue,
                        remarks: remarks.items,
                        more_remarks: remarks.next,
                    }))
                }
            },
            cx,
            move |this, result, cx| {
                if this.open.finish(generation, result) {
                    this.patch.update(cx, |patch, cx| patch.show(None, cx));
                    cx.notify();
                }
            },
        );
        self.mark_slow_later(move |this| this.open.mark_slow(generation), cx);
        cx.notify();
    }

    fn set_state(&mut self, state: Option<PullState>, cx: &mut Context<Self>) {
        self.state = state;
        self.load_list(1, cx);
    }

    fn set_remote(&mut self, remote: String, cx: &mut Context<Self>) {
        self.remote = Some(remote);
        self.client = None;
        self.forget_open();
        self.load_list(1, cx);
    }

    // ---- Rendering ----

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let places = self.places.value.clone().unwrap_or_default();
        let current = self.place().cloned();
        let kinds = [Kind::Pulls, Kind::Issues];
        let project = current.as_ref().map(|place| {
            let label = format!("{} · {}", place.project.platform.name(), place.project.path);
            let current = place.remote.clone();
            let several = places.len() > 1;
            let button = Button::new("hosting-remote").small().ghost().label(label);
            if !several {
                return button.into_any_element();
            }
            let owner = owner.clone();
            button
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, _| {
                    places.iter().fold(menu, |menu, place| {
                        let (owner, remote) = (owner.clone(), place.remote.clone());
                        let label = format!("{} · {}", place.remote, place.project.path);
                        menu.item(
                            PopupMenuItem::new(label)
                                .checked(place.remote == current)
                                .on_click(move |_, _, cx| {
                                    let _ = owner.update(cx, |this, cx| this.set_remote(remote.clone(), cx));
                                }),
                        )
                    })
                })
                .into_any_element()
        });
        let page = self.page(&match self.kind {
            Kind::Pulls => WebPage::Pulls,
            Kind::Issues => WebPage::Issues,
        });
        h_flex()
            .h_10()
            .flex_none()
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                TabBar::new("hosting-kinds")
                    .segmented()
                    .min_w_0()
                    .small()
                    .selected_index(kinds.iter().position(|kind| *kind == self.kind).unwrap_or(0))
                    .child(Tab::new().label(t!("hosting.pulls")))
                    .child(Tab::new().label(t!("hosting.issues")))
                    .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                        if let Some(kind) = kinds.get(*ix) {
                            this.show(*kind, cx);
                        }
                    })),
            )
            .children(project)
            .child(div().flex_1())
            .when(self.kind == Kind::Pulls && current.is_some(), |this| {
                this.child(
                    Button::new("new-pull")
                        .small()
                        .label(t!("hosting.new_pull"))
                        .disabled(self.sending)
                        .on_click(cx.listener(|this, _, window, cx| this.new_pull(window, cx))),
                )
            })
            .when_some(page, |this, page| {
                this.child(
                    common::icon_button("hosting-web", IconName::ExternalLink, hosting::open_label(&page))
                        .on_click(move |_, _, cx| hosting::open(&page, cx)),
                )
            })
            .child(
                common::icon_button("hosting-refresh", IconName::RefreshCw, t!("app.command.refresh"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reload(cx);
                        this.load_open(cx);
                    })),
            )
            .into_any_element()
    }

    fn render_filter(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let mut states = vec![Some(PullState::Open), Some(PullState::Closed), None];
        if self.kind == Kind::Pulls {
            states.insert(1, Some(PullState::Merged));
        }
        let current = self.state;
        h_flex()
            .p_2()
            .gap_2()
            .child(div().flex_1().min_w_0().child(Input::new(&self.search).small()))
            .child(
                Button::new("hosting-state")
                    .small()
                    .label(state_name(current))
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        states.iter().fold(menu, |menu, state| {
                            let (owner, state) = (owner.clone(), *state);
                            menu.item(
                                PopupMenuItem::new(state_name(state))
                                    .checked(state == current)
                                    .on_click(move |_, _, cx| {
                                        let _ = owner.update(cx, |this, cx| this.set_state(state, cx));
                                    }),
                            )
                        })
                    }),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        chosen: Chosen,
        title: &str,
        about: String,
        marks: Vec<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.chosen.as_ref() == Some(&chosen);
        let id = match &chosen {
            Chosen::Pull(number) => format!("pull:{number}"),
            Chosen::Issue(id) => format!("issue:{id}"),
        };
        let key = SharedString::from(id);
        v_flex()
            .id(key.clone())
            .test_support()
            .role(gpui_kit::Role::Button)
            .relative()
            .aria_label(title.to_owned())
            .w_full()
            .px_3()
            .py_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.6))
            .when(selected, |this| this.bg(common::selection(cx)))
            .when(!selected, |this| this.child(self.list_glide.row(key.into())))
            .child(div().text_sm().child(title.to_owned()))
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        std::iter::once(about)
                            .chain(marks)
                            .collect::<Vec<_>>()
                            .join(" · "),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.choose(chosen.clone(), cx)))
            .into_any_element()
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(list) = &self.list.value else {
            return match &self.list.error {
                Some(error) => self.render_problem(error, window, cx),
                None if self.list.is_slow() => common::loading_rows(cx),
                None => div().into_any_element(),
            };
        };
        let pulls = list.pulls.iter().map(|pull| {
            let about = format!(
                "#{} · {} · {}",
                pull.number,
                pull.author,
                format::relative(pull.updated)
            );
            let mut marks = vec![];
            if pull.draft {
                marks.push(t!("hosting.draft"));
            }
            if self.state.is_none() {
                marks.push(state_name(Some(pull.state)));
            }
            marks.extend(pull.labels.clone());
            self.render_row(Chosen::Pull(pull.number), &pull.title, about, marks, cx)
        });
        let mut rows: Vec<_> = pulls.collect();
        for issue in &list.issues {
            let about = format!(
                "#{} · {} · {}",
                issue.id,
                issue.author,
                format::relative(issue.updated.max(issue.created))
            );
            rows.push(self.render_row(
                Chosen::Issue(issue.id.clone()),
                &issue.title,
                about,
                issue.labels.clone(),
                cx,
            ));
        }
        let next = list.next;
        if rows.is_empty() && next.is_none() {
            let icon = match self.kind {
                Kind::Pulls => IconName::GitMerge,
                Kind::Issues => IconName::CircleAlert,
            };
            return common::empty(icon, t!("hosting.empty"), t!("hosting.empty_hint"), cx);
        }
        let list = v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .children(rows)
            .when_some(self.list.error.clone(), |this, error| {
                this.child(
                    div()
                        .p_3()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(format::error_title(&error)),
                )
            })
            .when_some(next, |this, next| {
                this.child(
                    h_flex().p_3().justify_center().child(
                        Button::new("hosting-more")
                            .small()
                            .label(t!("hosting.more"))
                            .loading(self.list.is_loading())
                            .on_click(cx.listener(move |this, _, _, cx| this.load_list(next, cx))),
                    ),
                )
            });
        self.list_glide.behind(list, px(0.), cx).into_any_element()
    }

    /// A failure with the place where it can be fixed.
    fn render_problem(&self, error: &GitError, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let signed_out = matches!(
            error.code,
            ErrorCode::AuthFailed | ErrorCode::NotFound | ErrorCode::NotPermitted
        );
        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().child(common::error(
                "hosting-error",
                error,
                move |_, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.reload(cx);
                        this.load_open(cx);
                    });
                },
                window,
                cx,
            )))
            .when(signed_out, |this| {
                this.child(
                    h_flex()
                        .p_4()
                        .justify_center()
                        .child(accounts_button("hosting-accounts-again")),
                )
            })
            .into_any_element()
    }
}

fn accounts_button(id: &'static str) -> Button {
    Button::new(id)
        .small()
        .label(t!("hosting.account.manage"))
        .on_click(|_, window, cx| connections::open(connections::Section::Accounts, window, cx))
}

/// Everything about one pull request. A platform without checks must not keep the rest away.
fn read_pull(client: &Client, number: u64, cancel: &Cancel) -> Result<OpenPull> {
    let detail = client.pull(number, cancel)?;
    let remarks = client.remarks(number, 1, cancel)?;
    let commits = client.commits(number, 1, cancel)?;
    let files = client.files(number, 1, cancel)?;
    Ok(OpenPull {
        checks: client.checks(&detail.pull.head, cancel),
        detail,
        remarks: remarks.items,
        more_remarks: remarks.next,
        commits: commits.items,
        more_commits: commits.next,
        files: files.items,
        more_files: files.next,
    })
}

fn state_name(state: Option<PullState>) -> String {
    match state {
        Some(PullState::Open) => t!("hosting.state.open"),
        Some(PullState::Merged) => t!("hosting.state.merged"),
        Some(PullState::Closed) => t!("hosting.state.closed"),
        None => t!("hosting.state.all"),
    }
}

impl Render for HostingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(cx);
        let body = match self.place() {
            None if self.places.error.is_some() => match self.places.error.clone() {
                Some(error) => self.render_problem(&error, window, cx),
                None => div().into_any_element(),
            },
            None if self.places.value.is_none() => div().into_any_element(),
            None => common::empty_with(
                IconName::Globe,
                t!("hosting.no_place"),
                t!("hosting.no_place_hint"),
                Some(accounts_button("hosting-accounts")),
                cx,
            ),
            Some(place) if !place.project.platform.has_api() => {
                let open = place.project.page(&WebPage::Pulls).map(|page| {
                    Button::new("hosting-web-only")
                        .label(hosting::open_label(&page))
                        .on_click(move |_, _, cx| hosting::open(&page, cx))
                });
                common::empty_with(
                    IconName::Globe,
                    t!("hosting.web_only", name = place.project.platform.name()),
                    t!("hosting.web_only_hint"),
                    open,
                    cx,
                )
            }
            Some(_) => h_resizable("pulls-split")
                .on_resize(common::Split::Pulls.keep())
                .child(
                    resizable_panel()
                        .size(common::Split::Pulls.size(rems(22.).to_pixels(window.rem_size()), cx))
                        .size_range(px(220.)..px(640.))
                        .child(
                            v_flex()
                                .size_full()
                                .child(self.render_filter(cx))
                                .child(div().flex_1().min_h_0().child(self.render_list(window, cx))),
                        ),
                )
                .child(
                    resizable_panel()
                        .size_range(px(300.)..px(10_000.))
                        .child(self.render_open(window, cx)),
                )
                .into_any_element(),
        };
        v_flex()
            .id("hosting-view")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
    }
}

fn quiet(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    div()
        .min_w_0()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn strong(text: impl Into<SharedString>) -> gpui_kit::Div {
    div().text_sm().font_medium().child(text.into())
}
