//! ext-session-lock: a locker such as swaylock covers every output and
//! takes all input until the user unlocks.
//!
//! From the moment a lock is requested until it is released, no window,
//! layer surface or overlay is drawn: each output shows the locker's
//! surface for it, or a solid colour while there is none. If the locker
//! crashes, the session stays locked; a new locker can take over and
//! unlock it.

use smithay::{
    output::Output,
    reexports::{
        wayland_protocols::ext::session_lock::v1::server::{
            ext_session_lock_manager_v1::ExtSessionLockManagerV1,
            ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
            ext_session_lock_v1::{self, ExtSessionLockV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource, delegate_dispatch,
            delegate_global_dispatch,
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
        },
    },
    wayland::session_lock::{
        ExtLockSurfaceUserData, LockSurface, SessionLockHandler, SessionLockManagerGlobalData,
        SessionLockManagerState, SessionLockState, SessionLocker,
    },
};
use tracing::{info, warn};

use super::send_scale;
use crate::{
    fade::{LOCK_FADE, WAKE_FADE},
    state::State,
};

/// Behind the lock screen, and all there is until the locker draws one.
pub const LOCKED_BACKGROUND: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Whether the session is locked.
#[derive(Debug, Default)]
pub enum Lock {
    #[default]
    Unlocked,
    /// A locker asked to lock. Windows are hidden already, but the locker
    /// is only told the session is locked once every output that is on has
    /// shown a frame without them.
    Locking(SessionLocker),
    /// Locked until the locker unlocks.
    Locked,
}

/// The screen lock and the locker holding it.
#[derive(Debug, Default)]
pub struct ScreenLock {
    pub lock: Lock,
    /// The lock object of the client that holds the lock. Only it can
    /// unlock.
    locker: Option<ExtSessionLockV1>,
    /// The locker's surface for each output.
    surfaces: Vec<(Output, LockSurface)>,
    locked_frames: LockedFrames,
}

/// The outputs that have shown a frame without the windows since the lock
/// was asked for.
#[derive(Debug, Default)]
struct LockedFrames(Vec<Output>);

impl LockedFrames {
    fn shown_on(&mut self, output: &Output) {
        if !self.0.contains(output) {
            self.0.push(output.clone());
        }
    }

    fn forget(&mut self, output: &Output) {
        self.0.retain(|o| o != output);
    }

    fn cover<'a>(&self, mut lit: impl Iterator<Item = &'a Output>) -> bool {
        lit.all(|output| self.0.contains(output))
    }
}

impl State {
    pub fn is_locked(&self) -> bool {
        !matches!(self.screen_lock.lock, Lock::Unlocked)
    }

    /// Whether a lock was asked for and is not yet confirmed.
    pub fn is_locking(&self) -> bool {
        matches!(self.screen_lock.lock, Lock::Locking(_))
    }

    /// Whether the lock has taken the windows off the screen: locked, or
    /// locking once the fade to black is over. Until then the windows are
    /// still drawn, darkening, and no frame counts as locked.
    pub fn lock_hides_windows(&self) -> bool {
        match self.screen_lock.lock {
            Lock::Unlocked => false,
            Lock::Locked => true,
            Lock::Locking(_) => self.fade.is_dark(std::time::Instant::now()),
        }
    }

    /// The lock surface shown on `output`, if the locker has made one.
    pub fn lock_surface(&self, output: &Output) -> Option<&LockSurface> {
        self.screen_lock
            .surfaces
            .iter()
            .find(|(o, surface)| o == output && surface.alive())
            .map(|(_, surface)| surface)
    }

    pub fn lock_surface_output(&self, surface: &WlSurface) -> Option<Output> {
        self.screen_lock
            .surfaces
            .iter()
            .find(|(_, lock)| lock.wl_surface() == surface)
            .map(|(output, _)| output.clone())
    }

    /// The lock surface that gets keyboard focus while locked: the active
    /// output's, or any while the locker has made none for that one.
    pub fn lock_focus(&self) -> Option<&LockSurface> {
        self.active_output()
            .and_then(|output| self.lock_surface(&output))
            .or_else(|| {
                let mut surfaces = self.screen_lock.surfaces.iter().map(|(_, s)| s);
                surfaces.find(|surface| surface.alive())
            })
    }

