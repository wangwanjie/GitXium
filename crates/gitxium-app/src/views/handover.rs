//! Tasks in other folders and branches: what is on record, what the author says, and taking parts of it.

use std::{collections::HashSet, path::PathBuf, rc::Rc, sync::Arc};

use gitxium_core::{
    GitError, Result,
    handover::{CheckResult, Content, Decision, Note, Piece, Task, TaskFile, TaskSource, TaskSummary},
    journal::{Changed, Step},
    model::{DiffSource, LineSelection, Oid, RefKind},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        resizable::{h_resizable, resizable_panel},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use super::{
    common,
    diff_pane::{DiffPane, DiffTarget, Elsewhere, TakePart},
    glide::Glide,
    journal::{actor_icon, actor_name, as_planned},
    period::{self, Period},
};
use crate::{
    actions::{
        perform, registry,
        target::{Object, Target},
    },
    commands::{self, CompareEnd},
    format,
    icons::IconName,
    settings::settings,
    state::{Load, RepoEvent, RepoState, patch::PreparedDiff, repo::SLOW_AFTER},
};

/// Rows per list; nobody picks single files out of more.
const SHOWN: usize = 300;

/// Which side of the last commit of a task a file is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Committed,
    Uncommitted,
}

type FileKey = (Part, String);

pub struct HandoverView {
    repo: Entity<RepoState>,
    active: bool,
    tasks: Load<Arc<Vec<TaskSummary>>>,
    period: Period,
    /// Fixed when the period was chosen.
    since: i64,
    selected: Option<String>,
    task: Load<Arc<Task>>,
    commits: HashSet<Oid>,
    files: HashSet<FileKey>,
    open: Option<FileKey>,
    diff: Entity<DiffPane>,
    task_glide: Glide,
    /// By `Part`, as both lists are on screen at once.
    file_glides: [Glide; 2],
}

