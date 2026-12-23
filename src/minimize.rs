//! Minimizing: a window leaves the screen, with its dialogs, and stays
//! listed in the overview and Alt+Tab until the user or an app picks it
//! again. It keeps its layout and its group.
//!
//! A window and its dialogs, theirs included, are a family here and are
//! always minimized and restored together.

use smithay::{
    desktop::PopupManager,
    utils::{Logical, Point},
};
use tracing::info;

use crate::{focus::WindowId, state::State};

impl State {
    /// Takes window `id` and its family off the screen. The focus goes to
    /// the most recently used window still shown.
    pub fn minimize_window(&mut self, id: WindowId) {
        let family: Vec<WindowId> = self
            .family_of(id)
            .into_iter()
            .filter(|&w| self.window(w).is_some_and(|w| w.on_screen()))
            .collect();
        if family.is_empty() {
            return;
        }
        self.close_menus_of(&family);
        // Most recently used first, so demoting keeps their order.
        for &member in &family {
            self.hide_minimized(member);
            self.desktops.demote(member, &mut self.focus);
        }
        info!(window = id.0, "window minimized");
        self.sync_focus();
        // The pointer is over whatever was behind the window now.
        self.refresh_pointer_focus();
    }

    fn hide_minimized(&mut self, id: WindowId) {
        let Some(window) = self.windows.iter_mut().find(|w| w.id == id) else {
            return;
        };
        window.minimized = true;
        let element = window.window.clone();
        // `sync_focus` only reaches windows in the space, so the client is
        // told here that its window is no longer the active one.
        element.set_activated(false);
        if let Some(toplevel) = element.toplevel() {
            toplevel.send_pending_configure();
        }
        self.space.unmap_elem(&element);
    }

    /// Puts window `id`'s family back on the screen where it is minimized,
    /// and returns the windows that came back, least recently used first.
    fn restore_window(&mut self, id: WindowId) -> Vec<WindowId> {
        let mut family = self.family_of(id);
        family.retain(|&w| self.window(w).is_some_and(|w| w.minimized));
        family.reverse();
        for &member in &family {
            if let Some(window) = self.windows.iter_mut().find(|w| w.id == member) {
                window.minimized = false;
            }
            // Ahead of the windows still minimized, which stay last.
            self.focus.promote(member);
            self.place_window(member);
            info!(window = member.0, "window restored");
        }
        family
    }

    /// Focuses a window because the user, its client or its appearing asked
    /// for it, recording it as most recently used. A minimized window comes
    /// back first, and a window on another desktop brings that desktop.
    pub fn focus_window(&mut self, id: WindowId) {
        self.focus_entry(&[id]);
    }

    /// Focuses an entry picked in the overview or Alt+Tab: its first window.
    /// An entry with every window minimized, such as a whole group, comes
    /// back as its thumbnail shows it; otherwise its minimized windows stay
    /// away.
    pub fn pick_entry(&mut self, windows: &[WindowId]) {
        let all_minimized = windows
            .iter()
            .all(|&id| self.window(id).is_some_and(|w| w.minimized));
        if all_minimized {
            self.focus_entry(windows);
        } else {
            self.focus_entry(&windows[..windows.len().min(1)]);
        }
    }

    /// Restores `windows` and focuses the first, showing its desktop if
    /// it is on another one.
    fn focus_entry(&mut self, windows: &[WindowId]) {
        let Some(&first) = windows.first() else {
            return;
        };
        self.show_desktop_of(first);
        let mut restored = Vec::new();
        for &id in windows.iter().rev() {
            restored.extend(self.restore_window(id));
        }
        self.focus.promote(first);
        self.sync_focus();
        if !restored.is_empty() {
            self.raise_restored_dialogs(&restored);
            self.restore_on_other_desktops(first, &restored);
            self.refresh_pointer_focus();
        }
    }

    /// Focusing a window raises it above its dialogs that are not modal.
    /// Dialogs that just came back with their window go on top again, the
    /// focused window last if it is one of them.
    fn raise_restored_dialogs(&mut self, restored: &[WindowId]) {
        let focused = self.focused_window();
        for &id in restored.iter().chain(&focused) {
            if self.parent_of(id).is_some() {
                self.raise_with_dialogs(id, false);
            }
        }
    }

    /// Brings pinned windows that just came back forward on the desktops not
    /// shown too, in the order they have here. `first`, now focused, goes
    /// along though it may not have been minimized: a dialog that opened for
    /// a minimized window must not end up behind it.
    fn restore_on_other_desktops(&mut self, first: WindowId, restored: &[WindowId]) {
        let mut windows = self.focus.order().to_vec();
        windows.retain(|id| *id == first || restored.contains(id));
        let stack = self.stacking_order_of(&windows);
        self.desktops.restore(&windows, &stack);
    }

    /// The window with the focus: none while every window is minimized, or
    /// while the current desktop has none.
    pub fn focused_window(&self) -> Option<WindowId> {
        self.focus
            .current()
            .filter(|&id| self.desktops.is_current(id))
            .filter(|&id| self.window(id).is_some_and(|w| !w.minimized))
    }

    /// The windows minimized and restored along with window `id`, itself
    /// included: the outermost window it is a dialog of and all dialogs
    /// under that one, most recently used first.
    fn family_of(&self, id: WindowId) -> Vec<WindowId> {
        let root = self.ancestors_of(id).last().copied().unwrap_or(id);
        self.focus
            .order()
            .iter()
            .copied()
            .filter(|&w| self.window(w).is_some_and(|w| w.mapped))
            .filter(|&w| w == id || w == root || self.ancestors_of(w).contains(&root))
            .collect()
    }

    /// Closes the menus open on `windows`, whose grabs would keep the
    /// keyboard and the pointer from the window focused next.
    pub fn close_menus_of(&mut self, windows: &[WindowId]) {
        let mut closed = false;
        for &id in windows {
            let Some(surface) = self.window(id).and_then(|w| w.wl_surface()) else {
                continue;
            };
            let popups: Vec<_> = PopupManager::popups_for_surface(surface).collect();
            for (popup, _) in popups {
                // Only a dead surface fails, and it has no menu to close.
                let _ = PopupManager::dismiss_popup(surface, &popup);
                closed = true;
            }
        }
        if closed {
            self.release_grabs();
        }
    }

    /// Where each of an entry's windows is drawn in the entry's thumbnail.
    /// Minimized windows are left out (`None`) as long as one of the entry's
    /// windows is on the screen, and are where they would sit when none is.
    pub fn thumbnail_places(
        &self,
        windows: &[WindowId],
    ) -> Vec<(WindowId, Option<Point<i32, Logical>>)> {
        let any_shown = windows
            .iter()
            .any(|&id| self.window(id).is_some_and(|w| w.on_screen()));
        windows
            .iter()
            .map(|&id| {
                let place = if any_shown {
                    self.window(id)
                        .and_then(|w| self.space.element_location(&w.window))
                } else {
                    self.resting_location(id)
                };
                (id, place)
            })
            .collect()
    }
}
