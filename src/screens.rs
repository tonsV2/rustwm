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

/// Compares the connected monitors with the driven ones. A monitor in
/// `refused` is tried again only after it was unplugged or another one went
/// away, since trying makes the others flicker.
pub fn changes(
    connected: &[connector::Handle],
    driven: &[connector::Handle],
    refused: &mut Vec<connector::Handle>,
) -> Changes {
    let missing_from = |list: &[connector::Handle], other: &[connector::Handle]| {
        list.iter()
            .copied()
            .filter(|connector| !other.contains(connector))
            .collect::<Vec<_>>()
    };
    let gone = missing_from(driven, connected);
    if !gone.is_empty() {
        refused.clear();
    }
    refused.retain(|connector| connected.contains(connector));
    let mut new = missing_from(connected, driven);
    new.retain(|connector| !refused.contains(connector));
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
pub fn bring_up(display: &mut impl Display, new: &[Monitor]) -> Vec<connector::Handle> {
    let mut refused = Vec::new();
    for monitor in new {
        let busy = display.busy_crtcs();
        let Some(&crtc) = monitor.crtcs.iter().find(|crtc| !busy.contains(crtc)) else {
            warn!(
                output = monitor.name,
                "no free display controller for monitor"
            );
            continue;
        };
        if !display.light_up(monitor.connector, crtc) {
            refused.push(monitor.connector);
        }
    }
    refused
}

/// When one monitor is drawn: each frame waits for the page flip of the last,
/// or for a timer when there was nothing to flip.
///
/// Turning a display controller off or writing its gamma table waits in the
/// kernel for a flip under way, up to ten seconds if that never completes,
/// and would hold up every monitor. So both are put off until it lands.
#[derive(Debug, Default)]
pub struct FrameLoop {
    state: FrameState,
    /// Ticks since a frame was last shown or found unchanged.
    silent_ticks: u32,
    last_timer: u64,
    gamma_due: bool,
    off_due: bool,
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
        self.state == FrameState::Idle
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

    /// Called regularly while the monitor should be showing something. True
    /// when it has been stuck for another [`STUCK_TICKS`]: a flip under way
    /// is then given up on, and the next frame may be drawn.
    pub fn tick(&mut self) -> bool {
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
        self.is_stuck() || matches!(self.state, FrameState::Flipping { .. })
    }

    /// True when the gamma table must wait for [`landed`](Self::landed).
    pub fn hold_gamma(&mut self) -> bool {
        self.gamma_due = self.may_block();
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
        if let FrameState::Flipping { .. } = self.state {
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

    #[derive(Default)]
    struct FakeGpu {
        lit: Vec<(connector::Handle, crtc::Handle)>,
        too_much_bandwidth: Option<connector::Handle>,
    }

    impl Display for FakeGpu {
        fn busy_crtcs(&mut self) -> Vec<crtc::Handle> {
            self.lit.iter().map(|&(_, crtc)| crtc).collect()
        }

        fn light_up(&mut self, connector: connector::Handle, crtc: crtc::Handle) -> bool {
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
        assert_eq!(bring_up(&mut gpu, &monitors), [connector(2)]);
        assert_eq!(gpu.lit, [(connector(1), crtc(1)), (connector(3), crtc(2))]);
    }

    #[test]
    fn plugging_and_unplugging_leaves_the_others_alone() {
        let [a, b, c] = [1, 2, 3].map(connector);
        let mut refused = Vec::new();
        let changed = changes(&[a, c], &[a, b], &mut refused);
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
        let mut refused = vec![c];
        assert_eq!(changes(&[a, b, c], &[a, b], &mut refused).new, []);
        assert_eq!(changes(&[a, c], &[a, b], &mut refused).new, [c]);

        refused = vec![c];
        assert_eq!(changes(&[a, b], &[a, b], &mut refused).new, []);
        assert_eq!(changes(&[a, b, c], &[a, b], &mut refused).new, [c]);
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
            assert!(!good.hold_gamma());
            assert!(bad.hold_gamma(), "writing gamma would block");
            assert_eq!(bad.tick(), tick == STUCK_TICKS);
        }
        assert!(bad.is_stuck() && !good.is_stuck());

        // Drawn again, and the GPU says it is still busy.
        assert!(bad.is_ready());
        bad.wait(false);
        assert!(bad.is_stuck() && bad.hold_gamma() && bad.hold_off());

        // The flip lands after all.
        let landed = bad.landed();
        assert!(landed.gamma_due && landed.off_due && !landed.locked);
        assert!(!bad.is_stuck() && !bad.hold_gamma());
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
        assert!(frames.is_stuck(), "a lock must not wait for it");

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
