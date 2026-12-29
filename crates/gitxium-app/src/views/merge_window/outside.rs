//! Keeping up with the files on disk while the window is open. A result nobody worked on follows them; otherwise the
//! user is asked, as something would be lost.

use gitxium_core::{ErrorCode, Repository, conflict::OnDisk, merge::files::Target};

use super::{saving::Offer, *};

/// What became of a conflict.
enum Found {
    Same,
    /// Resolved by someone else.
    Gone,
    /// The versions to merge are other ones, for example because the merge was begun again.
    Other,
    Changed {
        on_disk: OnDisk,
        version: String,
    },
}

/// `seen` is the version of the file that is known already.
fn look_at(repo: &Repository, path: &str, seen: Option<&str>, inputs: &Inputs) -> Result<Found, GitError> {
    // Taken before the text: a change in between makes saving fail rather than replace it
    let (now, version) = match repo.conflict_inputs(path) {
        Ok(found) => found,
        Err(error) if error.code == ErrorCode::NotFound => return Ok(Found::Gone),
        Err(error) => return Err(error),
    };
    // The names of the sides are only for show
    if (&now.left, &now.right, &now.base) != (&inputs.left, &inputs.right, &inputs.base) {
        return Ok(Found::Other);
    }
    if seen == Some(version.as_str()) {
        return Ok(Found::Same);
    }
    Ok(Found::Changed {
        on_disk: repo.conflict_details(path)?.on_disk,
        version,
    })
}

impl MergeView {
    /// Looks whether the files changed while the user was elsewhere, for example in an editor.
    pub(super) fn look_outside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || self.content.is_loading() {
            return;
        }
        match self.request.goal.clone() {
            Goal::Conflict { repo, path, version } => {
                let seen = self.has_looked.then_some(version);
                self.look_at_conflict(repo, path, seen, window, cx);
            }
            Goal::Choose | Goal::File(_) => self.look_at_sides(cx),
        }
    }

    fn look_at_conflict(
        &mut self,
        repo: Repository,
        path: String,
        seen: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (inputs, loads) = (self.request.inputs.clone(), self.loads);
        let work = cx.background_spawn(async move { look_at(&repo, &path, seen.as_deref(), &inputs) });
        cx.spawn_in(window, async move |this, cx| {
            // Whatever cannot be read now is reported when saving
            let Ok(found) = work.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                // Saved or read again in the meantime
                if this.saving || this.loads != loads {
                    return;
                }
                this.has_looked = true;
                match found {
                    Found::Same => {}
                    Found::Gone => {
                        this.problem = Some(Problem::new(t!("merging.resolved_outside"), Offer::Nothing));
                    }
                    Found::Other => this.reload(window, cx),
                    Found::Changed { on_disk, version } => this.take_note(on_disk, version, window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn take_note(&mut self, on_disk: OnDisk, version: String, window: &mut Window, cx: &mut Context<Self>) {
        let is_touched = self
            .draft
            .as_ref()
            .is_none_or(|draft| draft.read(cx).result.touched);
        let (text, offer) = match on_disk {
            OnDisk::Changed(Some(text)) if !is_touched => {
                self.accept_version(version);
                self.follow(Some(text.into()), window, cx);
                return;
            }
            OnDisk::AsGitLeftIt => {
                self.accept_version(version);
                if !is_touched {
                    self.follow(None, window, cx);
                }
                return;
            }
            OnDisk::Changed(Some(text)) => (t!("app.conflict.outside"), Some(text.into())),
            OnDisk::Changed(None) => (t!("app.conflict.outside_other"), None),
            OnDisk::Deleted => (t!("app.conflict.outside_deleted"), None),
        };
        self.problem = Some(Problem::new(text, Offer::Outside { text: offer, version }));
    }

    /// Saving may replace this version of the conflicted file from now on.
    pub(super) fn accept_version(&mut self, now: String) {
        if let Goal::Conflict { version, .. } = &mut self.request.goal {
            *version = now;
        }
        self.problem = None;
    }

    fn follow(&mut self, text: Option<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        self.with_result(window, cx, |draft, window, cx| {
            if text.is_some() || draft.result.followed {
                draft.result.follow(text, window, cx);
                cx.notify();
            }
        });
    }

    /// The files on both sides, where they are files that stay.
    fn look_at_sides(&mut self, cx: &mut Context<Self>) {
        let mut known: Vec<Target> = vec![];
        let mut whole: Vec<(PathBuf, String)> = vec![];
        if let Some(draft) = &self.draft {
            known = draft.read(cx).side_targets();
        } else if let Some((opened, _)) = &self.unfit {
            let sides = [&opened.left, &opened.right].into_iter();
            whole = sides
                .filter_map(|side| Some((side.path.clone()?, side.version.clone())))
                .collect();
        }
        whole.extend(
            known
                .into_iter()
                .map(|target| (target.path, target.format.version)),
        );
        let loads = self.loads;
        let work = cx.background_spawn(async move {
            whole
                .iter()
                .any(|(path, version)| version_on_disk(path).is_ok_and(|now| now != *version))
        });
        cx.spawn(async move |this, cx| {
            if !work.await {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if this.saving || this.loads != loads {
                    return;
                }
                if this.at_stake(cx).is_empty() {
                    this.request.begun = None;
                    this.load(cx);
                } else {
                    this.problem = Some(Problem::new(t!("merging.sources_changed"), Offer::Reload));
                }
                cx.notify();
            });
        })
        .detach();
    }
}
