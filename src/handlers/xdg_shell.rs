//! xdg-shell: application windows and their popups.

use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    delegate_xdg_shell,
    desktop::{
        PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window,
        find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output,
    },
    input::{Seat, pointer::Focus},
    reexports::wayland_server::protocol::{wl_output::WlOutput, wl_seat, wl_surface::WlSurface},
    utils::{Rectangle, Serial},
    wayland::shell::xdg::{
        PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    },
};
use tracing::warn;

use super::log_window;
use crate::{focus::WindowId, layout::Layout, state::State, window::ManagedWindow};

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let Some(output) = self.active_output() else {
            warn!("new window but no output; closing it");
            surface.send_close();
            return;
        };
        let id = self.next_window_id();
        log_window("window created", id.0, &surface);

        // Placement is decided on the first commit, once the client has had
        // the chance to say whether this is a dialog with a parent.
        self.windows.push(ManagedWindow {
            id,
            window: Window::new_wayland_window(surface),
            layout: None,
            output,
            mapped: false,
            minimized: false,
            elsewhere: false,
            unzoomed: None,
            fullscreen: false,
            foreign_toplevel: None,
            icon: None,
            pending_icon: None,
        });
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let Some(pos) = self
            .windows
            .iter()
            .position(|w| w.wl_surface() == Some(surface.wl_surface()))
        else {
            return;
        };
        let id = self.windows[pos].id;
        self.withdraw_window(id);
        self.unpin_dialogs_of(id);
        let window = self.windows.remove(pos);
        log_window("window destroyed", window.id.0, &surface);

        self.space.unmap_elem(&window.window);
        self.leave_desktop(window.id);
        self.groups.remove(window.id);
        self.reconnects.forget_window(window.id);
        self.sync_focus();
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        if let Some(parent) = surface.get_parent_surface() {
            self.follow_parent_scale(surface.wl_surface(), &parent);
        }
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            warn!(?err, "failed to track popup");
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    /// A popup (menu) wants all input until it is dismissed.
    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        // Windows get no input while the screen is locked, or while the
        // end-session dialog takes it all.
        if self.is_locked() || self.end_session.is_modal() {
            surface.send_popup_done();
            return;
        }
        let Some(seat) = Seat::<State>::from_resource(&seat) else {
            return;
        };
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let of_layer = self.layer_for_surface(&root).is_some();
        let Ok(mut grab) = self.popups.grab_popup(root, kind, &seat, serial) else {
            return;
        };

        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial)
                    || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial)
                    || pointer.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial())))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
        if of_layer {
            self.layer_menu = Some(grab);
        }
    }

    // Window placement is keyboard-driven, so client requests to maximize
    // are ignored. The protocol still requires an answering configure, which
    // repeats the current state.
    fn maximize_request(&mut self, surface: ToplevelSurface) {
        reject_state_request(&surface);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        reject_state_request(&surface);
    }

    /// A video player or browser going full screen covers the whole output,
    /// panels included, until it asks to leave or the user snaps it.
    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        self.set_fullscreen(surface.wl_surface(), true);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.set_fullscreen(surface.wl_surface(), false);
    }

    /// A dialog goes only with its window, so its own request is ignored.
    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if surface.parent().is_some() {
            return;
        }
        if let Some(id) = self.window_for_surface(surface.wl_surface()).map(|w| w.id) {
            self.minimize_window(id);
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        self.update_window_title(surface.wl_surface());
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.update_window_title(surface.wl_surface());
    }
}
delegate_xdg_shell!(State);

fn reject_state_request(surface: &ToplevelSurface) {
    if surface.is_initial_configure_sent() {
        surface.send_pending_configure();
    }
}

/// Handles the window-management side of a surface commit.
pub fn handle_commit(state: &mut State, surface: &WlSurface) {
    if let Some(window) = state.window_for_surface(surface) {
        let id = window.id;
        let mapped = window.mapped;
        let Some(toplevel) = window.window.toplevel().cloned() else {
            return;
        };

        if !toplevel.is_initial_configure_sent() {
            state.send_initial_configure(id, &toplevel);
            return;
        }

        let has_buffer =
            with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false);
        if has_buffer && !mapped {
            state.map_window(id);
        } else if !has_buffer && mapped {
            state.unmap_window(id);
        }
        return;
    }

    if let Some(PopupKind::Xdg(popup)) = state.popups.find_popup(surface)
        && !popup.is_initial_configure_sent()
        && let Err(err) = popup.send_configure()
    {
        warn!(?err, "failed to configure popup");
    }
}

impl State {
    /// Decides a new window's layout and sends the first configure.
    ///
    /// Windows with a parent are dialogs: they keep their own size and float
    /// centred. Everything else starts out filling the output.
    fn send_initial_configure(&mut self, id: WindowId, toplevel: &ToplevelSurface) {
        let is_dialog = toplevel.parent().is_some();
        let parent_output = self
            .parent_of(id)
            .and_then(|parent| self.window(parent))
            .map(|parent| parent.output.clone());
        if let Some(window) = self.windows.iter_mut().find(|w| w.id == id) {
            window.layout = (!is_dialog).then_some(Layout::Fullscreen);
            if let Some(output) = parent_output {
                window.output = output;
            }
            window.follow_output_scale();
        }
        if !is_dialog {
            self.apply_layout(id);
        }
        toplevel.send_configure();
    }

    /// Shows a window once the client has attached its first buffer.
    fn map_window(&mut self, id: WindowId) {
        let Some(window) = self.windows.iter_mut().find(|w| w.id == id) else {
            return;
        };
        window.mapped = true;
        let element = window.window.clone();
        self.announce_window(id);
        if let Some(toplevel) = element.toplevel() {
            log_window("window mapped", id.0, toplevel);
        }
        if self.open_on_desktop(id) {
            self.place_window(id);
            self.focus_window(id);
        }
    }

    /// Hides a window whose client removed its buffer. The window stays
    /// managed and is shown again on its next buffer.
    fn unmap_window(&mut self, id: WindowId) {
        let Some(window) = self.windows.iter_mut().find(|w| w.id == id) else {
            return;
        };
        window.mapped = false;
        window.minimized = false;
        let element = window.window.clone();
        if let Some(toplevel) = element.toplevel() {
            log_window("window unmapped", id.0, toplevel);
        }

        self.space.unmap_elem(&element);
        self.unpin_dialogs_of(id);
        self.leave_desktop(id);
        // It may come back on another desktop, away from its group.
        self.groups.remove(id);
        self.sync_focus();
    }

    /// Keeps a popup inside the output of the window or layer surface it
    /// belongs to, flipping or sliding it as its positioner allows.
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let kind = PopupKind::Xdg(popup.clone());
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };

        // The target area is relative to the popup's parent geometry.
        let (output, parent_loc) = if let Some(window) = self.window_for_surface(&root) {
            let Some(geo) = self.space.element_geometry(&window.window) else {
                return;
            };
            let Some(output_geo) = self.space.output_geometry(&window.output) else {
                return;
            };
            (output_geo, geo.loc)
        } else if let Some((output, layer)) = self.layer_for_surface(&root) {
            let Some(output_geo) = self.space.output_geometry(&output) else {
                return;
            };
            let Some(layer_geo) = layer_map_for_output(&output).layer_geometry(&layer) else {
                return;
            };
            (output_geo, output_geo.loc + layer_geo.loc)
        } else {
            return;
        };

        let mut target = Rectangle::new(output.loc, output.size);
        target.loc -= get_popup_toplevel_coords(&kind);
        target.loc -= parent_loc;

        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}
