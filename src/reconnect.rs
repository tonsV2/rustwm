//! Which windows were on a monitor that was disconnected, so that they can go
//! back when it returns within `output.reconnect_wait_ms`. They are on another
//! monitor meanwhile: a note here only names windows to move later. No
//! Smithay; [`crate::state::State::output_unplugged`] makes the notes.

use crate::{edid::Identity, focus::WindowId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepartedId(u64);

struct Departed {
    id: DepartedId,
    /// The connector's name, such as `DP-1`.
    name: String,
    identity: Identity,
    windows: Vec<WindowId>,
    /// Whether the wait has begun.
    timed: bool,
}

/// Oldest first.
#[derive(Default)]
pub struct Reconnects {
    departed: Vec<Departed>,
    next_id: u64,
}

impl Reconnects {
    pub fn remember(
        &mut self,
        name: String,
        identity: Identity,
        windows: Vec<WindowId>,
        timed: bool,
    ) -> DepartedId {
        self.next_id += 1;
        let id = DepartedId(self.next_id);
        self.departed.push(Departed {
            id,
            name,
            identity,
            windows,
            timed,
        });
        id
    }

    /// The windows of the monitor that is now on connector `name`, if it is
    /// one that was disconnected.
    ///
    /// They are taken out of the notes made since, which list them only
    /// because they had moved to a monitor that then went away too. An older
    /// note keeps them: they were on that monitor first, and go on to it when
    /// it returns as well.
    pub fn claim(&mut self, name: &str, identity: &Identity) -> Option<Vec<WindowId>> {
        let fits = |departed: &&Departed| departed.is(name, identity);
        let id = self
            .departed
            .iter()
            .filter(fits)
            .find(|departed| departed.name == name)
            .or_else(|| self.departed.iter().find(fits))?
            .id;
        let index = self.departed.iter().position(|d| d.id == id)?;
        let claimed = self.departed.remove(index).windows;
        for newer in &mut self.departed[index..] {
            newer.windows.retain(|window| !claimed.contains(window));
        }
        Some(claimed)
    }

    /// Ends the wait; the windows stay where they are.
    pub fn expire(&mut self, id: DepartedId) {
        self.departed.retain(|departed| departed.id != id);
    }

    pub fn forget_window(&mut self, window: WindowId) {
        for departed in &mut self.departed {
            departed.windows.retain(|&w| w != window);
        }
    }

    /// The notes whose wait has not begun, which now does.
    pub fn untimed(&mut self) -> Vec<DepartedId> {
        let untimed = self.departed.iter_mut().filter(|d| !d.timed);
        untimed
            .map(|departed| {
                departed.timed = true;
                departed.id
            })
            .collect()
    }

    pub fn clear(&mut self) {
        self.departed.clear();
    }
}

impl Departed {
    /// A dock can bring a monitor back on another connector, so the serial
    /// number decides when both have one.
    fn is(&self, name: &str, identity: &Identity) -> bool {
        if self.identity.serial.is_some() && identity.serial.is_some() {
            self.identity == *identity
        } else {
            self.name == name
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(serial: Option<&str>) -> Identity {
        Identity {
            make: "Dell Inc.".into(),
            model: "DELL U2720Q".into(),
            serial: serial.map(Into::into),
        }
    }

    fn windows(ids: &[u64]) -> Vec<WindowId> {
        ids.iter().map(|&id| WindowId(id)).collect()
    }

    fn unplug(notes: &mut Reconnects, name: &str, serial: Option<&str>, ids: &[u64]) -> DepartedId {
        notes.remember(name.into(), monitor(serial), windows(ids), true)
    }

    #[test]
    fn the_same_serial_on_another_connector_is_the_same_monitor() {
        let mut notes = Reconnects::default();
        unplug(&mut notes, "DP-3", Some("A"), &[1]);
        unplug(&mut notes, "DP-4", Some("B"), &[2]);
        assert_eq!(
            notes.claim("DP-4", &monitor(Some("A"))),
            Some(windows(&[1]))
        );
        assert_eq!(
            notes.claim("DP-3", &monitor(Some("B"))),
            Some(windows(&[2]))
        );
        assert_eq!(notes.claim("DP-3", &monitor(Some("B"))), None);
    }

    #[test]
    fn another_serial_on_the_same_connector_is_another_monitor() {
        let mut notes = Reconnects::default();
        unplug(&mut notes, "DP-3", Some("A"), &[1]);
        assert_eq!(notes.claim("DP-3", &monitor(Some("B"))), None);
    }

    #[test]
    fn without_a_serial_the_connector_decides() {
        for (before, after) in [(None, None), (Some("A"), None), (None, Some("A"))] {
            let mut notes = Reconnects::default();
            unplug(&mut notes, "DP-3", before, &[1]);
            assert_eq!(notes.claim("DP-4", &monitor(after)), None);
            assert_eq!(notes.claim("DP-3", &monitor(after)), Some(windows(&[1])));
        }
    }

    #[test]
    fn of_two_equal_monitors_the_one_on_the_same_connector_comes_first() {
        let mut notes = Reconnects::default();
        unplug(&mut notes, "DP-1", Some("0"), &[1]);
        unplug(&mut notes, "DP-2", Some("0"), &[2]);
        unplug(&mut notes, "DP-3", Some("0"), &[3]);
        assert_eq!(
            notes.claim("DP-3", &monitor(Some("0"))),
            Some(windows(&[3]))
        );
        assert_eq!(
            notes.claim("DP-9", &monitor(Some("0"))),
            Some(windows(&[1]))
        );
    }

    /// DP-1's window 1 went to DP-2 before that went away too.
    #[test]
    fn two_monitors_get_their_own_windows_whichever_returns_first() {
        let both_gone = || {
            let mut notes = Reconnects::default();
            unplug(&mut notes, "DP-1", None, &[1]);
            unplug(&mut notes, "DP-2", None, &[1, 2]);
            notes
        };
        let mut notes = both_gone();
        assert_eq!(notes.claim("DP-1", &monitor(None)), Some(windows(&[1])));
        assert_eq!(notes.claim("DP-2", &monitor(None)), Some(windows(&[2])));

        let mut notes = both_gone();
        assert_eq!(notes.claim("DP-2", &monitor(None)), Some(windows(&[1, 2])));
        assert_eq!(notes.claim("DP-1", &monitor(None)), Some(windows(&[1])));
    }

    #[test]
    fn an_expired_note_is_not_claimed() {
        let mut notes = Reconnects::default();
        let first = unplug(&mut notes, "DP-1", None, &[1]);
        unplug(&mut notes, "DP-2", None, &[2]);
        notes.expire(first);
        assert_eq!(notes.claim("DP-1", &monitor(None)), None);
        assert_eq!(notes.claim("DP-2", &monitor(None)), Some(windows(&[2])));
    }

    #[test]
    fn a_forgotten_window_is_in_no_note() {
        let mut notes = Reconnects::default();
        unplug(&mut notes, "DP-1", None, &[1]);
        unplug(&mut notes, "DP-2", None, &[1, 2]);
        notes.forget_window(WindowId(1));
        assert_eq!(notes.claim("DP-1", &monitor(None)), Some(Vec::new()));
        assert_eq!(notes.claim("DP-2", &monitor(None)), Some(windows(&[2])));
    }

    #[test]
    fn a_wait_begins_once() {
        let mut notes = Reconnects::default();
        unplug(&mut notes, "DP-1", None, &[1]);
        let asleep = notes.remember("DP-2".into(), monitor(None), windows(&[2]), false);
        assert_eq!(notes.untimed(), [asleep]);
        assert_eq!(notes.untimed(), []);
    }

    #[test]
    fn clearing_drops_every_note() {
        let mut notes = Reconnects::default();
        unplug(&mut notes, "DP-1", None, &[1]);
        notes.clear();
        assert_eq!(notes.claim("DP-1", &monitor(None)), None);
    }
}
