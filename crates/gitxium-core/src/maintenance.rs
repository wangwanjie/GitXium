//! Tidying up the object store. The states that undo needs are ordinary objects with refs of their own, so Git keeps
//! them; what Git would drop on its own terms is switched off here.

use serde::{Deserialize, Serialize};

use crate::{
    error::Result,
    journal,
    remote::{Progress, run_network},
    repo::Repository,
    runner::{Cancel, Git},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceTask {
    /// Everything below, and removes what nothing has led to for two weeks.
    CollectGarbage,
    /// Puts all objects into one pack.
    Repack,
    /// Speeds up walking the history.
    CommitGraph,
    /// Puts branches and tags into one file.
    PackRefs,
}

impl MaintenanceTask {
    pub const ALL: [Self; 4] = [
        Self::CollectGarbage,
        Self::Repack,
        Self::CommitGraph,
        Self::PackRefs,
    ];

    fn action(self) -> &'static str {
        match self {
            Self::CollectGarbage => "maintenance.gc",
            Self::Repack => "maintenance.repack",
            Self::CommitGraph => "maintenance.commit_graph",
            Self::PackRefs => "maintenance.pack_refs",
        }
    }
}

/// `git count-objects -v`
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ObjectStore {
    /// Objects in files of their own.
    pub loose: u64,
    pub loose_size: u64,
    pub packed: u64,
    pub packs: u64,
    pub pack_size: u64,
}

