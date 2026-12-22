//! wlr-foreign-toplevel-management: lets a taskbar such as Waybar's
//! `wlr/taskbar` list the windows with their state, and focus, close,
//! minimize and maximize them or make them full screen.
//!
//! Smithay has no helper for this protocol, so its two interfaces are
//! implemented here. It lists the same windows as ext-foreign-toplevel-list
//! (`super::foreign_toplevel`), which calls in here whenever its own list
//! changes.

use smithay::{
    desktop::find_popup_root_surface,
    reexports::{
        wayland_protocols_wlr::foreign_toplevel::v1::server::{
            zwlr_foreign_toplevel_handle_v1::{
                self, EVT_PARENT_SINCE, State as ToplevelState, ZwlrForeignToplevelHandleV1,
            },
            zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::ClientId, protocol::wl_output::WlOutput,
        },
    },
};
use tracing::{info, warn};

use super::foreign_toplevel::listed_app_id_and_title;
use crate::{focus::WindowId, layout::Layout, state::State, window::ManagedWindow};

const VERSION: u32 = 3;

/// The version that added full screen to the states.
const FULLSCREEN_SINCE: u32 = 2;

/// The taskbars listening, and what each was told about every window.
#[derive(Debug, Default)]
pub struct WlrForeignToplevelState {
    managers: Vec<ZwlrForeignToplevelManagerV1>,
    entries: Vec<Entry>,
}

impl WlrForeignToplevelState {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<State, ZwlrForeignToplevelManagerV1, _>(VERSION, ());
        Self::default()
    }
}

/// One window as one manager sees it.
#[derive(Debug)]
struct Entry {
    window: WindowId,
    manager: ZwlrForeignToplevelManagerV1,
    handle: ZwlrForeignToplevelHandleV1,
    /// `None` until the first details go out.
    sent: Option<Details>,
}

/// What is told about a window besides its title and app id.
#[derive(Debug, Clone, PartialEq)]
struct Details {
    states: Vec<ToplevelState>,
    /// The client's own `wl_output` objects for the window's output.
    outputs: Vec<WlOutput>,
    parent: Option<ZwlrForeignToplevelHandleV1>,
}

impl Entry {
    fn send_title(&self, app_id: &str, title: &str) {
        self.handle.title(title.to_owned());
        self.handle.app_id(app_id.to_owned());
    }

    /// Tells the client what is new in `details` since the last time.
    fn send_changes(&mut self, details: Details) {
        if self.sent.as_ref() == Some(&details) {
            return;
        }
        let handle = &self.handle;
        let sent = self.sent.as_ref();
        let sent_outputs = sent.map_or(&[][..], |sent| &sent.outputs);
        // The client may have released an output since.
        for output in sent_outputs.iter().filter(|o| o.is_alive()) {
            if !details.outputs.contains(output) {
                handle.output_leave(output);
            }
        }
        for output in &details.outputs {
            if !sent_outputs.contains(output) {
                handle.output_enter(output);
            }
        }
        if sent.is_none_or(|sent| sent.states != details.states) {
            handle.state(encode_states(&details.states));
        }
        if handle.version() >= EVT_PARENT_SINCE
            && sent.is_none_or(|sent| sent.parent != details.parent)
        {
            handle.parent(details.parent.as_ref());
        }
        handle.done();
        self.sent = Some(details);
    }
}

impl State {
    /// Adds a window that was just listed to every taskbar. Its state
    /// follows from [`Self::refresh_taskbars`] after this dispatch.
    pub fn announce_to_taskbars(&mut self, id: WindowId, app_id: &str, title: &str) {
        for manager in self.wlr_foreign_toplevel.managers.clone() {
            self.add_taskbar_entry(&manager, id, app_id, title);
        }
    }

    pub fn withdraw_from_taskbars(&mut self, id: WindowId) {
        self.wlr_foreign_toplevel.entries.retain(|entry| {
            if entry.window == id {
                entry.handle.closed();
            }
            entry.window != id
        });
    }

