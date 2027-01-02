//! Desktops: nine screenfuls of windows, one of them shown at a time, on
//! every output at once. Each has its own windows, focus history and
//! stacking order.
//!
//! [`Desktops`] is pure bookkeeping with no Smithay types, so it can be unit
//! tested in isolation.

use std::collections::HashMap;

use smithay::utils::{Logical, Point};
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

    /// The desktop before this one; `None` for the first.
    pub fn previous(self) -> Option<Self> {
        self.0.checked_sub(1).map(Self)
    }

    /// The desktop after this one; `None` for the last.
    pub fn next(self) -> Option<Self> {
        let index = self.0 + 1;
        (index < COUNT).then_some(Self(index))
    }
}

/// Where a window is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    On(Desktop),
    /// On every desktop.
    Pinned,
}

/// Which desktop each window is on, and the state of the desktops not shown.
///
/// The current desktop's focus history is `State::focus`, which the methods
/// here take as `focus`, and its stacking order is the space's. Its slot in
/// `parked` is empty.
///
/// A pinned window is in the current focus history and in the history and
/// stack of every parked desktop other than the current one. Each desktop
/// has it at a place of its own. While it is minimized it is last in all the
/// histories, and a stack can lack it until it is restored.
#[derive(Debug, Default)]
pub struct Desktops {
    current: Desktop,
    /// Only mapped windows are on a desktop.
    windows: HashMap<WindowId, Place>,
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

    /// Makes `windows`, most recently used first, the most recently used
    /// here. `stack` has those of them that are shown, back to front, and
    /// they go in front; the others are minimized and go last in the focus
    /// history.
    fn arrive(&mut self, windows: &[WindowId], stack: &[WindowId]) {
        for &id in windows.iter().rev() {
            self.focus.promote(id);
        }
        for &id in windows.iter().filter(|id| !stack.contains(id)) {
            self.focus.demote(id);
        }
        for &id in stack {
            self.raise(id);
        }
    }
}

impl Desktops {
    pub fn current(&self) -> Desktop {
        self.current
    }

    /// The desktop window `id` is on, the current one if it is pinned;
    /// `None` while it is not mapped.
    pub fn of(&self, id: WindowId) -> Option<Desktop> {
        self.place(id).map(|place| match place {
            Place::On(desktop) => desktop,
            Place::Pinned => self.current,
        })
    }

    /// Where window `id` is; `None` while it is not mapped.
    pub fn place(&self, id: WindowId) -> Option<Place> {
        self.windows.get(&id).copied()
    }

    pub fn is_pinned(&self, id: WindowId) -> bool {
        self.place(id) == Some(Place::Pinned)
    }

    pub fn is_current(&self, id: WindowId) -> bool {
        self.of(id) == Some(self.current)
    }

    fn shows(&self, desktop: Desktop, id: WindowId) -> bool {
        self.is_pinned(id) || self.place(id) == Some(Place::On(desktop))
    }

    /// The desktops in use, in order: the ones with windows of their own and
    /// the current one. Pinned windows are everywhere, so they do not count.
    pub fn used(&self) -> Vec<Desktop> {
        (0..COUNT)
            .map(Desktop)
            .filter(|&desktop| {
                desktop == self.current || self.windows.values().any(|&p| p == Place::On(desktop))
            })
            .collect()
    }

    /// The desktops to choose from: the ones in use and the first other one,
    /// for starting afresh.
    pub fn choices(&self) -> Vec<Desktop> {
        let mut choices = self.used();
        let empty = (0..COUNT).map(Desktop).find(|d| !choices.contains(d));
        choices.extend(empty);
        choices.sort();
        choices
    }

    /// The desktops next to the current one whose edge the overview shows:
    /// the one before and the one after, each only if it is among the
    /// [`choices`](Self::choices). An unused one in between shows nothing.
    pub fn neighbours(&self) -> (Option<Desktop>, Option<Desktop>) {
        let choices = self.choices();
        let offered = |desktop: Option<Desktop>| desktop.filter(|d| choices.contains(d));
        (
            offered(self.current.previous()),
            offered(self.current.next()),
        )
    }

