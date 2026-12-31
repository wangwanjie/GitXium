//! Dragging on the home page: repositories from one place to another, and folders that come from outside. Folders are
//! listed where they are dropped and stay closed, as arranging many of them is not a wish to work on each.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gitxium_core::{ErrorCode, GitError, Repository};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, DragMoveEvent, ExternalPaths, InteractiveElement as _,
    IntoElement as _, ListOffset, Pixels, Point, Styled as _, Task, TestSupportExt as _, Window,
    component::{ActiveTheme as _, WindowExt as _, notification::Notification},
    div,
    prelude::FluentBuilder as _,
    px,
};

use super::{
    Home,
    list::{Line, ROW_HEIGHT, Section},
    open_failure,
};
use crate::{
    commands::{arrange, folder_name, project_name},
    dialogs,
    settings::{list_repos, settings},
};

/// How close to the upper or lower end of the list the pointer makes it scroll.
const EDGE: Pixels = px(48.);
/// How often it scrolls, and how far when the pointer is right at the end. Beyond the end it is up to twice as far.
const TICK: Duration = Duration::from_millis(16);
const STEP: Pixels = px(12.);

/// What is being dragged: all selected repositories, or the one under the pointer.
#[derive(Clone)]
pub(super) struct DraggedProjects(pub Rc<[PathBuf]>);

#[derive(Clone)]
pub(super) struct DraggedGroup(pub String);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Folders,
    Projects,
    /// Only moves between other groups, whose heads take it by themselves.
    Group,
}

/// Where something would go if it was dropped now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Spot {
    section: Section,
    /// The repository it is put in front of; the end of the section without one.
    before: Option<PathBuf>,
    /// The line with the mark, and whether that is below it.
    mark: Option<(usize, bool)>,
}

/// A drag that has reached the page. The task ends it, as nobody tells when a drag is given up.
pub(super) struct Dragging {
    kind: Kind,
    /// Where the pointer was last. The window does not know it for certain between two events.
    at: Point<Pixels>,
    spot: Option<Spot>,
    _task: Task<()>,
}

/// How far the list goes on while the pointer is here; negative is up.
fn scroll_step(y: Pixels, top: Pixels, bottom: Pixels) -> Pixels {
    // In a very low list the two zones must not meet
    let edge = EDGE.min((bottom - top) / 3.);
    if edge <= px(0.) {
        return px(0.);
    }
    let depth = |inside: Pixels| ((edge - inside) / edge).clamp(0., 2.);
    STEP * (depth(bottom - y) - depth(y - top))
}

impl Home {
    /// Lets the page follow and take what is dragged over it.
    pub(super) fn attach_drop<E: gpui_kit::InteractiveElement>(root: E, cx: &mut Context<Self>) -> E {
        root.on_drag_move::<ExternalPaths>(cx.listener(
            |this, drag: &DragMoveEvent<ExternalPaths>, window, cx| {
                this.follow_drag(Kind::Folders, drag.event.position, window, cx)
            },
        ))
        .on_drag_move::<DraggedProjects>(cx.listener(
            |this, drag: &DragMoveEvent<DraggedProjects>, window, cx| {
                this.follow_drag(Kind::Projects, drag.event.position, window, cx)
            },
        ))
        .on_drag_move::<DraggedGroup>(
            cx.listener(|this, drag: &DragMoveEvent<DraggedGroup>, window, cx| {
                this.follow_drag(Kind::Group, drag.event.position, window, cx)
            }),
        )
        .on_drop(cx.listener(|this, dropped: &ExternalPaths, window, cx| {
            let spot = this.spot_at(window.mouse_position(), Kind::Folders, window);
            this.dragging = None;
            this.focus.focus(window, cx);
            if let Some(spot) = spot {
                this.take_folders(dropped.paths().to_vec(), spot, window, cx);
            }
        }))
        .on_drop(cx.listener(|this, dragged: &DraggedProjects, window, cx| {
            let spot = this.spot_at(window.mouse_position(), Kind::Projects, window);
            this.dragging = None;
            cx.notify();
            if let Some(spot) = spot {
                arrange(cx, |library| {
                    spot.section.take(library, &dragged.0, spot.before.as_deref())
                });
            }
        }))
    }