impl HandoverView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
            // Files here decide which parts are the same already
            if matches!(event, RepoEvent::Refs | RepoEvent::Journal | RepoEvent::Status) {
                this.reload(cx);
            }
        })
        .detach();
        let diff = cx.new(|cx| DiffPane::new(repo.clone(), cx).readonly());
        Self {
            repo,
            task_glide: Glide::default(),
            file_glides: Default::default(),
            active: false,
            tasks: Load::default(),
            period: Period::Any,
            since: Period::Any.start(),
            selected: None,
            task: Load::default(),
            commits: HashSet::new(),
            files: HashSet::new(),
            open: None,
            diff,
        }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        let opened = active && !self.active;
        self.active = active;
        if opened {
            self.reload(cx);
        }
    }

    /// Reads the list again, and the selected task after it.
    fn reload(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        let Some(generation) = self.tasks.begin_or_queue() else {
            return;
        };
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.tasks().map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.tasks.finish(generation, result) {
                    return;
                }
                cx.notify();
                this.keep_selection(cx);
                if this.tasks.take_again() {
                    this.reload(cx);
                }
            });
        })
        .detach();
        Self::mark_slow_later(|this| &mut this.tasks, generation, cx);
    }

    fn keep_selection(&mut self, cx: &mut Context<Self>) {
        let Some(tasks) = self.tasks.value.clone() else {
            return;
        };
        // Somebody came back to this task, which counts more than the filter
        let hidden = |task: &TaskSummary| self.selected.as_ref() == Some(&task.id) && !self.lists(task);
        if tasks.iter().any(hidden) {
            self.period = Period::Any;
            self.since = Period::Any.start();
        }
        let known = |id: &String| tasks.iter().any(|task| task.id == *id);
        if self.selected.as_ref().is_some_and(known) {
            if let Some(generation) = self.task.begin_or_queue() {
                self.load_task(generation, cx);
            }
        } else {
            let first = tasks.iter().find(|task| self.lists(task));
            self.select(first.map(|task| task.id.clone()), cx);
        }
    }

    /// Whether something happened there within the chosen period.
    fn lists(&self, task: &TaskSummary) -> bool {
        task.last_active >= self.since
    }

    fn set_period(&mut self, period: Period, cx: &mut Context<Self>) {
        self.period = period;
        self.since = period.start();
        cx.notify();
        let Some(tasks) = self.tasks.value.clone() else {
            return;
        };
        let mut listed = tasks.iter().filter(|task| self.lists(task));
        let stays = listed
            .clone()
            .any(|task| self.selected.as_ref() == Some(&task.id));
        if !stays {
            let first = listed.next().map(|task| task.id.clone());
            self.select(first, cx);
        }
    }

    pub fn selected(&self) -> Option<String> {
        self.selected.clone()
    }

    pub fn period(&self) -> Period {
        self.period
    }

    /// Goes back to a task, which is read together with the list.
    pub fn unpack(&mut self, selected: Option<String>, period: Period) {
        self.selected = selected;
        self.period = period;
        self.since = period.start();
    }

    /// Finds in the open diff. Returns whether there is one.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.open.is_some() {
            self.diff.update(cx, |diff, cx| diff.search(window, cx));
        }
        self.open.is_some()
    }

    pub fn select(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.selected == id && self.task.value.is_some() {
            return;
        }
        self.selected = id;
        self.task.clear();
        self.commits.clear();
        self.files.clear();
        self.close_file(cx);
        if self.selected.is_some() {
            let generation = self.task.begin();
            self.load_task(generation, cx);
        }
        cx.notify();
    }

    fn load_task(&mut self, generation: u64, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.task(&id).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| this.install(generation, result, cx));
        })
        .detach();
        Self::mark_slow_later(|this| &mut this.task, generation, cx);
    }

    fn install(&mut self, generation: u64, result: Result<Arc<Task>>, cx: &mut Context<Self>) {
        if !self.task.finish(generation, result) {
            return;
        }
        cx.notify();
        if let Some(task) = self.task.value.clone() {
            // What is gone from the task must not be taken by a selection made earlier
            self.commits
                .retain(|id| task.commits.iter().any(|commit| commit.id == *id));
            self.files
                .retain(|(part, path)| find(&task, *part, path).is_some());
            match self.open.clone() {
                Some((part, path)) if find(&task, part, &path).is_some() => {
                    self.show_file(part, path, cx);
                }
                Some(_) => self.close_file(cx),
                None => {}
            }
        }
        if self.task.take_again()
            && let Some(generation) = self.task.begin_or_queue()
        {
            self.load_task(generation, cx);
        }
    }

    fn mark_slow_later<T: 'static>(
        slot: fn(&mut Self) -> &mut Load<T>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if slot(this).mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn close_file(&mut self, cx: &mut Context<Self>) {
        self.open = None;
        self.diff.update(cx, |diff, cx| diff.show(None, cx));
    }

    fn show_file(&mut self, part: Part, path: String, cx: &mut Context<Self>) {
        let Some(task) = &self.task.value else {
            return;
        };
        let (folder, source) = match (part, &task.base) {
            (Part::Committed, Some(base)) => (
                None,
                DiffSource::Range {
                    from: base.id.clone(),
                    to: task.summary.head.clone(),
                    three_dot: false,
                },
            ),
            (Part::Committed, None) => return,
            (Part::Uncommitted, _) => (task.summary.folder.clone(), DiffSource::Worktree),
        };
        self.open = Some((part, path.clone()));
        let takes = !task.summary.here && source_of(task, part).is_some();
        let owner = cx.entity().downgrade();
        let elsewhere = Elsewhere {
            folder,
            take: takes.then(|| -> TakePart {
                Rc::new(move |lines, shown, window, cx| {
                    let _ = owner.update(cx, |this, cx| this.take_lines(lines, &shown, window, cx));
                })
            }),
        };
        self.diff.update(cx, |diff, cx| {
            diff.show_elsewhere(elsewhere, DiffTarget { source, path }, cx);
        });
        cx.notify();
    }

    fn take_lines(
        &mut self,
        lines: LineSelection,
        shown: &PreparedDiff,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((part, path)) = self
            .open
            .clone()
            .filter(|(_, path)| *path == shown.file().change.path)
        {
            self.take(part, &[path], Some((lines, shown)), window, cx);
        }
    }

    /// Takes whole files, or a part of one together with the diff it was chosen in.
    fn take(
        &self,
        part: Part,
        paths: &[String],
        lines: Option<(LineSelection, &PreparedDiff)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(task) = &self.task.value else {
            return;
        };
        let Some(source) = source_of(task, part) else {
            return;
        };
        let (lines, seen) = match lines {
            Some((lines, shown)) => (Some(lines), shown.file().hunks.clone()),
            None => (None, Vec::new()),
        };
        let pieces: Vec<Piece> = paths
            .iter()
            .filter_map(|path| find(task, part, path))
            .map(|file| Piece {
                path: file.change.path.clone(),
                old_path: file.change.old_path.clone(),
                part: lines.clone(),
                seen: seen.clone(),
            })
            .collect();
        commands::accept_pieces(&self.repo, task.summary.id.clone(), source, pieces, window, cx);
    }

    /// Chosen files of one part, in the order they are listed.
    fn chosen(&self, task: &Task, part: Part) -> Vec<String> {
        files_of(task, part)
            .iter()
            .map(|file| file.change.path.clone())
            .filter(|path| self.files.contains(&(part, path.clone())))
            .collect()
    }

    fn render_list(&self, tasks: &[TaskSummary], cx: &mut Context<Self>) -> AnyElement {
        let listed: Vec<&TaskSummary> = tasks.iter().filter(|task| self.lists(task)).collect();
        let hidden = tasks.len() - listed.len();
        let rows: Vec<_> = listed
            .into_iter()
            .map(|task| {
                let theme = cx.theme();
                let selected = self.selected.as_ref() == Some(&task.id);
                let title = task.id.clone();
                let id = task.id.clone();
                let place = match (&task.folder, task.here) {
                    (_, true) => t!("app.handover.here"),
                    (Some(folder), _) => folder.file_name().map_or_else(
                        || folder.display().to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    ),
                    (None, _) => t!("app.handover.no_folder"),
                };
                let origin = if task.agent_seen {
                    t!("app.handover.agent_seen")
                } else {
                    t!("app.handover.no_agent")
                };
                v_flex()
                    .id(SharedString::from(format!("task:{}", task.id)))
                    .test_support()
                    .role(gpui_kit::Role::ListItem)
                    .aria_label(title.clone())
                    .aria_selected(selected)
                    .relative()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.6))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(common::selection(cx)))
                    .when(!selected, |this| {
                        this.child(self.task_glide.row(title.clone().into()))
                    })
                    .child(div().text_sm().font_medium().truncate().child(title))
                    .child(
                        v_flex()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .children(claimed_title(task).map(|title| div().truncate().child(title)))
                            .child(div().truncate().child(place))
                            .child(div().truncate().child(origin))
                            .children(
                                task.reply
                                    .as_ref()
                                    .filter(|_| task.decision_holds)
                                    .and_then(decision)
                                    .map(|decision| div().child(commands::decision_name(decision))),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.select(Some(id.clone()), cx)))
            })
            .collect();
        let owner = cx.entity().downgrade();
        let period = period::picker("tasks-period", self.period, move |period, _, cx| {
            let _ = owner.update(cx, |this, cx| this.set_period(period, cx));
        });
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .p_2()
                    .gap_1()
                    .child(
                        div().flex_1().min_w_0().child(
                            Button::new("new-task")
                                .small()
                                .icon(IconName::FolderPlus)
                                .label(t!("app.handover.new_title"))
                                .on_click(|_, window, cx| perform(&registry::NEW_TASK, None, window, cx)),
                        ),
                    )
                    .child(
                        // Files in other folders are not watched
                        common::icon_button("tasks-refresh", IconName::RefreshCw, t!("app.handover.refresh"))
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            )
            .child(h_flex().flex_none().px_2().pb_2().child(period))
            .child(
                div().flex_1().min_h_0().child(
                    self.task_glide.behind(
                        v_flex()
                            .id("task-list")
                            .role(gpui_kit::Role::List)
                            .size_full()
                            .overflow_y_scrollbar()
                            .children(rows)
                            .when(hidden > 0, |this| {
                                this.child(
                                    quiet(t!("app.handover.older_tasks", count = hidden), cx)
                                        .id("tasks-older")
                                        .test_support()
                                        .px_3()
                                        .py_2(),
                                )
                            }),
                        px(0.),
                        cx,
                    ),
                ),
            )
            .into_any_element()
    }

    fn render_task(&self, task: &Arc<Task>, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let summary = &task.summary;
        let base = match &task.base {
            Some(base) => t!(
                "app.handover.starts_at",
                id = format::short_id(&base.id),
                subject = base.subject
            ),
            None => t!("app.handover.no_base"),
        };
        let mut place = vec![base];
        if let Some(folder) = summary.folder.as_ref().filter(|_| !summary.here) {
            place.push(folder.display().to_string());
        }
        v_flex()
            .id("task-details")
            .test_support()
            .size_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .p_4()
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().font_medium().child(summary.id.clone()))
                            .children(claimed_title(summary).map(|title| quiet(title, cx)))
                            .children(
                                place
                                    .into_iter()
                                    .map(|line| div().text_xs().text_color(muted).child(line)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(match summary.uncommitted {
                                        Some(_) => t!(
                                            "app.handover.counts",
                                            commits = task.commit_count,
                                            files = task.uncommitted.len()
                                        ),
                                        None => t!("app.worktree.unknown"),
                                    }),
                            ),
                    )
                    .child(self.render_actions(task, cx))
                    .when(summary.here, |this| {
                        this.child(
                            div()
                                .id("task-mixed")
                                .test_support()
                                .text_sm()
                                .child(t!("app.handover.mixed")),
                        )
                    })
                    .child(render_notes(task, cx))
                    .child(self.render_commits(task, cx))
                    .children(self.render_files(task, Part::Committed, cx))
                    .children(self.render_files(task, Part::Uncommitted, cx))
                    .child(render_steps(task, cx)),
            )
            .into_any_element()
    }

    fn render_actions(&self, task: &Arc<Task>, cx: &mut Context<Self>) -> AnyElement {
        let id = task.summary.id.clone();
        let reply = |button: Button, decision: Option<Decision>| {
            let (repo, id) = (self.repo.clone(), id.clone());
            button.small().on_click(move |_, window, cx| {
                commands::reply_to_task(&repo, id.clone(), decision, window, cx);
            })
        };
        let simple = settings(cx).simple;
        let commits: Vec<Oid> = task
            .commits
            .iter()
            .filter(|commit| self.commits.contains(&commit.id))
            .map(|commit| commit.id.clone())
            .collect();
        // Named as it is now, so that a branch that moved meanwhile is refused
        let whole = self.repo.read(cx).refs.value.as_ref().and_then(|refs| {
            refs.of_kind(RefKind::LocalBranch)
                .find(|info| Some(&info.name) == task.summary.branch.as_ref())
                .map(|info| Target::new(&self.repo, Object::of_ref(info)))
        });
        let receive = !task.summary.here;
        // Simple mode has no comparison of any two versions
        let compared = task.base.as_ref().filter(|_| !simple).map(|base| {
            let end = match whole.as_ref().map(|target| &target.object) {
                Some(Object::Ref { info, .. }) => CompareEnd::reference(info),
                _ => CompareEnd::commit(&task.summary.head),
            };
            (CompareEnd::commit(&base.id), end)
        });
        h_flex()
            .flex_wrap()
            .gap_2()
            .when_some(
                whole.filter(|_| receive && task.commit_count > 0),
                |this, target| {
                    this.child(
                        Button::new("task-take-all")
                            .small()
                            .primary()
                            .label(t!("app.handover.take_all"))
                            .on_click(move |_, window, cx| {
                                perform(&registry::INTEGRATE, Some(target.clone()), window, cx);
                            }),
                    )
                },
            )
            .when(receive && !simple && !commits.is_empty(), |this| {
                let target = Target::new(&self.repo, Object::Commits(commits.clone()));
                this.child(
                    Button::new("task-take-commits")
                        .small()
                        .label(t!("app.handover.take_commits", count = commits.len()))
                        .on_click(move |_, window, cx| {
                            perform(&registry::CHERRY_PICK, Some(target.clone()), window, cx);
                        }),
                )
            })
            .when_some(compared, |this, (from, to)| {
                let repo = self.repo.clone();
                this.child(
                    Button::new("task-compare")
                        .small()
                        .icon(IconName::Columns2)
                        .label(t!("app.handover.compare"))
                        .on_click(move |_, _, cx| commands::compare(&repo, from.clone(), to.clone(), cx)),
                )
            })
            .child(reply(
                Button::new("task-changes").label(t!("app.handover.ask_changes")),
                Some(Decision::ChangesWanted),
            ))
            .child(reply(
                Button::new("task-accepted")
                    .ghost()
                    .label(t!("app.handover.mark_accepted")),
                Some(Decision::Accepted),
            ))
            .child(reply(
                Button::new("task-decline")
                    .ghost()
                    .label(t!("app.handover.decline")),
                Some(Decision::Declined),
            ))
            .child(reply(
                Button::new("task-note").ghost().label(t!("app.handover.reply")),
                None,
            ))
            .when_some(
                task.summary.folder.clone().filter(|_| receive),
                |this, folder: PathBuf| {
                    this.child(
                        Button::new("task-open")
                            .small()
                            .ghost()
                            .label(t!("app.handover.open_folder"))
                            .on_click(move |_, window, cx| {
                                let target = Target::outside(Object::Project(folder.clone()));
                                perform(&registry::OPEN_PROJECT, Some(target), window, cx);
                            }),
                    )
                },
            )
            .into_any_element()
    }

    fn render_commits(&self, task: &Arc<Task>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let simple = settings(cx).simple;
        let rows: Vec<_> = task
            .commits
            .iter()
            .map(|commit| {
                let id = commit.id.clone();
                let subject = match commit.subject.as_str() {
                    "" => t!("app.history.no_subject"),
                    subject => subject.to_owned(),
                };
                let origin = match &commit.origin {
                    Some(origin) => t!("app.handover.recorded", actor = actor_name(origin.actor)),
                    None => t!("app.handover.no_agent"),
                };
                let shown = Target::new(&self.repo, Object::Commit(id.clone()));
                h_flex()
                    .id(SharedString::from(format!("task-commit:{id}")))
                    .test_support()
                    .role(gpui_kit::Role::ListItem)
                    .aria_label(format!("{subject}, {origin}"))
                    .py_1()
                    .gap_2()
                    .text_sm()
                    .when(!simple && !task.summary.here, |this| {
                        let picked = id.clone();
                        this.child(
                            Checkbox::new("pick")
                                .checked(self.commits.contains(&id))
                                .accessibility_label(t!("app.handover.select", name = subject))
                                .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                    if *checked {
                                        this.commits.insert(picked.clone());
                                    } else {
                                        this.commits.remove(&picked);
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground)
                            .child(format::short_id(&id).to_owned()),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(subject))
                    .when(commit.taken, |this| {
                        this.child(quiet(t!("app.handover.taken"), cx).text_color(theme.success))
                    })
                    .child(quiet(origin, cx))
                    .when(!simple, |this| {
                        this.child(
                            common::icon_button(
                                "show",
                                IconName::GitCommitHorizontal,
                                t!("app.handover.show_commit"),
                            )
                            .xsmall()
                            .on_click(move |_, window, cx| {
                                perform(&registry::SHOW_COMMIT, Some(shown.clone()), window, cx);
                            }),
                        )
                    })
            })
            .collect();
        section(t!("app.handover.commits"), None, cx)
            .children(rows)
            .children(rest(task.commit_count, task.commits.len(), cx))
            .into_any_element()
    }

    fn render_files(&self, task: &Arc<Task>, part: Part, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files = files_of(task, part);
        if files.is_empty() {
            return None;
        }
        let takes = !task.summary.here && source_of(task, part).is_some();
        let (title, hint) = match part {
            Part::Committed => (t!("app.handover.files"), None),
            Part::Uncommitted if takes => (
                t!("app.handover.uncommitted"),
                Some(t!("app.handover.uncommitted_hint")),
            ),
            Part::Uncommitted if !task.summary.here => (
                t!("app.handover.uncommitted"),
                Some(t!("app.handover.blocked_files")),
            ),
            Part::Uncommitted => (t!("app.handover.uncommitted"), None),
        };
        let name = match part {
            Part::Committed => "c",
            Part::Uncommitted => "u",
        };
        let rows: Vec<_> = files
            .iter()
            .take(SHOWN)
            .map(|file| {
                let key = (part, file.change.path.clone());
                let (opened, picked) = (key.clone(), key.clone());
                h_flex()
                    .id(SharedString::from(format!("task-file:{name}:{}", key.1)))
                    .test_support()
                    .role(gpui_kit::Role::ListItem)
                    .aria_label(key.1.clone())
                    .relative()
                    .py_1()
                    .gap_2()
                    .text_sm()
                    .cursor_pointer()
                    .map(|this| {
                        if self.open.as_ref() == Some(&key) {
                            this.bg(common::selection(cx))
                        } else {
                            let key = SharedString::from(format!("{name}:{}", key.1));
                            this.child(self.file_glides[part as usize].row(key.into()))
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_file(opened.0, opened.1.clone(), cx);
                    }))
                    .when(takes, |this| {
                        this.child(
                            Checkbox::new("pick")
                                .checked(self.files.contains(&key))
                                .accessibility_label(t!("app.handover.select", name = key.1))
                                .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                    cx.stop_propagation();
                                    if *checked {
                                        this.files.insert(picked.clone());
                                    } else {
                                        this.files.remove(&picked);
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(common::change_badge(file.change.kind, cx))
                    .child(common::path_label(&file.change.path, cx))
                    .when(file.same_here, |this| {
                        this.child(quiet(t!("app.handover.same_here"), cx).text_color(cx.theme().success))
                    })
                    .child(common::line_counts(&file.change, cx))
            })
            .collect();
        let chosen = self.chosen(task, part);
        Some(
            section(title, hint, cx)
                .child(
                    v_flex()
                        .relative()
                        .child(
                            self.file_glides[part as usize].layer(cx.theme().list_hover, cx.theme().radius),
                        )
                        .children(rows),
                )
                .children(rest(files.len(), files.len().min(SHOWN), cx))
                .when(takes && !chosen.is_empty(), |this| {
                    this.child(
                        h_flex().pt_1().child(
                            Button::new(("task-take-files", part as usize))
                                .small()
                                .label(t!("app.handover.take_files", count = chosen.len()))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.take(part, &chosen, None, window, cx);
                                })),
                        ),
                    )
                })
                .into_any_element(),
        )
    }
}

fn files_of(task: &Task, part: Part) -> &[TaskFile] {
    match part {
        Part::Committed => &task.files,
        Part::Uncommitted => &task.uncommitted,
    }
}

fn find<'a>(task: &'a Task, part: Part, path: &str) -> Option<&'a TaskFile> {
    files_of(task, part).iter().find(|file| file.change.path == path)
}