    /// Puts a newly mapped window at `place`, out of any focus history it
    /// got into before it was mapped. It joins its desktop's when it is
    /// promoted; a pinned one is at once the most recently used and the front
    /// one on every desktop not shown.
    pub fn open(&mut self, id: WindowId, place: Place, focus: &mut FocusHistory) {
        self.remove(id, focus);
        self.windows.insert(id, place);
        if place == Place::Pinned {
            for parked in self.parked_elsewhere() {
                parked.arrive(&[id], &[id]);
            }
        }
    }

    /// Puts `windows`, on the current desktop and most recently used first,
    /// on every desktop. On the others they arrive as moved windows do, with
    /// `stack` as in [`Self::move_windows`]; the current one stays as it is.
    pub fn pin(&mut self, windows: &[WindowId], stack: &[WindowId]) {
        for &id in windows {
            self.windows.insert(id, Place::Pinned);
        }
        for parked in self.parked_elsewhere() {
            parked.arrive(windows, stack);
        }
    }

    /// Leaves pinned `windows` on the current desktop only.
    pub fn unpin(&mut self, windows: &[WindowId]) {
        for &id in windows {
            self.windows.insert(id, Place::On(self.current));
            self.forget_parked(id);
        }
    }

    /// Lets window `id`, which has the focus, keep it when `to` is shown
    /// next, if it is pinned.
    pub fn keep_focus(&mut self, id: WindowId, to: Desktop) {
        if self.is_pinned(id) && to != self.current {
            self.parked[to.0].arrive(&[id], &[id]);
        }
    }

    /// Makes minimized window `id` the least recently used, on every desktop
    /// if it is pinned.
    pub fn demote(&mut self, id: WindowId, focus: &mut FocusHistory) {
        focus.demote(id);
        if self.is_pinned(id) {
            for parked in self.parked_elsewhere() {
                parked.focus.demote(id);
            }
        }
    }

    /// Makes the pinned ones of `windows`, back from being minimized, the
    /// most recently used and the front ones on every desktop not shown.
    /// `windows` is most recently used first and `stack` has the same windows
    /// back to front.
    pub fn restore(&mut self, windows: &[WindowId], stack: &[WindowId]) {
        let pinned = |ids: &[WindowId]| -> Vec<WindowId> {
            ids.iter()
                .copied()
                .filter(|&id| self.is_pinned(id))
                .collect()
        };
        let (windows, stack) = (pinned(windows), pinned(stack));
        for parked in self.parked_elsewhere() {
            parked.arrive(&windows, &stack);
        }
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
        self.forget_parked(id);
    }

    fn forget_parked(&mut self, id: WindowId) {
        for parked in &mut self.parked {
            parked.focus.remove(id);
            parked.stack.retain(|&w| w != id);
        }
    }

    /// The desktops not shown.
    fn parked_elsewhere(&mut self) -> impl Iterator<Item = &mut Parked> {
        let current = self.current.0;
        self.parked
            .iter_mut()
            .enumerate()
            .filter(move |&(index, _)| index != current)
            .map(|(_, parked)| parked)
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
        for &id in windows {
            self.remove(id, focus);
            self.windows.insert(id, Place::On(to));
        }
        self.parked[to.0].arrive(windows, stack);
    }
}

