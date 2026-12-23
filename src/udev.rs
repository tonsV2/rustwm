//! DRM/KMS backend: runs directly on the hardware from a text console.
//!
//! One GPU and every monitor connected to it, each drawn at its own pace.
//! What to do with which monitor is decided in [`crate::screens`], which has
//! tests; only this file talks to the GPU.

use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow};
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode,
            compositor::FrameFlags,
            exporter::gbm::GbmFramebufferExporter,
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            ImportDma, ImportMemWl,
            element::{
                Element, Kind,
                memory::MemoryRenderBufferRenderElement,
                render_elements,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            },
            gles::GlesRenderer,
        },
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu},
    },
    desktop::space::{SpaceRenderElements, space_render_elements},
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    output::{Mode, Output, PhysicalProperties, Scale as OutputScale, Subpixel},
    reexports::{
        calloop::{
            EventLoop, LoopHandle, RegistrationToken,
            channel::{self, Sender},
            timer::{TimeoutAction, Timer},
        },
        drm::control::{
            AtomicCommitFlags, Device as ControlDevice, ModeTypeFlags, ResourceHandles,
            atomic::AtomicModeReq, connector, crtc, property,
        },
        input::{self, Libinput},
        rustix::fs::OFlags,
        wayland_server::{DisplayHandle, backend::GlobalId},
    },
    utils::{DeviceFd, IsAlive, Logical, Point, Scale, Transform},
    wayland::{
        compositor::with_states,
        dmabuf::{DmabufFeedbackBuilder, DmabufState},
    },
};
use tracing::{error, info, warn};

use crate::{
    config::{ClickMethod, InputConfig, OutputConfig, auto_scale},
    cursor::Cursors,
    gamma::{self, CrtcGamma},
    handlers::LOCKED_BACKGROUND,
    screens::{self, Display, FrameLoop, Monitor, Refused},
    state::{Backend, State},
    switcher::SwitcherElement,
};

type GbmOutputManager = DrmOutputManager<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    (),
    DrmDeviceFd,
>;
type GbmOutput =
    DrmOutput<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

/// Formats tried for the screen's framebuffer, best first.
const COLOR_FORMATS: [Fourcc; 2] = [Fourcc::Argb8888, Fourcc::Xrgb8888];
/// A last resort for a VT switch that was accepted but never paused the
/// session: after this the night light tints the screen again. A real
/// switch pauses it within milliseconds, after which the session being
/// inactive keeps the table alone anyway.
const VT_SWITCH_TIMEOUT: Duration = Duration::from_secs(10);
/// How often [`FrameLoop::tick`] looks for a monitor that shows no frames.
const TICK: Duration = Duration::from_millis(250);
pub const BACKGROUND: [f32; 4] = [0.1, 0.1, 0.1, 1.0];

render_elements! {
    pub OutputElements<=GlesRenderer>;
    Space=SpaceRenderElements<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>,
    CursorSurface=WaylandSurfaceRenderElement<GlesRenderer>,
    CursorImage=MemoryRenderBufferRenderElement<GlesRenderer>,
    Switcher=SwitcherElement,
}

pub struct UdevData {
    pub session: LibSeatSession,
    libinput: Libinput,
    /// Kept so input settings can be applied again when the config changes.
    input_devices: Vec<smithay::reexports::input::Device>,
    pub renderer: GlesRenderer,
    drm: GbmOutputManager,
    screens: Vec<Screen>,
    /// Monitors the GPU could not drive next to the others; see
    /// [`screens::changes`].
    refused: Vec<Refused>,
    /// A monitor was plugged in or out while another VT had the session.
    rescan: bool,
    /// Tells the event loop whether a monitor could be forced off.
    forced_off: Sender<(Output, io::Result<()>)>,
    pub cursors: Cursors,
    /// False while another VT has the session; the GPU must not be touched.
    pub active: bool,
    /// When a VT switch was asked for and the gamma table reset for it.
    /// While set, the night light leaves the table alone. Set only for a
    /// switch to another VT, so a pause is sure to follow; cleared when the
    /// switch fails or the session comes back, with [`VT_SWITCH_TIMEOUT`]
    /// as a last resort.
    switching_vt: Option<Instant>,
}

/// A monitor in use.
struct Screen {
    output: Output,
    global: GlobalId,
    connector: connector::Handle,
    drm_output: GbmOutput,
    refresh: Duration,
    frames: FrameLoop,
    /// The night light's tint; `None` when the display controller has no
    /// gamma table.
    gamma: Option<CrtcGamma>,
}

