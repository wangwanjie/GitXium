//! Rebasing without flattening merges: the todo list that rebuilds the same shape from the changed commits.

use std::collections::{HashMap, HashSet};

use crate::{
    error::{GitError, Result},
    integrate::{RebaseAction, RebaseStep, combine},
    model::Oid,
    repo::Repository,
};

/// A commit after the base, with its parents.
struct Node {
    id: Oid,
    parents: Vec<Oid>,
}

fn short(id: &str) -> &str {
    &id[..id.len().min(10)]
}

impl Repository {
    fn graph_after(&self, base: &str) -> Result<Vec<Node>> {
        let output = self
            .git()
            .args(["rev-list", "--topo-order", "--reverse", "--parents"])
            .arg(format!("{base}..HEAD"))
            .run()?
            .text();
        Ok(output
            .lines()
            .filter_map(|line| {
                let mut ids = line.split(' ').map(str::to_owned);
                Some(Node {
                    id: ids.next()?,
                    parents: ids.collect(),
                })
            })
            .collect())
    }

    /// Checks steps that keep merges: every commit once, in the present order, and combined only along one line.
    pub(crate) fn check_topology(&self, base: &str, steps: &[RebaseStep]) -> Result<Vec<RebaseStep>> {
        let nodes = self.graph_after(base)?;
        let mut resolved = vec![];
        for step in steps {
            resolved.push(RebaseStep {
                commit: self.resolve(&step.commit)?,
                ..step.clone()
            });
        }
        if resolved.is_empty() {
            return Err(GitError::invalid("there are no commits to rebase"));
        }
        let place: HashMap<&str, usize> = nodes
            .iter()
            .enumerate()
            .map(|(ix, node)| (node.id.as_str(), ix))
            .collect();
        let mut last = None;
        let mut seen = HashSet::new();
        for step in &resolved {
            let id = step.commit.as_str();
            let Some(ix) = place.get(id).copied() else {
                return Err(GitError::invalid(format!(
                    "{} is not between the base and the current branch",
                    short(id)
                )));
            };
            if !seen.insert(id) {
                return Err(GitError::invalid(format!("{} appears twice", short(id))));
            }
            if last.is_some_and(|last| ix < last) {
                return Err(GitError::invalid("commits cannot be moved while merges are kept")
                    .with_hint("Leave the commits in their order, or rearrange a stretch without merges."));
            }
            last = Some(ix);
            let is_merge = nodes[ix].parents.len() > 1;
            if is_merge && !matches!(step.action, RebaseAction::Pick | RebaseAction::Reword) {
                return Err(GitError::invalid(format!("{} is a merge commit", short(id)))
                    .with_hint("Merges can be kept or get another message, nothing else."));
            }
        }
        if let Some(missing) = nodes.iter().find(|node| !seen.contains(node.id.as_str())) {
            return Err(
                GitError::invalid(format!("{} is missing from the steps", short(&missing.id)))
                    .with_hint("List every commit, and mark the ones to remove as dropped."),
            );
        }
        let actions: HashMap<&str, RebaseAction> = resolved
            .iter()
            .map(|step| (step.commit.as_str(), step.action))
            .collect();
        for node in &nodes {
            if !matches!(
                actions[node.id.as_str()],
                RebaseAction::Squash | RebaseAction::Fixup
            ) {
                continue;
            }
            // Down the line to the commit it is combined with
            let mut child = node;
            let target = loop {
                let below = child
                    .parents
                    .first()
                    .and_then(|parent| place.get(parent.as_str()))
                    .map(|ix| &nodes[*ix]);
                let Some(parent) = below else {
                    return Err(GitError::invalid(format!(
                        "nothing kept comes before {}",
                        short(&node.id)
                    )));
                };
                let others = nodes
                    .iter()
                    .filter(|other| other.id != child.id && other.parents.contains(&parent.id))
                    .count();
                if others > 0 || parent.parents.len() > 1 {
                    return Err(GitError::invalid(format!(
                        "{} cannot be combined across a merge or branch",
                        short(&node.id)
                    )));
                }
                if actions[parent.id.as_str()] != RebaseAction::Drop {
                    break parent;
                }
                child = parent;
            };
            // `combine` goes by the order of the list, which may have another line in between
            let before = resolved
                .iter()
                .take_while(|step| step.commit != node.id)
                .filter(|step| step.action != RebaseAction::Drop)
                .last();
            if before.is_none_or(|step| step.commit != target.id) {
                return Err(GitError::invalid(format!(
                    "{} cannot be combined with a commit of another line",
                    short(&node.id)
                )));
            }
        }
        Ok(resolved)
    }