impl State {
    /// Shows `desktop` on every output, with the focus on the window used
    /// last there, or still on the focused window if that is pinned. Closes
    /// the overview and shows the desktop indicator, also when `desktop` is
    /// already the current one.
    pub fn switch_desktop(&mut self, desktop: Desktop) {
        if desktop == self.desktops.current() {
            self.close_overview();
            self.show_desktop_indicator();
            return;
        }
        self.focus.cancel_switch();
        self.switcher.hide();
        let shown = self.stacking_order();
        self.close_menus_of(&shown);
        self.close_layer_menu();
        self.release_grabs();

        if let Some(focused) = self.focused_window() {
            self.desktops.keep_focus(focused, desktop);
        }
        for &id in &shown {
            if !self.desktops.is_pinned(id) {
                self.take_off_screen(id);
            }
        }
        let stack = self.desktops.switch(desktop, shown, &mut self.focus);
        self.mark_elsewhere();
        // A pinned window is still in the space, where placing it again only
        // brings it to the front, so the order comes out right.
        for id in self.shown_on(desktop, &stack) {
            self.place_window(id);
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
        self.show_desktop_indicator();
    }

    /// The windows `desktop` shows, back to front, given its `stack`. That
    /// only gives the order: a desktop left while no output was there to show
    /// it left an empty one, so windows missing from it go in behind.
    fn shown_on(&self, desktop: Desktop, stack: &[WindowId]) -> Vec<WindowId> {
        let mut order: Vec<WindowId> = self
            .windows
            .iter()
            .map(|w| w.id)
            .filter(|id| !stack.contains(id))
            .collect();
        order.extend(stack);
        order.retain(|&id| {
            self.desktops.shows(desktop, id)
                && self.window(id).is_some_and(|w| w.mapped && !w.minimized)
        });
        order
    }

    /// The windows to picture `desktop` with, front to back, and where each
    /// sits, also while it is not the current one: the ones it shows, or its
    /// minimized ones, where they would sit, when it shows none.
    pub fn desktop_places(&self, desktop: Desktop) -> Vec<(WindowId, Option<Point<i32, Logical>>)> {
        let parked = &self.desktops.parked[desktop.0];
        let (mut stack, focus) = if desktop == self.desktops.current() {
            (self.stacking_order(), &self.focus)
        } else {
            (self.shown_on(desktop, &parked.stack), &parked.focus)
        };
        if stack.is_empty() {
            let minimized = |id: &WindowId| self.window(*id).is_some_and(|w| w.minimized);
            stack = focus.order().iter().copied().filter(minimized).collect();
            stack.reverse();
        }
        let place = |id: WindowId| {
            self.window(id)
                .and_then(|w| self.space.element_location(&w.window))
                .or_else(|| self.resting_location(id))
        };
        stack.into_iter().rev().map(|id| (id, place(id))).collect()
    }

    /// Moves window `id`, on the current desktop, to `desktop` without
    /// following it. Its dialogs and its group go along. A pinned window is
    /// unpinned, so it ends up on `desktop` only.
    pub fn move_to_desktop(&mut self, id: WindowId, desktop: Desktop) {
        if self.desktops.is_pinned(id) {
            self.toggle_pin(id);
        }
        if desktop == self.desktops.current() || !self.desktops.is_current(id) {
            return;
        }
        let windows = self.moving_with(id);
        let stack = self.stacking_order_of(&windows);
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

    /// Pins window `id`, on the current desktop, to every desktop, or leaves
    /// it on this one only if it is pinned. Its dialogs and its group go
    /// along.
    pub fn toggle_pin(&mut self, id: WindowId) {
        if !self.desktops.is_current(id) {
            return;
        }
        let windows = self.moving_with(id);
        if self.desktops.is_pinned(id) {
            self.desktops.unpin(&windows);
            info!(window = id.0, "window unpinned");
        } else {
            let stack = self.stacking_order_of(&windows);
            self.desktops.pin(&windows, &stack);
            info!(window = id.0, "window pinned to every desktop");
        }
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

    /// Puts newly mapped window `id` on its parent's desktop, on every one
    /// if its parent is pinned, or on the current one. Returns whether it is
    /// on the current one.
    pub fn open_on_desktop(&mut self, id: WindowId) -> bool {
        let place = self
            .parent_of(id)
            .and_then(|parent| self.desktops.place(parent))
            .unwrap_or(Place::On(self.desktops.current()));
        self.desktops.open(id, place, &mut self.focus);
        self.mark_elsewhere();
        let Place::On(desktop) = place else {
            return true;
        };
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

    /// Unpins the dialogs of pinned window `id`, which is going away: it comes
    /// back unpinned if it is mapped again, and they must not stay pinned
    /// without it.
    pub fn unpin_dialogs_of(&mut self, id: WindowId) {
        if !self.desktops.is_pinned(id) {
            return;
        }
        let dialogs: Vec<WindowId> = self
            .windows
            .iter()
            .map(|w| w.id)
            .filter(|&w| self.desktops.is_pinned(w) && self.ancestors_of(w).contains(&id))
            .collect();
        self.desktops.unpin(&dialogs);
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

    /// Those of `windows` that are on the screen, back to front.
    pub fn stacking_order_of(&self, windows: &[WindowId]) -> Vec<WindowId> {
        let mut stack = self.stacking_order();
        stack.retain(|id| windows.contains(id));
        stack
    }

    /// Window `id` and the windows of the current desktop that move with it,
    /// most recently used first: dialogs with their window, a group whole.
    pub fn moving_with(&self, id: WindowId) -> Vec<WindowId> {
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
            desktops.open(id, Place::On(desktops.current()), focus);
            desktops.promote(id, focus);
        }
    }

    #[test]
    fn the_choices_are_the_used_desktops_and_one_empty_one() {
        let numbers = |desktops: Vec<Desktop>| -> Vec<usize> {
            desktops.into_iter().map(Desktop::number).collect()
        };
        let used = |desktops: &Desktops| numbers(desktops.used());
        let choices = |desktops: &Desktops| numbers(desktops.choices());
        let mut focus = FocusHistory::default();
        let mut desktops = Desktops::default();
        assert_eq!(used(&desktops), [1]);
        assert_eq!(choices(&desktops), [1, 2]);

        desktops.open(WindowId(1), Place::Pinned, &mut focus);
        assert_eq!(used(&desktops), [1]);
        assert_eq!(choices(&desktops), [1, 2]);

        desktops.open(WindowId(2), Place::On(desktop(2)), &mut focus);
        desktops.open(WindowId(3), Place::On(desktop(5)), &mut focus);
        assert_eq!(used(&desktops), [1, 2, 5]);
        assert_eq!(choices(&desktops), [1, 2, 3, 5]);

        // The current desktop counts though it is empty, and 1 no longer does.
        desktops.switch(desktop(7), Vec::new(), &mut focus);
        assert_eq!(used(&desktops), [2, 5, 7]);
        assert_eq!(choices(&desktops), [1, 2, 5, 7]);

        for number in 1..=9 {
            let id = WindowId(10 + u64::from(number));
            desktops.open(id, Place::On(desktop(number)), &mut focus);
        }
        assert_eq!(used(&desktops), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(choices(&desktops), used(&desktops));
    }

    #[test]
    fn the_neighbours_are_the_adjacent_desktops_to_choose_from() {
        // Desktops with a window each on `used`, while `current` is shown.
        let neighbours = |used: &[u8], current: u8| {
            let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
            for &number in used {
                let id = WindowId(u64::from(number));
                desktops.open(id, Place::On(desktop(number)), &mut focus);
            }
            desktops.switch(desktop(current), Vec::new(), &mut focus);
            let (previous, next) = desktops.neighbours();
            (previous.map(Desktop::number), next.map(Desktop::number))
        };
        assert_eq!(neighbours(&[1, 2], 1), (None, Some(2)));
        // 3 is the lowest-numbered empty one.
        assert_eq!(neighbours(&[1, 2], 2), (Some(1), Some(3)));
        assert_eq!(neighbours(&[1, 5], 5), (None, None));
        assert_eq!(neighbours(&[8, 9], 9), (Some(8), None));
    }

    #[test]
    fn a_pinned_window_does_not_make_a_neighbour() {
        let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
        desktops.open(WindowId(1), Place::Pinned, &mut focus);
        assert_eq!(desktops.neighbours(), (None, Some(desktop(2))));
        desktops.switch(desktop(3), ids(&[1]), &mut focus);
        assert_eq!(desktops.neighbours(), (None, None));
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
        desktops.open(WindowId(2), Place::On(desktop(2)), &mut focus);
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
        desktops.open(WindowId(4), Place::On(desktop(1)), &mut focus);
        desktops.promote(WindowId(4), &mut focus);
        desktops.promote(WindowId(1), &mut focus);
        assert_eq!(focus.current(), None);
        let stack = desktops.switch(desktop(1), Vec::new(), &mut focus);
        assert_eq!(stack, ids(&[2, 3, 4, 1]));
        assert_eq!(focus.order(), ids(&[1, 4, 3, 2]));
    }

    /// Windows 1 and 2 on desktop 1, with 3 and 4 on desktop 2, and 1
    /// pinned while desktop 1 is shown.
    fn pinned() -> (Desktops, FocusHistory) {
        let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
        desktops.switch(desktop(2), Vec::new(), &mut focus);
        open(&mut desktops, &mut focus, &[3, 4]);
        desktops.switch(desktop(1), ids(&[3, 4]), &mut focus);
        open(&mut desktops, &mut focus, &[1, 2]);
        desktops.pin(&ids(&[1]), &ids(&[1]));
        (desktops, focus)
    }

    #[test]
    fn a_pinned_window_is_first_and_in_front_on_every_other_desktop() {
        let (mut desktops, mut focus) = pinned();
        assert_eq!(focus.order(), ids(&[2, 1]), "desktop 1 is as it was");
        assert!(desktops.is_pinned(WindowId(1)));
        assert!(!desktops.is_pinned(WindowId(2)));

        let mut left = ids(&[1, 2]);
        for number in 2..=9 {
            let stack = desktops.switch(desktop(number), left, &mut focus);
            let (shown, order) = if number == 2 {
                (ids(&[3, 4, 1]), ids(&[1, 4, 3]))
            } else {
                (ids(&[1]), ids(&[1]))
            };
            assert_eq!(stack, shown);
            assert_eq!(focus.order(), order);
            assert_eq!(desktops.of(WindowId(1)), Some(desktop(number)));
            assert!(desktops.is_current(WindowId(1)));
            left = stack;
        }
        let stack = desktops.switch(desktop(1), left, &mut focus);
        assert_eq!(stack, ids(&[1, 2]));
        assert_eq!(focus.order(), ids(&[2, 1]));
    }

    #[test]
    fn each_desktop_has_a_pinned_window_at_its_own_place() {
        let (mut desktops, mut focus) = pinned();
        desktops.switch(desktop(2), ids(&[1, 2]), &mut focus);
        desktops.promote(WindowId(3), &mut focus);
        let stack = desktops.switch(desktop(1), ids(&[4, 1, 3]), &mut focus);
        assert_eq!(stack, ids(&[1, 2]));
        assert_eq!(focus.order(), ids(&[2, 1]));
        let stack = desktops.switch(desktop(2), stack, &mut focus);
        assert_eq!(stack, ids(&[4, 1, 3]));
        assert_eq!(focus.order(), ids(&[3, 1, 4]));
    }

    #[test]
    fn only_a_focused_pinned_window_keeps_the_focus() {
        let (mut desktops, mut focus) = pinned();
        desktops.switch(desktop(2), ids(&[1, 2]), &mut focus);
        desktops.promote(WindowId(3), &mut focus);
        desktops.switch(desktop(1), ids(&[4, 1, 3]), &mut focus);

        // 2, not pinned, has the focus on desktop 1.
        desktops.keep_focus(WindowId(2), desktop(2));
        desktops.switch(desktop(2), ids(&[1, 2]), &mut focus);
        assert_eq!(focus.order(), ids(&[3, 1, 4]));
        desktops.switch(desktop(1), ids(&[4, 1, 3]), &mut focus);

        desktops.promote(WindowId(1), &mut focus);
        desktops.keep_focus(WindowId(1), desktop(2));
        let stack = desktops.switch(desktop(2), ids(&[2, 1]), &mut focus);
        assert_eq!(stack, ids(&[4, 3, 1]));
        assert_eq!(focus.order(), ids(&[1, 3, 4]));
    }

    #[test]
    fn an_unpinned_window_stays_on_the_current_desktop_only() {
        let (mut desktops, mut focus) = pinned();
        desktops.switch(desktop(2), ids(&[1, 2]), &mut focus);
        desktops.unpin(&ids(&[1]));
        assert_eq!(desktops.place(WindowId(1)), Some(Place::On(desktop(2))));
        assert_eq!(focus.order(), ids(&[1, 4, 3]));
        let mut left = ids(&[3, 4, 1]);
        for number in [1, 3, 4, 5, 6, 7, 8, 9] {
            left = desktops.switch(desktop(number), left, &mut focus);
            assert!(!left.contains(&WindowId(1)));
            assert!(!focus.order().contains(&WindowId(1)));
            assert!(!desktops.is_current(WindowId(1)));
        }
    }

    #[test]
    fn a_closed_pinned_window_is_forgotten_everywhere() {
        let (mut desktops, mut focus) = pinned();
        desktops.remove(WindowId(1), &mut focus);
        assert_eq!(desktops.place(WindowId(1)), None);
        assert_eq!(focus.order(), ids(&[2]));
        let mut left = ids(&[2]);
        for number in 2..=9 {
            left = desktops.switch(desktop(number), left, &mut focus);
            assert!(!left.contains(&WindowId(1)));
            assert!(!focus.order().contains(&WindowId(1)));
        }
    }

    #[test]
    fn a_minimized_pinned_window_is_last_everywhere_until_restored() {
        let (mut desktops, mut focus) = pinned();
        desktops.demote(WindowId(1), &mut focus);
        assert_eq!(focus.order(), ids(&[2, 1]));
        desktops.switch(desktop(2), ids(&[2]), &mut focus);
        assert_eq!(focus.order(), ids(&[4, 3, 1]));

        desktops.promote(WindowId(1), &mut focus);
        desktops.restore(&ids(&[1]), &ids(&[1]));
        assert_eq!(focus.order(), ids(&[1, 4, 3]));
        let stack = desktops.switch(desktop(1), ids(&[3, 4, 1]), &mut focus);
        assert_eq!(stack, ids(&[2, 1]));
        assert_eq!(focus.order(), ids(&[1, 2]));
    }

    #[test]
    fn restoring_leaves_windows_not_pinned_on_their_desktop() {
        let (mut desktops, mut focus) = pinned();
        desktops.restore(&ids(&[2]), &ids(&[2]));
        let stack = desktops.switch(desktop(2), ids(&[1, 2]), &mut focus);
        assert_eq!(stack, ids(&[3, 4, 1]));
        assert_eq!(focus.order(), ids(&[1, 4, 3]));
    }

    #[test]
    fn a_window_pinned_while_minimized_arrives_last() {
        let (mut desktops, mut focus) = (Desktops::default(), FocusHistory::default());
        desktops.switch(desktop(2), Vec::new(), &mut focus);
        open(&mut desktops, &mut focus, &[3]);
        desktops.switch(desktop(1), ids(&[3]), &mut focus);
        open(&mut desktops, &mut focus, &[1, 2]);

        // 1 is minimized, so it is not in the stack.
        desktops.pin(&ids(&[2, 1]), &ids(&[2]));
        let stack = desktops.switch(desktop(2), ids(&[2]), &mut focus);
        assert_eq!(stack, ids(&[3, 2]));
        assert_eq!(focus.order(), ids(&[2, 3, 1]));
    }

    #[test]
    fn a_dialog_opened_pinned_is_on_every_desktop() {
        let (mut desktops, mut focus) = pinned();
        desktops.open(WindowId(5), Place::Pinned, &mut focus);
        desktops.promote(WindowId(5), &mut focus);
        assert_eq!(focus.order(), ids(&[5, 2, 1]));
        let mut left = ids(&[1, 2, 5]);
        for number in 2..=9 {
            left = desktops.switch(desktop(number), left, &mut focus);
            assert_eq!(left.last(), Some(&WindowId(5)));
            assert_eq!(focus.order()[..2], ids(&[5, 1]));
        }
    }
}
