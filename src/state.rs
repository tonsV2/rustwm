//! Compositor state: Smithay protocol state plus window-management policy.

use std::{
    collections::HashSet,
    ffi::OsString,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    desktop::{
        LayerSurface, PopupGrab, PopupManager, Space, Window, WindowSurfaceType,
        layer_map_for_output,
        utils::{send_frames_surface_tree, under_from_surface_tree},
    },
    input::{
        Seat, SeatState,
        keyboard::XkbConfig,
        pointer::{CursorImageStatus, MotionEvent},
    },
    output::Output,
    reexports::{
        calloop::{
            EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{
        alpha_modifier::AlphaModifierState,
        compositor::{CompositorClientState, CompositorState},
        content_type::ContentTypeState,
        cursor_shape::CursorShapeManagerState,
        dmabuf::DmabufState,
        foreign_toplevel_list::ForeignToplevelListState,
        fractional_scale::FractionalScaleManagerState,
        idle_inhibit::IdleInhibitManagerState,
        keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        relative_pointer::RelativePointerManagerState,
        security_context::{SecurityContext, SecurityContextState},
        selection::{
            data_device::DataDeviceState, ext_data_control,
            primary_selection::PrimarySelectionState, wlr_data_control,
        },
        session_lock::SessionLockManagerState,
        shell::{
            wlr_layer::{Layer, WlrLayerShellState},
            xdg::{XdgShellState, decoration::XdgDecorationState, dialog::XdgDialogState},
        },
        shm::ShmState,
        single_pixel_buffer::SinglePixelBufferState,
        socket::ListeningSocketSource,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
        xdg_system_bell::XdgSystemBellState,
    },
};
use tracing::{error, info, warn};

use crate::{
    bell::Bell,
    capture::{image_copy::ImageCopyState, screencopy::ScreencopyState},
    config::{Config, KeyboardConfig},
    desktops::Desktops,
    edid::Identity,
    end_session::EndSession,
    fade::Fade,
    focus::{FocusHistory, WindowId},
    group::Groups,
    handlers::{
        ExtWorkspaceState, IdleNotifyState, OutputManagementState, OutputPowerState, ScreenLock,
        ToplevelIconManager, VirtualKeyboards, VirtualPointers, WlrForeignToplevelState,
    },
    headless::HeadlessData,
    icon::WindowIcon,
    keyboard::Bindings,
    keymap,
    layout::{Layout, Rect},
    logind::Logind,
    night_light::NightLight,
    osd::Osd,
    output_config::Overrides,
    outputs::{self, OutputInfo},
    overview::Overview,
    panel::Panel,
    reconnect::{DepartedId, Reconnects},
    screenshot::Screenshots,
    session::ChildEnv,
    share_picker::SharePicker,
    swipe::Swipe,
    switcher::Switcher,
    udev::UdevData,
    window::ManagedWindow,
    winit::WinitData,
    xwayland::Satellite,
};

/// Where the compositor draws and gets input from.
pub enum Backend {
    /// A window inside an existing desktop session, for development.
    Winit(WinitData),
    /// Directly on the hardware, as a session of its own.
    Udev(UdevData),
    /// Offscreen, with input from the control socket, for scripted tests.
    Headless(HeadlessData),
}

impl Backend {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        match self {
            Backend::Winit(winit) => winit.backend.renderer(),
            Backend::Udev(udev) => &mut udev.renderer,
            Backend::Headless(headless) => &mut headless.renderer,
        }
    }

    pub fn kind(&self) -> BackendKind {
        match self {
            Backend::Winit(_) => BackendKind::Nested,
            Backend::Udev(_) => BackendKind::Hardware,
            Backend::Headless(_) => BackendKind::Headless,
        }
    }
}

/// Which backend runs, without its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Nested,
    Hardware,
    Headless,
}

impl BackendKind {
    /// From `RUSTWM_BACKEND`; `None` for anything else.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "nested" => Some(BackendKind::Nested),
            "hardware" => Some(BackendKind::Hardware),
            "headless" => Some(BackendKind::Headless),
            _ => None,
        }
    }

    /// Whether rustwm runs inside someone else's session rather than as the
    /// user's session: nested in a desktop, or headless under a test. A
    /// hosted rustwm never asks logind to suspend or power off, never starts
    /// `graphical-session.target` and never changes the shared D-Bus or
    /// systemd activation environment.
    pub fn hosted(self) -> bool {
        match self {
            BackendKind::Nested | BackendKind::Headless => true,
            BackendKind::Hardware => false,
        }
    }
}

pub struct State {
    pub start_time: Instant,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, State>,
    pub loop_signal: LoopSignal,
    pub backend: Backend,

