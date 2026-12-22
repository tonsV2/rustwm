//! Most-recently-used focus history and Alt+Tab switching.
//!
//! Pure logic with no Smithay types, so it can be unit tested in isolation.

/// Stable identifier the compositor assigns to each managed window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(pub u64);

/// Focus history, most recently focused window first.
#[derive(Debug, Default)]
pub struct FocusHistory {
    order: Vec<WindowId>,
    switch: Option<Switch>,
}

/// An Alt+Tab session in progress, from the first Tab until Alt is released.
#[derive(Debug)]
struct Switch {
    /// The entries, most recently used first, each the windows that shared
    /// it when the session started, most recently used first. The first
    /// window of each is the one the entry stands for. The list is taken
    /// when the session starts, so that repeated Tab presses walk deeper
    /// instead of bouncing between two entries. When an entry's window goes
    /// away during the session, the next of its windows still open takes
    /// its place, so a group, or a window whose modal dialog closed, stays
    /// in the list; the entry goes only with the last of them.
    entries: Vec<Vec<WindowId>>,
    index: usize,
}

impl FocusHistory {
    /// The window that should currently have focus.
    ///
    /// While Alt+Tab is held this stays the window focused before the
    /// switch; the highlighted entry only takes focus when Alt is released.
    ///
    /// Minimized windows are last in the order, so this is a minimized
    /// window only when every window is; `State::focused_window` leaves it
    /// out then.
    pub fn current(&self) -> Option<WindowId> {
        self.order.first().copied()
    }

    /// All windows, most recently focused first.
    pub fn order(&self) -> &[WindowId] {
        &self.order
    }

    pub fn is_switching(&self) -> bool {
        self.switch.is_some()
    }

    /// How many entries the Alt+Tab session in progress has, and the index
    /// of the highlighted one: [`Self::switch_list`] without building the
    /// list, for the pointer's hit tests.
    pub fn switch_position(&self) -> Option<(usize, usize)> {
        self.switch
            .as_ref()
            .map(|switch| (switch.entries.len(), switch.index))
    }

    /// The entries of the Alt+Tab session in progress, most recent first,
    /// and the index of the highlighted one. A group is its most recently
    /// used member.
    pub fn switch_list(&self) -> Option<(Vec<WindowId>, usize)> {
        self.switch.as_ref().map(|switch| {
            let fronts = switch.entries.iter().map(|windows| windows[0]).collect();
            (fronts, switch.index)
        })
    }

    /// Records that `id` was focused by something other than Alt+Tab,
    /// such as a new window appearing or a pointer click.
    ///
    /// This ends any Alt+Tab session, since the user picked a window
    /// another way.
    pub fn promote(&mut self, id: WindowId) {
        self.switch = None;
        self.move_to_front(id);
    }

    /// Moves the Alt+Tab highlight one entry forwards (towards less recently
    /// used windows) or backwards, starting a session if none is running,
    /// and returns the highlighted window. Windows for which `group_of`
    /// gives the same group share one entry.
    ///
    /// Returns `None` when there is nothing to switch to.
    pub fn step<G: PartialEq>(
        &mut self,
        forward: bool,
        group_of: impl Fn(WindowId) -> Option<G>,
    ) -> Option<WindowId> {
        if self.switch.is_none() {
            let entries = self.switch_entries(group_of);
            if entries.len() < 2 {
                return None;
            }
            self.switch = Some(Switch { entries, index: 0 });
        }
        let switch = self.switch.as_mut()?;
        let len = switch.entries.len();
        switch.index = if forward {
            (switch.index + 1) % len
        } else {
            (switch.index + len - 1) % len
        };
        switch.entries.get(switch.index).map(|windows| windows[0])
    }