    /// Called by the backend after it presented a frame on `output` that was
    /// drawn while locked.
    pub fn lock_frame_shown(&mut self, output: &Output) {
        // A frame queued during an earlier lock, or drawn black because the
        // output was off, can come while this lock still fades the windows
        // out. The next frame would show them again.
        if self.is_locking() && self.lock_hides_windows() {
            self.screen_lock.locked_frames.shown_on(output);
            self.confirm_lock();
        }
    }

    /// Tells a waiting locker that the session is locked if nothing from
    /// before the lock is on any screen any more: every output that is on has
    /// shown a locked frame, or the backend shows nothing at all. A monitor
    /// that shows no new frames at all is not waited for, or the locker would
    /// wait forever and could not unlock either.
    pub fn confirm_lock(&mut self) {
        if !self.is_locking() {
            return;
        }
        let mut lit = self
            .space
            .outputs()
            .filter(|o| !self.is_powered_off(o) && !self.is_stuck(o));
        if self.is_showing() && !self.screen_lock.locked_frames.cover(&mut lit) {
            return;
        }
        if let Lock::Locking(locker) = std::mem::replace(&mut self.screen_lock.lock, Lock::Locked) {
            info!("session locked");
            locker.lock();
        }
    }

    /// Drops what the lock kept for `output`, which went away, and moves the
    /// keyboard to the lock surface of one that is left.
    pub fn lock_output_removed(&mut self, output: &Output) {
        self.screen_lock.surfaces.retain(|(o, _)| o != output);
        self.screen_lock.locked_frames.forget(output);
        self.confirm_lock();
        if self.is_locked() {
            self.sync_focus();
            self.refresh_pointer_focus();
        }
    }

    /// Resizes the lock surfaces to their outputs, after an output changed
    /// size.
    pub fn configure_lock_surfaces(&self) {
        for (output, surface) in &self.screen_lock.surfaces {
            if let Some(geo) = self.space.output_geometry(output) {
                surface.with_pending_state(|state| {
                    state.size = Some((geo.size.w as u32, geo.size.h as u32).into());
                });
                surface.send_configure();
            }
        }
    }

    /// Takes input away from windows when the screen locks.
    fn start_lock(&mut self) {
        // An Alt+Tab switch in progress ends with nothing changed, and the
        // overview closes.
        self.focus.cancel_switch();
        self.switcher.hide();
        self.close_overview();
        self.end_session_interrupted(crate::end_session::Interruption::Locked);
        self.cancel_screenshot_overlay();
        // A popup menu or a held mouse button must not keep input flowing
        // to a window.
        self.release_grabs();
        // A cursor surface is drawn by its client, which could be a window.
        self.cursor_status = smithay::input::pointer::CursorImageStatus::default_named();
        self.sync_focus();
        self.refresh_pointer_focus();
    }
}

impl SessionLockHandler for State {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        // Dropping the confirmation tells the client it did not get the lock.
        if self
            .screen_lock
            .locker
            .as_ref()
            .is_some_and(|locker| locker.is_alive())
        {
            warn!("lock requested while another locker holds it; refusing");
            return;
        }
        self.screen_lock.locker = Some(confirmation.ext_session_lock().clone());
        // Surfaces of a locker that died are replaced by the new one's.
        self.screen_lock.surfaces.clear();

        match self.screen_lock.lock {
            Lock::Unlocked => {}
            Lock::Locked => {
                // The screen shows no windows already.
                info!("new locker took over the locked session");
                confirmation.lock();
                return;
            }
            Lock::Locking(_) => {
                // The windows may still be fading out, so this one waits for
                // the same frames as the locker that died.
                info!("new locker took over while locking");
                self.screen_lock.lock = Lock::Locking(confirmation);
                return;
            }
        }