/// Exactly the content on screen; `None` when it cannot be taken.
fn source_of(task: &Task, part: Part) -> Option<TaskSource> {
    Some(match part {
        Part::Committed => TaskSource::Committed {
            from: task.base.as_ref()?.id.clone(),
            to: task.summary.head.clone(),
        },
        Part::Uncommitted => TaskSource::Uncommitted {
            folder: task.summary.folder.clone()?,
            content: task.content.clone()?,
        },
    })
}

/// What the author calls the task. Never the heading itself: it could claim anything.
fn claimed_title(task: &TaskSummary) -> Option<String> {
    let note = task.statement.as_ref()?;
    let title = &note.statement()?.title;
    Some(t!(
        "app.handover.says_title",
        actor = actor_name(note.actor),
        title = title
    ))
}

fn decision(note: &Note) -> Option<Decision> {
    match &note.body {
        Content::Reply { decision, .. } => *decision,
        Content::Statement(_) => None,
    }
}

fn quiet(text: String, cx: &App) -> gpui_kit::Div {
    div()
        .flex_none()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

fn section(title: String, hint: Option<String>, cx: &App) -> gpui_kit::Div {
    v_flex()
        .child(div().text_sm().font_medium().child(title))
        .children(hint.map(|hint| quiet(hint, cx)))
}

fn rest(count: usize, shown: usize, cx: &App) -> Option<gpui_kit::Div> {
    (count > shown).then(|| quiet(t!("app.handover.more", count = count - shown), cx))
}

/// The latest notes of both sides. Statements keep their own box, apart from what
/// GitXium found out itself.
fn render_notes(task: &Task, cx: &App) -> AnyElement {
    let theme = cx.theme();
    /// Earlier answers matter next to a new statement, but not the whole past.
    const NOTES: usize = 10;
    let latest = task.notes.iter().rposition(|note| note.statement().is_some());
    let notes = &task.notes[task.notes.len().saturating_sub(NOTES)..];
    let boxes = notes.iter().map(|note| {
        let mut lines = vec![];
        let heading = match &note.body {
            Content::Statement(statement) => {
                lines.push(statement.title.clone());
                lines.extend(Some(statement.summary.clone()).filter(|text| !text.is_empty()));
                lines.extend(statement.checks.iter().map(|check| match check.result {
                    CheckResult::Passed => t!("app.handover.says_passed", name = check.name),
                    CheckResult::Failed => t!("app.handover.says_failed", name = check.name),
                    CheckResult::NotRun => t!("app.handover.says_not_run", name = check.name),
                }));
                if statement.unfinished.is_empty() {
                    lines.push(t!("app.handover.nothing_unfinished"));
                }
                lines.extend(
                    statement
                        .unfinished
                        .iter()
                        .map(|text| t!("app.handover.unfinished", text = text)),
                );
                t!("app.handover.statement", actor = actor_name(note.actor))
            }
            Content::Reply { decision, text } => {
                lines.extend(decision.map(commands::decision_name));
                lines.extend(Some(text.clone()).filter(|text| !text.is_empty()));
                t!("app.handover.your_note")
            }
        };
        v_flex()
            .id(SharedString::from(format!("task-note:{}", note.id)))
            .test_support()
            .aria_label(format!("{heading}\n{}", lines.join("\n")))
            .p_3()
            .gap_1()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .text_sm()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Icon::new(actor_icon(note.actor))
                            .size_4()
                            .text_color(theme.muted_foreground),
                    )
                    .child(quiet(format!("{heading} · {}", format::relative(note.time)), cx)),
            )
            .children(lines.into_iter().map(|line| div().child(line)))
    });
    v_flex()
        .gap_2()
        .when(latest.is_none(), |this| {
            this.child(quiet(t!("app.handover.no_statement"), cx))
        })
        .children(boxes)
        .when(task.changed_since == Some(true), |this| {
            this.child(
                div()
                    .id("task-changed-since")
                    .test_support()
                    .text_sm()
                    .text_color(theme.warning)
                    .child(t!("app.handover.changed_since")),
            )
        })
        .when(latest.is_some() && task.changed_since.is_none(), |this| {
            this.child(quiet(t!("app.handover.changed_unknown"), cx))
        })
        .into_any_element()
}