    /// Starts an Alt+Tab session while no window has the focus, because all
    /// are minimized. The first entry is then not where the user already is,
    /// so the highlight starts on it (or on the last, backwards), and a
    /// single entry is enough. Goes on as [`Self::step`] during a session.
    pub fn step_from_nothing<G: PartialEq>(
        &mut self,
        forward: bool,
        group_of: impl Fn(WindowId) -> Option<G>,
    ) -> Option<WindowId> {
        if self.is_switching() {
            return self.step(forward, group_of);
        }
        let entries = self.switch_entries(group_of);
        let index = if forward {
            0
        } else {
            entries.len().saturating_sub(1)
        };
        let highlighted = entries.get(index)?[0];
        self.switch = Some(Switch { entries, index });
        Some(highlighted)
    }

    /// The entries of an Alt+Tab session starting now.
    fn switch_entries<G: PartialEq>(
        &self,
        group_of: impl Fn(WindowId) -> Option<G>,
    ) -> Vec<Vec<WindowId>> {
        entries(&self.order, &group_of)
            .into_iter()
            .map(|entry| entry_windows(entry, &self.order, &group_of))
            .collect()
    }

    /// Highlights entry `index` of the Alt+Tab session in progress, as when
    /// its thumbnail is clicked. Does nothing without a session or for an
    /// index past the end.
    pub fn select(&mut self, index: usize) {
        if let Some(switch) = &mut self.switch
            && index < switch.entries.len()
        {
            switch.index = index;
        }
    }

    /// Ends an Alt+Tab session without changing focus.
    pub fn cancel_switch(&mut self) {
        self.switch = None;
    }

    /// Ends an Alt+Tab session, moving the selected window to the front.
    /// Returns the windows of the selected entry, that window first.
    pub fn finish_switch(&mut self) -> Option<Vec<WindowId>> {
        let mut switch = self.switch.take()?;
        if switch.index >= switch.entries.len() {
            return None;
        }
        let windows = switch.entries.swap_remove(switch.index);
        self.move_to_front(windows[0]);
        Some(windows)
    }

    /// Records that `id` was minimized: it becomes the least recently used.
    ///
    /// An Alt+Tab session keeps its entries in place, so the highlight does
    /// not jump, but in an entry with several windows another one now stands
    /// for it.
    pub fn demote(&mut self, id: WindowId) {
        move_to_back(&mut self.order, id);
        if let Some(switch) = &mut self.switch {
            for windows in &mut switch.entries {
                move_to_back(windows, id);
            }
        }
    }

    /// Forgets a destroyed or unmapped window. In an Alt+Tab session, an
    /// entry whose window this was falls back to the next window that
    /// shared its entry, and goes away only when none is left.
    pub fn remove(&mut self, id: WindowId) {
        self.order.retain(|&w| w != id);

        if let Some(switch) = &mut self.switch {
            // An entry left with no window goes; any other keeps its place,
            // its next window now standing for it.
            // Positions are compared with the highlight as it was, so the
            // count stays right however many entries go.
            let selected = switch.index;
            let mut pos = 0;
            switch.entries.retain_mut(|windows| {
                windows.retain(|&w| w != id);
                let keep = !windows.is_empty();
                if !keep && pos < selected {
                    switch.index -= 1;
                }
                pos += 1;
                keep
            });
            if switch.entries.len() < 2 {
                self.switch = None;
            } else if switch.index >= switch.entries.len() {
                switch.index = 0;
            }
        }
    }

    fn move_to_front(&mut self, id: WindowId) {
        self.order.retain(|&w| w != id);
        self.order.insert(0, id);
    }
}

/// Moves `id` to the end of `windows`, if it is in there.
fn move_to_back(windows: &mut Vec<WindowId>, id: WindowId) {
    if let Some(pos) = windows.iter().position(|&w| w == id) {
        windows.remove(pos);
        windows.push(id);
    }
}