    pub fn retitle_in_taskbars(&self, id: WindowId, app_id: &str, title: &str) {
        let entries = &self.wlr_foreign_toplevel.entries;
        for entry in entries.iter().filter(|entry| entry.window == id) {
            entry.send_title(app_id, title);
            entry.handle.done();
        }
    }

    /// Tells the taskbars about every window whose state, output or parent
    /// changed. Run after each dispatch, so nothing that changes a window
    /// has to remember the taskbars.
    pub fn refresh_taskbars(&mut self) {
        if self.wlr_foreign_toplevel.entries.is_empty() {
            return;
        }
        let active = self.active_window();
        let details: Vec<Option<Details>> = self
            .wlr_foreign_toplevel
            .entries
            .iter()
            .map(|entry| self.taskbar_details(entry, active))
            .collect();
        for (entry, details) in self.wlr_foreign_toplevel.entries.iter_mut().zip(details) {
            if let Some(details) = details {
                entry.send_changes(details);
            }
        }
    }

    fn taskbar_details(&self, entry: &Entry, active: Option<WindowId>) -> Option<Details> {
        let window = self.window(entry.window)?;
        let client = entry.handle.client()?;
        let mut states = toplevel_states(
            window.layout,
            window.fullscreen,
            window.minimized,
            active == Some(window.id),
        );
        if entry.handle.version() < FULLSCREEN_SINCE {
            states.retain(|&state| state != ToplevelState::Fullscreen);
        }
        let parent = self.parent_of(window.id).and_then(|parent| {
            self.wlr_foreign_toplevel
                .entries
                .iter()
                .find(|e| e.window == parent && e.manager == entry.manager)
                .map(|e| e.handle.clone())
        });
        Some(Details {
            states,
            outputs: window.output.client_outputs(&client).collect(),
            parent,
        })
    }

    /// The focused window while it, or a menu of it, has the keyboard.
    fn active_window(&self) -> Option<WindowId> {
        let focused = self.focused_window()?;
        let surface = self.seat.get_keyboard()?.current_focus()?;
        let toplevel = match self.popups.find_popup(&surface) {
            Some(popup) => find_popup_root_surface(&popup).ok()?,
            None => surface,
        };
        let window = self.window_for_surface(&toplevel)?;
        (window.id == focused).then_some(focused)
    }

    fn add_taskbar_entry(
        &mut self,
        manager: &ZwlrForeignToplevelManagerV1,
        id: WindowId,
        app_id: &str,
        title: &str,
    ) {
        let Some(client) = manager.client() else {
            return;
        };
        let handle = match client.create_resource::<ZwlrForeignToplevelHandleV1, WindowId, State>(
            &self.display_handle,
            manager.version(),
            id,
        ) {
            Ok(handle) => handle,
            Err(err) => {
                warn!(%err, "failed to list a window in a taskbar");
                return;
            }
        };
        manager.toplevel(&handle);
        let entry = Entry {
            window: id,
            manager: manager.clone(),
            handle,
            sent: None,
        };
        entry.send_title(app_id, title);
        self.wlr_foreign_toplevel.entries.push(entry);
    }

    /// Carries out what a taskbar asked for window `id`.
    fn taskbar_request(&mut self, id: WindowId, request: zwlr_foreign_toplevel_handle_v1::Request) {
        use zwlr_foreign_toplevel_handle_v1::Request;

        if self.is_locked() || self.end_session.is_modal() {
            return;
        }
        // The window may have closed while the request was on its way, or its
        // client may be hiding it, as tray apps do.
        let Some(window) = self.window(id).filter(|w| w.mapped).cloned() else {
            return;
        };
        match request {
            Request::Activate { .. } => {
                info!(window = id.0, "window activated by a taskbar");
                // Windows get no keyboard while the overview is open.
                self.close_overview();
                self.focus_window(id);
            }
            Request::Close => self.close_window(id),
            Request::SetMinimized => self.minimize_window(id),
            Request::UnsetMinimized if window.minimized => self.focus_window(id),
            Request::SetMaximized => self.set_layout(id, Layout::Fullscreen),
            // The requested output is ignored: there is only one.
            Request::SetFullscreen { .. } => self.set_window_fullscreen(&window, true),
            Request::UnsetFullscreen => self.set_window_fullscreen(&window, false),
            // Windows have no floating state for `unset_maximized` to go
            // back to, and nothing animates towards `set_rectangle`.
            _ => {}
        }
    }