    /// Writes the todo list for steps that went through `check_topology`.
    pub(crate) fn topology_todo(&self, base: &str, steps: &[RebaseStep]) -> Result<String> {
        const ONTO: &str = "onto";
        let nodes = self.graph_after(base)?;
        // What to pick for the commit that leads a group, and what follows it
        let mut leads: HashMap<Oid, (Oid, Vec<Oid>)> = HashMap::new();
        for group in combine(steps, &mut |id| self.message_of(id))? {
            let lead = group.commits[0].clone();
            let commit = match group.message {
                Some(message) => self.with_message(&lead, &message)?,
                None => lead.clone(),
            };
            leads.insert(lead, (commit, group.commits[1..].to_vec()));
        }
        let followers: HashMap<&Oid, &Oid> = leads
            .iter()
            .flat_map(|(lead, (_, followers))| followers.iter().map(move |follower| (follower, lead)))
            .collect();
        // Where the children of a commit continue: a label, or a commit that stays as it is
        let mut places: HashMap<Oid, String> = HashMap::from([(base.to_owned(), ONTO.to_owned())]);
        let mut todo = format!("label {ONTO}\n");
        let mut current = ONTO.to_owned();
        for (ix, node) in nodes.iter().enumerate() {
            if let Some(lead) = followers.get(&node.id) {
                let place = places.get(*lead).cloned().unwrap_or_default();
                places.insert(node.id.clone(), place);
                continue;
            }
            let place = |id: &Oid| places.get(id).cloned().unwrap_or_else(|| id.clone());
            let start = node
                .parents
                .first()
                .map_or_else(|| "[new root]".to_owned(), place);
            let Some((commit, group)) = leads.get(&node.id) else {
                // Dropped: its children continue where it began
                places.insert(node.id.clone(), start);
                continue;
            };
            if current != start {
                todo.push_str(&format!("reset {start}\n"));
            }
            if node.parents.len() > 1 {
                let others: Vec<String> = node.parents[1..].iter().map(place).collect();
                todo.push_str(&format!("merge -C {commit} {}\n", others.join(" ")));
            } else {
                todo.push_str(&format!("pick {commit}\n"));
            }
            for follower in group {
                todo.push_str(&format!("fixup {follower}\n"));
            }
            current = format!("commit-{ix}");
            todo.push_str(&format!("label {current}\n"));
            places.insert(node.id.clone(), current.clone());
        }
        let end = nodes
            .last()
            .and_then(|node| places.get(&node.id))
            .cloned()
            .unwrap_or_else(|| ONTO.to_owned());
        if end != current {
            todo.push_str(&format!("reset {end}\n"));
        }
        Ok(todo)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        conflict::Resolution,
        error::ErrorCode,
        integrate::{RebaseAction, RebaseStep},
        integration::RebaseOptions,
        testing::TestRepo,
    };

    const KEEP: RebaseOptions = RebaseOptions {
        keep_merges: true,
        autostash: false,
    };

