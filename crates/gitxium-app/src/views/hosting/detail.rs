//! One pull request or issue.

use gitxium_core::hosting::{CheckState, RemarkKind};
use gpui_kit::component::{Icon, notification::Notification};

use super::super::markdown;
use super::*;
use crate::{commands, state::Op, windows};

/// Characters of one description or comment that are laid out. The window would stand still for much more.
const MAX_SHOWN: usize = 100_000;

impl HostingView {
    pub(super) fn render_open(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match &self.open.value {
            Some(Opened::Pull(open)) => self.render_pull(open, window, cx),
            Some(Opened::Issue(open)) => self.render_issue(open, cx),
            None => match &self.open.error {
                Some(error) => self.render_problem(error, window, cx),
                None if self.open.is_slow() => common::loading_rows(cx),
                None if self.chosen.is_some() => div().into_any_element(),
                None => common::empty(
                    IconName::GitMerge,
                    t!("hosting.nothing_open"),
                    t!("hosting.nothing_open_hint"),
                    cx,
                ),
            },
        }
    }

    /// Fails quietly on screen otherwise: the old content stays while the new one could not be read.
    fn render_stale(&self, cx: &App) -> Option<AnyElement> {
        let error = self.open.error.as_ref()?;
        Some(
            div()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(format!(
                    "{} {}",
                    format::error_title(error),
                    format::error_hint(error)
                ))
                .into_any_element(),
        )
    }