impl ObjectStore {
    pub fn size(&self) -> u64 {
        self.loose_size + self.pack_size
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MaintenanceReport {
    pub before: ObjectStore,
    pub after: ObjectStore,
}

impl Repository {
    pub fn object_store(&self) -> Result<ObjectStore> {
        let output = self.git().args(["count-objects", "-v"]).run()?.text();
        let read = |name: &str| -> u64 {
            output
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(": ")?.parse().ok())
                .unwrap_or(0)
        };
        Ok(ObjectStore {
            loose: read("count"),
            loose_size: read("size") * 1024,
            packed: read("in-pack"),
            packs: read("packs"),
            pack_size: read("size-pack") * 1024,
        })
    }

    /// Runs one task. Branches, files and everything undo can go back to stay as they are.
    pub fn maintain(
        &self,
        task: MaintenanceTask,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<MaintenanceReport> {
        let before = self.object_store()?;
        self.mutate(task.action(), "", |_| {
            let steps = self.maintenance_steps(task);
            let count = steps.len();
            for (ix, (stage, git)) in steps.into_iter().enumerate() {
                // Git itself only reports progress for some of these
                on_progress(Progress {
                    stage: stage.into(),
                    percent: (count > 1).then(|| u8::try_from(ix * 100 / count).unwrap_or(0)),
                });
                run_network(git, cancel, on_progress)?;
            }
            Ok(())
        })?;
        Ok(MaintenanceReport {
            before,
            after: self.object_store()?,
        })
    }

    fn maintenance_steps(&self, task: MaintenanceTask) -> Vec<(&'static str, Git)> {
        let git = || self.git().writes();
        let refs = || ("Packing refs", git().args(["pack-refs", "--all", "--prune"]));
        let graph = || {
            (
                "Writing commit graph",
                git().args(["commit-graph", "write", "--reachable", "--progress"]),
            )
        };
        match task {
            MaintenanceTask::PackRefs => vec![refs()],
            MaintenanceTask::CommitGraph => vec![graph()],
            // Unreachable objects are kept: some may belong to work that only the reflog of another worktree knows
            MaintenanceTask::Repack => vec![(
                "Packing objects",
                git().args(["repack", "-a", "-d", "--keep-unreachable", "--quiet"]),
            )],
            MaintenanceTask::CollectGarbage => {
                // The files of removed worktrees are kept for undo, but Git no longer knows what they refer to
                let expire = if journal::keeps_worktrees(self) {
                    "never"
                } else {
                    "2.weeks.ago"
                };
                let collect = git()
                    // The reflog is where lost commits are found, and a missing disk is no reason to forget a worktree
                    .args([
                        "-c",
                        "gc.reflogExpire=never",
                        "-c",
                        "gc.reflogExpireUnreachable=never",
                    ])
                    .args(["-c", "gc.worktreePruneExpire=never", "-c", "gc.autoDetach=false"])
                    .args(["gc", "--quiet", &format!("--prune={expire}")]);
                vec![refs(), ("Collecting garbage", collect), graph()]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn quiet(_: Progress) {}

    /// Makes every loose object look old enough to be removed.
    fn age_objects(repo: &TestRepo) {
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 24 * 60 * 60);
        for folder in std::fs::read_dir(repo.path().join(".git/objects"))
            .unwrap()
            .flatten()
        {
            for file in std::fs::read_dir(folder.path()).into_iter().flatten().flatten() {
                let mut permissions = file.metadata().unwrap().permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                permissions.set_readonly(false);
                std::fs::set_permissions(file.path(), permissions).unwrap();
                let file = std::fs::File::options().write(true).open(file.path()).unwrap();
                file.set_modified(long_ago).unwrap();
            }
        }
    }

    #[test]
    fn undo_works_after_every_task() {
        for task in MaintenanceTask::ALL {
            let repo = TestRepo::new();
            repo.commit("a", "a", "one");
            repo.repo.create_branch("topic", None, true).unwrap();
            let lost = repo.commit("a", "b", "only in the snapshot");
            repo.write("draft", "never committed");
            repo.repo.switch("main").unwrap();
            repo.repo.delete_branch("topic", true).unwrap();
            repo.git(&["stash", "push", "-q", "-u"]);
            repo.repo.stash_drop(0).unwrap();
            // Nothing but the snapshots leads there now
            repo.git(&["reflog", "expire", "--expire=now", "--all"]);
            age_objects(&repo);

            let mut stages = vec![];
            repo.repo
                .maintain(task, &Cancel::new(), &mut |progress| stages.push(progress.stage))
                .unwrap();
            assert!(!stages.is_empty());
            let entry = repo.repo.journal(1).unwrap().remove(0);
            assert!(
                !entry.undoable && !entry.changed,
                "{task:?} changes nothing one could undo"
            );
            repo.git(&["rev-list", "--objects", "--glob=refs/gitxium/*"]);
            repo.repo.undo().unwrap();
            repo.repo.stash_apply(0, true).unwrap();
            assert_eq!(repo.read("draft"), "never committed");
            assert_eq!(repo.repo.resolve(&lost).unwrap(), lost);
        }
    }

    #[test]
    fn packs_objects_and_keeps_removed_worktrees() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.commit("a", "b", "two");
        let path = repo.sibling("wt");
        repo.git(&["worktree", "add", "-q", "--detach", &path.to_string_lossy()]);
        let there = Repository::open(&path).unwrap();
        std::fs::write(path.join("a"), "lonely").unwrap();
        there
            .git()
            .writes()
            .args(["commit", "-q", "-am", "lonely"])
            .run()
            .unwrap();
        let lonely = there.resolve("HEAD").unwrap();
        repo.repo.remove_worktree(&path, true).unwrap();
        age_objects(&repo);
        assert!(repo.repo.object_store().unwrap().loose > 0);
        let report = repo
            .repo
            .maintain(MaintenanceTask::CollectGarbage, &Cancel::new(), &mut quiet)
            .unwrap();
        assert!(report.after.loose < report.before.loose && report.after.packs >= 1);
        repo.repo.undo().unwrap();
        assert_eq!(Repository::open(&path).unwrap().resolve("HEAD").unwrap(), lonely);
    }

    #[test]
    fn can_be_cancelled() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let cancel = Cancel::new();
        cancel.cancel();
        let error = repo
            .repo
            .maintain(MaintenanceTask::Repack, &cancel, &mut quiet)
            .unwrap_err();
        assert_eq!(error.code, crate::ErrorCode::Cancelled);
    }
}