/// `order` with only the first, most recently used, member of each group.
/// The overview calls it too, on the order with unmapped windows left out,
/// so a group is one tile there as it is one entry in Alt+Tab.
pub(crate) fn entries<G: PartialEq>(
    order: &[WindowId],
    group_of: impl Fn(WindowId) -> Option<G>,
) -> Vec<WindowId> {
    let mut seen = Vec::new();
    order
        .iter()
        .copied()
        .filter(|&id| match group_of(id) {
            Some(group) if seen.contains(&group) => false,
            Some(group) => {
                seen.push(group);
                true
            }
            None => true,
        })
        .collect()
}

/// The windows the entry at `first` shows: `first` alone when `group_of`
/// gives it no group, or else every window of `order` in the same group, in
/// that order (most recently used first). The counterpart of [`entries`]:
/// called with the same `order` and `group_of`, each entry's windows start
/// with the entry itself. Alt+Tab uses it for the windows each entry can
/// fall back to, the overview for its tiles.
pub(crate) fn entry_windows<G: PartialEq>(
    first: WindowId,
    order: &[WindowId],
    group_of: impl Fn(WindowId) -> Option<G>,
) -> Vec<WindowId> {
    match group_of(first) {
        Some(group) => order
            .iter()
            .copied()
            .filter(|&id| group_of(id).as_ref() == Some(&group))
            .collect(),
        None => vec![first],
    }
}

/// The group whose Alt+Tab entry shows window `id`: the group of the window
/// it stands in for, `modal_root(id)`, which for a modal dialog is the
/// window waiting on it. So a group's entry also shows the modal dialogs its
/// windows wait on.
pub(crate) fn switch_group_of<G>(
    id: WindowId,
    modal_root: impl Fn(WindowId) -> WindowId,
    group_of: impl Fn(WindowId) -> Option<G>,
) -> Option<G> {
    group_of(modal_root(id))
}

