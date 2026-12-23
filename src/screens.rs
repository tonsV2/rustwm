//! What the hardware backend decides about its monitors: which display
//! controller (CRTC) each gets, and when each is drawn. No calls to
//! the GPU here; [`crate::udev`] makes them.

use smithay::reexports::drm::control::{connector, crtc};
use tracing::warn;

/// How many calls of [`FrameLoop::tick`] may pass without a frame before a
/// monitor counts as stuck.
const STUCK_TICKS: u32 = 12;

/// A connected monitor that is not driven yet.
pub struct Monitor {
    pub connector: connector::Handle,
    pub name: String,
    /// The display controllers that can drive it.
    pub crtcs: Vec<crtc::Handle>,
}

#[derive(Debug, PartialEq)]
pub struct Changes {
    pub gone: Vec<connector::Handle>,
    pub new: Vec<connector::Handle>,
}

/// A monitor the GPU could not drive next to the others.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Refused {
    pub connector: connector::Handle,
    /// The attempt used up its display controller. Smithay keeps the
    /// controller of a monitor whose very first frame failed and has no way to
    /// give it back.
    pub lost_crtc: bool,
}

/// Compares the connected monitors with the driven ones. A monitor in
/// `refused` is tried again only after it was unplugged or another one went
/// away, since trying makes the others flicker. If it used up a display
/// controller, only unplugging it counts, or a few changes would use up all.
pub fn changes(
    connected: &[connector::Handle],
    driven: &[connector::Handle],
    refused: &mut Vec<Refused>,
) -> Changes {
    let missing_from = |list: &[connector::Handle], other: &[connector::Handle]| {
        list.iter()
            .copied()
            .filter(|connector| !other.contains(connector))
            .collect::<Vec<_>>()
    };
    let gone = missing_from(driven, connected);
    if !gone.is_empty() {
        refused.retain(|monitor| monitor.lost_crtc);
    }
    refused.retain(|monitor| connected.contains(&monitor.connector));
    let mut new = missing_from(connected, driven);
    new.retain(|&connector| refused.iter().all(|r| r.connector != connector));
    Changes { gone, new }
}

/// The part of the GPU that [`bring_up`] needs.
pub trait Display {
    fn busy_crtcs(&mut self) -> Vec<crtc::Handle>;
    /// Starts driving the monitor; false when the GPU refuses.
    fn light_up(&mut self, connector: connector::Handle, crtc: crtc::Handle) -> bool;
}

/// Starts driving every monitor in `new` that the GPU can, skipping one that
/// fails. Returns those the GPU refused.
///
/// Not every controller can drive every monitor, so each monitor gets the one
/// that the fewest of those after it could use.
pub fn bring_up(display: &mut impl Display, new: &[Monitor]) -> Vec<Refused> {
    let mut refused = Vec::new();
    for (index, monitor) in new.iter().enumerate() {
        let busy = display.busy_crtcs();
        let wanted_by = |crtc: &crtc::Handle| {
            let waiting = new[index + 1..].iter();
            waiting.filter(|m| m.crtcs.contains(crtc)).count()
        };
        let free = monitor.crtcs.iter().filter(|crtc| !busy.contains(crtc));
        let Some(&crtc) = free.min_by_key(|crtc| wanted_by(crtc)) else {
            warn!(
                output = monitor.name,
                "no free display controller for monitor"
            );
            continue;
        };
        if !display.light_up(monitor.connector, crtc) {
            refused.push(Refused {
                connector: monitor.connector,
                lost_crtc: display.busy_crtcs().contains(&crtc),
            });
        }
    }
    refused
}

/// When one monitor is drawn: each frame waits for the page flip of the last,
/// or for a timer when there was nothing to flip.
///
/// Turning a display controller off or writing its gamma table waits in the
/// kernel for a flip under way, up to ten seconds if that never completes,
/// and would hold up every monitor. So both are put off until it lands. A
/// stuck monitor that has to be off is instead turned off on another thread,
/// see [`force_off`](Self::force_off).
#[derive(Debug, Default)]
pub struct FrameLoop {
    state: FrameState,
    /// Ticks since a frame was last shown or found unchanged.
    silent_ticks: u32,
    last_timer: u64,
    gamma_due: bool,
    off_due: bool,
    /// Being turned off on another thread, when any call for this monitor
    /// could wait for that.
    forcing_off: bool,
}

#[derive(Debug, Default, PartialEq)]
enum FrameState {
    #[default]
    Idle,
    /// `locked`: the frame was drawn while the session was locked.
    Flipping { locked: bool },
    /// For the timer with number `last_timer`.
    Waiting,
}