    // Smithay protocol state.
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    // Some of these are never read, but dropping them would remove their
    // Wayland globals.
    #[allow(dead_code)]
    pub xdg_decoration_state: XdgDecorationState,
    #[allow(dead_code)]
    pub xdg_dialog_state: XdgDialogState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    #[allow(dead_code)]
    pub viewporter_state: ViewporterState,
    #[allow(dead_code)]
    pub fractional_scale_state: FractionalScaleManagerState,
    #[allow(dead_code)]
    pub cursor_shape_state: CursorShapeManagerState,
    #[allow(dead_code)]
    pub single_pixel_buffer_state: SinglePixelBufferState,
    #[allow(dead_code)]
    pub alpha_modifier_state: AlphaModifierState,
    #[allow(dead_code)]
    pub content_type_state: ContentTypeState,
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    pub xdg_activation_state: XdgActivationState,
    #[allow(dead_code)]
    pub system_bell_state: XdgSystemBellState,
    pub screencopy_state: ScreencopyState,
    pub image_copy_state: ImageCopyState,
    /// Shown windows, for screen sharing tools to offer.
    pub foreign_toplevel_list: ForeignToplevelListState,
    /// The same windows for taskbars, which can also control them.
    pub wlr_foreign_toplevel: WlrForeignToplevelState,
    /// The desktops for panels, which can also switch between them.
    pub ext_workspace: ExtWorkspaceState,
    pub session_lock_state: SessionLockManagerState,
    pub idle_notify: IdleNotifyState,
    #[allow(dead_code)]
    pub idle_inhibit_state: IdleInhibitManagerState,
    #[allow(dead_code)]
    pub relative_pointer_state: RelativePointerManagerState,
    #[allow(dead_code)]
    pub pointer_constraints_state: PointerConstraintsState,
    #[allow(dead_code)]
    pub security_context_state: SecurityContextState,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    /// Surfaces whose shortcuts inhibitor the user turned off with
    /// Super+Escape. A new inhibitor from one of them is not turned on, so a
    /// client cannot undo that by asking again.
    pub shortcuts_revoked: Vec<WlSurface>,
    pub output_power: OutputPowerState,
    pub output_management: OutputManagementState,
    pub virtual_keyboards: VirtualKeyboards,
    pub virtual_pointers: VirtualPointers,
    pub seat_state: SeatState<State>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub ext_data_control_state: ext_data_control::DataControlState,
    pub wlr_data_control_state: wlr_data_control::DataControlState,
    pub seat: Seat<State>,
    /// The pointer image clients asked for. Only the DRM backend draws it;
    /// nested, the host shows its own cursor.
    pub cursor_status: CursorImageStatus,

    /// Positions and stacking order of mapped windows, plus the outputs they
    /// are shown on. Smithay renders from this.
    pub space: Space<Window>,
    pub popups: PopupManager,

    // Window-management policy.
    /// Every toplevel the compositor knows about, mapped or not.
    pub windows: Vec<ManagedWindow>,
    next_window_id: u64,
    /// The current desktop's focus history; `desktops` keeps the others.
    pub focus: FocusHistory,
    pub desktops: Desktops,
    pub groups: Groups,
    /// The focused window and its layout when the current Super hold started, so a group member zoomed to full screen can go back to that tile.
    pub snap_hold: Option<(WindowId, Layout)>,
    pub bindings: Bindings,
    pub swipe: Swipe,
    /// The held key whose action repeats, and the timer repeating it.
    pub key_repeat: Option<(u32, RegistrationToken)>,
    /// Pointer buttons whose press the overview or the switcher took. Their
    /// release is dropped too, or a client would see a release without a
    /// press.
    pub suppressed_buttons: HashSet<u32>,
    /// When a click on a layer surface, such as a notification, last got
    /// an activation token, and the client that got it. The next token
    /// request from another client within a moment is granted too.
    pub shell_click: Option<(Instant, ClientId)>,
    /// Runs X11 apps; `None` when xwayland-satellite is not installed.
    pub xwayland: Option<Satellite>,
    pub switcher: Switcher,
    /// The Super tap overview.
    pub overview: Overview,
    /// The brightness and volume indicator.
    pub osd: Osd,
    pub panel: Panel,
    pub config: Config,
    /// What display tools changed about the outputs since they were plugged
    /// in; see [`State::apply_output_layout`].
    pub output_overrides: Overrides,
    /// The windows of monitors that may come back in a moment.
    pub reconnects: Reconnects,
    /// A layer surface that has taken keyboard focus. While set, it keeps
    /// focus over windows.
    pub layer_focus: Option<WlSurface>,
    /// The grab of a layer surface's open menu, such as a tray icon's.
    pub layer_menu: Option<PopupGrab<State>>,
    /// The screen lock (ext-session-lock). While locked, only the lock
    /// screen is drawn and gets input.
    pub screen_lock: ScreenLock,
    /// Surfaces whose clients asked to keep the session from going idle,
    /// such as a video player. Only visible ones count.
    pub idle_inhibitors: Vec<WlSurface>,
    /// The screen fading to black before the lock and back on input.
    pub fade: Fade,
    /// The visual bell's flash.
    pub bell: Bell,
    /// The warm tint at night.
    pub night_light: NightLight,
    /// Suspend, Log Out, Restart and Power Off from the overview.
    pub end_session: EndSession,
    /// Asks logind about suspending, restarting and powering off.
    pub logind: Logind,
    /// Saves screenshots to files, and the overlay to select an area.
    pub screenshots: Screenshots,
    /// The picker of what to share, while an app asks.
    pub share_picker: Option<SharePicker>,
}

