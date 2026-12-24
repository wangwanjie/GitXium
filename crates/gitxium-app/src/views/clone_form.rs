//! Asks for the address of a repository, and in professional mode for how much of it to copy.

use gitxium_core::cloning::{CloneFilter, CloneOptions};
use gitxium_i18n::t;
use gpui_kit::{
    App, Window,
    component::{WindowExt as _, notification::Notification},
};

use super::sheet::{self, Entered, Part, Sheet};
use crate::{commands::split_list, settings::settings};

const URL: usize = 1;
const SUBMODULES: usize = 2;
const DEPTH: usize = 3;
const BRANCH: usize = 4;
const SINGLE: usize = 5;
const CONTENT: usize = 6;
const FOLDERS: usize = 7;

/// Files above this size are left out by the option for large files.
const LARGE: u64 = 1024 * 1024;

pub fn open(
    window: &mut Window,
    cx: &mut App,
    on_submit: impl Fn(String, CloneOptions, &mut Window, &mut App) + 'static,
) {
    let mut parts = vec![
        Part::Note(t!("app.clone.note")),
        Part::text(t!("app.remote.url"), "", "https://example.com/team/project.git"),
        Part::toggle(
            t!("repo.clone.submodules"),
            t!("repo.clone.submodules_hint"),
            false,
        ),
    ];
    if !settings(cx).simple {
        parts.extend([
            Part::optional_text(t!("repo.clone.depth"), "", t!("repo.clone.depth_hint")),
            Part::optional_text(t!("repo.clone.branch"), "", t!("repo.clone.branch_hint")),
            Part::toggle(t!("repo.clone.single"), t!("repo.clone.single_hint"), false),
            Part::Choice {
                label: t!("repo.clone.content"),
                options: vec![
                    (t!("repo.clone.everything"), t!("repo.clone.everything_hint")),
                    (t!("repo.clone.no_large"), t!("repo.clone.later_hint")),
                    (t!("repo.clone.no_blobs"), t!("repo.clone.later_hint")),
                ],
                selected: 0,
            },
            Part::optional_text(t!("repo.clone.folders"), "", "apps/web, libs/ui"),
        ]);
    }
    sheet::open(
        Sheet {
            title: t!("app.clone.title"),
            parts,
            submit: t!("app.clone.choose_folder"),
            danger: false,
        },
        window,
        cx,
        move |entered, window, cx| match options(&entered) {
            Some(options) => on_submit(entered.text(URL).to_owned(), options, window, cx),
            None => window.push_notification(Notification::warning(t!("repo.clone.bad_depth")), cx),
        },
    );
}

/// `None` when the depth is not a number.
fn options(entered: &Entered) -> Option<CloneOptions> {
    let depth = match entered.given(DEPTH) {
        Some(text) => Some(text.parse().ok().filter(|depth| *depth > 0)?),
        None => None,
    };
    Some(CloneOptions {
        depth,
        branch: entered.given(BRANCH),
        single_branch: entered.toggle(SINGLE),
        filter: match entered.choice(CONTENT) {
            1 => Some(CloneFilter::LargeBlobs(LARGE)),
            2 => Some(CloneFilter::Blobs),
            _ => None,
        },
        folders: split_list(entered.text(FOLDERS)),
        submodules: entered.toggle(SUBMODULES),
    })
}
