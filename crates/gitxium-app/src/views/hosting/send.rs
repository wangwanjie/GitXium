//! Sending something to a platform: write, look at the preview, agree, send once.

use std::rc::Rc;

use gitxium_core::{
    hosting::{
        Caution, LineComment, MergeMethod, NewPull, Verdict, Write, WritePreview,
        write::{takes_line_comments, verdicts},
    },
    model::RefKind,
};
use gpui_kit::component::{WindowExt as _, button::ButtonVariant, notification::Notification};

use super::{
    compose::{Compose, Composed},
    *,
};
use crate::{dialogs::git_output, views::annotations, windows};

/// Something to send, with the remarks that go along and are done with afterwards.
#[derive(Clone)]
struct Outgoing {
    write: Write,
    remarks: Vec<u64>,
}

impl From<Write> for Outgoing {
    fn from(write: Write) -> Self {
        Self {
            write,
            remarks: vec![],
        }
    }
}

impl HostingView {
    /// Where a text is kept until it was really sent.
    fn draft_key(&self, about: &str) -> String {
        let project = self.place().map_or("", |place| place.project.path.as_str());
        format!("{project} {about}")
    }

    fn write_text(
        &mut self,
        about: &str,
        spec: Compose,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl Fn(&Composed) -> Outgoing + 'static,
    ) {
        let key = self.draft_key(about);
        let draft = self
            .repo
            .read(cx)
            .hosting_drafts
            .get(&key)
            .cloned()
            .unwrap_or_default();
        let spec = Compose {
            text: spec
                .text
                .map(|(label, value)| (label, if draft.is_empty() { value } else { draft })),
            ..spec
        };
        let (owner, repo, kept) = (cx.entity().downgrade(), self.repo.clone(), key.clone());
        compose::open(
            spec,
            window,
            cx,
            move |text, cx| {
                repo.update(cx, |state, _| {
                    if text.trim().is_empty() {
                        state.hosting_drafts.remove(&kept);
                    } else {
                        state.hosting_drafts.insert(kept.clone(), text);
                    }
                });
            },
            move |composed, _, cx| {
                let outgoing = build(&composed);
                let _ = owner.update(cx, |this, cx| this.prepare(outgoing, key.clone(), cx));
            },
        );
    }