/// Opens the session and GPU and wires their events into the event loop.
///
/// Also returns the event source of the DRM device's events. It holds a
/// reference to the device, so Smithay restores the display state it found
/// only once both the backend and this source are gone; `main` removes it
/// on exit for that.
pub fn init_backend(
    event_loop: &mut EventLoop<'static, State>,
    dh: &DisplayHandle,
) -> anyhow::Result<(UdevData, DmabufState, RegistrationToken)> {
    let (session, session_notifier) = LibSeatSession::new().context(
        "failed to start a session; run rustwm from a text console (Ctrl+Alt+F3), \
         not from inside a desktop, and make sure logind or seatd is running",
    )?;
    let seat = session.seat();

    let gpu_path = find_gpu(&seat)?;
    info!(gpu = %gpu_path.display(), "using GPU");
    let node = DrmNode::from_path(&gpu_path).context("GPU is not a DRM device")?;

    let fd = session
        .clone()
        .open(
            &gpu_path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )
        .with_context(|| {
            format!(
                "failed to open {} (permission problem?)",
                gpu_path.display()
            )
        })?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    // Before Smithay takes its snapshot of the display state, so its restore
    // on exit stays valid; see `gamma::clear_color_tables`.
    gamma::clear_color_tables(&fd);

    let (drm, drm_notifier) =
        DrmDevice::new(fd.clone(), true).context("failed to initialise DRM device")?;
    let gbm = GbmDevice::new(fd.clone()).context("failed to initialise GBM")?;

    // Safety: the GBM device outlives the display, which holds a clone of it.
    let egl_display =
        unsafe { EGLDisplay::new(gbm.clone()) }.context("failed to initialise EGL")?;
    let render_node = EGLDevice::device_for_display(&egl_display)
        .ok()
        .and_then(|device| device.try_get_render_node().ok().flatten())
        .unwrap_or(node);
    let context = EGLContext::new(&egl_display).context("failed to create EGL context")?;
    // Safety: the context is current only on this thread.
    let renderer =
        unsafe { GlesRenderer::new(context) }.context("failed to initialise OpenGL renderer")?;

    let render_formats = renderer.egl_context().dmabuf_render_formats().clone();
    let drm = DrmOutputManager::new(
        drm,
        GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        ),
        GbmFramebufferExporter::new(gbm.clone(), Some(render_node)),
        Some(gbm),
        COLOR_FORMATS,
        render_formats,
    );

    let mut dmabuf_state = DmabufState::new();
    let formats = renderer.dmabuf_formats();
    match DmabufFeedbackBuilder::new(render_node.dev_id(), formats.clone()).build() {
        Ok(feedback) => {
            dmabuf_state.create_global_with_default_feedback::<State>(dh, &feedback);
        }
        Err(err) => {
            warn!(
                ?err,
                "no dmabuf feedback; GPU clients may fall back to software"
            );
            dmabuf_state.create_global::<State>(dh, formats);
        }
    }

    let mut libinput = Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput
        .udev_assign_seat(&seat)
        .map_err(|()| anyhow!("failed to assign libinput to seat {seat}"))?;

    let handle = event_loop.handle();
    let (forced_off, receiver) = channel::channel();
    handle
        .insert_source(receiver, |event, _, state| {
            if let channel::Event::Msg((output, result)) = event {
                on_forced_off(state, &output, result);
            }
        })
        .map_err(|e| anyhow!("failed to add event source: {}", e.error))?;
    let drm_events = insert_sources(
        &handle,
        drm_notifier,
        session_notifier,
        LibinputInputBackend::new(libinput.clone()),
        UdevBackend::new(&seat).context("failed to watch udev for monitor changes")?,
        node,
    )?;

    Ok((
        UdevData {
            session,
            libinput,
            input_devices: Vec::new(),
            renderer,
            drm,
            screens: Vec::new(),
            refused: Vec::new(),
            rescan: false,
            forced_off,
            cursors: Cursors::load(1),
            active: true,
            switching_vt: None,
        },
        dmabuf_state,
        drm_events,
    ))
}

fn find_gpu(seat: &str) -> anyhow::Result<PathBuf> {
    if let Some(path) = primary_gpu(seat).context("failed to query udev for GPUs")? {
        return Ok(path);
    }
    all_gpus(seat)
        .context("failed to query udev for GPUs")?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no GPU found (is DRM available?)"))
}

