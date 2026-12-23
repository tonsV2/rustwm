//! Desktops: nine screenfuls of windows, one of them shown at a time, on
//! every output at once. Each has its own windows, focus history and
//! stacking order.
//!
//! [`Desktops`] is pure bookkeeping with no Smithay types, so it can be unit
//! tested in isolation.

use std::collections::HashMap;

use tracing::info;

use crate::{
    focus::{FocusHistory, WindowId},
    state::State,
};

const COUNT: usize = 9;

/// One of the nine desktops, as an index from 0.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Desktop(usize);

impl Desktop {
    /// The desktop the user knows as `number`, from 1 to 9.
    pub fn from_number(number: u8) -> Option<Self> {
        let index = usize::from(number).checked_sub(1)?;
        (index < COUNT).then_some(Self(index))
    }

    pub fn number(self) -> usize {
        self.0 + 1
    }
}

/// Which desktop each window is on, and the state of the desktops not shown.
///
/// The current desktop's focus history is `State::focus`, which the methods
/// here take as `focus`, and its stacking order is the space's. Its slot in
/// `parked` is empty.
#[derive(Debug, Default)]
pub struct Desktops {
    current: Desktop,
    /// Only mapped windows are on a desktop.
    windows: HashMap<WindowId, Desktop>,
    parked: [Parked; COUNT],
}

#[derive(Debug, Default)]
struct Parked {
    focus: FocusHistory,
    /// The windows to show, back to front. It can also hold minimized ones,
    /// which are skipped when the desktop is shown.
    stack: Vec<WindowId>,
}

impl Parked {
    fn raise(&mut self, id: WindowId) {
        self.stack.retain(|&w| w != id);
        self.stack.push(id);
    }
}

impl Desktops {
    pub fn current(&self) -> Desktop {
        self.current
    }

    /// The desktop window `id` is on; `None` while it is not mapped.
    pub fn of(&self, id: WindowId) -> Option<Desktop> {
        self.windows.get(&id).copied()
    }

    pub fn is_current(&self, id: WindowId) -> bool {
        self.of(id) == Some(self.current)
    }

    /// Puts a newly mapped window on `desktop`, out of any focus history it
    /// got into before it was mapped. It joins `desktop`'s when it is
    /// promoted.
    pub fn open(&mut self, id: WindowId, desktop: Desktop, focus: &mut FocusHistory) {
        self.remove(id, focus);
        self.windows.insert(id, desktop);
    }

    /// Makes window `id` the most recently used on its desktop, and the
    /// front one if that desktop is not shown.
    pub fn promote(&mut self, id: WindowId, focus: &mut FocusHistory) {
        match self.of(id) {
            Some(desktop) if desktop != self.current => {
                let parked = &mut self.parked[desktop.0];
                parked.focus.promote(id);
                parked.raise(id);
            }
            _ => focus.promote(id),
        }
    }

    /// Forgets a destroyed or unmapped window, whichever desktop it is on.
    pub fn remove(&mut self, id: WindowId, focus: &mut FocusHistory) {
        self.windows.remove(&id);
        focus.remove(id);
        for parked in &mut self.parked {
            parked.focus.remove(id);
            parked.stack.retain(|&w| w != id);
        }
    }

    /// Makes `to` the current desktop. `stack` is what the desktop left
    /// behind shows, back to front; returns the same for `to`.
    pub fn switch(
        &mut self,
        to: Desktop,
        stack: Vec<WindowId>,
        focus: &mut FocusHistory,
    ) -> Vec<WindowId> {
        if to == self.current {
            return stack;
        }
        let left = &mut self.parked[self.current.0];
        left.focus = std::mem::take(focus);
        left.stack = stack;
        self.current = to;
        let shown = std::mem::take(&mut self.parked[to.0]);
        *focus = shown.focus;
        shown.stack
    }