        info!("locking session");
        self.screen_lock.lock = Lock::Locking(confirmation);
        self.screen_lock.locked_frames = LockedFrames::default();
        self.start_lock();
        if self.is_showing() {
            // The windows fade to black; the first frame without them on
            // every output confirms the lock. The screen then stays black until input
            // brings the lock screen up.
            self.fade.fade_to(1.0, LOCK_FADE);
        } else {
            // Nothing is on screen that could give away the session, such as
            // while another VT is active or the monitor is off, so the next
            // frame shown will be locked.
            self.fade.set(1.0);
            self.confirm_lock();
        }
    }

    fn unlock(&mut self) {
        info!("session unlocked");
        self.screen_lock = ScreenLock::default();
        // Unlocked from elsewhere while the screen was black, the desktop
        // fades in.
        self.fade.fade_to(0.0, WAKE_FADE);
        // Focus returns to the window that had it.
        self.sync_focus();
        self.refresh_pointer_focus();
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        // Only the client holding the lock may cover the screen.
        let locker = self.screen_lock.locker.as_ref().and_then(|l| l.client());
        if locker.is_none() || surface.wl_surface().client() != locker {
            warn!("lock surface from a client not holding the lock; ignoring");
            return;
        }
        let Some(output) = Output::from_resource(&wl_output) else {
            return;
        };
        let Some(geo) = self.space.output_geometry(&output) else {
            return;
        };
        // Smithay sends the configure with this size once this returns.
        surface.with_pending_state(|state| {
            state.size = Some((geo.size.w as u32, geo.size.h as u32).into());
        });
        output.enter(surface.wl_surface());
        send_scale(surface.wl_surface(), &output);
        info!(output = output.name(), "lock surface created");

        self.screen_lock.surfaces.retain(|(o, _)| o != &output);
        self.screen_lock.surfaces.push((output, surface));
        self.sync_focus();
        self.refresh_pointer_focus();
    }
}

// The lock object is dispatched here rather than by the delegate macro, so
// that only the locker holding a confirmed lock can unlock. Smithay unlocks
// on any `unlock_and_destroy`, even from a client whose lock was refused.
delegate_global_dispatch!(State: [ExtSessionLockManagerV1: SessionLockManagerGlobalData] => SessionLockManagerState);
delegate_dispatch!(State: [ExtSessionLockManagerV1: ()] => SessionLockManagerState);
delegate_dispatch!(State: [ExtSessionLockSurfaceV1: ExtLockSurfaceUserData] => SessionLockManagerState);

impl Dispatch<ExtSessionLockV1, SessionLockState> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ExtSessionLockV1,
        request: ext_session_lock_v1::Request,
        data: &SessionLockState,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, ext_session_lock_v1::Request::UnlockAndDestroy) {
            let holds_lock = matches!(state.screen_lock.lock, Lock::Locked)
                && state.screen_lock.locker.as_ref() == Some(resource);
            if !holds_lock {
                warn!("unlock from a client not holding the lock; refusing");
                resource.post_error(
                    ext_session_lock_v1::Error::InvalidUnlock,
                    "this lock was never confirmed",
                );
                return;
            }
        }
        <SessionLockManagerState as Dispatch<ExtSessionLockV1, SessionLockState, Self>>::request(
            state, client, resource, request, data, dh, data_init,
        );
    }
}

#[cfg(test)]
mod tests {
    use smithay::output::{PhysicalProperties, Subpixel};

    use super::*;

    fn output(name: &str) -> Output {
        let properties = PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "test".into(),
            model: "test".into(),
        };
        Output::new(name.to_string(), properties)
    }

    #[test]
    fn a_lock_waits_for_a_frame_on_every_lit_output() {
        let (left, right) = (output("left"), output("right"));
        let mut frames = LockedFrames::default();
        assert!(!frames.cover([&left, &right].into_iter()));
        frames.shown_on(&left);
        frames.shown_on(&left);
        assert!(!frames.cover([&left, &right].into_iter()));
        frames.shown_on(&right);
        assert!(frames.cover([&left, &right].into_iter()));
    }

    #[test]
    fn a_lock_does_not_wait_for_an_output_that_is_off_or_gone() {
        let (left, right) = (output("left"), output("right"));
        let mut frames = LockedFrames::default();
        assert!(frames.cover([].into_iter()));
        frames.shown_on(&left);
        assert!(frames.cover([&left].into_iter()));

        // Turned on, or plugged in, before the lock is confirmed.
        assert!(!frames.cover([&left, &right].into_iter()));
    }

    #[test]
    fn an_output_plugged_back_in_has_to_show_a_new_frame() {
        let old = output("left");
        let mut frames = LockedFrames::default();
        frames.shown_on(&old);
        assert!(!frames.cover([&output("left")].into_iter()));
        frames.forget(&old);
        assert!(!frames.cover([&old].into_iter()));
    }
}