fn insert_sources(
    handle: &LoopHandle<'static, State>,
    drm_notifier: smithay::backend::drm::DrmDeviceNotifier,
    session_notifier: smithay::backend::session::libseat::LibSeatSessionNotifier,
    libinput: LibinputInputBackend,
    udev: UdevBackend,
    node: DrmNode,
) -> anyhow::Result<RegistrationToken> {
    let insert_error = |err| anyhow!("failed to add event source: {err}");

    let drm_events = handle
        .insert_source(drm_notifier, |event, _, state| match event {
            DrmEvent::VBlank(crtc) => on_vblank(state, crtc),
            DrmEvent::Error(err) => error!(?err, "DRM error"),
        })
        .map_err(|e| insert_error(e.error))?;

    handle
        .insert_source(libinput, |mut event, _, state| {
            if let Backend::Udev(udev) = &mut state.backend {
                match &mut event {
                    InputEvent::DeviceAdded { device } => {
                        configure_device(device, &state.config.input);
                        udev.input_devices.push(device.clone());
                    }
                    InputEvent::DeviceRemoved { device } => {
                        udev.input_devices.retain(|d| d != device);
                    }
                    _ => {}
                }
            }
            state.process_input_event(event);
        })
        .map_err(|e| insert_error(e.error))?;

    handle
        .insert_source(session_notifier, |event, _, state| {
            let Backend::Udev(udev) = &mut state.backend else {
                return;
            };
            match event {
                SessionEvent::PauseSession => {
                    info!("session paused (switched away)");
                    // Best effort: the session is usually handed over by
                    // now, so this mostly fails. A switch with Ctrl+Alt+Fn
                    // resets the table before it starts (see `change_vt`).
                    udev.reset_gamma();
                    udev.active = false;
                    udev.libinput.suspend();
                    udev.drm.pause();
                    // The held key's release will not arrive.
                    state.stop_key_repeat();
                    // Whoever is at the screen now cannot see the dialog.
                    state.end_session_interrupted(crate::end_session::Interruption::Paused);
                    state.cancel_screenshot_overlay();
                    // Nothing of the session is on screen any more.
                    state.confirm_lock();
                }
                SessionEvent::ActivateSession => {
                    info!("session resumed");
                    udev.active = true;
                    udev.switching_vt = None;
                    if udev.libinput.resume().is_err() {
                        error!("failed to resume input");
                    }
                    if let Err(err) = udev.drm.activate(false) {
                        error!(%err, "failed to resume display");
                    }
                    // Whoever had the display meanwhile may have set its own
                    // gamma table.
                    for screen in &mut udev.screens {
                        if let Some(gamma) = &mut screen.gamma {
                            gamma.forget();
                        }
                        screen.frames.reset();
                    }
                    if std::mem::take(&mut udev.rescan) {
                        scan_connectors(state);
                    }
                    // Resuming lit the monitors again; the user switched back
                    // and wants to see them.
                    state.power_on_outputs();
                    for output in outputs(state) {
                        render(state, &output);
                    }
                    // Shows neutral at once, over whatever table the other
                    // VT left, then fades the tint back in.
                    state.night_light_untinted();
                }
            }
        })
        .map_err(|e| insert_error(e.error))?;

    handle
        .insert_source(udev, move |event, _, state| {
            // Only connector changes on our GPU matter; other GPUs are ignored.
            if let UdevEvent::Changed { device_id } = event
                && device_id == node.dev_id()
            {
                scan_connectors(state);
            }
        })
        .map_err(|e| insert_error(e.error))?;

    handle
        .insert_source(Timer::from_duration(TICK), |_, _, state| {
            check_for_stuck_screens(state);
            TimeoutAction::ToDuration(TICK)
        })
        .map_err(|e| insert_error(e.error))?;

    Ok(drm_events)
}

/// Starts driving monitors that were plugged in and stops driving those that
/// were unplugged. The others are left alone.
pub fn scan_connectors(state: &mut State) {
    let Backend::Udev(udev) = &mut state.backend else {
        return;
    };
    // The GPU belongs to another VT; a monitor could be neither lit nor
    // turned off.
    if !udev.active {
        udev.rescan = true;
        return;
    }
    let device = udev.drm.device();
    let resources = match device.resource_handles() {
        Ok(resources) => resources,
        Err(err) => {
            error!(%err, "failed to read display resources");
            return;
        }
    };
    let connected: Vec<connector::Info> = resources
        .connectors()
        .iter()
        .filter_map(|&handle| device.get_connector(handle, true).ok())
        .filter(|info| info.state() == connector::State::Connected)
        .collect();
    if connected.is_empty() {
        warn!("no monitor connected");
    }

    let handles: Vec<connector::Handle> = connected.iter().map(|info| info.handle()).collect();
    let driven: Vec<connector::Handle> = udev.screens.iter().map(|s| s.connector).collect();
    let changes = screens::changes(&handles, &driven, &mut udev.refused);
    let new: Vec<Monitor> = connected
        .iter()
        .filter(|info| changes.new.contains(&info.handle()))
        .map(|info| describe(device, info, &resources))
        .collect();

    for connector in changes.gone {
        remove_screen(state, connector);
    }
    let refused = screens::bring_up(
        &mut Gpu {
            state,
            connected: &connected,
        },
        &new,
    );
    if let Backend::Udev(udev) = &mut state.backend {
        udev.refused.extend(refused);
    }
}

fn describe(device: &DrmDevice, info: &connector::Info, resources: &ResourceHandles) -> Monitor {
    let crtcs = info
        .encoders()
        .iter()
        .filter_map(|&encoder| device.get_encoder(encoder).ok())
        .flat_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()))
        .collect();
    Monitor {
        connector: info.handle(),
        name: output_name(info),
        crtcs,
    }
}

fn output_name(info: &connector::Info) -> String {
    format!("{}-{}", info.interface().as_str(), info.interface_id())
}