    fn set_window_fullscreen(&mut self, window: &ManagedWindow, fullscreen: bool) {
        if window.fullscreen == fullscreen {
            return;
        }
        if let Some(surface) = window.wl_surface() {
            self.set_fullscreen(surface, fullscreen);
        }
    }
}

/// The states of a window as the protocol has them. A window that fills the
/// space beside the panel is maximized; only one that covers the panel too
/// is full screen, as in `ManagedWindow::configure_for_layout`.
fn toplevel_states(
    layout: Option<Layout>,
    fullscreen: bool,
    minimized: bool,
    activated: bool,
) -> Vec<ToplevelState> {
    let maximized = layout == Some(Layout::Fullscreen) && !fullscreen;
    [
        (maximized, ToplevelState::Maximized),
        (minimized, ToplevelState::Minimized),
        (activated, ToplevelState::Activated),
        (fullscreen, ToplevelState::Fullscreen),
    ]
    .into_iter()
    .filter_map(|(on, state)| on.then_some(state))
    .collect()
}

/// The states as a Wayland array: 32-bit integers in native byte order.
fn encode_states(states: &[ToplevelState]) -> Vec<u8> {
    states
        .iter()
        .flat_map(|&state| u32::from(state).to_ne_bytes())
        .collect()
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    /// Hidden from sandboxed clients.
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security::is_privileged(&client)
    }

    fn bind(
        state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let listed: Vec<(WindowId, String, String)> = state
            .windows
            .iter()
            .filter(|w| w.foreign_toplevel.is_some())
            .filter_map(|w| {
                let (app_id, title) = listed_app_id_and_title(w.wl_surface()?);
                Some((w.id, app_id, title))
            })
            .collect();
        for (id, app_id, title) in listed {
            state.add_taskbar_entry(&manager, id, &app_id, &title);
        }
        state.wlr_foreign_toplevel.managers.push(manager);
        // Not left for after the dispatch: a client that asks for a
        // roundtrip right after binding expects the states before its end.
        state.refresh_taskbars();
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            // The windows it already has keep their handles until the client
            // destroys them.
            state.wlr_foreign_toplevel.managers.retain(|m| m != manager);
            manager.finished();
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        manager: &ZwlrForeignToplevelManagerV1,
        _data: &(),
    ) {
        state.wlr_foreign_toplevel.managers.retain(|m| m != manager);
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, WindowId> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _handle: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        id: &WindowId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        state.taskbar_request(*id, request);
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        handle: &ZwlrForeignToplevelHandleV1,
        _id: &WindowId,
    ) {
        state
            .wlr_foreign_toplevel
            .entries
            .retain(|entry| &entry.handle != handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_of_a_window() {
        use ToplevelState::{Activated, Maximized, Minimized};

        let full = Some(Layout::Fullscreen);
        let half = Some(Layout::Left);
        assert_eq!(toplevel_states(full, false, false, false), [Maximized]);
        assert_eq!(
            toplevel_states(full, false, false, true),
            [Maximized, Activated]
        );
        assert_eq!(
            toplevel_states(full, false, true, false),
            [Maximized, Minimized]
        );
        assert_eq!(toplevel_states(half, false, false, true), [Activated]);
        assert_eq!(toplevel_states(None, false, false, false), []);
    }

    #[test]
    fn a_full_screen_window_is_not_maximized() {
        use ToplevelState::{Activated, Fullscreen};

        assert_eq!(
            toplevel_states(Some(Layout::Fullscreen), true, false, true),
            [Activated, Fullscreen]
        );
        assert_eq!(toplevel_states(None, true, false, false), [Fullscreen]);
    }

    #[test]
    fn states_go_out_as_32_bit_integers() {
        let states = [ToplevelState::Maximized, ToplevelState::Fullscreen];
        let expected = [0u32.to_ne_bytes(), 3u32.to_ne_bytes()].concat();
        assert_eq!(encode_states(&states), expected);
        assert!(encode_states(&[]).is_empty());
    }
}