impl State {
    pub fn new(
        event_loop: &mut EventLoop<'static, State>,
        display: Display<State>,
        backend: Backend,
        dmabuf_state: DmabufState,
        config: Config,
    ) -> anyhow::Result<Self> {
        let dh = display.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        // Maximize requests are ignored and there is no window menu, so
        // toolkits that honour this leave those buttons out.
        let xdg_shell_state = XdgShellState::new_with_capabilities::<Self>(
            &dh,
            [
                xdg_toplevel::WmCapabilities::Fullscreen,
                xdg_toplevel::WmCapabilities::Minimize,
            ],
        );
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&dh);
        let xdg_dialog_state = XdgDialogState::new::<Self>(&dh);
        // A layer surface can take the keyboard and cover the screen, so
        // sandboxed apps get none.
        let layer_shell_state =
            WlrLayerShellState::new_with_filter::<Self, _>(&dh, crate::security::is_privileged);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let viewporter_state = ViewporterState::new::<Self>(&dh);
        let fractional_scale_state = FractionalScaleManagerState::new::<Self>(&dh);
        let cursor_shape_state = CursorShapeManagerState::new::<Self>(&dh);
        // Smithay's surface render elements draw single-pixel buffers and
        // apply the alpha multiplier themselves, so both need little more than
        // the globals; the exception is the hardware cursor plane (udev.rs).
        let single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(&dh);
        let alpha_modifier_state = AlphaModifierState::new::<Self>(&dh);
        // Clients say whether a surface shows video or a game. Nothing reads
        // it yet; it is there for tearing or VRR later.
        let content_type_state = ContentTypeState::new::<Self>(&dh);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let xdg_activation_state = XdgActivationState::new::<Self>(&dh);
        let system_bell_state = XdgSystemBellState::new::<Self>(&dh);
        ToplevelIconManager::create_global::<Self>(&dh);
        let screencopy_state = ScreencopyState::new::<Self>(&dh);
        let image_copy_state = ImageCopyState::new::<Self>(&dh);
        let foreign_toplevel_list =
            ForeignToplevelListState::new_with_filter::<Self>(&dh, crate::security::is_privileged);
        let wlr_foreign_toplevel = WlrForeignToplevelState::new(&dh);
        let ext_workspace = ExtWorkspaceState::new(&dh);
        let session_lock_state =
            SessionLockManagerState::new::<Self, _>(&dh, crate::security::is_privileged);
        let idle_notify = IdleNotifyState::new(&dh);
        let idle_inhibit_state = IdleInhibitManagerState::new::<Self>(&dh);
        let relative_pointer_state = RelativePointerManagerState::new::<Self>(&dh);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&dh);
        // A sandboxed client must not make a socket of its own, which would
        // also let it out of the sandbox.
        let security_context_state =
            SecurityContextState::new::<Self, _>(&dh, crate::security::is_privileged);
        let keyboard_shortcuts_inhibit_state = KeyboardShortcutsInhibitState::new::<Self>(&dh);
        let output_power = OutputPowerState::new(&dh);
        let output_management = OutputManagementState::new(&dh);
        let virtual_keyboards = VirtualKeyboards::new(&dh);
        let virtual_pointers = VirtualPointers::new(&dh);
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&dh);
        // Any client with these reads the clipboard at any time, so
        // sandboxed apps get neither.
        let ext_data_control_state = ext_data_control::DataControlState::new::<Self, _>(
            &dh,
            Some(&primary_selection_state),
            crate::security::is_privileged,
        );
        let wlr_data_control_state = wlr_data_control::DataControlState::new::<Self, _>(
            &dh,
            Some(&primary_selection_state),
            crate::security::is_privileged,
        );

        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&dh, "seat0");
        add_keyboard(&mut seat, &config.keyboard)?;
        seat.add_pointer();

        let socket_name = init_wayland_listener(display, event_loop)?;
        let osd = Osd::new(&event_loop.handle())?;
        let overview = Overview::new(&event_loop.handle())?;
        let hosted = backend.kind().hosted();
        let logind = Logind::new(&event_loop.handle(), hosted)?;
        let screenshots = Screenshots::new(&event_loop.handle())?;

        Ok(Self {
            start_time: Instant::now(),
            socket_name,
            display_handle: dh,
            loop_handle: event_loop.handle(),
            loop_signal: event_loop.get_signal(),
            backend,
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            xdg_dialog_state,
            layer_shell_state,
            shm_state,
            dmabuf_state,
            viewporter_state,
            fractional_scale_state,
            cursor_shape_state,
            single_pixel_buffer_state,
            alpha_modifier_state,
            content_type_state,
            output_manager_state,
            xdg_activation_state,
            system_bell_state,
            screencopy_state,
            image_copy_state,
            foreign_toplevel_list,
            wlr_foreign_toplevel,
            ext_workspace,
            session_lock_state,
            idle_notify,
            idle_inhibit_state,
            relative_pointer_state,
            pointer_constraints_state,
            security_context_state,
            keyboard_shortcuts_inhibit_state,
            shortcuts_revoked: Vec::new(),
            output_power,
            output_management,
            virtual_keyboards,
            virtual_pointers,
            seat_state,
            data_device_state,
            primary_selection_state,
            ext_data_control_state,
            wlr_data_control_state,
            seat,
            cursor_status: CursorImageStatus::default_named(),
            space: Space::default(),
            popups: PopupManager::default(),
            windows: Vec::new(),
            next_window_id: 0,
            focus: FocusHistory::default(),
            desktops: Desktops::default(),
            groups: Groups::default(),
            snap_hold: None,
            bindings: Bindings::default(),
            swipe: Swipe::default(),
            key_repeat: None,
            suppressed_buttons: HashSet::new(),
            shell_click: None,
            xwayland: None,
            switcher: Switcher::default(),
            overview,
            osd,
            panel: Panel::default(),
            config,
            output_overrides: Overrides::new(),
            reconnects: Reconnects::default(),
            layer_focus: None,
            layer_menu: None,
            screen_lock: ScreenLock::default(),
            idle_inhibitors: Vec::new(),
            fade: Fade::default(),
            bell: Bell::default(),
            night_light: NightLight::default(),
            end_session: EndSession::new(hosted),
            logind,
            screenshots,
            share_picker: None,
        })
    }

    /// Runs after every batch of events. Replies to clients are sent here
    /// rather than only after rendering: the host stops asking the nested
    /// window to redraw while it is hidden, and clients waiting on a reply
    /// would hang.
    pub fn after_dispatch(&mut self) {
        self.space.refresh();
        self.popups.cleanup();
        self.after_layer_menu();
        self.update_idle_inhibit();
        self.end_session_after_dispatch();
        self.carry_out_taskbar_requests();
        self.carry_out_workspace_requests();
        self.refresh_taskbars();
        self.refresh_display_tools();
        self.refresh_workspaces();
        if let Err(err) = self.display_handle.flush_clients() {
            warn!(%err, "failed to flush clients");
        }
    }

    /// Tells clients on `output` that a frame was shown, so they draw the
    /// next one.
    pub fn send_frame_callbacks(&self, output: &Output) {
        let time = self.start_time.elapsed();
        let throttle = Some(Duration::ZERO);
        // Hidden windows wait for the lock to end.
        if self.is_locked() {
            if let Some(surface) = self.lock_surface(output) {
                send_frames_surface_tree(surface.wl_surface(), output, time, throttle, |_, _| {
                    Some(output.clone())
                });
            }
            return;
        }
        for window in self
            .windows
            .iter()
            .filter(|w| &w.output == output && w.on_screen())
        {
            window
                .window
                .send_frame(output, time, throttle, |_, _| Some(output.clone()));
        }
        let mut layers = layer_map_for_output(output);
        for layer in layers.layers() {
            layer.send_frame(output, time, throttle, |_, _| Some(output.clone()));
        }
        layers.cleanup();
    }

    /// Puts a new output into the arrangement. No window moves to it, except
    /// those left without an output when the last one went away and those
    /// that were on this monitor a moment ago.
    pub fn add_output(&mut self, output: &Output, identity: &Identity) {
        self.cancel_screenshot_overlay();
        self.space.map_output(output, (0, 0));
        self.arrange_outputs();
        self.adopt_windows(output);
        self.take_back_windows(output, identity);
    }

    /// Remembers which windows are on `output`, whose monitor was
    /// disconnected and not just turned off. Called before
    /// [`State::remove_output`] moves them.
    pub fn output_unplugged(&mut self, output: &Output, identity: Identity) {
        if self.config.output.reconnect_wait_ms == 0 {
            return;
        }
        let windows = self.windows.iter().filter(|w| &w.output == output);
        let windows: Vec<WindowId> = windows.map(|w| w.id).collect();
        // A monitor that is asleep can disconnect for hours, so the wait
        // begins when the screens are woken.
        let awake = !self.screens_asleep();
        let id = self
            .reconnects
            .remember(output.name(), identity, windows, awake);
        if awake {
            self.start_reconnect_wait(id);
        }
    }

    pub fn start_reconnect_wait(&mut self, id: DepartedId) {
        let wait = Duration::from_millis(self.config.output.reconnect_wait_ms);
        let timer = Timer::from_duration(wait);
        let inserted = self.loop_handle.insert_source(timer, move |_, _, state| {
            state.reconnects.expire(id);
            TimeoutAction::Drop
        });
        if let Err(err) = inserted {
            warn!(%err, "failed to time the wait for the monitor to return");
            self.reconnects.expire(id);
        }
    }

    /// Moves the windows back to `output` that were on its monitor when it
    /// was disconnected. Dialogs go where the window they belong to goes.
    fn take_back_windows(&mut self, output: &Output, identity: &Identity) {
        let Some(remembered) = self.reconnects.claim(&output.name(), identity) else {
            return;
        };
        let returning: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|w| &w.output != output)
            .map(|w| w.id)
            .filter(|&id| {
                let ancestors = self.ancestors_of(id);
                remembered.contains(ancestors.last().unwrap_or(&id))
            })
            .collect();
        info!(
            output = output.name(),
            windows = returning.len(),
            "monitor returned"
        );
        self.move_windows(&returning, output);
        self.refresh_pointer_focus();
    }

    /// Takes `output` out of the arrangement and moves its windows to the
    /// first one left. Without any they wait for the next output.
    pub fn remove_output(&mut self, output: &Output) {
        self.cancel_screenshot_overlay();
        self.output_power_removed(output);
        self.space.unmap_output(output);
        // Launchers and the like hold the keyboard until they are closed.
        for layer in layer_map_for_output(output).layers() {
            layer.layer_surface().send_close();
        }
        self.arrange_outputs();
        if let Some(first) = self.first_output() {
            self.adopt_windows(&first);
        }
        if self.overview.output.as_ref() == Some(output) {
            self.close_overview();
        }
        if self.switcher.output.as_ref() == Some(output) {
            self.cancel_switch();
        }
        self.end_session.forget_drawn();
        self.lock_output_removed(output);
    }

    /// Moves every output to its place, which may have changed because one
    /// was added, removed or rescaled or the config changed, and brings the
    /// pointer back if it is no longer on one.
    pub fn arrange_outputs(&mut self) {
        let (outputs, infos): (Vec<Output>, Vec<OutputInfo>) = self
            .space
            .outputs()
            .filter_map(|output| {
                let size = self.space.output_geometry(output)?.size;
                let info = OutputInfo {
                    name: output.name(),
                    size: (size.w, size.h),
                };
                Some((output.clone(), info))
            })
            .unzip();
        let pointer = self.seat.get_pointer().map(|p| p.current_location());
        // In the order they were added, since a new output still lies over
        // the one at the origin.
        let under_pointer = pointer.and_then(|pos| {
            let mut areas = outputs.iter().map(|o| (o, self.space.output_geometry(o)));
            let (output, area) =
                areas.find(|(_, area)| area.is_some_and(|area| area.to_f64().contains(pos)))?;
            Some((output, area?.loc))
        });

        let positions = outputs::arrange(&infos, &self.output_positions());
        let mut moved = Vec::new();
        for (output, position) in outputs.iter().zip(positions) {
            if self.space.output_geometry(output).map(|geo| geo.loc) == Some(position.into()) {
                continue;
            }
            info!(output = output.name(), ?position, "output placed");
            self.space.map_output(output, position);
            output.change_current_state(None, None, None, Some(position.into()));
            moved.push(output);
        }
        if !moved.is_empty() {
            self.cancel_screenshot_overlay();
        }
        for output in moved {
            self.relayout_output(output);
            self.centre_floating(output);
        }
        self.keep_panel_on_first_output();

        let Some(pointer) = pointer else {
            return;
        };
        // The pointer stays where it is on its output.
        let carried = under_pointer
            .and_then(|(output, old)| Some(self.space.output_geometry(output)?.loc - old))
            .map_or(pointer, |shift| pointer + shift.to_f64());
        let pos = self.clamp_to_screen(carried);
        if pos != pointer
            && let Some(handle) = self.seat.get_pointer()
        {
            handle.set_location(pos);
            self.refresh_pointer_focus();
        }
    }

    /// Moves windows whose output went away onto `output` and lays them out
    /// there.
    fn adopt_windows(&mut self, output: &Output) {
        let known: Vec<Output> = self.space.outputs().cloned().collect();
        let orphans = self.windows.iter().filter(|w| !known.contains(&w.output));
        let orphans: Vec<WindowId> = orphans.map(|w| w.id).collect();
        self.move_windows(&orphans, output);
    }

    /// Moves windows to `output` with the layouts they have, keeping the
    /// stacking order and the focus.
    fn move_windows(&mut self, ids: &[WindowId], output: &Output) {
        if ids.is_empty() {
            return;
        }
        for window in self.windows.iter_mut().filter(|w| ids.contains(&w.id)) {
            window.output = output.clone();
            window.follow_output_scale();
        }
        for &id in ids {
            self.apply_layout(id);
        }
        self.centre_floating(output);
    }

    /// Moves window `id`, on the current desktop, to the output on the right
    /// or left of its own, if there is one, with the same layout there. Its
    /// dialogs and its group go along.
    pub fn move_to_output(&mut self, id: WindowId, right: bool) {
        let Some(from) = self.window(id).map(|w| w.output.clone()) else {
            return;
        };
        let Some(from) = self.output_rect(&from) else {
            return;
        };
        let (outputs, areas): (Vec<Output>, Vec<Rect>) = self
            .space
            .outputs()
            .filter_map(|output| Some((output.clone(), self.output_rect(output)?)))
            .unzip();
        let Some(index) = outputs::beside(from, &areas, right) else {
            return;
        };
        let to = &outputs[index];
        let moving = self.moving_with(id);
        self.close_menus_of(&moving);
        for window in self.windows.iter_mut().filter(|w| moving.contains(&w.id)) {
            window.output = to.clone();
            window.follow_output_scale();
        }
        for &window in &moving {
            self.apply_layout(window);
        }
        // In front of the windows there, and floating ones centred.
        for window in self.stacking_order_of(&moving) {
            self.place_window(window);
        }
        info!(window = id.0, output = to.name(), "window moved to output");
        self.sync_focus();
        self.refresh_pointer_focus();
    }

    fn output_rect(&self, output: &Output) -> Option<Rect> {
        let geo = self.space.output_geometry(output)?;
        Some(Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h))
    }

    pub fn next_window_id(&mut self) -> WindowId {
        self.next_window_id += 1;
        WindowId(self.next_window_id)
    }

    pub fn window(&self, id: WindowId) -> Option<&ManagedWindow> {
        self.windows.iter().find(|w| w.id == id)
    }

    /// Finds the managed window whose toplevel surface is `surface`.
    pub fn window_for_surface(&self, surface: &WlSurface) -> Option<&ManagedWindow> {
        self.windows
            .iter()
            .find(|w| w.wl_surface() == Some(surface))
    }

    /// The icon the only one of `windows` set for itself; `None` for a
    /// group, which has no icon.
    pub fn own_icon(&self, windows: &[WindowId]) -> Option<WindowIcon> {
        match windows {
            [id] => self.window(*id)?.icon.clone(),
            _ => None,
        }
    }

    /// The output new windows and layer surfaces go to: the one under the
    /// pointer, else the focused window's, else the first.
    pub fn active_output(&self) -> Option<Output> {
        let under_pointer = self
            .seat
            .get_pointer()
            .and_then(|p| self.space.output_under(p.current_location()).next());
        let focused = self
            .focused_window()
            .and_then(|id| self.window(id))
            .map(|window| &window.output);
        under_pointer
            .or_else(|| focused.filter(|focused| self.space.outputs().any(|o| &o == focused)))
            .cloned()
            .or_else(|| self.first_output())
    }

    /// The output an indicator or dialog is shown on: the one it is on
    /// already, or the active one when it opens or that one went away.
    pub fn overlay_output(&self, current: Option<Output>) -> Option<Output> {
        current
            .filter(|current| self.space.outputs().any(|o| o == current))
            .or_else(|| self.active_output())
    }

    /// The leftmost output, the topmost of those.
    pub fn first_output(&self) -> Option<Output> {
        self.space
            .outputs()
            .min_by_key(|output| {
                let location = output.current_location();
                (location.x, location.y)
            })
            .cloned()
    }

    /// The part of `output` available to windows: its full area minus
    /// exclusive zones claimed by layer surfaces such as panels.
    pub fn usable_area(&self, output: &Output) -> Option<Rect> {
        let geo = self.space.output_geometry(output)?;
        let zone = layer_map_for_output(output).non_exclusive_zone();
        Some(Rect::new(
            geo.loc.x + zone.loc.x,
            geo.loc.y + zone.loc.y,
            zone.size.w,
            zone.size.h,
        ))
    }

    /// Changes a window's layout, telling the client its new size and moving
    /// it to its new position.
    pub fn set_layout(&mut self, id: WindowId, layout: Layout) {
        let Some(window) = self.windows.iter_mut().find(|w| w.id == id) else {
            return;
        };
        window.layout = Some(layout);
        window.fullscreen = false;
        info!(window = id.0, ?layout, "layout changed");
        self.apply_layout(id);
    }

    /// Sets whether the window with toplevel `surface` covers its whole
    /// output, as the client asked. A dialog leaving full screen picks its own
    /// size again.
    pub fn set_fullscreen(&mut self, surface: &WlSurface, fullscreen: bool) {
        let Some(window) = self
            .windows
            .iter_mut()
            .find(|w| w.wl_surface() == Some(surface))
        else {
            return;
        };
        window.fullscreen = fullscreen;
        let (id, floating) = (window.id, window.layout.is_none());
        info!(window = id.0, fullscreen, "full screen changed");

        if !fullscreen && floating {
            let window = window.clone();
            if let Some(toplevel) = window.window.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.size = None;
                    state.states.unset(xdg_toplevel::State::Fullscreen);
                });
                if toplevel.is_initial_configure_sent() {
                    toplevel.send_pending_configure();
                }
            }
        } else {
            self.apply_layout(id);
        }
        // A video going full screen on a desktop not shown stays there, and
        // a window not mapped yet gets the focus when it is.
        if fullscreen && self.desktops.is_current(id) {
            self.focus_window(id);
        }
    }

    /// Sends the configure for a window's current layout, or for covering
    /// its output while it is full screen, and, if on screen, moves it in the
    /// space without changing the stacking order.
    pub fn apply_layout(&mut self, id: WindowId) {
        let Some(window) = self.window(id) else {
            return;
        };
        let geometry = if window.fullscreen {
            let Some(geometry) = self.output_rect(&window.output) else {
                return;
            };
            window.configure_fullscreen(geometry);
            geometry
        } else {
            let Some(layout) = window.layout else {
                return;
            };
            let Some(area) = self.usable_area(&window.output) else {
                return;
            };
            let geometry = layout.geometry(area);
            window.configure_for_layout(layout, geometry, area);
            geometry
        };

        if window.on_screen() {
            // Keeping the stacking order, or re-laying out an output, as when
            // a notification closes, would bring the newest window to the
            // front.
            let element = window.window.clone();
            self.move_element(element, (geometry.x, geometry.y).into());
            self.place_dialogs_of(id);
        }
    }

    /// Re-applies every window's layout on `output`, after its size or
    /// exclusive zones changed. Lock surfaces are resized too.
    pub fn relayout_output(&mut self, output: &Output) {
        self.configure_lock_surfaces();
        let ids: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|w| &w.output == output)
            .map(|w| w.id)
            .collect();
        for id in ids {
            self.apply_layout(id);
        }
    }

    /// Centres the floating windows on `output` that have no parent to
    /// follow, after the output changed or the windows moved.
    pub fn centre_floating(&mut self, output: &Output) {
        let floating: Vec<(WindowId, Window)> = self
            .windows
            .iter()
            .filter(|w| &w.output == output && w.on_screen())
            .filter(|w| w.layout.is_none() && !w.fullscreen && self.parent_of(w.id).is_none())
            .map(|w| (w.id, w.window.clone()))
            .collect();
        for (id, element) in floating {
            if let Some(location) = self.resting_location(id) {
                self.move_element(element, location);
                self.place_dialogs_of(id);
            }
        }
    }

    pub fn child_env(&self) -> ChildEnv {
        ChildEnv {
            wayland_display: self.socket_name.clone(),
            x_display: self.xwayland.as_ref().map(|s| s.display.clone()),
        }
    }

    /// Asks window `id` to close. The application may ask to save first, so
    /// the window stays until it actually goes away.
    pub fn close_window(&mut self, id: WindowId) {
        if let Some(toplevel) = self.window(id).and_then(|w| w.window.toplevel()) {
            toplevel.send_close();
        }
    }

    /// Makes the compositor's visible and keyboard focus match
    /// `self.focus.current()`: raises and activates that window and gives it
    /// keyboard focus unless a layer surface holds it or the overview is
    /// open. While every window is minimized, no window gets it.
    pub fn sync_focus(&mut self) {
        let mut current = self.focused_window();
        // A window waiting on a modal dialog passes the focus to the dialog.
        if !self.focus.is_switching()
            && let Some(modal) = current.and_then(|id| self.modal_dialog_of(id))
        {
            self.focus.promote(modal);
            current = Some(modal);
        }
        let current_window = current.and_then(|id| self.window(id)).cloned();

        match &current_window {
            Some(window) if window.on_screen() => {
                // A dialog comes forward with the windows it belongs to.
                for ancestor in self.ancestors_of(window.id).into_iter().rev() {
                    self.raise_group_of(ancestor);
                    self.raise_with_dialogs(ancestor, false);
                }
                self.raise_group_of(window.id);
                self.raise_with_dialogs(window.id, true);
            }
            _ => {
                for element in self.space.elements() {
                    element.set_activated(false);
                }
            }
        }
        for element in self.space.elements() {
            if let Some(toplevel) = element.toplevel()
                && toplevel.is_initial_configure_sent()
            {
                toplevel.send_pending_configure();
            }
        }

        // While locked, only the lock screen gets the keyboard.
        let target = if self.is_locked() {
            self.lock_focus().map(|s| s.wl_surface().clone())
        } else if self.overview.open || self.end_session.is_modal() {
            None
        } else {
            match &self.layer_focus {
                Some(layer) => Some(layer.clone()),
                None => current_window.and_then(|w| w.wl_surface().cloned()),
            }
        };
        let changed = self
            .seat
            .get_keyboard()
            .is_some_and(|k| k.current_focus() != target);
        if changed {
            if self.is_locked() {
                info!("focus changed to lock screen");
            } else if self.layer_focus.is_some() {
                info!("focus changed to layer surface");
            } else {
                info!(window = current.map(|id| id.0), "focus changed");
            }
        }
        self.set_keyboard_focus(target);
    }

    /// Ends any keyboard or pointer grab, such as an open popup menu or a
    /// held mouse button, so input stops flowing to the window that has it.
    pub fn release_grabs(&mut self) {
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.unset_grab(self);
        }
        if let Some(pointer) = self.seat.get_pointer() {
            let time = self.start_time.elapsed().as_millis() as u32;
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
        }
    }

    pub fn set_keyboard_focus(&mut self, surface: Option<WlSurface>) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if keyboard.current_focus() == surface {
            return;
        }
        keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
        // A pointer constraint follows the keyboard: it ends when its window
        // loses the keyboard and can start when one with a constraint gets it.
        self.release_pointer_constraint();
        self.update_pointer_constraint();
    }

    /// Finds the surface under `pos`, in stacking order: overlay and top
    /// layers, then windows, then bottom and background layers. While
    /// locked, only the lock screen is there; while the overview is open,
    /// only the overlay and top layers, such as the panel; while the
    /// screenshot overlay or the share picker is, nothing.
    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.space.output_under(pos).next()?;
        let output_geo = self.space.output_geometry(output)?;
        if self.is_locked() {
            let surface = self.lock_surface(output)?.wl_surface();
            return under_from_surface_tree(surface, pos, output_geo.loc, WindowSurfaceType::ALL)
                .map(|(surface, loc)| (surface, loc.to_f64()));
        }
        // The dialog's dimming covers everything, the panel too; the panel
        // listing windows still open covers only itself.
        if self.end_session.is_modal() || self.end_session.covers(pos) {
            return None;
        }
        if self.screenshot_overlay_open() || self.share_picker_open() {
            return None;
        }
        let layers = layer_map_for_output(output);
        let pos_in_output = pos - output_geo.loc.to_f64();

        let layer_hit = |layer_kind: Layer| {
            let layer = layers.layer_under(layer_kind, pos_in_output)?;
            let layer_loc = layers.layer_geometry(layer)?.loc + output_geo.loc;
            layer
                .surface_under(pos - layer_loc.to_f64(), WindowSurfaceType::ALL)
                .map(|(surface, loc)| (surface, (loc + layer_loc).to_f64()))
        };

        layer_hit(Layer::Overlay)
            .or_else(|| layer_hit(Layer::Top))
            .or_else(|| {
                if self.overview.open {
                    return None;
                }
                self.space
                    .element_under(pos)
                    .and_then(|(window, location)| {
                        window
                            .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                            .map(|(surface, loc)| (surface, (loc + location).to_f64()))
                    })
            })
            .or_else(|| layer_hit(Layer::Bottom).filter(|_| !self.overview.open))
            .or_else(|| layer_hit(Layer::Background).filter(|_| !self.overview.open))
    }

    /// Sends the pointer's current position again, so that the surface
    /// under it gets pointer focus after what is shown changed, such as
    /// when the screen locks.
    pub fn refresh_pointer_focus(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let pos = pointer.current_location();
        // A held pointer stays on its surface, whatever now covers it.
        let under = match self.held_pointer() {
            Some(held) => Some(held.focus()),
            None => self.surface_under(pos),
        };
        let time = self.start_time.elapsed().as_millis() as u32;
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: pos,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
        // A window that wants the pointer may now be under it.
        self.update_pointer_constraint();
    }

    /// Whether the backend shows a picture at all: not while another VT has
    /// the screen, or while every monitor is off or missing.
    pub fn is_showing(&self) -> bool {
        let has_screen = match &self.backend {
            Backend::Winit(_) | Backend::Headless(_) => true,
            Backend::Udev(udev) => udev.is_active(),
        };
        has_screen && self.space.outputs().any(|o| self.shows_picture(o))
    }

    /// Whether `output` may still show a picture: it is on, or its monitor has
    /// yet to turn off.
    pub fn shows_picture(&self, output: &Output) -> bool {
        let powered_off = self.is_powered_off(output);
        match &self.backend {
            Backend::Udev(udev) => udev.shows_picture(output, powered_off),
            _ => !powered_off,
        }
    }

    /// Finds the layer surface with `surface` as its main surface.
    pub fn layer_for_surface(&self, surface: &WlSurface) -> Option<(Output, LayerSurface)> {
        self.space.outputs().find_map(|output| {
            let map = layer_map_for_output(output);
            map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .map(|layer| (output.clone(), layer.clone()))
        })
    }
}