struct Gpu<'a> {
    state: &'a mut State,
    connected: &'a [connector::Info],
}

impl Display for Gpu<'_> {
    /// Asks Smithay rather than looking at the screens: it also keeps the
    /// controller of a monitor whose very first frame failed.
    fn busy_crtcs(&mut self) -> Vec<crtc::Handle> {
        let Backend::Udev(udev) = &mut self.state.backend else {
            return Vec::new();
        };
        udev.drm
            .with_compositors(|compositors| compositors.keys().copied().collect())
    }

    fn light_up(&mut self, connector: connector::Handle, crtc: crtc::Handle) -> bool {
        self.connected
            .iter()
            .find(|info| info.handle() == connector)
            .is_some_and(|info| add_screen(self.state, info, crtc))
    }
}

/// False when the GPU refuses the monitor.
fn add_screen(state: &mut State, info: &connector::Info, crtc: crtc::Handle) -> bool {
    let Some(&drm_mode) = info
        .modes()
        .iter()
        .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
        .or_else(|| info.modes().first())
    else {
        // Not refused, so it is tried again once it does report some.
        warn!(output = output_name(info), "monitor reports no modes");
        return true;
    };
    let mode = Mode::from(drm_mode);
    let name = output_name(info);
    let (phys_w, phys_h) = info.size().unwrap_or((0, 0));
    let scale = output_scale(&state.config.output, &name, mode, phys_w);

    let output = Output::new(
        name.clone(),
        PhysicalProperties {
            size: (phys_w as i32, phys_h as i32).into(),
            subpixel: Subpixel::Unknown,
            make: "Unknown".into(),
            model: "Unknown".into(),
        },
    );
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        Some(OutputScale::Fractional(scale)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);

    // To make room for another monitor, Smithay may draw the others again
    // with less bandwidth. Without their contents it would draw them black.
    let mut others = DrmOutputRenderElements::default();
    for (output, crtc) in lit_screens(state) {
        let frame = draw(state, &output);
        others.add_output(&crtc, frame.background.into(), frame.elements);
    }
    let Backend::Udev(udev) = &mut state.backend else {
        return false;
    };
    let result = udev.drm.initialize_output::<_, OutputElements>(
        crtc,
        drm_mode,
        &[info.handle()],
        &output,
        None,
        &mut udev.renderer,
        &others,
    );
    turn_off_again(state);
    let drm_output = match result {
        Ok(drm_output) => drm_output,
        Err(err) => {
            error!(%err, output = name, "failed to set up monitor");
            return false;
        }
    };

    info!(
        output = name,
        width = mode.size.w,
        height = mode.size.h,
        refresh_mhz = mode.refresh,
        scale,
        "output added"
    );
    let global = output.create_global::<State>(&state.display_handle);
    let Backend::Udev(udev) = &mut state.backend else {
        return false;
    };
    let gamma = CrtcGamma::new(udev.drm.device(), crtc);
    let first = udev.screens.is_empty();
    udev.screens.push(Screen {
        output: output.clone(),
        global,
        connector: info.handle(),
        drm_output,
        refresh: Duration::from_secs_f64(1000.0 / mode.refresh.max(1) as f64),
        frames: FrameLoop::default(),
        gamma,
    });
    udev.load_cursors();

    state.add_output(&output);
    if first && let Some(pointer) = state.seat.get_pointer() {
        let center = (
            mode.size.w as f64 / scale / 2.0,
            mode.size.h as f64 / scale / 2.0,
        );
        pointer.set_location(center.into());
    }
    render(state, &output);
    // After the first frame, which enabled the display controller.
    apply_gamma(state);
    true
}

/// The monitors that are not turned off, and their display controllers.
fn lit_screens(state: &State) -> Vec<(Output, crtc::Handle)> {
    let Backend::Udev(udev) = &state.backend else {
        return Vec::new();
    };
    udev.screens
        .iter()
        .filter(|screen| !state.is_powered_off(&screen.output))
        .map(|screen| (screen.output.clone(), screen.drm_output.crtc()))
        .collect()
}

/// Smithay's redraw for a new monitor also lights the ones that are off.
fn turn_off_again(state: &mut State) {
    for output in outputs(state) {
        if state.is_powered_off(&output) {
            set_power(state, &output, false);
        }
    }
}

fn outputs(state: &State) -> Vec<Output> {
    match &state.backend {
        Backend::Udev(udev) => udev.screens.iter().map(|s| s.output.clone()).collect(),
        _ => Vec::new(),
    }
}

fn output_scale(config: &OutputConfig, name: &str, mode: Mode, width_mm: u32) -> f64 {
    config
        .scale_of(name)
        .unwrap_or_else(|| auto_scale(mode.size.w, width_mm))
        .clamp(1.0, 4.0)
}

/// Applies the input settings to every connected device.
pub fn reconfigure_input(state: &mut State) {
    if let Backend::Udev(udev) = &mut state.backend {
        for device in &mut udev.input_devices {
            configure_device(device, &state.config.input);
        }
    }
}