    pub(super) fn comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chosen) = self.chosen.clone() else {
            return;
        };
        let name = match &chosen {
            Chosen::Pull(number) => format!("#{number}"),
            Chosen::Issue(id) => format!("#{id}"),
        };
        let spec = Compose {
            title: t!("hosting.comment_title", name = name),
            text: Some((t!("hosting.text"), String::new())),
            needs_text: true,
            submit: t!("hosting.preview"),
            ..Compose::default()
        };
        self.write_text(&format!("comment {name}"), spec, window, cx, move |composed| {
            let body = composed.text.clone();
            match &chosen {
                Chosen::Pull(number) => Write::CommentPull {
                    number: *number,
                    body,
                },
                Chosen::Issue(id) => Write::CommentIssue { id: id.clone(), body },
            }
            .into()
        });
    }

    pub(super) fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Opened::Pull(open)), Some(place)) = (&self.open.value, self.place()) else {
            return;
        };
        let (number, head, platform) = (
            open.detail.pull.number,
            open.detail.pull.head.clone(),
            place.project.platform,
        );
        let source = patch::source(number);
        // The same number exists in every project, and lines move with every push
        let origin = self.origin(open);
        let (ids, remarks): (Vec<u64>, Vec<LineComment>) = self
            .repo
            .read(cx)
            .annotations
            .iter()
            .filter(|known| {
                known.remark.source == source
                    && known.remark.origin.is_some()
                    && known.remark.origin == origin
            })
            .map(|known| {
                let remark = &known.remark;
                let comment = LineComment {
                    path: remark.path.clone(),
                    line: remark.end,
                    old: remark.old,
                    body: remark.text.clone(),
                };
                (known.id, comment)
            })
            .unzip();
        let verdicts = verdicts(platform);
        let own = takes_line_comments(platform);
        let spec = Compose {
            title: t!("hosting.review_title", number = number),
            note: Some(t!("hosting.review_note", id = format::short_id(&head))),
            text: Some((t!("hosting.text"), String::new())),
            needs_text: true,
            choices: verdicts.iter().map(|verdict| verdict_name(*verdict)).collect(),
            // Elsewhere an approval has no text of its own; where it has one, it may stay empty
            silent: if own {
                vec![]
            } else {
                verdicts
                    .iter()
                    .position(|verdict| *verdict == Verdict::Approve)
                    .into_iter()
                    .collect()
            },
            toggle: (!remarks.is_empty())
                .then(|| (t!("hosting.review_remarks", count = remarks.len()), true)),
            submit: t!("hosting.preview"),
            ..Compose::default()
        };
        self.write_text(&format!("review #{number}"), spec, window, cx, move |composed| {
            let verdict = verdicts.get(composed.choice).copied().unwrap_or(Verdict::Comment);
            let taken = if composed.toggle { remarks.clone() } else { vec![] };
            let mut body = composed.text.clone();
            let lines = if own {
                taken
            } else {
                // The text is the only place left for them
                for remark in &taken {
                    body.push_str(&format!("\n\n`{}:{}` {}", remark.path, remark.line, remark.body));
                }
                vec![]
            };
            Outgoing {
                write: Write::Review {
                    number,
                    verdict,
                    body: body.trim().to_owned(),
                    head: head.clone(),
                    lines,
                },
                remarks: if composed.toggle { ids.clone() } else { vec![] },
            }
        });
    }

    pub(super) fn merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Opened::Pull(open)) = &self.open.value else {
            return;
        };
        let (number, head) = (open.detail.pull.number, open.detail.pull.head.clone());
        let methods = open.detail.methods.clone();
        let spec = Compose {
            title: t!("hosting.merge_title", number = number),
            note: Some(t!("hosting.merge_note")),
            choices: methods.iter().map(|method| method_name(*method)).collect(),
            submit: t!("hosting.preview"),
            ..Compose::default()
        };
        self.write_text(&format!("merge #{number}"), spec, window, cx, move |composed| {
            Write::Merge {
                number,
                method: methods
                    .get(composed.choice)
                    .copied()
                    .unwrap_or(MergeMethod::Merge),
                head: head.clone(),
            }
            .into()
        });
    }

    pub fn new_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.place().cloned() else {
            return;
        };
        let state = self.repo.read(cx);
        let Some(branch) = state.status().and_then(|status| status.branch.clone()) else {
            window.push_notification(Notification::warning(t!("app.reason.detached")), cx);
            return;
        };
        let refs = state.refs.value.clone().unwrap_or_default();
        let remote = |name: &str| {
            let full = format!("{}/{name}", place.remote);
            refs.of_kind(RefKind::RemoteBranch).any(|info| info.name == full)
        };
        if !remote(&branch) {
            // The platform can only compare what it has
            window.push_notification(Notification::warning(t!("hosting.push_first", name = branch)), cx);
            return;
        }
        let base = ["main", "master", "develop"]
            .into_iter()
            .find(|name| *name != branch && remote(name))
            .unwrap_or_default();
        let subject = refs.head().map(|info| info.target.clone());
        let title = subject
            .and_then(|id| {
                // The tip is at the top; nobody wants to wait for a search through everything
                let mut newest = state.history.value.as_ref()?.iter().take(200);
                Some(newest.find(|row| row.id() == id)?.subject().to_owned())
            })
            .unwrap_or_default();
        let spec = Compose {
            title: t!("hosting.new_pull_title", name = branch),
            note: Some(t!("hosting.new_pull_note", project = place.project.path)),
            lines: vec![
                (t!("hosting.pull_title"), title),
                (t!("hosting.pull_target"), base.to_owned()),
            ],
            text: Some((t!("hosting.pull_text"), String::new())),
            toggle: Some((t!("hosting.pull_draft"), false)),
            submit: t!("hosting.preview"),
            ..Compose::default()
        };
        self.write_text(&format!("new {branch}"), spec, window, cx, move |composed| {
            let line = |ix: usize| composed.lines.get(ix).cloned().unwrap_or_default();
            Write::CreatePull(NewPull {
                title: line(0),
                body: composed.text.clone(),
                source_branch: branch.clone(),
                source_project: None,
                target_branch: line(1),
                draft: composed.toggle,
            })
            .into()
        });
    }

    /// Asks the platform what this would affect and shows it.
    fn prepare(&mut self, outgoing: Outgoing, draft: String, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        self.sending = true;
        let asked = outgoing.write.clone();
        self.request(
            Cancel::new(),
            move |client, cancel| client.preview(&asked, cancel),
            cx,
            move |this, result, cx| {
                this.sending = false;
                cx.notify();
                let owner = cx.entity().downgrade();
                windows::present(&this.repo, cx, move |window, cx| match result {
                    Ok(preview) => confirm(preview, window, cx, move |preview, _, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            this.send(outgoing.clone(), preview.state.clone(), draft.clone(), cx);
                        });
                    }),
                    Err(error) => crate::dialogs::show_error(error, window, cx),
                });
            },
        );
        cx.notify();
    }

    fn send(&mut self, outgoing: Outgoing, shown: String, draft: String, cx: &mut Context<Self>) {
        // A double click on the button of the preview must not send it twice
        if self.sending {
            return;
        }
        self.sending = true;
        let Outgoing { write, remarks } = outgoing;
        self.request(
            Cancel::new(),
            move |client, cancel| client.perform(&write, &shown, cancel),
            cx,
            move |this, result, cx| {
                this.sending = false;
                cx.notify();
                match result {
                    Ok(done) => {
                        this.repo.update(cx, |state, _| {
                            state.hosting_drafts.remove(&draft);
                            // At once, so that the next review cannot take them along again
                            state.annotations.retain(|known| !remarks.contains(&known.id));
                        });
                        if !remarks.is_empty() {
                            annotations::change(&this.repo, cx, move |repo| {
                                repo.remove_annotations(&remarks)
                            });
                        }
                        let page = done.page.clone();
                        let notice = Notification::success(t!("hosting.sent"));
                        let notice = match page {
                            Some(page) => notice.action(move |_, _, _| {
                                let page = page.clone();
                                Button::new("open-sent")
                                    .small()
                                    .label(hosting::open_label(&page))
                                    .on_click(move |_, _, cx| hosting::open(&page, cx))
                            }),
                            None => notice,
                        };
                        this.tell(notice, cx);
                        if let Some(number) = done.number {
                            this.chosen = Some(Chosen::Pull(number));
                        }
                        this.load_list(1, cx);
                        this.load_open(cx);
                    }
                    Err(error) => {
                        if error.code == ErrorCode::StalePlan {
                            this.load_open(cx);
                        }
                        windows::present(&this.repo, cx, move |window, cx| {
                            crate::dialogs::show_error(error, window, cx);
                        });
                    }
                }
            },
        );
        cx.notify();
    }
}