    fn render_pull(&self, open: &OpenPull, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let pull = &open.detail.pull;
        let is_open = pull.state == PullState::Open;
        let page = self.page(&WebPage::Pull(pull.number));
        let from = match (&pull.source_project, self.place()) {
            (Some(project), Some(place)) if *project != place.project.path => {
                format!("{project}:{}", pull.source_branch)
            }
            _ => pull.source_branch.clone(),
        };
        let parts = [Part::Talk, Part::Commits, Part::Files];
        let body = match self.part {
            Part::Talk => self.render_talk(open, cx),
            Part::Commits => self.render_commits(open, cx),
            Part::Files => self.render_files(open, window, cx),
        };
        let blocked = self.sending;
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .flex_none()
                    .p_4()
                    .gap_2()
                    .child(
                        div()
                            .id("hosting-title")
                            .test_support()
                            .aria_label(pull.title.clone())
                            .font_semibold()
                            .child(format!("{} #{}", pull.title, pull.number)),
                    )
                    .child(quiet(
                        format!(
                            "{}{} · {} · {from} → {}",
                            state_name(Some(pull.state)),
                            if pull.draft {
                                format!(" ({})", t!("hosting.draft"))
                            } else {
                                String::new()
                            },
                            pull.author,
                            pull.target_branch
                        ),
                        cx,
                    ))
                    .children(self.render_stale(cx))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("pull-checkout")
                                    .small()
                                    .label(t!("hosting.checkout"))
                                    .on_click(cx.listener(|this, _, window, cx| this.check_out(window, cx))),
                            )
                            .child(
                                Button::new("pull-comment")
                                    .small()
                                    .label(t!("hosting.comment"))
                                    .disabled(blocked)
                                    .on_click(cx.listener(|this, _, window, cx| this.comment(window, cx))),
                            )
                            .child(
                                Button::new("pull-review")
                                    .small()
                                    .label(t!("hosting.review"))
                                    .disabled(blocked || !is_open)
                                    .on_click(cx.listener(|this, _, window, cx| this.review(window, cx))),
                            )
                            .child(
                                Button::new("pull-merge")
                                    .small()
                                    .label(t!("hosting.merge"))
                                    .disabled(blocked || !is_open)
                                    .on_click(cx.listener(|this, _, window, cx| this.merge(window, cx))),
                            )
                            .child(self.source_button(cx))
                            .when_some(page, |this, page| {
                                this.child(
                                    common::icon_button(
                                        "pull-web",
                                        IconName::ExternalLink,
                                        hosting::open_label(&page),
                                    )
                                    .on_click(move |_, _, cx| hosting::open(&page, cx)),
                                )
                            }),
                    )
                    .child(
                        h_flex().child(
                            TabBar::new("pull-parts")
                                .segmented()
                                .min_w_0()
                                .small()
                                .selected_index(parts.iter().position(|part| *part == self.part).unwrap_or(0))
                                .child(Tab::new().label(t!("hosting.talk")))
                                .child(Tab::new().label(t!("hosting.commits")))
                                .child(Tab::new().label(t!("hosting.files")))
                                .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                                    if let Some(part) = parts.get(*ix) {
                                        this.show_part(*part, cx);
                                    }
                                })),
                        ),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    pub(super) fn show_part(&mut self, part: Part, cx: &mut Context<Self>) {
        self.part = part;
        cx.notify();
    }

    fn render_talk(&self, open: &OpenPull, cx: &mut Context<Self>) -> AnyElement {
        let checks = match &open.checks {
            Ok(checks) if checks.is_empty() => vec![quiet(t!("hosting.no_checks"), cx).into_any_element()],
            Ok(checks) => checks
                .iter()
                .enumerate()
                .map(|(ix, check)| render_check(ix, check, cx))
                .collect(),
            Err(error) => vec![
                quiet(
                    format!("{}: {}", t!("hosting.checks_unknown"), format::error_title(error)),
                    cx,
                )
                .into_any_element(),
            ],
        };
        let more = open.more_remarks.is_some();
        v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .p_4()
                    .gap_4()
                    .child(self.render_text("pull-body", &open.detail.body, cx))
                    .when_some(open.detail.blocked.clone(), |this, reason| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().warning)
                                .child(t!("hosting.caution.not_mergeable", reason = reason)),
                        )
                    })
                    .child(
                        v_flex()
                            .gap_1()
                            .child(strong(t!("hosting.checks")))
                            .children(checks),
                    )
                    .child(strong(t!("hosting.talk")))
                    .children(self.render_remarks(&open.remarks, cx))
                    .when(more, |this| this.child(self.render_more("more-remarks", cx))),
            )
            .into_any_element()
    }

    fn render_more(&self, id: &'static str, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .p_2()
            .justify_center()
            .child(
                Button::new(id)
                    .small()
                    .label(t!("hosting.more"))
                    .loading(self.open.is_loading())
                    .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
            )
            .into_any_element()
    }

    /// Goes on with whatever part is on screen.
    fn load_more(&mut self, cx: &mut Context<Self>) {
        enum More {
            Remarks(gitxium_core::hosting::Page<Remark>),
            Commits(gitxium_core::hosting::Page<PullCommit>),
            Files(gitxium_core::hosting::Page<PullFile>),
        }
        let (Some(chosen), Some(open)) = (self.chosen.clone(), &self.open.value) else {
            return;
        };
        let part = self.part;
        let page = match open {
            Opened::Issue(open) => open.more_remarks,
            Opened::Pull(open) => match part {
                Part::Talk => open.more_remarks,
                Part::Commits => open.more_commits,
                Part::Files => open.more_files,
            },
        };
        let (Some(page), false) = (page, self.open.is_loading()) else {
            return;
        };
        let generation = self.open.begin();
        self.request(
            self.opening.clone(),
            move |client, cancel| match (chosen, part) {
                (Chosen::Issue(id), _) => client.issue_remarks(&id, page, cancel).map(More::Remarks),
                (Chosen::Pull(number), Part::Talk) => client.remarks(number, page, cancel).map(More::Remarks),
                (Chosen::Pull(number), Part::Commits) => {
                    client.commits(number, page, cancel).map(More::Commits)
                }
                (Chosen::Pull(number), Part::Files) => client.files(number, page, cancel).map(More::Files),
            },
            cx,
            move |this, result, cx| {
                if !this.open.is_current(generation) {
                    return;
                }
                let Some(mut open) = this.open.value.take() else {
                    return;
                };
                let error = match (result, &mut open) {
                    (Ok(More::Remarks(found)), Opened::Pull(open)) => {
                        open.remarks.extend(found.items);
                        open.more_remarks = found.next;
                        None
                    }
                    (Ok(More::Remarks(found)), Opened::Issue(open)) => {
                        open.remarks.extend(found.items);
                        open.more_remarks = found.next;
                        None
                    }
                    (Ok(More::Commits(found)), Opened::Pull(open)) => {
                        open.commits.extend(found.items);
                        open.more_commits = found.next;
                        None
                    }
                    (Ok(More::Files(found)), Opened::Pull(open)) => {
                        open.files.extend(found.items);
                        open.more_files = found.next;
                        None
                    }
                    (Ok(_), Opened::Issue(_)) => None,
                    (Err(error), _) => Some(error),
                };
                this.open.finish(generation, Ok(open));
                this.open.error = error;
                cx.notify();
            },
        );
        cx.notify();
    }

    fn render_commits(&self, open: &OpenPull, cx: &mut Context<Self>) -> AnyElement {
        let rows = open.commits.iter().map(|commit| {
            h_flex()
                .px_4()
                .py_2()
                .gap_3()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(format::short_id(&commit.id).to_owned()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .child(commit.subject.clone()),
                )
                .child(quiet(
                    format!("{} · {}", commit.author, format::relative(commit.time)),
                    cx,
                ))
        });
        let rows: Vec<_> = rows.collect();
        let more = open.more_commits.is_some();
        v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .children(rows)
            .when(more, |this| this.child(self.render_more("more-commits", cx)))
            .into_any_element()
    }

    fn render_files(&self, open: &OpenPull, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.patch.read(cx).path().map(str::to_owned);
        let number = open.detail.pull.number;
        let origin = self.origin(open);
        let rows = open.files.iter().map(|file| {
            let path = file.change.path.clone();
            let selected = shown.as_ref() == Some(&path);
            let (picked, origin) = (file.clone(), origin.clone());
            h_flex()
                .id(SharedString::from(format!("pull-file:{path}")))
                .test_support()
                .role(gpui_kit::Role::Button)
                .aria_label(path.clone())
                .relative()
                .px_3()
                .py_1()
                .gap_2()
                .text_sm()
                .when(selected, |this| this.bg(common::selection(cx)))
                .when(!selected, |this| {
                    let key = SharedString::from(path.clone());
                    this.child(self.file_glide.row(key.into()))
                })
                .child(common::change_badge(file.change.kind, cx))
                .child(common::path_label(&path, cx))
                .child(common::line_counts(&file.change, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let file = origin.clone().map(|origin| (picked.clone(), number, origin));
                    this.patch.update(cx, |patch, cx| patch.show(file, cx));
                    cx.notify();
                }))
        });
        let rows: Vec<_> = rows.collect();
        let more = open.more_files.is_some();
        let list = v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .children(rows)
            .when(more, |this| this.child(self.render_more("more-files", cx)));
        let split = h_resizable("pull-files-split")
            .on_resize(common::Split::PullFiles.keep())
            .child(
                resizable_panel()
                    .size(common::Split::PullFiles.size(rems(18.).to_pixels(window.rem_size()), cx))
                    .size_range(px(180.)..px(560.))
                    .child(self.file_glide.behind(list, px(0.), cx)),
            )
            .child(
                resizable_panel()
                    .size_range(px(240.)..px(10_000.))
                    .child(self.patch.clone()),
            );
        div()
            .size_full()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(split)
            .into_any_element()
    }

    fn render_issue(&self, open: &OpenIssue, cx: &mut Context<Self>) -> AnyElement {
        let issue = &open.issue;
        let page = self.page(&WebPage::Issue(&issue.id));
        let state = if issue.open {
            PullState::Open
        } else {
            PullState::Closed
        };
        let more = open.more_remarks.is_some();
        v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .p_4()
                    .gap_3()
                    .child(
                        div()
                            .id("hosting-title")
                            .test_support()
                            .aria_label(issue.title.clone())
                            .font_semibold()
                            .child(format!("{} #{}", issue.title, issue.id)),
                    )
                    .child(quiet(
                        format!("{} · {}", state_name(Some(state)), issue.author),
                        cx,
                    ))
                    .children(self.render_stale(cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("issue-branch")
                                    .small()
                                    .label(t!("hosting.issue_branch"))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.branch_from_issue(window, cx)),
                                    ),
                            )
                            .child(
                                Button::new("issue-comment")
                                    .small()
                                    .label(t!("hosting.comment"))
                                    .disabled(self.sending)
                                    .on_click(cx.listener(|this, _, window, cx| this.comment(window, cx))),
                            )
                            .child(self.source_button(cx))
                            .when_some(page, |this, page| {
                                this.child(
                                    common::icon_button(
                                        "issue-web",
                                        IconName::ExternalLink,
                                        hosting::open_label(&page),
                                    )
                                    .on_click(move |_, _, cx| hosting::open(&page, cx)),
                                )
                            }),
                    )
                    .child(self.render_text("issue-body", &issue.body, cx))
                    .children(self.render_remarks(&open.remarks, cx))
                    .when(more, |this| this.child(self.render_more("more-remarks", cx))),
            )
            .into_any_element()
    }

    /// Asks for the name of the local branch, then downloads exactly what is on screen.
    fn check_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::dialogs::{Field, Prompt, prompt};
        let (Some(Opened::Pull(open)), Some(place)) = (&self.open.value, self.place().cloned()) else {
            return;
        };
        let pull = open.detail.pull.clone();
        let same = pull.source_project.as_deref() == Some(place.project.path.as_str());
        let source_branch = same.then(|| pull.source_branch.clone());
        let name = source_branch
            .clone()
            .unwrap_or_else(|| format!("pr/{}", pull.number));
        let (repo, dir) = (self.repo.clone(), hosting::config_dir(cx));
        prompt(
            Prompt {
                title: t!("hosting.checkout_title", number = pull.number),
                note: Some(t!(
                    "hosting.checkout_note",
                    id = format::short_id(&pull.head),
                    remote = place.remote
                )),
                fields: vec![Field::new(t!("app.branch.name")).value(name)],
                toggles: Vec::new(),
                submit: t!("hosting.checkout"),
            },
            window,
            cx,
            move |answers, _, cx| {
                let wanted = gitxium_core::hosting::PullCheckout {
                    remote: place.remote.clone(),
                    platform: place.project.platform,
                    number: pull.number,
                    head: pull.head.clone(),
                    source_branch: source_branch.clone(),
                    branch: answers.text(0).to_owned(),
                };
                let (dir, project) = (dir.clone(), place.project.clone());
                let op = Op {
                    undoable: true,
                    ..Op::network("pull.checkout")
                };
                repo.update(cx, |state, cx| {
                    state
                        .run(op, cx, move |repo, cancel, progress| {
                            let login = hosting::git_login(&dir, &project)?;
                            repo.check_out_pull(&wanted, login.as_ref(), cancel, progress)
                        })
                        .detach();
                });
            },
        );
    }

    fn branch_from_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::dialogs::{Field, Prompt, prompt};
        let Some(Opened::Issue(open)) = &self.open.value else {
            return;
        };
        let current = self
            .repo
            .read(cx)
            .status()
            .and_then(|status| status.branch.clone());
        let repo = self.repo.clone();
        prompt(
            Prompt {
                title: t!("hosting.issue_branch"),
                note: Some(t!(
                    "hosting.issue_branch_note",
                    name = current.unwrap_or_else(|| "HEAD".to_owned())
                )),
                fields: vec![Field::new(t!("app.branch.name")).value(open.issue.branch_name())],
                toggles: Vec::new(),
                submit: t!("app.common.create"),
            },
            window,
            cx,
            move |answers, _, cx| {
                let name = answers.text(0).to_owned();
                commands::run(&repo, Op::new("branch.create"), cx, move |repo| {
                    repo.create_branch(&name, None, true)
                });
            },
        );
    }

    /// A description. Its button is for the comments as well.
    fn render_text(&self, id: &'static str, text: &str, cx: &mut Context<Self>) -> AnyElement {
        if text.trim().is_empty() {
            return quiet(t!("hosting.no_description"), cx).into_any_element();
        }
        render_clipped(id.into(), text, self.source, cx)
    }

    fn render_remarks(&self, remarks: &[Remark], cx: &App) -> Vec<AnyElement> {
        let remarks = remarks.iter().enumerate();
        remarks
            .map(|(ix, remark)| render_remark(ix, remark, self.source, cx))
            .collect()
    }

    fn source_button(&self, cx: &mut Context<Self>) -> Button {
        let toggle = cx.listener(|this, _, _, cx| {
            this.source ^= true;
            cx.notify();
        });
        markdown::source_button("hosting-source", self.source, toggle).small()
    }

    pub(super) fn tell(&self, notice: Notification, cx: &mut App) {
        windows::tell(&self.repo, notice, cx);
    }
}