/// What to do now that a flip has landed.
#[derive(Debug, Default, PartialEq)]
pub struct Landed {
    pub locked: bool,
    pub gamma_due: bool,
    pub off_due: bool,
}

impl FrameLoop {
    pub fn is_ready(&self) -> bool {
        self.state == FrameState::Idle && !self.forcing_off
    }

    pub fn queued(&mut self, locked: bool) {
        self.state = FrameState::Flipping { locked };
    }

    /// No flip was queued, because nothing changed or because drawing
    /// failed. Returns the number of the timer to wait for.
    pub fn wait(&mut self, unchanged: bool) -> u64 {
        // A stuck monitor has to show a frame before it is trusted again.
        if unchanged && !self.is_stuck() {
            self.silent_ticks = 0;
        }
        self.state = FrameState::Waiting;
        self.last_timer += 1;
        self.last_timer
    }

    /// Whether to draw now. An old timer, from before a reset, is ignored.
    pub fn timer_fired(&mut self, timer: u64) -> bool {
        let current = self.state == FrameState::Waiting && timer == self.last_timer;
        if current {
            self.state = FrameState::Idle;
        }
        current
    }

    /// A flip landed, possibly one given up on earlier.
    pub fn landed(&mut self) -> Landed {
        if self.forcing_off {
            return Landed::default();
        }
        self.silent_ticks = 0;
        let locked = self.state == FrameState::Flipping { locked: true };
        if let FrameState::Flipping { .. } = self.state {
            self.state = FrameState::Idle;
        }
        Landed {
            locked,
            gamma_due: std::mem::take(&mut self.gamma_due),
            off_due: std::mem::take(&mut self.off_due),
        }
    }

    /// Called regularly while the monitor shows something. True
    /// when it has been stuck for another [`STUCK_TICKS`]: a flip under way
    /// is then given up on, and the next frame may be drawn.
    pub fn tick(&mut self) -> bool {
        if self.forcing_off {
            return false;
        }
        self.silent_ticks += 1;
        if !self.silent_ticks.is_multiple_of(STUCK_TICKS) {
            return false;
        }
        if let FrameState::Flipping { .. } = self.state {
            self.state = FrameState::Idle;
        }
        true
    }

    /// Whether nothing drawn has reached the monitor for seconds.
    pub fn is_stuck(&self) -> bool {
        self.silent_ticks >= STUCK_TICKS
    }

    fn may_block(&self) -> bool {
        self.is_stuck() || self.forcing_off || matches!(self.state, FrameState::Flipping { .. })
    }

    /// Whether the monitor may still show a picture: it is on, or was asked to
    /// turn off and has not yet.
    pub fn shows_picture(&self, powered_off: bool) -> bool {
        !powered_off || self.off_due || self.forcing_off
    }

    /// True when a stuck monitor has to be turned off on another thread now:
    /// it was asked to turn off, or the session is locking and what it shows
    /// could be the desktop. [`forced_off`](Self::forced_off) must follow.
    pub fn force_off(&mut self, locking: bool) -> bool {
        let force = self.is_stuck() && !self.forcing_off && (locking || self.off_due);
        self.forcing_off |= force;
        force
    }

    /// The other thread is done. If it failed, [`force_off`](Self::force_off)
    /// asks again while the monitor stays stuck.
    pub fn forced_off(&mut self, is_off: bool) {
        self.forcing_off = false;
        if is_off {
            self.reset();
        } else {
            self.state = FrameState::Idle;
        }
    }

    pub fn is_forcing_off(&self) -> bool {
        self.forcing_off
    }

    /// The GPU refused to turn the monitor off.
    pub fn off_refused(&mut self) {
        self.off_due = true;
    }

    /// True when the gamma table must wait for [`landed`](Self::landed), also
    /// when `blocked` by another monitor.
    pub fn hold_gamma(&mut self, blocked: bool) -> bool {
        self.gamma_due = blocked || self.may_block();
        self.gamma_due
    }

    /// True when turning off must wait for [`landed`](Self::landed).
    pub fn hold_off(&mut self) -> bool {
        if let FrameState::Flipping { locked } = &mut self.state {
            *locked = false;
        }
        self.off_due = self.may_block();
        self.off_due
    }

    /// True when a frame may be drawn now, false when a flip under way will
    /// be followed by one.
    pub fn power_on(&mut self) -> bool {
        self.off_due = false;
        if self.forcing_off || matches!(self.state, FrameState::Flipping { .. }) {
            return false;
        }
        self.state = FrameState::Idle;
        true
    }