fn verdict_name(verdict: Verdict) -> String {
    match verdict {
        Verdict::Comment => t!("hosting.verdict.comment"),
        Verdict::Approve => t!("hosting.verdict.approve"),
        Verdict::RequestChanges => t!("hosting.verdict.request_changes"),
    }
}

fn method_name(method: MergeMethod) -> String {
    match method {
        MergeMethod::Merge => t!("hosting.method.merge"),
        MergeMethod::Squash => t!("hosting.method.squash"),
        MergeMethod::Rebase => t!("hosting.method.rebase"),
    }
}

fn caution(caution: &Caution) -> String {
    match caution {
        Caution::Published => t!("hosting.caution.published"),
        Caution::FailedChecks { count } => t!("hosting.caution.failed_checks", count = count),
        Caution::PendingChecks { count } => t!("hosting.caution.pending_checks", count = count),
        Caution::UnknownChecks => t!("hosting.checks_unknown"),
        Caution::Draft => t!("hosting.caution.draft"),
        Caution::NotMergeable { reason } => t!("hosting.caution.not_mergeable", reason = reason),
        Caution::Unguarded => t!("hosting.caution.unguarded"),
    }
}

/// Shows who sends what to where. The button names the action; the focus starts on "Cancel".
fn confirm(
    preview: WritePreview,
    window: &mut Window,
    cx: &mut App,
    agreed: impl Fn(&WritePreview, &mut Window, &mut App) + 'static,
) {
    let (title, button) = match preview.action {
        "pull.create" => (t!("hosting.confirm.create"), t!("hosting.confirm.create_button")),
        "pull.merge" => (t!("hosting.confirm.merge"), t!("hosting.merge")),
        "pull.review" => (t!("hosting.confirm.review"), t!("hosting.confirm.send")),
        _ => (t!("hosting.confirm.comment"), t!("hosting.confirm.send")),
    };
    let mut content = preview.content.clone();
    if preview.action == "pull.merge" {
        let method = MergeMethod::ALL.into_iter().find(|method| method.id() == content);
        content = method.map(method_name).unwrap_or(content);
    }
    for line in &preview.lines {
        content.push_str(&format!("\n\n{}:{}\n{}", line.path, line.line, line.body));
    }
    let content: SharedString = content.trim().to_owned().into();
    let (preview, agreed) = (Rc::new(preview), Rc::new(agreed));
    window.open_alert_dialog(cx, move |alert, window, cx| {
        let rows = [
            (
                t!("hosting.confirm.to"),
                format!("{} · {}", preview.host, preview.project),
            ),
            (t!("hosting.confirm.as"), preview.login.clone()),
            (t!("hosting.confirm.target"), preview.target.clone()),
        ];
        let verdict = preview
            .verdict
            .map(|verdict| (t!("hosting.confirm.verdict"), verdict_name(verdict)));
        let draft = preview.draft.map(|draft| {
            let state = if draft {
                t!("hosting.draft")
            } else {
                t!("hosting.confirm.ready")
            };
            (t!("hosting.confirm.state"), state)
        });
        let muted = cx.theme().muted_foreground;
        let (preview, agreed) = (preview.clone(), agreed.clone());
        alert
            .entrance(crate::motion::DIALOG)
            .confirm()
            .width(rems(38.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(
                v_flex()
                    .gap_3()
                    .text_sm()
                    .children(rows.into_iter().chain(verdict).chain(draft).map(|(label, text)| {
                        h_flex()
                            .items_start()
                            .gap_3()
                            .child(div().w(rems(5.5)).flex_none().text_color(muted).child(label))
                            .child(div().flex_1().min_w_0().child(text))
                    }))
                    .when(!content.is_empty(), |this| {
                        this.child(git_output(content.clone(), cx))
                    })
                    .children(preview.cautions.iter().map(|known| {
                        let color = match known {
                            Caution::Published => muted,
                            _ => cx.theme().warning,
                        };
                        div().text_color(color).child(caution(known))
                    })),
            )
            .ok_text(button.clone())
            .ok_variant(ButtonVariant::Danger)
            .cancel_text(t!("app.common.cancel"))
            .on_ok(move |_, window, cx| {
                let (preview, agreed) = (preview.clone(), agreed.clone());
                window.defer(cx, move |window, cx| agreed(&preview, window, cx));
                true
            })
    });
}