    /// Moves `windows`, most recently used first, from the current desktop
    /// to `to`, where they become the most recently used. `stack` has those
    /// of them that are shown, back to front; the others are minimized and
    /// stay last in the focus history.
    pub fn move_windows(
        &mut self,
        windows: &[WindowId],
        stack: &[WindowId],
        to: Desktop,
        focus: &mut FocusHistory,
    ) {
        if to == self.current {
            return;
        }
        for &id in windows.iter().rev() {
            self.remove(id, focus);
            self.windows.insert(id, to);
            self.parked[to.0].focus.promote(id);
        }
        let target = &mut self.parked[to.0];
        for &id in windows.iter().filter(|id| !stack.contains(id)) {
            target.focus.demote(id);
        }
        target.stack.extend(stack);
    }
}

impl State {
    /// Shows `desktop` on every output, with the focus on the window used
    /// last there. Closes the overview, also when `desktop` is already the
    /// current one.
    pub fn switch_desktop(&mut self, desktop: Desktop) {
        if desktop == self.desktops.current() {
            self.close_overview();
            return;
        }
        self.focus.cancel_switch();
        self.switcher.hide();
        let shown = self.stacking_order();
        self.close_menus_of(&shown);
        self.close_layer_menu();
        self.release_grabs();

        for &id in &shown {
            self.take_off_screen(id);
        }
        let stack = self.desktops.switch(desktop, shown, &mut self.focus);
        self.mark_elsewhere();
        // The stack only gives the order: a desktop left while no output was
        // there to show it left an empty one, so its windows go in behind.
        let mut order: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|w| w.on_screen() && !stack.contains(&w.id))
            .map(|w| w.id)
            .collect();
        order.extend(stack);
        for id in order {
            if self.window(id).is_some_and(|w| w.on_screen()) {
                self.place_window(id);
            }
        }
        info!(desktop = desktop.number(), "desktop switched");