/// Adds the keyboard with the keymap from [`keymap::resolve`]. A keymap
/// that does not compile, such as a misspelt layout, is logged and replaced
/// by the US layout rather than stopping the compositor.
fn add_keyboard(seat: &mut Seat<State>, config: &KeyboardConfig) -> anyhow::Result<()> {
    let names = keymap::resolve(config);
    let (delay, rate) = (config.repeat_delay, config.repeat_rate);
    match seat.add_keyboard(xkb_config(&names), delay, rate) {
        Ok(_) => info!(?names, "keyboard layout set"),
        Err(err) => {
            warn!(?names, ?err, "invalid keyboard layout; using us");
            let us = XkbConfig {
                layout: "us",
                ..XkbConfig::default()
            };
            seat.add_keyboard(us, delay, rate)
                .context("failed to set up keyboard")?;
        }
    }
    Ok(())
}

pub fn xkb_config(names: &keymap::Names) -> XkbConfig<'_> {
    XkbConfig {
        rules: "",
        model: &names.model,
        layout: &names.layout,
        variant: &names.variant,
        options: (!names.options.is_empty()).then(|| names.options.clone()),
    }
}

fn init_wayland_listener(
    display: Display<State>,
    event_loop: &mut EventLoop<'static, State>,
) -> anyhow::Result<OsString> {
    let socket = ListeningSocketSource::new_auto()
        .context("failed to create Wayland socket (is XDG_RUNTIME_DIR set?)")?;
    let socket_name = socket.socket_name().to_os_string();

    let handle = event_loop.handle();
    handle
        .insert_source(socket, |stream, _, state| {
            if let Err(err) = state
                .display_handle
                .insert_client(stream, Arc::new(ClientState::default()))
            {
                warn!(?err, "failed to add client");
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to add socket to event loop: {err}"))?;

    handle
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, state| {
                // Safety: the display is owned by this event source and is
                // never dropped while the source is alive.
                let result = unsafe { display.get_mut().dispatch_clients(state) };
                if let Err(err) = result {
                    error!(?err, "failed to dispatch clients");
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to add display to event loop: {err}"))?;

    Ok(socket_name)
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// The sandbox the client runs in, for one that connected through a
    /// sandbox's socket (security-context).
    pub security_context: Option<SecurityContext>,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        if let DisconnectReason::ProtocolError(err) = reason {
            warn!(?client_id, ?err, "client disconnected with protocol error");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_names() {
        assert_eq!(BackendKind::from_name("nested"), Some(BackendKind::Nested));
        assert_eq!(
            BackendKind::from_name("hardware"),
            Some(BackendKind::Hardware)
        );
        assert_eq!(
            BackendKind::from_name("headless"),
            Some(BackendKind::Headless)
        );
        assert_eq!(BackendKind::from_name("winit"), None);
    }

    #[test]
    fn only_the_hardware_backend_is_the_users_session() {
        assert!(BackendKind::Nested.hosted());
        assert!(BackendKind::Headless.hosted());
        assert!(!BackendKind::Hardware.hosted());
    }
}