    /// Starts afresh when the session has the display again.
    pub fn reset(&mut self) {
        *self = Self {
            last_timer: self.last_timer,
            ..Self::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use smithay::reexports::drm::control::from_u32;

    use super::*;

    fn connector(id: u32) -> connector::Handle {
        from_u32(id).unwrap()
    }

    fn crtc(id: u32) -> crtc::Handle {
        from_u32(id).unwrap()
    }

    fn monitor(id: u32, crtcs: &[u32]) -> Monitor {
        Monitor {
            connector: connector(id),
            name: format!("DP-{id}"),
            crtcs: crtcs.iter().copied().map(crtc).collect(),
        }
    }

    fn refused(id: u32, lost_crtc: bool) -> Refused {
        Refused {
            connector: connector(id),
            lost_crtc,
        }
    }

    #[derive(Default)]
    struct FakeGpu {
        lit: Vec<(connector::Handle, crtc::Handle)>,
        too_much_bandwidth: Option<connector::Handle>,
        first_frame_fails: Option<connector::Handle>,
        lost: Vec<crtc::Handle>,
    }

    impl Display for FakeGpu {
        fn busy_crtcs(&mut self) -> Vec<crtc::Handle> {
            let lit = self.lit.iter().map(|&(_, crtc)| crtc);
            lit.chain(self.lost.iter().copied()).collect()
        }

        fn light_up(&mut self, connector: connector::Handle, crtc: crtc::Handle) -> bool {
            if self.first_frame_fails == Some(connector) {
                self.lost.push(crtc);
                return false;
            }
            let fits = self.too_much_bandwidth != Some(connector);
            if fits {
                self.lit.push((connector, crtc));
            }
            fits
        }
    }

    #[test]
    fn more_monitors_than_controllers() {
        let mut gpu = FakeGpu::default();
        let monitors = [1, 2, 3].map(|id| monitor(id, &[1, 2]));
        // Not refused: it is tried again at the next change.
        assert_eq!(bring_up(&mut gpu, &monitors), []);
        assert_eq!(gpu.lit, [(connector(1), crtc(1)), (connector(2), crtc(2))]);
    }

    #[test]
    fn bandwidth_refused_for_the_second_monitor() {
        let mut gpu = FakeGpu {
            too_much_bandwidth: Some(connector(2)),
            ..FakeGpu::default()
        };
        let monitors = [1, 2, 3].map(|id| monitor(id, &[1, 2]));
        assert_eq!(bring_up(&mut gpu, &monitors), [refused(2, false)]);
        assert_eq!(gpu.lit, [(connector(1), crtc(1)), (connector(3), crtc(2))]);
    }

    #[test]
    fn a_failing_first_frame_uses_up_one_controller_per_plug() {
        let [a, b, bad] = [1, 2, 3].map(connector);
        let mut gpu = FakeGpu {
            first_frame_fails: Some(bad),
            ..FakeGpu::default()
        };
        let mut skipped = bring_up(&mut gpu, &[monitor(3, &[1, 2, 3])]);
        assert_eq!(skipped, [refused(3, true)]);
        assert_eq!(gpu.lost, [crtc(1)]);

        // Others come and go.
        assert_eq!(changes(&[a, b, bad], &[a], &mut skipped).new, [b]);
        assert_eq!(changes(&[a, bad], &[a, b], &mut skipped).new, []);

        assert_eq!(changes(&[a], &[a], &mut skipped).new, []);
        assert_eq!(changes(&[a, bad], &[a], &mut skipped).new, [bad]);
    }

    #[test]
    fn a_monitor_leaves_the_only_controller_another_can_use() {
        let mut gpu = FakeGpu::default();
        let monitors = [monitor(1, &[1, 2]), monitor(2, &[1])];
        assert_eq!(bring_up(&mut gpu, &monitors), []);
        assert_eq!(gpu.lit, [(connector(1), crtc(2)), (connector(2), crtc(1))]);
    }

    #[test]
    fn plugging_and_unplugging_leaves_the_others_alone() {
        let [a, b, c] = [1, 2, 3].map(connector);
        let changed = changes(&[a, c], &[a, b], &mut Vec::new());
        assert_eq!(
            changed,
            Changes {
                gone: vec![b],
                new: vec![c]
            }
        );
    }

    #[test]
    fn a_refused_monitor_is_tried_again_when_something_was_unplugged() {
        let [a, b, c] = [1, 2, 3].map(connector);
        let mut skipped = vec![refused(3, false)];
        assert_eq!(changes(&[a, b, c], &[a, b], &mut skipped).new, []);
        assert_eq!(changes(&[a, c], &[a, b], &mut skipped).new, [c]);

        skipped = vec![refused(3, false)];
        assert_eq!(changes(&[a, b], &[a, b], &mut skipped).new, []);
        assert_eq!(changes(&[a, b, c], &[a, b], &mut skipped).new, [c]);
    }

    #[test]
    fn a_timer_from_before_a_vt_switch_is_ignored() {
        let mut frames = FrameLoop::default();
        let old = frames.wait(true);
        frames.reset();
        assert!(frames.is_ready());
        let new = frames.wait(true);
        assert!(!frames.timer_fired(old));
        assert!(frames.timer_fired(new));
    }

    /// One monitor's flips never land while the other goes on.
    #[test]
    fn a_flip_that_never_completes_holds_up_only_its_own_monitor() {
        let mut good = FrameLoop::default();
        let mut bad = FrameLoop::default();
        bad.queued(false);
        for tick in 1..=STUCK_TICKS {
            good.queued(false);
            good.landed();
            assert!(!good.tick());
            assert!(!good.hold_gamma(false));
            assert!(bad.hold_gamma(false), "writing gamma would block");
            assert_eq!(bad.tick(), tick == STUCK_TICKS);
        }
        assert!(bad.is_stuck() && !good.is_stuck());

        // Drawn again, and the GPU says it is still busy.
        assert!(bad.is_ready());
        bad.wait(false);
        assert!(bad.is_stuck() && bad.hold_gamma(false) && bad.hold_off());

        // The flip lands after all.
        let landed = bad.landed();
        assert!(landed.gamma_due && landed.off_due && !landed.locked);
        assert!(!bad.is_stuck() && !bad.hold_gamma(false));
    }

    /// The cable is pulled: every frame fails until the unplug is noticed.
    #[test]
    fn a_connector_that_vanishes_mid_frame() {
        let mut frames = FrameLoop::default();
        frames.queued(false);
        frames.landed();
        for _ in 1..STUCK_TICKS {
            let timer = frames.wait(false);
            assert!(!frames.tick());
            assert!(frames.timer_fired(timer));
        }
        frames.wait(false);
        assert!(frames.tick());
        assert!(frames.force_off(true), "a lock must not wait forever");

        let [laptop, pulled] = [1, 2].map(connector);
        let changed = changes(&[laptop], &[laptop, pulled], &mut Vec::new());
        assert_eq!(
            changed,
            Changes {
                gone: vec![pulled],
                new: vec![]
            }
        );
    }

    fn stuck() -> FrameLoop {
        let mut frames = FrameLoop::default();
        frames.queued(false);
        while !frames.tick() {}
        frames
    }

    #[test]
    fn a_lock_waits_until_a_stuck_monitor_is_off() {
        let mut frames = stuck();
        assert!(!frames.force_off(false), "it may still recover");
        assert!(frames.force_off(true));
        assert!(!frames.force_off(true), "once at a time");
        // Nothing else is asked of it meanwhile, which could wait as well.
        assert!(!frames.is_ready() && !frames.power_on());
        assert!(frames.hold_gamma(false) && !frames.tick());
        assert_eq!(frames.landed(), Landed::default());
        assert!(frames.shows_picture(true));

        frames.forced_off(false);
        assert!(frames.shows_picture(false), "refused, so still on");
        assert!(frames.is_ready() && frames.force_off(true));

        frames.forced_off(true);
        assert!(!frames.shows_picture(true));
        // Input turns it on again, with another chance.
        assert!(frames.power_on() && !frames.is_stuck());
    }

    #[test]
    fn a_stuck_monitor_turns_off_when_asked() {
        let mut already = stuck();
        assert!(already.hold_off() && already.shows_picture(true));
        assert!(already.force_off(false));

        let mut later = FrameLoop::default();
        later.queued(false);
        assert!(later.hold_off() && !later.force_off(false));
        while !later.tick() {}
        assert!(later.force_off(false));
        later.forced_off(true);
        assert!(!later.shows_picture(true));

        let mut refusing = FrameLoop::default();
        assert!(!refusing.hold_off());
        refusing.off_refused();
        while !refusing.tick() {}
        assert!(refusing.force_off(false));
    }

    #[test]
    fn a_still_picture_is_not_stuck() {
        let mut frames = FrameLoop::default();
        for _ in 0..3 * STUCK_TICKS {
            let timer = frames.wait(true);
            assert!(!frames.tick());
            assert!(frames.timer_fired(timer));
        }
    }

    #[test]
    fn turning_off_waits_for_the_flip() {
        let mut frames = FrameLoop::default();
        assert!(!frames.hold_off());

        frames.queued(true);
        assert!(frames.hold_off());
        let landed = frames.landed();
        assert!(landed.off_due && !landed.locked);
        assert!(frames.power_on());

        // On again before the flip landed: nothing was turned off.
        frames.queued(false);
        assert!(frames.hold_off());
        assert!(!frames.power_on());
        assert_eq!(frames.landed(), Landed::default());
    }
}
