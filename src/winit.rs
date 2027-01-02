//! Nested backend: runs the compositor inside a window of an existing
//! Wayland or X11 session, for safe development.

use anyhow::Context;
use smithay::{
    backend::{
        egl::EGLDevice,
        renderer::{
            ImportDma,
            damage::OutputDamageTracker,
            element::{
                Kind,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            },
            gles::{GlesRenderer, GlesTarget},
        },
        winit::{self, WinitEvent, WinitEventLoop, WinitGraphicsBackend},
    },
    desktop::{Space, Window, layer_map_for_output, space::render_output},
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    },
    utils::{Rectangle, Transform},
    wayland::dmabuf::{DmabufFeedbackBuilder, DmabufState},
};
use tracing::{info, warn};

use crate::{
    edid::Identity,
    handlers::LOCKED_BACKGROUND,
    output_config::Head,
    output_layout,
    state::{Backend, State},
    switcher::SwitcherElement,
};

const REFRESH_MHZ: i32 = 60_000;
const BACKGROUND: [f32; 4] = [0.1, 0.1, 0.1, 1.0];

pub struct WinitData {
    pub backend: WinitGraphicsBackend<GlesRenderer>,
    pub output: Output,
    damage_tracker: OutputDamageTracker,
}

/// Opens the host window and creates the output and dmabuf global.
pub fn init_backend(
    dh: &DisplayHandle,
) -> anyhow::Result<(WinitData, WinitEventLoop, DmabufState)> {
    let (mut backend, winit_loop) = winit::init::<GlesRenderer>()
        .map_err(|err| anyhow::anyhow!("failed to open nested window: {err}"))?;

    let mode = Mode {
        size: backend.window_size(),
        refresh: REFRESH_MHZ,
    };
    let output = Output::new(
        "winit".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "rustwm".into(),
            model: "nested".into(),
        },
    );
    output.create_global::<State>(dh);
    // GL renders upside down relative to the window, hence the flip.
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        None,
        Some((0, 0).into()),
    );
    output.set_preferred(mode);

    let dmabuf_state = create_dmabuf_global(dh, backend.renderer());
    let damage_tracker = OutputDamageTracker::from_output(&output);

    Ok((
        WinitData {
            backend,
            output,
            damage_tracker,
        },
        winit_loop,
        dmabuf_state,
    ))
}

/// Lets GPU clients share buffers with the compositor. Mesa's EGL needs
/// dmabuf v4 feedback, which requires knowing the render node.
pub fn create_dmabuf_global(dh: &DisplayHandle, renderer: &GlesRenderer) -> DmabufState {
    let mut dmabuf_state = DmabufState::new();
    let formats = renderer.dmabuf_formats();

    let render_node = EGLDevice::device_for_display(renderer.egl_context().display())
        .ok()
        .and_then(|device| device.try_get_render_node().ok().flatten());
    let feedback = render_node.and_then(|node| {
        DmabufFeedbackBuilder::new(node.dev_id(), formats.clone())
            .build()
            .ok()
    });

    match feedback {
        Some(feedback) => {
            dmabuf_state.create_global_with_default_feedback::<State>(dh, &feedback);
        }
        None => {
            warn!("no render node found; GPU clients may fall back to software rendering");
            dmabuf_state.create_global::<State>(dh, formats);
        }
    }
    dmabuf_state
}

pub fn run(
    event_loop: &mut EventLoop<'static, State>,
    state: &mut State,
    winit_loop: WinitEventLoop,
) -> anyhow::Result<()> {
    if let Backend::Winit(winit) = &state.backend {
        let output = winit.output.clone();
        state.add_output(&output, &identity(&output));
    }

    event_loop
        .handle()
        .insert_source(winit_loop, |event, _, state| match event {
            WinitEvent::Resized { size, .. } => {
                let Backend::Winit(winit) = &state.backend else {
                    return;
                };
                let output = winit.output.clone();
                info!(width = size.w, height = size.h, "output resized");
                state.cancel_screenshot_overlay();
                output.change_current_state(
                    Some(Mode {
                        size,
                        refresh: REFRESH_MHZ,
                    }),
                    None,
                    None,
                    None,
                );
                layer_map_for_output(&output).arrange();
                state.relayout_output(&output);
            }
            WinitEvent::Input(event) => state.process_input_event(event),
            WinitEvent::Redraw => render(state),
            WinitEvent::CloseRequested => state.loop_signal.stop(),
            _ => {}
        })
        .map_err(|err| anyhow::anyhow!("failed to add winit source: {err}"))
        .context("failed to start nested backend")?;
    Ok(())
}

