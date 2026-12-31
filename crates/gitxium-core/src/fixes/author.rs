//! Commits that were made under the wrong name.

use std::collections::HashSet;

use super::{FixBlocker, MAX_REWRITTEN, refuse};
use crate::{
    commit::{Author, check_person},
    error::{GitError, Result},
    model::Oid,
    rebuild::Rebuild,
    repo::Repository,
    rewrite::CommitTitle,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorScope {
    Commits(Vec<String>),
    /// Every commit of the current branch that is on no remote yet.
    Unpushed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorRequest {
    pub scope: AuthorScope,
    /// Only commits that carry one of these addresses now; empty for all. Leaves alone what others wrote.
    pub from: Vec<String>,
    /// Who they are by.
    pub author: Author,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthoredCommit {
    pub title: CommitTitle,
    /// Who it is by now.
    pub author: Author,
    /// Someone else committed it, as with a patch or a commit that was taken over.
    pub foreign: bool,
    /// Whether that will change.
    pub changes: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorPlan {
    pub request: AuthorRequest,
    pub head: Oid,
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// The commits in question, oldest first.
    pub commits: Vec<AuthoredCommit>,
    /// How many commits get a new ID: those that change and all that build on them.
    pub rewritten: usize,
    /// How many of these are signed. The new ones will not be.
    pub signed: usize,
    /// Other branches, tags and folders that keep the commits as they are.
    pub kept_by: Vec<String>,
    pub blockers: Vec<FixBlocker>,
}

impl AuthorPlan {
    /// How many commits get another author.
    pub fn changed(&self) -> usize {
        self.commits.iter().filter(|commit| commit.changes).count()
    }

    /// Everyone the commits are by now, with the number of commits, in the order they first appear.
    pub fn authors(&self) -> Vec<(Author, usize)> {
        let mut authors: Vec<(Author, usize)> = vec![];
        for commit in &self.commits {
            match authors.iter_mut().find(|(author, _)| *author == commit.author) {
                Some((_, count)) => *count += 1,
                None => authors.push((commit.author.clone(), 1)),
            }
        }
        authors
    }
}

impl Repository {
    /// Works out which commits would change. Changes nothing.
    pub fn author_plan(&self, request: &AuthorRequest) -> Result<AuthorPlan> {
        let (name, email) = check_person(&request.author.name, &request.author.email)?;
        let author = Author {
            name: name.to_owned(),
            email: email.to_owned(),
        };
        let branch = self.current_branch()?;
        let head = self.resolve("HEAD")?;
        let mut plan = AuthorPlan {
            request: AuthorRequest {
                author: author.clone(),
                ..request.clone()
            },
            blockers: self.general_blockers(branch.as_deref())?,
            branch,
            commits: vec![],
            rewritten: 0,
            signed: 0,
            kept_by: vec![],
            head,
        };
        let unpushed = self.unpushed(&plan.head)?;
        if unpushed.len() > MAX_REWRITTEN {
            plan.blockers.push(FixBlocker::TooManyCommits);
            return Ok(plan);
        }
        let ids: Vec<Oid> = match &request.scope {
            AuthorScope::Unpushed => unpushed,
            AuthorScope::Commits(commits) => {
                let mut wanted: HashSet<Oid> = HashSet::new();
                for commit in commits {
                    wanted.insert(self.resolve(commit)?);
                }
                let own: Vec<Oid> = unpushed.into_iter().filter(|id| wanted.contains(id)).collect();
                for id in wanted.iter().filter(|id| !own.contains(id)) {
                    if !self.is_ancestor(id, &plan.head)? {
                        plan.blockers.push(FixBlocker::NotIncluded);
                        return Ok(plan);
                    }
                }
                if own.len() < wanted.len() {
                    plan.blockers
                        .push(FixBlocker::Published(wanted.len() - own.len()));
                }
                own
            }
        };
        if ids.is_empty() {
            if plan.blockers.is_empty() {
                plan.blockers.push(FixBlocker::NothingUnpushed);
            }
            return Ok(plan);
        }
        let from: Vec<String> = request.from.iter().map(|email| email.to_lowercase()).collect();
        for (title, (now, foreign)) in self.titles(&ids)?.into_iter().zip(self.authors_of(&ids)?) {
            let meant = from.is_empty() || from.contains(&now.email.to_lowercase());
            plan.commits.push(AuthoredCommit {
                changes: meant && now != author,
                title,
                author: now,
                foreign,
            });
        }
        let changed = plan.changed_ids();
        if changed.is_empty() {
            plan.blockers.push(FixBlocker::NothingToChange);
            return Ok(plan);
        }
        let all: Vec<Oid> = self
            .descendants(&changed.iter().cloned().collect(), &plan.head)?
            .into_iter()
            .map(|node| node.id)
            .collect();
        plan.rewritten = all.len();
        plan.signed = self
            .raw_commits(&all)?
            .iter()
            .filter(|commit| commit.is_signed())
            .count();
        plan.kept_by = self.other_holders(&changed[0], plan.branch.as_deref())?;
        Ok(plan)
    }

    /// Names as people read them, whatever the encoding of a commit, and whether someone else committed it.
    fn authors_of(&self, ids: &[Oid]) -> Result<Vec<(Author, bool)>> {
        let output = self
            .git()
            .args(["log", "--no-walk=unsorted", "-z", "--no-show-signature"])
            .args(["--encoding=UTF-8", "--format=%an%n%ae%n%ce", "--stdin"])
            .stdin(ids.join("\n"))
            .run()?
            .text();
        let authors: Vec<(Author, bool)> = output
            .split('\0')
            .filter_map(|record| {
                let mut fields = record.lines();
                let (name, email, committer) = (fields.next()?, fields.next()?, fields.next()?);
                let author = Author {
                    name: name.to_owned(),
                    email: email.to_owned(),
                };
                Some((author, !email.eq_ignore_ascii_case(committer)))
            })
            .collect();
        if authors.len() != ids.len() {
            return Err(GitError::invalid("unexpected output of git log"));
        }
        Ok(authors)
    }

    /// Puts the planned commits under the other name. Their messages, dates, content and merges stay as they are; no
    /// file is written.
    ///
    /// Fails with `StalePlan` when the branch is not as in `plan` any more. One step in the journal.
    pub fn correct_author(&self, plan: &AuthorPlan) -> Result<()> {
        let recheck = {
            let expected = plan.clone();
            move |repo: &Repository| {
                if repo.author_plan(&expected.request)? == expected {
                    return Ok(());
                }
                Err(GitError::stale("the branch or its commits"))
            }
        };
        recheck(self)?;
        refuse(&plan.blockers)?;
        let changed: HashSet<Oid> = plan.changed_ids().into_iter().collect();
        let nodes = self.descendants(&changed, &plan.head)?;
        let ids: Vec<Oid> = nodes.into_iter().map(|node| node.id).collect();
        let mut rebuild = Rebuild::new(self, &ids)?;
        let author = &plan.request.author;
        for id in &ids {
            rebuild.relabel(id, changed.contains(id).then_some(author))?;
        }
        let head = rebuild
            .now(&plan.head)
            .ok_or_else(|| GitError::invalid("nothing would be left"))?;
        self.adopt(
            ("commit.author", &format!("{} <{}>", author.name, author.email)),
            &rebuild.view,
            (&plan.head, &head),
            recheck,
        )
    }
}

impl AuthorPlan {
    /// Oldest first.
    fn changed_ids(&self) -> Vec<Oid> {
        self.commits
            .iter()
            .filter(|commit| commit.changes)
            .map(|commit| commit.title.id.clone())
            .collect()
    }
}