fn render_steps(task: &Task, cx: &App) -> AnyElement {
    let rows = task
        .steps
        .steps
        .iter()
        .rev()
        .take(SHOWN)
        .map(|step| render_step(step, cx));
    section(t!("app.handover.steps"), None, cx)
        .when(task.steps.steps.is_empty(), |this| {
            this.child(quiet(t!("app.handover.no_steps"), cx))
        })
        .children(rows)
        .when(task.steps.truncated, |this| {
            this.child(quiet(t!("app.handover.older_steps"), cx))
        })
        .into_any_element()
}

/// One recorded step, and below it what changed before it without a record.
fn render_step(step: &Step, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let entry = &step.entry;
    let note = if !step.finished {
        Some(t!("app.handover.interrupted"))
    } else if entry.undone_by.is_some() {
        Some(t!("app.journal.undone"))
    } else if !entry.success {
        Some(t!("app.journal.failed"))
    } else {
        None
    };
    let files = |id: &'static str, text: String, changed: &Changed| {
        let mut names = changed.paths.join("\n");
        if changed.count > changed.paths.len() {
            names.push_str("\n…");
        }
        let names: SharedString = names.into();
        quiet(text, cx)
            .id(id)
            .tooltip(move |window, cx| Tooltip::new(names.clone()).build(window, cx))
    };
    v_flex()
        .id(SharedString::from(format!("task-step:{}", entry.id)))
        .test_support()
        .py_1()
        .text_sm()
        .child(
            h_flex()
                .gap_2()
                .child(
                    Icon::new(actor_icon(entry.actor))
                        .size_4()
                        .text_color(theme.muted_foreground),
                )
                .child(div().flex_none().child(format::action(&entry.action, cx)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(entry.target.clone()),
                )
                .children(note.map(|note| quiet(note, cx).text_color(theme.warning)))
                .when(step.files.count > 0, |this| {
                    let text = t!("app.handover.step_files", count = step.files.count);
                    this.child(files("files", text, &step.files))
                })
                .children(as_planned(entry, cx))
                .child(quiet(actor_name(entry.actor), cx))
                .child(quiet(format::relative(entry.time), cx)),
        )
        .when(step.outside.count > 0, |this| {
            let text = t!("app.handover.outside", count = step.outside.count);
            this.child(h_flex().pl_6().child(files("outside", text, &step.outside)))
        })
        .into_any_element()
}