/// Gives each monitor its configured scale, if that changed.
pub fn rescale_output(state: &mut State) {
    for output in outputs(state) {
        let Some(mode) = output.current_mode() else {
            continue;
        };
        let width_mm = output.physical_properties().size.w.max(0) as u32;
        let scale = output_scale(&state.config.output, &output.name(), mode, width_mm);
        if scale == output.current_scale().fractional_scale() {
            continue;
        }
        info!(output = output.name(), scale, "output scale changed");
        output.change_current_state(None, None, Some(OutputScale::Fractional(scale)), None);
        if let Backend::Udev(udev) = &mut state.backend {
            udev.load_cursors();
        }
        state.output_rescaled(&output);
    }
}

fn remove_screen(state: &mut State, connector: connector::Handle) {
    let Backend::Udev(udev) = &mut state.backend else {
        return;
    };
    let Some(index) = udev.screens.iter().position(|s| s.connector == connector) else {
        return;
    };
    let screen = udev.screens.remove(index);
    udev.load_cursors();
    info!(output = screen.output.name(), "output removed");
    state.remove_output(&screen.output);
    state.display_handle.disable_global::<State>(screen.global);
}

fn on_vblank(state: &mut State, crtc: crtc::Handle) {
    let Backend::Udev(udev) = &mut state.backend else {
        return;
    };
    let mut screens = udev.screens.iter_mut();
    let Some(screen) = screens.find(|s| s.drm_output.crtc() == crtc) else {
        return;
    };
    let output = screen.output.clone();
    if let Err(err) = screen.drm_output.frame_submitted() {
        warn!(?err, "frame was not presented");
    }
    let landed = screen.frames.landed();
    if landed.off_due {
        screen.turn_off();
        // A lock may have waited for it.
        state.confirm_lock();
    }
    let Backend::Udev(udev) = &mut state.backend else {
        return;
    };
    if landed.gamma_due {
        let kelvin = state.night_light.kelvin();
        udev.tint(kelvin, |screen| screen.output == output);
    }
    if landed.locked {
        state.lock_frame_shown(&output);
    }
    render(state, &output);
}

/// Gives up on page flips that never complete, so that such a monitor holds
/// up nothing else, and tries to draw on it again, or turns it off if it has
/// to be off.
fn check_for_stuck_screens(state: &mut State) {
    let locking = state.is_locking();
    for output in outputs(state) {
        if !state.shows_picture(&output) {
            continue;
        }
        let Backend::Udev(udev) = &mut state.backend else {
            return;
        };
        if !udev.active {
            return;
        }
        let Some(screen) = udev.screen(&output) else {
            continue;
        };
        let was_stuck = screen.frames.is_stuck();
        if !screen.frames.tick() {
            continue;
        }
        if !was_stuck {
            warn!(output = output.name(), "monitor shows no frames");
        }
        let _ = screen.drm_output.frame_submitted();
        // The next frame must not count as unchanged.
        screen.drm_output.reset_buffers();
        if screen.frames.force_off(locking) {
            udev.force_off(output);
        } else {
            render(state, &output);
        }
    }
}

fn on_forced_off(state: &mut State, output: &Output, result: io::Result<()>) {
    let Backend::Udev(udev) = &mut state.backend else {
        return;
    };
    let Some(screen) = udev.screen(output) else {
        return;
    };
    screen.frames.forced_off(result.is_ok());
    if let Err(err) = result {
        warn!(%err, output = output.name(), "failed to turn a stuck monitor off");
        render(state, output);
        return;
    }
    info!(output = output.name(), "stuck monitor turned off");
    if state.is_powered_off(output) {
        // Smithay does not know yet.
        set_power(state, output, false);
        state.confirm_lock();
    } else {
        // Input turns it on again, as after `wlopm --off`.
        state.set_output_power(output, false);
    }
}

/// Turns a display controller off. This waits, up to ten seconds, for a page
/// flip that never completes. Only `ACTIVE` changes, so the kernel locks no
/// other controller meanwhile and the other monitors go on.
fn turn_off_crtc(fd: &DrmDeviceFd, crtc: crtc::Handle) -> io::Result<()> {
    let properties = fd.get_properties(crtc)?;
    let (handles, _) = properties.as_props_and_values();
    for &handle in handles {
        if fd.get_property(handle)?.name().to_bytes() == b"ACTIVE" {
            let mut request = AtomicModeReq::new();
            request.add_property(crtc, handle, property::Value::Boolean(false));
            return fd.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, request);
        }
    }
    Err(io::Error::other("not an atomic driver"))
}

/// What a monitor shows.
struct Frame {
    /// Front to back.
    elements: Vec<OutputElements>,
    background: [f32; 4],
    flags: FrameFlags,
}