/// The windows each of `snapshot`'s Alt+Tab entries shows: the entry itself
/// first, then the other windows of `order` in its group, most recently used
/// first. A window is shown once: one that is an entry of its own, or that an
/// earlier entry already shows, is left out. Normally that changes nothing,
/// since the snapshot was taken with a key that agrees with `group_of` on
/// every grouped window; but the list of entries is kept for the whole
/// switch while groups and dialogs can change under it, and a dialog turning modal
/// must not make two entries draw the same group.
/// Which entry then gets the group's other windows is simply the first in
/// the snapshot; it lasts only until Alt is let go.
pub(crate) fn switch_windows<G: PartialEq>(
    snapshot: &[WindowId],
    order: &[WindowId],
    group_of: impl Fn(WindowId) -> Option<G>,
) -> Vec<Vec<WindowId>> {
    let mut shown: Vec<WindowId> = snapshot.to_vec();
    snapshot
        .iter()
        .map(|&entry| {
            let mut windows = vec![entry];
            if let Some(group) = group_of(entry) {
                for &id in order {
                    if !shown.contains(&id) && group_of(id).as_ref() == Some(&group) {
                        shown.push(id);
                        windows.push(id);
                    }
                }
            }
            windows
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history(ids: &[u64]) -> FocusHistory {
        // Promote in reverse so the first id ends up most recent.
        let mut h = FocusHistory::default();
        for &id in ids.iter().rev() {
            h.promote(WindowId(id));
        }
        h
    }

    fn ungrouped(_: WindowId) -> Option<u64> {
        None
    }

    fn order(h: &FocusHistory) -> Vec<u64> {
        h.order.iter().map(|w| w.0).collect()
    }

    fn selected(h: &FocusHistory) -> Option<u64> {
        h.switch_list().map(|(list, index)| list[index].0)
    }

    #[test]
    fn promote_moves_to_front() {
        let mut h = history(&[1, 2, 3]);
        h.promote(WindowId(3));
        assert_eq!(order(&h), [3, 1, 2]);
        assert_eq!(h.current(), Some(WindowId(3)));
    }

    #[test]
    fn single_window_does_nothing() {
        let mut h = history(&[1]);
        assert_eq!(h.step(true, ungrouped), None);
        assert!(!h.is_switching());
    }

    #[test]
    fn quick_alt_tab_toggles_between_two_most_recent() {
        let mut h = history(&[1, 2, 3]);

        assert_eq!(h.step(true, ungrouped), Some(WindowId(2)));
        h.finish_switch();
        assert_eq!(order(&h), [2, 1, 3]);

        assert_eq!(h.step(true, ungrouped), Some(WindowId(1)));
        h.finish_switch();
        assert_eq!(order(&h), [1, 2, 3]);
    }

    #[test]
    fn holding_alt_steps_deeper_and_wraps() {
        let mut h = history(&[1, 2, 3]);
        assert_eq!(h.step(true, ungrouped), Some(WindowId(2)));
        assert_eq!(h.step(true, ungrouped), Some(WindowId(3)));
        // Order is frozen while switching.
        assert_eq!(order(&h), [1, 2, 3]);
        assert_eq!(h.step(true, ungrouped), Some(WindowId(1)));
        assert_eq!(h.step(true, ungrouped), Some(WindowId(2)));
    }

    #[test]
    fn release_commits_selection() {
        let mut h = history(&[1, 2, 3]);
        h.step(true, ungrouped);
        h.step(true, ungrouped);
        // Focus stays put until the switch finishes.
        assert_eq!(h.current(), Some(WindowId(1)));
        assert_eq!(
            h.switch_list(),
            Some((vec![WindowId(1), WindowId(2), WindowId(3)], 2))
        );
        h.finish_switch();
        assert!(!h.is_switching());
        assert_eq!(order(&h), [3, 1, 2]);
    }

    #[test]
    fn select_moves_highlight_and_finish_commits_it() {
        let mut h = history(&[1, 2, 3]);
        h.step(true, ungrouped);
        h.select(2);
        assert_eq!(selected(&h), Some(3));
        // Past the end is ignored.
        h.select(3);
        assert_eq!(selected(&h), Some(3));
        h.finish_switch();
        assert_eq!(order(&h), [3, 1, 2]);
    }

    #[test]
    fn select_without_switch_does_nothing() {
        let mut h = history(&[1, 2]);
        h.select(1);
        assert!(!h.is_switching());
        assert_eq!(order(&h), [1, 2]);
    }

    #[test]
    fn finish_without_switch_is_harmless() {
        let mut h = history(&[1, 2]);
        h.finish_switch();
        assert_eq!(order(&h), [1, 2]);
    }

    #[test]
    fn removing_focused_falls_back_to_next_most_recent() {
        let mut h = history(&[1, 2, 3]);
        h.remove(WindowId(1));
        assert_eq!(h.current(), Some(WindowId(2)));
        h.remove(WindowId(2));
        h.remove(WindowId(3));
        assert_eq!(h.current(), None);
    }

    #[test]
    fn removing_during_switch_keeps_selection_valid() {
        let mut h = history(&[1, 2, 3, 4]);
        h.step(true, ungrouped);
        h.step(true, ungrouped);
        assert_eq!(selected(&h), Some(3));

        // Removing an earlier entry keeps the same window selected.
        h.remove(WindowId(2));
        assert_eq!(selected(&h), Some(3));

        // Removing the selected one moves on to the next entry.
        h.remove(WindowId(3));
        assert_eq!(selected(&h), Some(4));

        // Removing the last entry leaves too few windows to switch between.
        h.remove(WindowId(4));
        assert!(!h.is_switching());
        assert_eq!(h.current(), Some(WindowId(1)));
    }

    #[test]
    fn shift_tab_steps_backwards_and_wraps() {
        let mut h = history(&[1, 2, 3]);
        assert_eq!(h.step(false, ungrouped), Some(WindowId(3)));
        assert_eq!(h.step(false, ungrouped), Some(WindowId(2)));
        assert_eq!(h.step(true, ungrouped), Some(WindowId(3)));
    }

    #[test]
    fn cancel_keeps_order() {
        let mut h = history(&[1, 2, 3]);
        h.step(true, ungrouped);
        h.cancel_switch();
        assert!(!h.is_switching());
        h.finish_switch();
        assert_eq!(order(&h), [1, 2, 3]);
    }

    #[test]
    fn promote_cancels_switch() {
        let mut h = history(&[1, 2, 3]);
        h.step(true, ungrouped);
        h.promote(WindowId(3));
        assert!(!h.is_switching());
        assert_eq!(order(&h), [3, 1, 2]);
    }

    #[test]
    fn demote_moves_to_the_back() {
        let mut h = history(&[1, 2, 3]);
        h.demote(WindowId(1));
        assert_eq!(order(&h), [2, 3, 1]);
        assert_eq!(h.current(), Some(WindowId(2)));
        // One further back keeps the focus where it is.
        h.demote(WindowId(3));
        assert_eq!(order(&h), [2, 1, 3]);
        // A window the history does not know is not added.
        h.demote(WindowId(9));
        assert_eq!(order(&h), [2, 1, 3]);
    }

    #[test]
    fn demote_during_a_switch_keeps_the_list_and_the_highlight() {
        let mut h = history(&[1, 2, 3]);
        h.step(true, ungrouped);
        h.demote(WindowId(2));
        assert_eq!(h.switch_list(), Some(([1, 2, 3].map(WindowId).to_vec(), 1)));
        assert_eq!(h.finish_switch(), Some(vec![WindowId(2)]));
        assert_eq!(order(&h), [2, 1, 3]);
    }

    #[test]
    fn a_demoted_group_member_hands_its_entry_to_the_next() {
        let group_of = |id: WindowId| matches!(id.0, 2 | 4).then_some('a');
        let mut h = history(&[1, 2, 3, 4]);
        h.step(true, group_of);
        h.demote(WindowId(2));
        assert_eq!(h.switch_list(), Some(([1, 4, 3].map(WindowId).to_vec(), 1)));
        assert_eq!(h.finish_switch(), Some([4, 2].map(WindowId).to_vec()));
        assert_eq!(order(&h), [4, 1, 3, 2]);
        // A new session has the group once too, at the member not demoted.
        h.step(true, group_of);
        assert_eq!(h.switch_list(), Some(([4, 1, 3].map(WindowId).to_vec(), 1)));
    }

    #[test]
    fn switching_from_nothing_starts_on_the_first_entry() {
        let mut h = history(&[1, 2, 3]);
        assert_eq!(h.step_from_nothing(true, ungrouped), Some(WindowId(1)));
        assert_eq!(h.step_from_nothing(true, ungrouped), Some(WindowId(2)));
        h.cancel_switch();
        assert_eq!(h.step_from_nothing(false, ungrouped), Some(WindowId(3)));
        h.cancel_switch();

        let mut h = history(&[1]);
        assert_eq!(h.step_from_nothing(true, ungrouped), Some(WindowId(1)));
        assert_eq!(h.step_from_nothing(true, ungrouped), Some(WindowId(1)));
        assert_eq!(h.finish_switch(), Some(vec![WindowId(1)]));

        let mut h = history(&[]);
        assert_eq!(h.step_from_nothing(true, ungrouped), None);
        assert!(!h.is_switching());
    }

    #[test]
    fn a_group_is_one_entry_at_its_most_recent_member() {
        // Windows 2 and 4 are one group, 3 and 5 another.
        let group_of = |id: WindowId| match id.0 {
            2 | 4 => Some('a'),
            3 | 5 => Some('b'),
            _ => None,
        };
        let mut h = history(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(h.step(true, group_of), Some(WindowId(2)));
        assert_eq!(h.switch_list().unwrap().0, [1, 2, 3, 6].map(WindowId));
        assert_eq!(h.step(true, group_of), Some(WindowId(3)));
        h.finish_switch();
        assert_eq!(order(&h), [3, 1, 2, 4, 5, 6]);
    }

    #[test]
    fn a_group_is_one_entry_in_a_filtered_order() {
        // Windows 2 and 4 are one group; 2, its most recent member, was left
        // out of the order (as the overview leaves out unmapped windows), so
        // the group shows once, at 4.
        let group_of = |id: WindowId| matches!(id.0, 2 | 4).then_some('a');
        let filtered = [1, 3, 4, 5].map(WindowId);
        assert_eq!(entries(&filtered, group_of), [1, 3, 4, 5].map(WindowId));
        let filtered = [1, 4, 3, 2].map(WindowId);
        assert_eq!(entries(&filtered, group_of), [1, 4, 3].map(WindowId));
    }

    #[test]
    fn a_single_group_does_nothing() {
        let mut h = history(&[1, 2]);
        assert_eq!(h.step(true, |_| Some(())), None);
        assert!(!h.is_switching());
    }

    #[test]
    fn entry_windows_are_the_group_in_order() {
        // 2, 4 and 7 (say a modal dialog of 2) share one entry.
        let group_of = |id: WindowId| matches!(id.0, 2 | 4 | 7).then_some('a');
        let order = [7, 1, 2, 4].map(WindowId);
        assert_eq!(
            entry_windows(WindowId(7), &order, group_of),
            [7, 2, 4].map(WindowId)
        );
        assert_eq!(entry_windows(WindowId(1), &order, group_of), [WindowId(1)]);
        // Windows missing from the order are left out.
        let order = [1, 4, 7].map(WindowId);
        assert_eq!(
            entry_windows(WindowId(4), &order, group_of),
            [4, 7].map(WindowId)
        );
    }

    #[test]
    fn each_entry_starts_its_own_windows() {
        let groupings: [fn(WindowId) -> Option<u64>; 3] = [
            |_| None,
            |id| matches!(id.0, 2 | 4 | 7).then_some(1),
            |id| match id.0 {
                1 | 5 => Some(1),
                3 | 6 | 7 => Some(2),
                _ => None,
            },
        ];
        let orders = [
            [7, 1, 2, 4, 3, 5, 6],
            [1, 2, 3, 4, 5, 6, 7],
            [6, 4, 5, 3, 1, 7, 2],
        ];
        for group_of in groupings {
            for order in orders {
                let order = order.map(WindowId);
                let mut shown = Vec::new();
                let snapshot = entries(&order, group_of);
                let switched = switch_windows(&snapshot, &order, group_of);
                for (entry, switched) in snapshot.into_iter().zip(switched) {
                    let windows = entry_windows(entry, &order, group_of);
                    assert_eq!(windows[0], entry);
                    assert_eq!(switched, windows);
                    shown.extend(windows);
                }
                shown.sort_by_key(|w| w.0);
                let mut all = order.to_vec();
                all.sort_by_key(|w| w.0);
                assert_eq!(shown, all);
            }
        }
    }

    #[test]
    fn a_groups_modal_dialog_is_in_its_entry() {
        // 2 and 4 are a group; 7 is the modal dialog 2 waits on, and has no
        // group of its own. 7, the most recently used, stands in for the
        // group and its entry shows the whole group behind it.
        let modal_root = |id: WindowId| if id.0 == 7 { WindowId(2) } else { id };
        let groups = |id: WindowId| matches!(id.0, 2 | 4).then_some('a');
        let group_of = |id| switch_group_of(id, modal_root, groups);
        assert_eq!(group_of(WindowId(7)), Some('a'));
        let mut h = history(&[1, 7, 2, 4]);
        assert_eq!(h.step(true, group_of), Some(WindowId(7)));
        let (snapshot, _) = h.switch_list().unwrap();
        assert_eq!(snapshot, [1, 7].map(WindowId));
        assert_eq!(
            switch_windows(&snapshot, h.order(), group_of),
            [vec![WindowId(1)], [7, 2, 4].map(WindowId).to_vec()]
        );
        // Without the dialog in the key, as before #116, the entry was the
        // dialog alone.
        assert_eq!(
            switch_windows(&snapshot, h.order(), groups),
            [vec![WindowId(1)], vec![WindowId(7)]]
        );
    }

    #[test]
    fn a_window_is_shown_in_one_entry() {
        // The snapshot was taken while 7 was a dialog of its own; it then
        // became modal for 2, of the group 2 and 4. 7's entry takes 4 too, 2
        // keeps its own entry, and nothing is drawn twice.
        let group_of = |id: WindowId| matches!(id.0, 2 | 4 | 7).then_some('a');
        let order = [1, 7, 2, 4].map(WindowId);
        let snapshot = [1, 7, 2].map(WindowId);
        assert_eq!(
            switch_windows(&snapshot, &order, group_of),
            [
                vec![WindowId(1)],
                [7, 4].map(WindowId).to_vec(),
                vec![WindowId(2)]
            ]
        );
    }

    #[test]
    fn a_closed_entry_falls_back_to_its_group() {
        // 2 and 4 are one group, 2 the most recent: entries 1, 2, 3.
        let group_of = |id: WindowId| matches!(id.0, 2 | 4).then_some('a');
        let mut h = history(&[1, 2, 3, 4]);
        h.step(true, group_of);
        h.step(true, group_of);
        assert_eq!(selected(&h), Some(3));
        // 2 closes while Alt is held: 4 takes its entry, and the highlight
        // stays on 3.
        h.remove(WindowId(2));
        assert_eq!(
            h.switch_list().map(|(list, _)| list.to_vec()),
            Some([1, 4, 3].map(WindowId).to_vec())
        );
        assert_eq!(selected(&h), Some(3));
        // With 4 gone too the entry goes, as an ungrouped window's does.
        h.remove(WindowId(4));
        assert_eq!(
            h.switch_list().map(|(list, _)| list.to_vec()),
            Some([1, 3].map(WindowId).to_vec())
        );
        assert_eq!(selected(&h), Some(3));
    }

    #[test]
    fn a_closed_dialog_hands_its_entry_back_to_its_window() {
        // 7 is a modal dialog of 2, which is in no group: Alt+Tab's key puts
        // them in one entry, shown as 7, the most recent.
        let key = |id: WindowId| Some(if id.0 == 7 { 2 } else { id.0 });
        let mut h = history(&[1, 7, 2]);
        h.step(true, key);
        assert_eq!(selected(&h), Some(7));
        h.remove(WindowId(7));
        assert_eq!(selected(&h), Some(2));
        h.finish_switch();
        assert_eq!(order(&h), [2, 1]);
    }

    #[test]
    fn an_entry_goes_with_its_last_window() {
        let group_of = |id: WindowId| matches!(id.0, 2 | 4).then_some('a');
        let mut h = history(&[1, 2, 3, 4]);
        h.step(true, group_of);
        // A window behind the front one closes first: nothing changes.
        h.remove(WindowId(4));
        assert_eq!(h.switch_list(), Some(([1, 2, 3].map(WindowId).to_vec(), 1)));
        // Then the front one: the entry goes, and the highlight on it moves
        // to the entry that took its place.
        h.remove(WindowId(2));
        assert_eq!(h.switch_list(), Some(([1, 3].map(WindowId).to_vec(), 1)));
    }

    #[test]
    fn the_highlighted_entry_falls_back_and_stepping_goes_on() {
        let group_of = |id: WindowId| matches!(id.0, 2 | 4).then_some('a');
        let mut h = history(&[1, 2, 3, 4]);
        h.step(true, group_of);
        assert_eq!(selected(&h), Some(2));
        h.remove(WindowId(2));
        assert_eq!(selected(&h), Some(4));
        assert_eq!(h.step(true, group_of), Some(WindowId(3)));
        assert_eq!(h.step(true, group_of), Some(WindowId(1)));
        assert_eq!(h.step(true, group_of), Some(WindowId(4)));
        h.finish_switch();
        assert_eq!(order(&h), [4, 1, 3]);
    }
}