    fn follow_drag(&mut self, kind: Kind, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let spot = self.spot_at(at, kind, window);
        if let Some(dragging) = &mut self.dragging {
            dragging.kind = kind;
            dragging.at = at;
            if dragging.spot != spot {
                dragging.spot = spot;
                cx.notify();
            }
            return;
        }
        // The pointer rests while the list scrolls below it, so there are no events to go by
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let goes_on = this.update_in(cx, |this, window, cx| this.tick(window, cx));
                if !goes_on.unwrap_or(false) {
                    return;
                }
            }
        });
        self.dragging = Some(Dragging {
            kind,
            at,
            spot,
            _task: task,
        });
        cx.notify();
    }

    /// Scrolls if the pointer is at an end of the list. Returns whether the drag still goes on.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((kind, at)) = self
            .dragging
            .as_ref()
            .map(|dragging| (dragging.kind, dragging.at))
        else {
            return false;
        };
        if !cx.has_active_drag() {
            self.dragging = None;
            cx.notify();
            return false;
        }
        let view = self.scroll.viewport_bounds();
        if at.x >= view.left() && at.x <= view.right() {
            let step = scroll_step(at.y, view.top(), view.bottom());
            if step != px(0.) {
                self.scroll.scroll_by(step);
                cx.notify();
            }
        }
        self.follow_drag(kind, at, window, cx);
        true
    }

    /// The place below the pointer. Folders from outside are welcome on the whole page.
    fn spot_at(&self, at: Point<Pixels>, kind: Kind, window: &Window) -> Option<Spot> {
        let arranged = match kind {
            Kind::Group => return None,
            _ => self.arranged_spot(at, window),
        };
        let unarranged = || Spot {
            section: Section::Recent,
            before: None,
            mark: None,
        };
        // The order of the recent ones is that of last use, so there is nothing to move there
        arranged.or_else(|| (kind == Kind::Folders).then(unarranged))
    }

    fn arranged_spot(&self, at: Point<Pixels>, window: &Window) -> Option<Spot> {
        if !self.scroll.viewport_bounds().contains(&at) {
            return None;
        }
        let first = self.scroll.logical_scroll_top().item_ix;
        let (ix, bounds) = (first..self.lines.len())
            .map_while(|ix| Some((ix, self.scroll.bounds_for_item(ix)?)))
            .find(|(_, bounds)| at.y < bounds.bottom())?;
        let end = |section: &Section| Spot {
            section: section.clone(),
            before: None,
            mark: None,
        };
        let spot = match &self.lines[ix] {
            Line::Head { section, .. } | Line::Empty { section, .. } => end(section),
            Line::Row { place, .. } | Line::Worktree { place, .. } => {
                let rem = window.rem_size();
                // Without the space around the row, see `render_line`
                let is_last = ix + 1 == self.lines.len();
                let bottom = bounds.bottom() - if is_last { rem * 1.5 } else { px(0.) };
                let middle = (bounds.top() + rem * 0.25 + bottom) / 2.;
                // Worktrees belong to the repository above them, so only what comes after all of them is another place
                let is_below = place.main.is_some() || at.y > middle + px(1.);
                let below = self.lines[ix + 1..].iter();
                let below = below.take_while(|line| matches!(line, Line::Worktree { .. }));
                let after = ix + 1 + below.count();
                let next = match self.lines.get(after) {
                    Some(Line::Row { place: next, .. }) if next.section == place.section => Some(next),
                    _ => None,
                };
                let (before, mark) = match next {
                    _ if !is_below => (Some(place.path.clone()), (ix, false)),
                    Some(next) => (Some(next.path.clone()), (after, false)),
                    None => (None, (after - 1, true)),
                };
                Spot {
                    before,
                    mark: Some(mark),
                    ..end(&place.section)
                }
            }
        };
        (spot.section != Section::Recent).then_some(spot)
    }

    fn spot(&self) -> Option<&Spot> {
        self.dragging.as_ref()?.spot.as_ref()
    }

    /// Whether this section, which is not that of the recent ones, takes what is dragged.
    pub(super) fn is_drop_target(&self, section: &Section) -> bool {
        *section != Section::Recent && self.spot().is_some_and(|spot| spot.section == *section)
    }

    /// Whether folders would go to the page and not to one of its groups.
    pub(super) fn is_page_drop_target(&self) -> bool {
        self.spot().is_some_and(|spot| spot.section == Section::Recent)
    }

    /// A line between two repositories where the dragged ones would go.
    pub(super) fn render_drop_mark(&self, ix: usize, cx: &App) -> Option<AnyElement> {
        let (_, is_below) = self.spot()?.mark.filter(|(line, _)| *line == ix)?;
        let mark = div()
            .id("drop-mark")
            .test_support()
            .absolute()
            .left_0()
            .right_0()
            .h(px(2.))
            .rounded_full()
            .bg(cx.theme().primary)
            .map(|this| {
                if is_below {
                    this.bottom_0()
                } else {
                    this.top(px(1.))
                }
            });
        Some(mark.into_any_element())
    }

    /// Lists the repositories that the folders belong to. A single folder that has none can get one.
    fn take_folders(
        &mut self,
        folders: Vec<PathBuf>,
        spot: Spot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let work = cx.background_spawn(async move {
            let look = |folder: PathBuf| match Repository::open(&folder) {
                Ok(repo) => Ok(repo.root().to_owned()),
                Err(error) => Err((folder, error)),
            };
            folders.into_iter().map(look).collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let looked_at = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let is_single = looked_at.len() == 1;
                let (mut roots, mut plain, mut failure) = (Vec::new(), Vec::new(), None);
                for result in looked_at {
                    match result {
                        Ok(root) => roots.push(root),
                        Err((folder, error)) if error.code == ErrorCode::NotARepository => plain.push(folder),
                        Err((_, error)) => failure = failure.or_else(|| open_failure(error)),
                    }
                }
                this.list_dropped(roots, &spot, window, cx);
                if let Some(error) = failure {
                    dialogs::show_error(error, window, cx);
                }
                match plain.pop() {
                    Some(folder) if is_single => this.offer_start(folder, spot, window, cx),
                    Some(_) => {
                        struct Skipped;
                        let text = t!("desktop.home.drop_skipped", count = plain.len() + 1);
                        window.push_notification(Notification::warning(text).id::<Skipped>(), cx);
                    }
                    None => {}
                }
            });
        })
        .detach();
    }

    fn offer_start(&mut self, folder: PathBuf, spot: Spot, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        dialogs::ask(
            t!("app.create.offer_title"),
            t!("app.create.offer", name = folder_name(&folder)),
            t!("app.create.start"),
            window,
            cx,
            move |window, cx| {
                let (folder, spot) = (folder.clone(), spot.clone());
                let _ = owner.update(cx, |_, cx| {
                    let work = cx.background_spawn(async move {
                        Ok::<_, GitError>(Repository::init(&folder)?.root().to_owned())
                    });
                    cx.spawn_in(window, async move |this, cx| {
                        let result = work.await;
                        let _ = this.update_in(cx, |this, window, cx| match result {
                            Ok(root) => this.list_dropped(vec![root], &spot, window, cx),
                            Err(error) => dialogs::show_error(error, window, cx),
                        });
                    })
                    .detach();
                });
            },
        );
    }

    /// Puts repositories where they were dropped, and shows them there.
    fn list_dropped(
        &mut self,
        mut roots: Vec<PathBuf>,
        spot: &Spot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Two folders may belong to the same repository
        let mut seen = HashSet::new();
        roots.retain(|root| seen.insert(root.clone()));
        if roots.is_empty() {
            return;
        }
        let library = &settings(cx).desktop.library;
        // The group may have been removed while the folders were looked at
        let section = match &spot.section {
            Section::Group(name) if library.groups.iter().all(|group| group.name != *name) => Section::Recent,
            section => section.clone(),
        };
        let what = match roots.as_slice() {
            [root] => project_name(root, cx),
            _ => t!("desktop.home.selected", count = roots.len()),
        };
        let text = if section == Section::Recent {
            // Those with a place of their own keep it
            let is_arranged = |root: &Path| {
                let entry = library.find(root);
                entry.is_some_and(|entry| entry.favorite || entry.group.is_some())
            };
            let fresh: Vec<PathBuf> = roots.iter().filter(|root| !is_arranged(root)).cloned().collect();
            let is_known = fresh.is_empty();
            list_repos(cx, &fresh);
            if is_known {
                t!("desktop.home.drop_known", name = what)
            } else {
                t!("desktop.home.drop_added", name = what, place = section.title())
            }
        } else {
            arrange(cx, |library| {
                section.take(library, &roots, spot.before.as_deref())
            });
            t!("desktop.home.drop_added", name = what, place = section.title())
        };
        struct Added;
        window.push_notification(Notification::success(text).id::<Added>(), cx);
        self.rebuild(cx);
        self.look(cx);
        self.show_added(Some(&section), &roots, cx);
    }

    /// Shows what was put back after it had been taken off the page.
    pub fn show_restored(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        self.rebuild(cx);
        self.look(cx);
        self.show_added(None, paths, cx);
    }

    /// Selects what was added, so that Enter opens it, and scrolls there if it is out of sight. Without a section it
    /// is looked for in all of them.
    fn show_added(&mut self, section: Option<&Section>, roots: &[PathBuf], cx: &mut Context<Self>) {
        let is_added = |path: &PathBuf| roots.contains(path);
        // A favorite may be in a group as well, and selecting it twice would undo it
        let mut seen = HashSet::new();
        let here = self.places.iter().filter(|place| {
            section.is_none_or(|section| place.section == *section)
                && is_added(&place.path)
                && seen.insert(&place.path)
        });
        let mut added: Vec<_> = here.cloned().collect();
        if added.is_empty() {
            // It has a place in another section already
            added.extend(self.places.iter().find(|place| is_added(&place.path)).cloned());
        }
        let Some(first) = added.first().cloned() else {
            // In a closed group, or not what the filter looks for
            return;
        };
        self.select(
            |selected, _| {
                selected.clear();
                added.into_iter().rev().for_each(|place| selected.toggle(place));
            },
            cx,
        );
        let is_first = |line: &Line| matches!(line, Line::Row { place, .. } if *place == first);
        let Some(ix) = self.lines.iter().position(is_first) else {
            return;
        };
        // None of the new lines has been measured yet
        let top = self.scroll.logical_scroll_top().item_ix;
        let fitting = (self.scroll.viewport_bounds().size.height / px(ROW_HEIGHT)) as usize;
        if ix < top || ix >= top + fitting {
            self.scroll.scroll_to(ListOffset {
                item_ix: ix.saturating_sub(fitting / 3),
                offset_in_item: px(0.),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_scrolls_faster_towards_its_ends() {
        let step = |y: f32| f32::from(scroll_step(px(y), px(100.), px(700.)));
        assert_eq!(step(400.), 0.);
        assert_eq!(step(148.), 0.);
        assert_eq!(step(124.), -6.);
        assert_eq!(step(100.), -12.);
        // Above the list, over the header or the title bar
        assert_eq!(step(0.), -24.);
        assert_eq!(step(676.), 6.);
        assert_eq!(step(900.), 24.);
        // Not laid out yet
        assert_eq!(scroll_step(px(5.), px(0.), px(0.)), px(0.));
    }
}