fn draw(state: &mut State, output: &Output) -> Frame {
    let hidden = state.lock_hides_windows();
    let switcher = if hidden {
        Vec::new()
    } else {
        state.overlay_elements(output)
    };
    let fade = state.fade.element(output);
    let lock_surface = state.lock_surface(output).map(|s| s.wl_surface().clone());
    let origin = state.space.output_geometry(output).unwrap_or_default().loc;
    let pointer_location = state
        .seat
        .get_pointer()
        .map(|p| p.current_location())
        .unwrap_or_default()
        - origin.to_f64();
    let State {
        backend,
        space,
        cursor_status,
        ..
    } = state;
    let mut elements: Vec<OutputElements> = Vec::new();
    let Backend::Udev(udev) = backend else {
        return Frame {
            elements,
            background: LOCKED_BACKGROUND,
            flags: FrameFlags::empty(),
        };
    };

    // Elements are ordered front to back. The fade to black comes first,
    // in front of the cursor too, then the cursor.
    let fading = fade.is_some();
    elements.extend(
        fade.map(SwitcherElement::Solid)
            .map(OutputElements::Switcher),
    );
    let scale = Scale::from(output.current_scale().fractional_scale());
    elements.extend(cursor_elements(
        &mut udev.renderer,
        &mut udev.cursors,
        cursor_status,
        pointer_location,
        scale,
    ));

    // While locked, the lock screen replaces windows, layer surfaces and
    // overlays. It has the same element type as a cursor surface.
    if hidden {
        if let Some(surface) = &lock_surface {
            elements.extend(render_elements_from_surface_tree(
                &mut udev.renderer,
                surface,
                (0, 0),
                scale,
                1.0,
                Kind::Unspecified,
            ));
        }
    } else {
        elements.extend(switcher.into_iter().map(OutputElements::Switcher));

        match space_render_elements(&mut udev.renderer, [&*space], output, 1.0) {
            Ok(space_elements) => elements.extend(space_elements.into_iter().map(Into::into)),
            Err(err) => warn!(?err, "failed to collect window elements"),
        }
    }

    let background = if hidden {
        LOCKED_BACKGROUND
    } else {
        BACKGROUND
    };
    // While fading, the cursor must not go on a plane of its own, which
    // would leave it lit in front of the fade. Nor may a client cursor made
    // translucent with the alpha modifier: Smithay copies its pixels to the
    // cursor plane as they are, dropping the alpha.
    let translucent_cursor = elements
        .iter()
        .any(|element| element.kind() == Kind::Cursor && element.alpha() < 1.0);
    let flags = if fading || translucent_cursor {
        FrameFlags::empty()
    } else {
        FrameFlags::DEFAULT
    };
    Frame {
        elements,
        background,
        flags,
    }
}

/// Draws a frame on `output` if anything changed, then sends frame callbacks.
/// Does nothing while the last one is not on screen yet.
///
/// When nothing changed no page flip happens, so no vblank will arrive to
/// trigger the next frame; a timer at the refresh interval takes its place.
fn render(state: &mut State, output: &Output) {
    let Backend::Udev(udev) = &mut state.backend else {
        return;
    };
    let ready = udev.active && udev.screen(output).is_some_and(|s| s.frames.is_ready());
    // A monitor that is off stays dark until something turns it on.
    if !ready || state.is_powered_off(output) {
        return;
    }
    let hidden = state.lock_hides_windows();
    let frame = draw(state, output);
    let Backend::Udev(UdevData {
        screens, renderer, ..
    }) = &mut state.backend
    else {
        return;
    };
    let Some(screen) = screens.iter_mut().find(|s| &s.output == output) else {
        return;
    };
    let stuck = screen.frames.is_stuck();
    let (queued, unchanged) = match screen.drm_output.render_frame(
        renderer,
        &frame.elements,
        frame.background,
        frame.flags,
    ) {
        Ok(result) if !result.is_empty => match screen.drm_output.queue_frame(()) {
            Ok(()) => (true, false),
            Err(err) => {
                if !stuck {
                    warn!(?err, "failed to queue frame");
                }
                (false, false)
            }
        },
        Ok(_) => (false, true),
        Err(err) => {
            if !stuck {
                warn!(?err, "failed to render frame");
            }
            (false, false)
        }
    };

    if queued {
        screen.frames.queued(hidden);
    } else {
        let timer = screen.frames.wait(unchanged);
        let delay = screen.refresh;
        let output = output.clone();
        let _ = state
            .loop_handle
            .insert_source(Timer::from_duration(delay), move |_, _, state| {
                if let Backend::Udev(udev) = &mut state.backend
                    && let Some(screen) = udev.screen(&output)
                    && screen.frames.timer_fired(timer)
                {
                    render(state, &output);
                }
                TimeoutAction::Drop
            });
    }

    // Nothing changed since a frame that was already drawn locked.
    if hidden && unchanged {
        state.lock_frame_shown(output);
    }
    crate::capture::render_queued(state, output);
    state.send_frame_callbacks(output);
}

