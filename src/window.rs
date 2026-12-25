//! A toplevel window as the window manager sees it.

use smithay::{
    desktop::Window,
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    wayland::foreign_toplevel_list::ForeignToplevelHandle,
};

use serde::Serialize;

use crate::{
    focus::WindowId,
    handlers::set_preferred_scale,
    icon::{IconState, WindowIcon},
    layout::{Layout, Rect},
    state::State,
    switcher::app_id_and_title,
};

#[derive(Debug, Clone)]
pub struct ManagedWindow {
    pub id: WindowId,
    pub window: Window,
    /// `None` for dialogs, which float at their own size in the middle of
    /// the output until the user snaps them.
    pub layout: Option<Layout>,
    pub output: Output,
    /// Whether the client has attached a buffer, so there is a window to
    /// show and list. See [`Self::on_screen`] for whether it is shown.
    pub mapped: bool,
    /// Taken off the screen until the user picks it again (see
    /// `crate::minimize`). Only ever set on a mapped window.
    pub minimized: bool,
    /// On a desktop that is not shown (see `crate::desktops`).
    pub elsewhere: bool,
    /// The tile a group member was zoomed to full screen from, which the next Super+arrow puts it back in.
    pub unzoomed: Option<Layout>,
    /// The client asked to cover the whole output, as a video player does, until it asks to leave or the user snaps it.
    pub fullscreen: bool,
    /// The window's entry in ext-foreign-toplevel-list from when it is
    /// first shown, which screen sharing tools offer to share.
    pub foreign_toplevel: Option<ForeignToplevelHandle>,
    /// The icon the window set for itself, shown instead of its
    /// application's.
    pub icon: Option<WindowIcon>,
    /// An icon set, or unset with an inner `None`, since the last commit,
    /// which applies it.
    pub pending_icon: Option<Option<WindowIcon>>,
}

impl ManagedWindow {
    /// Whether the window has its place on the screen, though other windows
    /// may cover it.
    pub fn on_screen(&self) -> bool {
        self.mapped && !self.minimized && !self.elsewhere
    }

    pub fn wl_surface(&self) -> Option<&WlSurface> {
        self.window.toplevel().map(|t| t.wl_surface())
    }

    /// Tells the window's surfaces the scale of the output it is on.
    pub fn follow_output_scale(&self) {
        let scale = self.output.current_scale().fractional_scale();
        self.window
            .with_surfaces(|_, states| set_preferred_scale(states, scale));
    }

    /// Tells the client its size and tiling state for `layout`.
    ///
    /// The window is marked maximized when it fills the output rather than
    /// fullscreen: the xdg "fullscreen" state makes browsers and video
    /// players hide their own UI. Tiled edges make clients drop shadows and
    /// rounded corners where the window meets the screen edge.
    pub fn configure_for_layout(&self, layout: Layout, geometry: Rect, area: Rect) {
        let Some(toplevel) = self.window.toplevel() else {
            return;
        };
        let edges = layout.tiled_edges();

        toplevel.with_pending_state(|state| {
            state.size = Some((geometry.width, geometry.height).into());
            state.bounds = Some((area.width, area.height).into());

            let mut set = |flag: xdg_toplevel::State, on: bool| {
                if on {
                    state.states.set(flag);
                } else {
                    state.states.unset(flag);
                }
            };
            set(xdg_toplevel::State::Fullscreen, false);
            set(xdg_toplevel::State::Maximized, layout == Layout::Fullscreen);
            set(xdg_toplevel::State::TiledLeft, edges.left);
            set(xdg_toplevel::State::TiledRight, edges.right);
            set(xdg_toplevel::State::TiledTop, edges.top);
            set(xdg_toplevel::State::TiledBottom, edges.bottom);
        });

        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    /// Tells the client it covers `output`, the whole output including where panels sit.
    pub fn configure_fullscreen(&self, output: Rect) {
        let Some(toplevel) = self.window.toplevel() else {
            return;
        };
        toplevel.with_pending_state(|state| {
            state.size = Some((output.width, output.height).into());
            state.bounds = Some((output.width, output.height).into());
            state.states.set(xdg_toplevel::State::Fullscreen);
            for flag in [
                xdg_toplevel::State::Maximized,
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ] {
                state.states.unset(flag);
            }
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}

/// A window in `rustwmctl test state`.
#[derive(Serialize)]
pub struct WindowState {
    id: u64,
    app_id: String,
    title: String,
    mapped: bool,
    minimized: bool,
    /// The desktop's number, from 1, the current one's for a pinned window;
    /// `None` while it is not mapped.
    desktop: Option<usize>,
    pinned: bool,
    layout: Option<Layout>,
    fullscreen: bool,
    /// Where the window is in the space; `None` while it is not in it.
    geometry: Option<Rect>,
    output: String,
    group: Option<u64>,
    /// The icon the window set for itself.
    icon: Option<IconState>,
    /// The window's identifier in ext-foreign-toplevel-list.
    toplevel: Option<String>,
}

impl State {
    pub fn window_state(&self, window: &ManagedWindow) -> WindowState {
        let (app_id, title) = window
            .wl_surface()
            .map(app_id_and_title)
            .unwrap_or_default();
        let geometry = self
            .space
            .element_geometry(&window.window)
            .map(|geo| Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h));
        WindowState {
            id: window.id.0,
            app_id,
            title,
            mapped: window.mapped,
            minimized: window.minimized,
            desktop: self.desktops.of(window.id).map(|d| d.number()),
            pinned: self.desktops.is_pinned(window.id),
            layout: window.layout,
            fullscreen: window.fullscreen,
            geometry,
            output: window.output.name(),
            group: self.groups.group_of(window.id).map(|group| group.raw()),
            icon: window.icon.as_ref().map(WindowIcon::state),
            toplevel: window.foreign_toplevel.as_ref().map(|t| t.identifier()),
        }
    }
}