    /// `base`, then `a` and `b`, a side branch with `s1` and `s2` from `a`, merged, then `c`.
    fn merged() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("base", "base", "base");
        repo.commit("a", "a", "a");
        repo.git(&["switch", "-qc", "side"]);
        repo.commit("s", "1", "s1");
        repo.commit("s", "2", "s2");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("b", "b", "b");
        repo.git(&["merge", "-q", "--no-edit", "side"]);
        repo.commit("c", "c", "c");
        repo
    }

    fn root(repo: &TestRepo) -> String {
        repo.git(&["rev-list", "--max-parents=0", "HEAD"])
    }

    fn steps(repo: &TestRepo, change: &[(&str, RebaseAction, Option<&str>)]) -> Vec<RebaseStep> {
        let plan = repo.repo.rebase_plan(&root(repo)).unwrap();
        plan.commits
            .iter()
            .map(|commit| {
                let changed = change.iter().find(|(name, ..)| *name == commit.subject());
                RebaseStep {
                    action: changed.map_or(RebaseAction::Pick, |(_, action, _)| *action),
                    commit: commit.id.clone(),
                    message: changed.and_then(|(.., message)| message.map(str::to_owned)),
                }
            })
            .collect()
    }

    /// Subjects with the number of parents. Made within the same second, the two lines come in any order, so they are
    /// listed by name.
    fn shape(repo: &TestRepo) -> String {
        let mut commits: Vec<String> = repo
            .git(&["log", "--format=%s/%p"])
            .lines()
            .map(|line| {
                let (subject, parents) = line.rsplit_once('/').unwrap();
                format!("{subject}/{}", parents.split_whitespace().count())
            })
            .collect();
        commits.sort();
        commits.join(" ")
    }

    fn rebase(repo: &TestRepo, change: &[(&str, RebaseAction, Option<&str>)]) -> crate::Result<()> {
        let steps = steps(repo, change);
        repo.repo.rebase_interactive_with(&root(repo), &steps, KEEP)
    }

    #[test]
    fn the_shape_survives_changes_on_both_lines() {
        let repo = merged();
        let head = repo.git(&["rev-parse", "HEAD"]);
        rebase(&repo, &[]).unwrap();
        // Nothing changed, so not even the IDs are new
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);

        rebase(
            &repo,
            &[
                ("a", RebaseAction::Reword, Some("A\n\nWhy.")),
                ("s2", RebaseAction::Fixup, None),
                ("b", RebaseAction::Drop, None),
            ],
        )
        .unwrap();
        assert_eq!(shape(&repo), "A/1 Merge branch 'side'/2 base/0 c/1 s1/1");
        assert_eq!(repo.git(&["ls-files"]), "a\nbase\nc\ns");
        assert_eq!(repo.read("s"), "2");
        assert_eq!(repo.git(&["for-each-ref", "refs/rewritten"]), "");
        repo.git(&["fsck", "--strict"]);
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.git(&["status", "--porcelain"]), "");
    }

    #[test]
    fn a_merge_gets_another_message() {
        let repo = merged();
        let merge = "Merge branch 'side'";
        rebase(&repo, &[(merge, RebaseAction::Reword, Some("Bring in side"))]).unwrap();
        assert_eq!(shape(&repo), "Bring in side/2 a/1 b/1 base/0 c/1 s1/1 s2/1");
        assert!(rebase(&repo, &[("Bring in side", RebaseAction::Drop, None)]).is_err());
    }

    #[test]
    fn what_would_mix_the_lines_is_refused() {
        let repo = merged();
        for change in [
            // `a` has two children, so combining would also change the other line
            ("b", RebaseAction::Fixup, None),
            ("s1", RebaseAction::Squash, None),
            // Would go into the merge
            ("c", RebaseAction::Fixup, None),
            ("a", RebaseAction::Fixup, None),
        ] {
            let error = rebase(&repo, &[change]).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument, "{change:?}");
        }
        let mut moved = steps(&repo, &[]);
        moved.swap(0, 1);
        assert!(
            repo.repo
                .rebase_interactive_with(&root(&repo), &moved, KEEP)
                .is_err()
        );
        moved.pop();
        assert!(
            repo.repo
                .rebase_interactive_with(&root(&repo), &moved, KEEP)
                .is_err()
        );
        assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    }

    #[test]
    fn a_conflict_can_be_resolved_or_aborted() {
        for finish in [true, false] {
            let repo = merged();
            let head = repo.git(&["rev-parse", "HEAD"]);
            repo.write("untracked", "mine");
            let error = rebase(&repo, &[("s1", RebaseAction::Drop, None)]).unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            if finish {
                repo.repo.resolve_conflict("s", &Resolution::Theirs).unwrap();
                repo.repo.continue_ongoing().unwrap();
                assert_eq!(shape(&repo), "Merge branch 'side'/2 a/1 b/1 base/0 c/1 s2/1");
                repo.repo.undo().unwrap();
                assert!(repo.path().join(".git/rebase-merge").exists());
            }
            repo.repo.abort_ongoing().unwrap();
            assert_eq!(repo.git(&["rev-parse", "main"]), head);
            assert_eq!(repo.git(&["status", "--porcelain"]), "?? untracked");
            assert_eq!(repo.git(&["for-each-ref", "refs/rewritten"]), "");
        }
    }
}