/// Nothing at first, then a placeholder, or the error.
fn pending(
    id: &'static str,
    error: Option<&GitError>,
    slow: bool,
    owner: Entity<HandoverView>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    match error {
        Some(error) => common::error(
            id,
            error,
            move |_, cx| owner.update(cx, |this, cx| this.reload(cx)),
            window,
            cx,
        ),
        None if slow => common::loading_rows(cx),
        None => div().into_any_element(),
    }
}

impl Render for HandoverView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.entity();
        let Some(tasks) = self.tasks.value.clone() else {
            let (error, slow) = (self.tasks.error.clone(), self.tasks.is_slow());
            return pending("tasks-error", error.as_ref(), slow, owner, window, cx);
        };
        let details = if tasks.is_empty() {
            common::empty(
                IconName::Bot,
                t!("app.handover.empty_title"),
                t!("app.handover.empty_hint"),
                cx,
            )
        } else if self.selected.is_none() {
            common::empty(
                IconName::Clock,
                t!("app.journal.filter.none_title"),
                t!("app.handover.none_in_period"),
                cx,
            )
        } else if let Some(task) = self.task.value.clone() {
            self.render_task(&task, cx)
        } else {
            let (error, slow) = (self.task.error.clone(), self.task.is_slow());
            pending("task-error", error.as_ref(), slow, owner, window, cx)
        };
        let split = h_resizable("tasks-split")
            .on_resize(common::Split::Tasks.keep())
            .child(
                resizable_panel()
                    .size(common::Split::Tasks.size(rems(15.).to_pixels(window.rem_size()), cx))
                    .size_range(px(180.)..px(480.))
                    .child(self.render_list(&tasks, cx)),
            )
            .child(
                resizable_panel().size_range(px(300.)..px(10_000.)).child(
                    v_flex()
                        .size_full()
                        .child(div().flex_1().min_h_0().child(details))
                        .when(self.open.is_some(), |this| {
                            this.child(
                                v_flex()
                                    .flex_1()
                                    .min_h_0()
                                    .border_t_1()
                                    .border_color(cx.theme().border)
                                    .child(
                                        h_flex().flex_none().justify_end().px_2().child(
                                            common::icon_button(
                                                "task-diff-close",
                                                IconName::Close,
                                                t!("app.common.close"),
                                            )
                                            .xsmall()
                                            .on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.close_file(cx);
                                                    cx.notify();
                                                }),
                                            ),
                                        ),
                                    )
                                    .child(div().flex_1().min_h_0().child(self.diff.clone())),
                            )
                        }),
                ),
            );
        div()
            .id("handover-view")
            .test_support()
            .size_full()
            .child(split)
            .into_any_element()
    }
}