/// The pointer at `pointer_location`, for the screen and for screen
/// captures. A cursor surface whose client went away falls back to the
/// default arrow.
pub fn cursor_elements(
    renderer: &mut GlesRenderer,
    cursors: &mut Cursors,
    cursor_status: &mut CursorImageStatus,
    pointer_location: Point<f64, Logical>,
    scale: Scale<f64>,
) -> Vec<OutputElements> {
    if let CursorImageStatus::Surface(surface) = cursor_status
        && !surface.alive()
    {
        *cursor_status = CursorImageStatus::default_named();
    }
    let mut elements = Vec::new();
    match cursor_status {
        CursorImageStatus::Hidden => {}
        CursorImageStatus::Surface(surface) => {
            let hotspot = with_states(surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .and_then(|data| data.lock().ok().map(|attrs| attrs.hotspot))
                    .unwrap_or_default()
            });
            let location = (pointer_location - hotspot.to_f64())
                .to_physical(scale)
                .to_i32_round();
            elements.extend(render_elements_from_surface_tree(
                renderer,
                surface,
                location,
                scale,
                1.0,
                Kind::Cursor,
            ));
        }
        CursorImageStatus::Named(icon) => {
            let cursor = cursors.get(*icon);
            let location = (pointer_location - cursor.hotspot.to_f64()).to_physical(scale);
            match MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                location,
                &cursor.buffer,
                None,
                None,
                None,
                Kind::Cursor,
            ) {
                Ok(element) => elements.push(element.into()),
                Err(err) => warn!(?err, "failed to draw cursor"),
            }
        }
    }
    elements
}

/// Turns a monitor off by disabling its display controller, or back on
/// by drawing a frame, which enables it again.
pub fn set_power(state: &mut State, output: &Output, on: bool) {
    let Backend::Udev(udev) = &mut state.backend else {
        return;
    };
    let active = udev.active;
    let Some(screen) = udev.screen(output) else {
        return;
    };
    if on {
        if screen.frames.power_on() {
            // Redraw everything rather than only what changed while off.
            screen.drm_output.reset_buffers();
            render(state, output);
        }
        // In case a write failed while the controller was off.
        apply_gamma(state);
    } else if active && !screen.frames.hold_off() {
        screen.turn_off();
    }
}

/// Switches to virtual terminal `vt` (Ctrl+Alt+Fn).
///
/// The night light is told when its wait for the switch ends without a
/// pause, so the tint comes back at once rather than at its next tick: at
/// once when the switch failed, as on a seat without VTs, and after
/// [`VT_SWITCH_TIMEOUT`] otherwise. A switch that paused the session by
/// then leaves it inactive, so the wake-up changes nothing.
pub fn change_vt(state: &mut State, vt: i32) {
    let Backend::Udev(udev) = &mut state.backend else {
        return;
    };
    udev.change_vt(vt);
    if udev.switching_vt.is_none() {
        state.wake_night_light();
        return;
    }
    let timer =
        state
            .loop_handle
            .insert_source(Timer::from_duration(VT_SWITCH_TIMEOUT), |_, _, state| {
                state.wake_night_light();
                TimeoutAction::Drop
            });
    if let Err(err) = timer {
        warn!(%err, "failed to time the VT switch; the tint returns at the next tick");
    }
}

/// Gives every screen the night light's current temperature. Does nothing
/// nested, while another VT has the session, or without a gamma table.
pub fn apply_gamma(state: &mut State) {
    let kelvin = state.night_light.kelvin();
    let Backend::Udev(udev) = &mut state.backend else {
        return;
    };
    udev.tint(kelvin, |_| true);
}

/// Applies the input settings to a newly connected mouse, touchpad or
/// keyboard. Settings a device does not support are skipped.
fn configure_device(device: &mut input::Device, config: &InputConfig) {
    if device.config_tap_finger_count() > 0 {
        let _ = device.config_tap_set_enabled(config.tap_to_click);
    }
    let method = match config.click_method {
        ClickMethod::Fingers => input::ClickMethod::Clickfinger,
        ClickMethod::Areas => input::ClickMethod::ButtonAreas,
    };
    if device.config_click_methods().contains(&method) {
        let _ = device.config_click_set_method(method);
    }
    if device.config_scroll_has_natural_scroll() {
        let _ = device.config_scroll_set_natural_scroll_enabled(config.natural_scroll);
    }
    if device.config_accel_is_available() {
        let _ = device.config_accel_set_speed(config.pointer_speed.clamp(-1.0, 1.0));
    }
}

impl UdevData {
    pub fn shm_formats(&self) -> Vec<smithay::reexports::wayland_server::protocol::wl_shm::Format> {
        self.renderer.shm_formats().collect()
    }

    fn screen(&mut self, output: &Output) -> Option<&mut Screen> {
        self.screens.iter_mut().find(|s| &s.output == output)
    }

    /// Whether the monitor of `output` may still show a picture.
    pub fn shows_picture(&self, output: &Output, powered_off: bool) -> bool {
        let mut screens = self.screens.iter();
        screens.any(|s| &s.output == output && s.frames.shows_picture(powered_off))
    }