        // Closing the overview syncs the focus itself. It waits until here
        // so that no window of the desktop left behind gets the keyboard.
        if self.overview.open {
            self.close_overview();
        } else {
            self.sync_focus();
            self.refresh_pointer_focus();
        }
    }

    /// Moves window `id`, on the current desktop, to `desktop` without
    /// following it. Its dialogs and its group go along.
    pub fn move_to_desktop(&mut self, id: WindowId, desktop: Desktop) {
        if desktop == self.desktops.current() || !self.desktops.is_current(id) {
            return;
        }
        let windows = self.moving_with(id);
        let mut stack = self.stacking_order();
        stack.retain(|w| windows.contains(w));
        self.close_menus_of(&windows);
        for &window in &stack {
            self.take_off_screen(window);
        }
        self.desktops
            .move_windows(&windows, &stack, desktop, &mut self.focus);
        self.mark_elsewhere();
        info!(
            window = id.0,
            desktop = desktop.number(),
            "window moved to desktop"
        );
        self.sync_focus();
        self.refresh_pointer_focus();
    }

    /// Shows the desktop window `id` is on, if it is another one, with `id`
    /// as its most recently used window so that no other window there gets
    /// the focus in between.
    pub fn show_desktop_of(&mut self, id: WindowId) {
        if let Some(desktop) = self.desktops.of(id)
            && desktop != self.desktops.current()
        {
            self.desktops.promote(id, &mut self.focus);
            self.switch_desktop(desktop);
        }
    }

    /// Puts newly mapped window `id` on its parent's desktop, or on the
    /// current one. Returns whether that is the current one.
    pub fn open_on_desktop(&mut self, id: WindowId) -> bool {
        let desktop = self
            .parent_of(id)
            .and_then(|parent| self.desktops.of(parent))
            .unwrap_or(self.desktops.current());
        self.desktops.open(id, desktop, &mut self.focus);
        self.mark_elsewhere();
        if desktop == self.desktops.current() {
            return true;
        }
        // While logging out, a save prompt must be seen to be answered.
        if self.end_session_is_closing() {
            self.switch_desktop(desktop);
            return true;
        }
        // In front there, as a new window would be here.
        self.desktops.promote(id, &mut self.focus);
        info!(
            window = id.0,
            desktop = desktop.number(),
            "window opened on hidden desktop"
        );
        false
    }

    /// Forgets window `id`, unmapped or destroyed, on whichever desktop it is.
    pub fn leave_desktop(&mut self, id: WindowId) {
        self.desktops.remove(id, &mut self.focus);
        if let Some(window) = self.windows.iter_mut().find(|w| w.id == id) {
            window.elsewhere = false;
        }
    }

    /// Takes window `id` out of the space and tells its client it is no
    /// longer the active window, since `sync_focus` only reaches windows in
    /// the space.
    fn take_off_screen(&mut self, id: WindowId) {
        let Some(element) = self.window(id).map(|w| w.window.clone()) else {
            return;
        };
        element.set_activated(false);
        if let Some(toplevel) = element.toplevel() {
            toplevel.send_pending_configure();
        }
        self.space.unmap_elem(&element);
    }

    /// Marks each window as on the current desktop or elsewhere.
    fn mark_elsewhere(&mut self) {
        let current = self.desktops.current();
        for window in &mut self.windows {
            window.elsewhere = self
                .desktops
                .of(window.id)
                .is_some_and(|desktop| desktop != current);
        }
    }

    /// The windows on the screen, back to front.
    fn stacking_order(&self) -> Vec<WindowId> {
        self.space
            .elements()
            .filter_map(|element| self.windows.iter().find(|w| &w.window == element))
            .map(|w| w.id)
            .collect()
    }

    /// Window `id` and the windows of the current desktop that move with it,
    /// most recently used first: dialogs with their window, a group whole.
    fn moving_with(&self, id: WindowId) -> Vec<WindowId> {
        let order = self.focus.order();
        let mut moving = vec![id];
        // A group brings in its members' dialogs, and a dialog can be in a
        // group itself, so look again until nothing new turns up.
        loop {
            let more: Vec<WindowId> = order
                .iter()
                .copied()
                .filter(|w| !moving.contains(w))
                .filter(|&w| moving.iter().any(|&m| self.move_together(m, w)))
                .collect();
            if more.is_empty() {
                break;
            }
            moving.extend(more);
        }
        order
            .iter()
            .copied()
            .filter(|w| moving.contains(w))
            .collect()
    }

    fn move_together(&self, a: WindowId, b: WindowId) -> bool {
        let group = self.groups.group_of(a);
        let root_of = |id: WindowId| self.ancestors_of(id).last().copied().unwrap_or(id);
        (group.is_some() && group == self.groups.group_of(b)) || root_of(a) == root_of(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop(number: u8) -> Desktop {
        Desktop::from_number(number).unwrap()
    }

    fn ids(ids: &[u64]) -> Vec<WindowId> {
        ids.iter().map(|&id| WindowId(id)).collect()
    }

    /// Windows opened on the current desktop, the last one focused.
    fn open(desktops: &mut Desktops, focus: &mut FocusHistory, windows: &[u64]) {
        for id in ids(windows) {
            desktops.open(id, desktops.current(), focus);
            desktops.promote(id, focus);
        }
    }

    #[test]
    fn desktops_are_numbered_from_one_to_nine() {
        assert_eq!(Desktop::from_number(0), None);
        assert_eq!(Desktop::from_number(10), None);
        assert_eq!(Desktop::from_number(1), Some(Desktop::default()));
        assert_eq!(desktop(9).number(), 9);
    }

    #[test]
    fn each_desktop_keeps_its_history_and_stack() {
        let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
        open(&mut desktops, &mut focus, &[1, 2]);
        // 1 is in front though 2 was used last, as in a group.
        let stack = desktops.switch(desktop(2), ids(&[2, 1]), &mut focus);
        assert_eq!(stack, []);
        assert_eq!(focus.current(), None);
        assert!(!desktops.is_current(WindowId(1)));

        open(&mut desktops, &mut focus, &[3]);
        assert_eq!(focus.order(), ids(&[3]));
        assert_eq!(desktops.of(WindowId(3)), Some(desktop(2)));

        let stack = desktops.switch(desktop(1), ids(&[3]), &mut focus);
        assert_eq!(stack, ids(&[2, 1]));
        assert_eq!(focus.order(), ids(&[2, 1]));
        assert!(desktops.is_current(WindowId(1)));
        assert_eq!(
            desktops.switch(desktop(2), stack, &mut focus),
            ids(&[3]),
            "desktop 2 is as it was left"
        );
    }

    #[test]
    fn switching_to_the_current_desktop_changes_nothing() {
        let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
        open(&mut desktops, &mut focus, &[1, 2]);
        let stack = desktops.switch(desktop(1), ids(&[1, 2]), &mut focus);
        assert_eq!(stack, ids(&[1, 2]));
        assert_eq!(focus.order(), ids(&[2, 1]));
    }

    #[test]
    fn a_moved_window_is_the_most_recent_and_in_front() {
        let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
        open(&mut desktops, &mut focus, &[3]);
        desktops.switch(desktop(2), ids(&[3]), &mut focus);
        open(&mut desktops, &mut focus, &[1, 2]);

        desktops.move_windows(&ids(&[2]), &ids(&[2]), desktop(1), &mut focus);
        assert_eq!(focus.order(), ids(&[1]));
        assert_eq!(desktops.of(WindowId(2)), Some(desktop(1)));
        let stack = desktops.switch(desktop(1), ids(&[1]), &mut focus);
        assert_eq!(stack, ids(&[3, 2]));
        assert_eq!(focus.order(), ids(&[2, 3]));
    }

    #[test]
    fn moved_minimized_windows_stay_last() {
        let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
        open(&mut desktops, &mut focus, &[3]);
        desktops.switch(desktop(2), ids(&[3]), &mut focus);
        open(&mut desktops, &mut focus, &[1, 2]);

        // 1 is minimized, so it is not in the stack.
        desktops.move_windows(&ids(&[2, 1]), &ids(&[2]), desktop(1), &mut focus);
        assert_eq!(focus.current(), None);
        let stack = desktops.switch(desktop(1), Vec::new(), &mut focus);
        assert_eq!(stack, ids(&[3, 2]));
        assert_eq!(focus.order(), ids(&[2, 3, 1]));
    }

    #[test]
    fn a_window_focused_before_it_was_mapped_opens_only_on_its_desktop() {
        let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
        open(&mut desktops, &mut focus, &[1]);
        // Asked for full screen before its first buffer, while desktop 1 showed.
        focus.promote(WindowId(2));
        desktops.switch(desktop(2), ids(&[1]), &mut focus);
        desktops.open(WindowId(2), desktop(2), &mut focus);
        desktops.promote(WindowId(2), &mut focus);
        assert_eq!(focus.order(), ids(&[2]));
        desktops.switch(desktop(1), ids(&[2]), &mut focus);
        assert_eq!(focus.order(), ids(&[1]));
    }

    #[test]
    fn a_closed_window_is_forgotten_on_any_desktop() {
        let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
        open(&mut desktops, &mut focus, &[1, 2]);
        desktops.switch(desktop(4), ids(&[1, 2]), &mut focus);
        desktops.remove(WindowId(2), &mut focus);
        assert_eq!(desktops.of(WindowId(2)), None);
        let stack = desktops.switch(desktop(1), Vec::new(), &mut focus);
        assert_eq!(stack, ids(&[1]));
        assert_eq!(focus.order(), ids(&[1]));
        desktops.remove(WindowId(1), &mut focus);
        assert_eq!(focus.current(), None);
    }

    #[test]
    fn windows_of_a_hidden_desktop_change_places_there() {
        let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
        open(&mut desktops, &mut focus, &[1, 2, 3]);
        desktops.switch(desktop(2), ids(&[1, 2, 3]), &mut focus);

        // A dialog opens there, and another window is activated.
        desktops.open(WindowId(4), desktop(1), &mut focus);
        desktops.promote(WindowId(4), &mut focus);
        desktops.promote(WindowId(1), &mut focus);
        assert_eq!(focus.current(), None);
        let stack = desktops.switch(desktop(1), Vec::new(), &mut focus);
        assert_eq!(stack, ids(&[2, 3, 4, 1]));
        assert_eq!(focus.order(), ids(&[1, 4, 3, 2]));
    }
}
