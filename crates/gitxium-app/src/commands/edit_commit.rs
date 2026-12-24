//! Changing one commit that is not the latest. Each command looks first, says what would happen, and does just that.

use gitxium_core::{edit_commit::AmendPlan, safety::Finding};

use super::*;
use crate::views::{commit_box::finding_name, split};

/// Opens the dialog that divides a commit.
pub fn split_commit(repo: &Entity<RepoState>, commit: String, window: &mut Window, cx: &mut App) {
    rewrite::inspect(
        repo,
        window,
        cx,
        move |repo| repo.split_plan(&commit),
        split::open,
    );
}

/// Makes what is staged a part of an older commit.
pub fn amend_into(repo: &Entity<RepoState>, commit: String, window: &mut Window, cx: &mut App) {
    rewrite::inspect(
        repo,
        window,
        cx,
        move |repo| repo.amend_plan(&commit),
        confirm_amend,
    );
}

fn confirm_amend(repo: &Entity<RepoState>, plan: AmendPlan, window: &mut Window, cx: &mut App) {
    let basis = &plan.basis;
    if !basis.blockers.is_empty() {
        split::show_blocked(t!("app.amend_into.title"), basis, window, cx);
        return;
    }
    let mut effect = vec![t!(
        "app.amend_into.effect",
        name = basis.commit.subject,
        count = plan.files.len()
    )];
    effect.extend(split::describe_effects(basis));
    if !plan.findings.is_empty() {
        effect.push(t!("app.safety.title", count = plan.findings.len()));
        let findings: Vec<String> = plan.findings.iter().map(describe_finding).collect();
        effect.extend(split::listed(&findings));
    }
    let files: Vec<String> = plan.files.iter().map(|file| file.path.clone()).collect();
    let spec = Confirmation {
        title: t!("app.amend_into.confirm_title", name = basis.commit.subject),
        effect: effect.join("\n"),
        scope: split::listed(&files).join("\n"),
        undo: t!("app.amend_into.undo"),
        confirm: t!("app.amend_into.confirm"),
    };
    let repo = repo.clone();
    confirm(spec, window, cx, move |_, cx| {
        let plan = plan.clone();
        run(&repo, Op::new("commit.amend_into"), cx, move |repo| {
            repo.amend_into(&plan).map(drop)
        });
    });
}

fn describe_finding(finding: &Finding) -> String {
    let place = match finding.line {
        Some(line) => format!("{}:{line}", finding.path),
        None => finding.path.clone(),
    };
    format!("{place} · {}", finding_name(finding.kind))
}
