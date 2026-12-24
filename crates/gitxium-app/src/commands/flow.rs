//! Git Flow: naming the branches, starting one, and finishing it with everything that takes.

use gitxium_core::flow::{FinishOptions, FinishPlan, FlowConfig, FlowKind};

use super::*;
use crate::views::sheet::{self, Part, Sheet};

pub fn kind_name(kind: FlowKind) -> String {
    match kind {
        FlowKind::Feature => t!("repo.flow.feature"),
        FlowKind::Bugfix => t!("repo.flow.bugfix"),
        FlowKind::Release => t!("repo.flow.release"),
        FlowKind::Hotfix => t!("repo.flow.hotfix"),
    }
}

pub fn flow_init(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let state = repo.read(cx);
    let known = state.flow.value.as_ref().and_then(|flow| flow.config.clone());
    let config = known.unwrap_or_else(|| {
        let exists = |name: &str| {
            let refs = state.refs.value.as_ref();
            refs.is_some_and(|refs| refs.of_kind(RefKind::LocalBranch).any(|info| info.name == name))
        };
        let mut config = FlowConfig::default();
        if !exists("main") && exists("master") {
            config.main = "master".into();
        }
        config
    });
    let repo = repo.clone();
    let text = |label: String, value: &str| Part::text(label, value, "");
    sheet::open(
        Sheet {
            title: t!("repo.flow.init_title"),
            parts: vec![
                Part::Note(t!("repo.flow.init_note")),
                text(t!("repo.flow.main"), &config.main),
                text(t!("repo.flow.develop"), &config.develop),
                text(t!("repo.flow.feature_prefix"), &config.feature),
                text(t!("repo.flow.bugfix_prefix"), &config.bugfix),
                text(t!("repo.flow.release_prefix"), &config.release),
                text(t!("repo.flow.hotfix_prefix"), &config.hotfix),
                Part::optional_text(t!("repo.flow.version_prefix"), &config.version_tag, "v"),
            ],
            submit: t!("app.common.save"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let text = |ix: usize| entered.text(ix).to_owned();
            let config = FlowConfig {
                main: text(1),
                develop: text(2),
                feature: text(3),
                bugfix: text(4),
                release: text(5),
                hotfix: text(6),
                version_tag: text(7),
            };
            run(&repo, Op::new("flow.init"), cx, move |repo| {
                repo.flow_init(&config)
            });
        },
    );
}

pub fn flow_start(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let Some(config) = repo
        .read(cx)
        .flow
        .value
        .as_ref()
        .and_then(|flow| flow.config.clone())
    else {
        return;
    };
    let options = FlowKind::ALL
        .into_iter()
        .map(|kind| {
            let base = if kind == FlowKind::Hotfix {
                &config.main
            } else {
                &config.develop
            };
            let hint = t!("repo.flow.starts_from", prefix = config.prefix(kind), name = base);
            (kind_name(kind), hint)
        })
        .collect();
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.flow.start_title"),
            parts: vec![
                Part::Choice {
                    label: t!("repo.flow.kind"),
                    options,
                    selected: 0,
                },
                Part::text(t!("repo.flow.name"), "", "login / 1.2.0"),
            ],
            submit: t!("app.common.create"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let kind = FlowKind::ALL[entered.choice(0).min(FlowKind::ALL.len() - 1)];
            let name = entered.text(1).to_owned();
            run(&repo, Op::new("flow.start"), cx, move |repo| {
                repo.flow_start(kind, &name)
            });
        },
    );
}

/// Says into which branches it goes and which tag it gets, before anything is merged.
pub fn flow_finish(repo: &Entity<RepoState>, info: &RefInfo, _: &mut Window, cx: &mut App) {
    let name = info.name.clone();
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("repo.flow.checking"), cx, move |repo, _, _| {
            repo.flow_finish_plan(&name)
        })
    });
    present_when(repo.clone(), work, cx, confirm_finish);
}

fn confirm_finish(repo: &Entity<RepoState>, plan: FinishPlan, window: &mut Window, cx: &mut App) {
    let mut note = vec![t!(
        "repo.flow.finish_merges",
        count = plan.commits,
        name = plan.targets.join(", ")
    )];
    if let Some(tag) = &plan.tag {
        note.push(t!("repo.flow.finish_tag", name = tag));
    }
    note.push(t!("repo.flow.finish_local"));
    let mut parts = vec![
        Part::Note(note.join("\n")),
        Part::toggle(t!("repo.flow.keep_branch"), String::new(), false),
    ];
    if let Some(tag) = &plan.tag {
        parts.push(Part::optional_text(t!("app.tag.message"), "", tag.clone()));
    }
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.flow.finish_title", name = plan.branch),
            parts,
            submit: t!("repo.flow.finish"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let options = FinishOptions {
                message: entered.given(2),
                keep_branch: entered.toggle(1),
            };
            let branch = plan.branch.clone();
            run(&repo, Op::new("flow.finish"), cx, move |repo| {
                repo.flow_finish(&branch, &options)
            });
        },
    );
}

pub fn flow_continue(repo: &Entity<RepoState>, cx: &mut App) {
    run(repo, Op::new("flow.continue"), cx, Repository::flow_continue);
}

pub fn flow_abort(repo: &Entity<RepoState>, cx: &mut App) {
    run(repo, Op::new("flow.abort"), cx, Repository::flow_abort);
}