    /// Turns a stuck monitor off on another thread; [`on_forced_off`] follows.
    fn force_off(&mut self, output: Output) {
        let Some(crtc) = self.screen(&output).map(|s| s.drm_output.crtc()) else {
            return;
        };
        let fd = self.drm.device().device_fd().clone();
        let sender = self.forced_off.clone();
        std::thread::spawn(move || {
            let _ = sender.send((output, turn_off_crtc(&fd, crtc)));
        });
    }

    /// Whether a thread is turning a monitor off. The kernel then keeps
    /// waiting whoever writes any gamma table.
    fn is_forcing_off(&self) -> bool {
        self.screens.iter().any(|s| s.frames.is_forcing_off())
    }

    /// Loads cursor images for the largest scale in use. They come in
    /// whole-number sizes; drawing a larger one scaled down keeps it sharp.
    fn load_cursors(&mut self) {
        let scales = self.screens.iter().map(|s| s.output.current_scale());
        let largest = scales
            .map(|scale| scale.fractional_scale().ceil() as i32)
            .max();
        self.cursors = Cursors::load(largest.unwrap_or(1));
    }

    /// Sets the colour temperature of the screens `which` picks, or lets it
    /// follow the page flip under way.
    fn tint(&mut self, kelvin: u32, which: impl Fn(&Screen) -> bool) {
        let switching = self
            .switching_vt
            .is_some_and(|asked| asked.elapsed() < VT_SWITCH_TIMEOUT);
        if !self.active || switching {
            return;
        }
        let blocked = self.is_forcing_off();
        for screen in self.screens.iter_mut().filter(|screen| which(screen)) {
            if let Some(gamma) = &mut screen.gamma
                && !screen.frames.hold_gamma(blocked)
            {
                gamma.set(self.drm.device(), kelvin);
            }
        }
    }

    /// False while another VT has the session.
    pub fn is_active(&self) -> bool {
        self.active
    }

    fn change_vt(&mut self, vt: i32) {
        info!(vt, "switching virtual terminal");
        // Switching to the VT already on screen, usually our own, does
        // nothing: no pause would come, so keep the tint as it is.
        if foreground_vt() != Some(vt) {
            // Untint before handing the display over: by the time the
            // session is paused, it is usually too late to write the table.
            // A night light tick before the pause must not tint it again.
            self.reset_gamma();
            self.switching_vt = Some(Instant::now());
        }
        if let Err(err) = self.session.change_vt(vt) {
            warn!(?err, vt, "failed to switch virtual terminal");
            // `change_vt` then wakes the night light to tint it again.
            self.switching_vt = None;
        }
    }

    /// Takes the night light's tint off the screens, for whoever has the
    /// display next.
    fn reset_gamma(&mut self) {
        if !self.active {
            return;
        }
        if self.is_forcing_off() {
            return;
        }
        for screen in &mut self.screens {
            // This cannot wait for a page flip, so a monitor whose flip does
            // not complete stays tinted rather than holding up the others.
            if let Some(gamma) = &mut screen.gamma
                && !screen.frames.is_stuck()
            {
                gamma.reset(self.drm.device());
            }
        }
    }
}

impl Screen {
    fn turn_off(&mut self) {
        if let Err(err) = self.drm_output.with_compositor(|c| c.clear()) {
            warn!(%err, output = self.output.name(), "failed to turn the monitor off");
            self.frames.off_refused();
        }
    }
}

/// The number of the VT on screen, from the kernel. `None` when it cannot be
/// read, which counts as a switch to another VT.
fn foreground_vt() -> Option<i32> {
    let active = std::fs::read_to_string("/sys/class/tty/tty0/active").ok()?;
    parse_tty_name(&active)
}

/// 3 for "tty3\n".
fn parse_tty_name(name: &str) -> Option<i32> {
    name.trim().strip_prefix("tty")?.parse().ok()
}

/// Untints the screens when rustwm exits, however `main` returns.
///
/// `drop` runs before the fields are dropped, so the DRM device is still
/// open and ours. On an atomic driver Smithay then restores the display
/// state it found at startup when its device drops, and since
/// [`gamma::clear_color_tables`] ran first, that state has no gamma table:
/// untinted as well. Smithay's legacy restore leaves gamma alone, so there
/// this identity table is what stays. A crash or SIGKILL skips both,
/// leaving the tint until the next program sets the table.
impl Drop for UdevData {
    fn drop(&mut self) {
        self.reset_gamma();
    }
}

#[cfg(test)]
mod tests {
    use super::parse_tty_name;

    #[test]
    fn tty_names_parse() {
        assert_eq!(parse_tty_name("tty3\n"), Some(3));
        assert_eq!(parse_tty_name("tty12"), Some(12));
        assert_eq!(parse_tty_name("ttyS0"), None);
        assert_eq!(parse_tty_name(""), None);
    }
}