/// The beginning of a text that may be shown, and whether that is not all of it.
fn clip(text: &str) -> (&str, bool) {
    let text = text.trim();
    match text.char_indices().nth(MAX_SHOWN) {
        Some((end, _)) => (&text[..end], true),
        None => (text, false),
    }
}

fn render_clipped(id: SharedString, text: &str, source: bool, cx: &App) -> AnyElement {
    let (shown, cut) = clip(text);
    v_flex()
        .id(id.clone())
        .test_support()
        .aria_label(shown.to_owned())
        .gap_1()
        .child(if source {
            div()
                .id(SharedString::from(format!("{id}:source")))
                .test_support()
                .text_sm()
                .child(shown.to_owned())
                .into_any_element()
        } else {
            markdown::formatted(SharedString::from(format!("{id}:text")), shown)
        })
        .when(cut, |this| {
            this.child(quiet(t!("hosting.text_cut", count = MAX_SHOWN), cx))
        })
        .into_any_element()
}

fn render_remark(ix: usize, remark: &Remark, source: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let verdict = match remark.kind {
        RemarkKind::Comment => None,
        RemarkKind::Approved => Some((theme.success, t!("hosting.approved"))),
        RemarkKind::ChangesRequested => Some((theme.danger, t!("hosting.changes_requested"))),
        RemarkKind::Dismissed => Some((theme.muted_foreground, t!("hosting.dismissed"))),
    };
    let place = remark.path.as_ref().map(|path| match remark.line {
        Some(line) => format!("{path}:{line}"),
        None => path.clone(),
    });
    v_flex()
        .p_3()
        .gap_1()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .child(div().font_medium().child(remark.author.clone()))
                .children(verdict.map(|(color, text)| div().text_color(color).child(text)))
                .child(quiet(format::relative(remark.time), cx))
                .children(place.map(|place| quiet(place, cx).truncate())),
        )
        .when(!remark.body.trim().is_empty(), |this| {
            this.child(render_clipped(
                format!("remark:{ix}").into(),
                &remark.body,
                source,
                cx,
            ))
        })
        .into_any_element()
}