fn identity(output: &Output) -> Identity {
    let properties = output.physical_properties();
    Identity {
        make: properties.make,
        model: properties.model,
        serial: None,
    }
}

/// The window as display tools see it: its only mode is the size the host
/// gives it, and turning the picture would put it upside down.
pub fn head(winit: &WinitData) -> Head {
    let mode = winit.output.current_mode();
    Head {
        name: winit.output.name(),
        identity: identity(&winit.output),
        size_mm: (0, 0),
        modes: mode.into_iter().collect(),
        preferred: mode,
        default_scale: 1.0,
        can_rotate: false,
        active: output_layout::active(&winit.output),
    }
}

fn render(state: &mut State) {
    let Backend::Winit(winit) = &state.backend else {
        return;
    };
    let output = winit.output.clone();
    let content = FrameContent::gather(state, &output);
    let hidden = content.hidden();
    let Backend::Winit(winit) = &mut state.backend else {
        return;
    };
    let size = winit.backend.window_size();

    let rendered = match winit.backend.bind() {
        Ok((renderer, mut framebuffer)) => draw_frame(
            renderer,
            &mut framebuffer,
            &mut winit.damage_tracker,
            &state.space,
            &output,
            content,
        ),
        Err(err) => {
            warn!(%err, "failed to bind nested window");
            false
        }
    };

    let mut presented = false;
    if rendered {
        let damage = Rectangle::from_size(size);
        match winit.backend.submit(Some(&[damage])) {
            Ok(()) => presented = true,
            Err(err) => warn!(%err, "failed to present frame"),
        }
    }
    // Winit only redraws on request, so keep the loop going at vsync.
    winit.backend.window().request_redraw();

    finish_frame(state, &output, presented && hidden);
}

/// What a frame on one output shows, gathered from the state before the
/// backend's renderer is borrowed.
pub struct FrameContent {
    /// While locked (or with the output off) only the lock screen is drawn,
    /// over a solid colour: no windows, layer surfaces or overlays. A lock
    /// being put up hides them once its fade to black is over.
    hidden: bool,
    lock_surface: Option<WlSurface>,
    overlay: Vec<SwitcherElement>,
}

impl FrameContent {
    pub fn gather(state: &mut State, output: &Output) -> Self {
        let hidden = state.lock_hides_windows() || state.is_powered_off(output);
        let lock_surface = state
            .lock_surface(output)
            .filter(|_| !state.is_powered_off(output))
            .map(|s| s.wl_surface().clone());
        // The fade to black goes in front of everything else.
        let mut overlay: Vec<SwitcherElement> = state
            .fade
            .element(output)
            .map(SwitcherElement::Solid)
            .into_iter()
            .collect();
        if !hidden {
            overlay.extend(state.overlay_elements(output));
        }
        Self {
            hidden,
            lock_surface,
            overlay,
        }
    }

    pub fn hidden(&self) -> bool {
        self.hidden
    }
}

/// Draws `content` and the space into `framebuffer`. Returns whether it
/// rendered.
pub fn draw_frame(
    renderer: &mut GlesRenderer,
    framebuffer: &mut GlesTarget<'_>,
    damage_tracker: &mut OutputDamageTracker,
    space: &Space<Window>,
    output: &Output,
    content: FrameContent,
) -> bool {
    if content.hidden {
        let scale = output.current_scale().fractional_scale();
        let mut elements = content.overlay;
        if let Some(surface) = &content.lock_surface {
            let surface: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                render_elements_from_surface_tree(
                    renderer,
                    surface,
                    (0, 0),
                    scale,
                    1.0,
                    Kind::Unspecified,
                );
            elements.extend(surface.into_iter().map(SwitcherElement::Surface));
        }
        return damage_tracker
            .render_output(renderer, framebuffer, 0, &elements, LOCKED_BACKGROUND)
            .is_ok();
    }
    render_output::<_, SwitcherElement, _, _>(
        output,
        renderer,
        framebuffer,
        1.0,
        0,
        [space],
        &content.overlay,
        damage_tracker,
        BACKGROUND,
    )
    .is_ok()
}

/// What follows every frame: a lock hears that this output shows it, queued screen captures are drawn, and clients hear the frame is done.
pub fn finish_frame(state: &mut State, output: &Output, lock_shown: bool) {
    if lock_shown {
        state.lock_frame_shown(output);
    }
    crate::capture::render_queued(state, output);
    state.send_frame_callbacks(output);
}
