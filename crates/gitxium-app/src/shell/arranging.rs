//! The order of the tabs. Pinned ones always come first.

use std::path::Path;

use gpui_kit::{Context, Window};

use super::{Shell, Tab};

/// Repairs the order of restored tabs, and says where the active one is then.
pub(super) fn pinned_first(tabs: Vec<Tab>, active: Option<usize>) -> (Vec<Tab>, Option<usize>) {
    let mut tabs: Vec<(usize, Tab)> = tabs.into_iter().enumerate().collect();
    tabs.sort_by_key(|(_, tab)| !tab.pinned);
    let active = active.and_then(|active| tabs.iter().position(|(ix, _)| *ix == active));
    (tabs.into_iter().map(|(_, tab)| tab).collect(), active)
}

impl Shell {
    /// Puts a tab at a place, or at the end, as far as pinned tabs can stay together. Returns where it is now.
    pub(super) fn insert(&mut self, tab: Tab, at: Option<usize>) -> usize {
        let pinned = self.tabs.iter().filter(|tab| tab.pinned).count();
        let count = self.tabs.len();
        let wanted = at.unwrap_or(count);
        let ix = if tab.pinned {
            wanted.min(pinned)
        } else {
            wanted.clamp(pinned, count)
        };
        self.tabs.insert(ix, tab);
        if let Some(active) = &mut self.active
            && *active >= ix
        {
            *active += 1;
        }
        ix
    }

    /// Moves a tab to where it will have this many tabs before it. The tab in front stays in front.
    fn rearrange(&mut self, from: usize, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        let in_front = self.active == Some(from);
        let tab = self.tabs.remove(from);
        self.active = self
            .active
            .filter(|_| !in_front)
            .map(|active| if active > from { active - 1 } else { active });
        let ix = self.insert(tab, Some(to));
        if in_front {
            self.active = Some(ix);
        }
        self.tab_scroll.scroll_to_item(ix);
        self.refresh_menus(window, cx);
        cx.notify();
    }

    /// Puts a tab where this many of the present tabs are before it.
    pub(super) fn move_to_slot(
        &mut self,
        path: &Path,
        slot: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self.tabs.iter().position(|tab| tab.path == path) else {
            return;
        };
        let to = if slot > from { slot - 1 } else { slot };
        if to != from {
            self.rearrange(from, to, window, cx);
        }
    }

    /// The keyboard's way of dragging a tab within its window.
    pub fn shift_tab(&mut self, path: &Path, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.tabs.iter().position(|tab| tab.path == path) else {
            return;
        };
        let to = if forward {
            Some(from + 1)
        } else {
            from.checked_sub(1)
        };
        // The ends of the pinned and of the other tabs are ends for this too
        if let Some(to) = to.filter(|to| {
            let other = self.tabs.get(*to);
            other.is_some_and(|other| other.pinned == self.tabs[from].pinned)
        }) {
            self.rearrange(from, to, window, cx);
        }
    }

    /// A tab joins the end of the pinned ones, or becomes the first of the others.
    pub fn toggle_pin(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.tabs.iter().position(|tab| tab.path == path) else {
            return;
        };
        self.tabs[ix].pinned ^= true;
        let before = self.tabs.iter().enumerate();
        let pinned = before.filter(|(other, tab)| *other != ix && tab.pinned).count();
        self.rearrange(ix, pinned, window, cx);
    }
}