fn render_check(ix: usize, check: &Check, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (icon, color, word) = match check.state {
        CheckState::Passed => (IconName::CircleCheck, theme.success, t!("hosting.check.passed")),
        CheckState::Failed => (IconName::CircleX, theme.danger, t!("hosting.check.failed")),
        CheckState::Pending => (IconName::Clock, theme.warning, t!("hosting.check.pending")),
        CheckState::Skipped => (
            IconName::Minus,
            theme.muted_foreground,
            t!("hosting.check.skipped"),
        ),
    };
    let link = check
        .link
        .as_deref()
        .and_then(gitxium_core::hosting::address::safe_link)
        .map(str::to_owned);
    h_flex()
        .gap_2()
        .text_sm()
        .child(Icon::new(icon).small().text_color(color))
        .child(div().min_w_0().truncate().child(check.name.clone()))
        .child(quiet(format!("{word} {}", check.summary), cx))
        .when_some(link, |this, link| {
            // The address is chosen by a third party, so it can be seen first
            let button = common::icon_button(("check-link", ix), IconName::ExternalLink, link.clone());
            this.child(button.xsmall().on_click(move |_, _, cx| hosting::open(&link, cx)))
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn very_long_texts_are_cut_between_characters() {
        assert_eq!(clip(" short \n"), ("short", false));
        let exact = "日".repeat(MAX_SHOWN);
        assert_eq!(clip(&exact), (exact.as_str(), false));
        let (shown, cut) = (format!("{exact}x"), true);
        assert_eq!(clip(&shown), (exact.as_str(), cut));
    }
}
