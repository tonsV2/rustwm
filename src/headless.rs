//! Headless backend: renders offscreen on the GPU's render node, with no
//! window, monitor or input device, so tests can drive rustwm through the
//! control socket (`rustwmctl test ...`) and look at it with screen capture.

use std::time::Duration;

use anyhow::Context;
use rustwm::ipc::OutputSpec;
use smithay::{
    backend::{
        allocator::Fourcc,
        egl::{EGLContext, EGLDevice, EGLDisplay},
        renderer::{
            Bind, Offscreen,
            damage::OutputDamageTracker,
            gles::{GlesRenderbuffer, GlesRenderer},
        },
    },
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_server::{DisplayHandle, backend::GlobalId},
    },
    utils::Transform,
    wayland::dmabuf::DmabufState,
};
use tracing::{info, warn};

use crate::{
    config::OutputConfig,
    edid::Identity,
    output_config::{Head, Override, SCALES},
    output_layout,
    state::{Backend, State},
    winit::{FrameContent, create_dmabuf_global, draw_frame, finish_frame},
};

const REFRESH_MHZ: i32 = 60_000;
const FRAME_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 60);
const DEFAULT_OUTPUTS: &str = "1920x1080@1";
/// Every monitor has this mode besides its own, so that tests can switch.
const SECOND_MODE: (i32, i32) = (1280, 720);

pub struct HeadlessData {
    pub renderer: GlesRenderer,
    /// Those plugged in, on or off.
    monitors: Vec<HeadlessMonitor>,
    outputs: Vec<HeadlessOutput>,
}

struct HeadlessMonitor {
    name: String,
    spec: OutputSpec,
}

pub struct HeadlessOutput {
    output: Output,
    global: GlobalId,
    buffer: GlesRenderbuffer,
    damage_tracker: OutputDamageTracker,
}

/// Creates the renderer and the dmabuf global.
pub fn init_backend(dh: &DisplayHandle) -> anyhow::Result<(HeadlessData, DmabufState)> {
    let renderer = create_renderer()?;
    let dmabuf_state = create_dmabuf_global(dh, &renderer);
    let headless = HeadlessData {
        renderer,
        monitors: Vec::new(),
        outputs: Vec::new(),
    };
    Ok((headless, dmabuf_state))
}

/// An OpenGL renderer on the first GPU with a render node, through
/// EGL_EXT_platform_device, which needs no window system or KMS.
fn create_renderer() -> anyhow::Result<GlesRenderer> {
    let device = EGLDevice::enumerate()
        .context("failed to list EGL devices")?
        .find(|device| device.try_get_render_node().ok().flatten().is_some())
        .context("no EGL device with a render node")?;
    info!(device = ?device.render_device_path().ok(), "rendering headless");
    // Safety: the display keeps the device it was made from.
    let display = unsafe { EGLDisplay::new(device) }.context("failed to initialise EGL")?;
    let context = EGLContext::new(&display).context("failed to create EGL context")?;
    // Safety: the context is current only on this thread.
    unsafe { GlesRenderer::new(context) }.context("failed to initialise OpenGL renderer")
}

/// Adds the outputs in `RUSTWM_HEADLESS_OUTPUTS`.
pub fn run(state: &mut State) -> anyhow::Result<()> {
    let specs =
        std::env::var("RUSTWM_HEADLESS_OUTPUTS").unwrap_or_else(|_| DEFAULT_OUTPUTS.to_string());
    for spec in parse_outputs(&specs).context("bad RUSTWM_HEADLESS_OUTPUTS")? {
        add_output(state, spec)?;
    }
    Ok(())
}

/// Plugs in a monitor under the first free name.
pub fn add_output(state: &mut State, spec: OutputSpec) -> anyhow::Result<()> {
    let Backend::Headless(headless) = &mut state.backend else {
        return Ok(());
    };
    let name = (1..)
        .map(|number| format!("HEADLESS-{number}"))
        .find(|name| headless.monitors.iter().all(|m| &m.name != name))
        .context("no free output name")?;
    headless.monitors.push(HeadlessMonitor {
        name: name.clone(),
        spec,
    });
    turn_on(state, &name)
}

/// Creates the output of a monitor that is plugged in and renders it at 60 Hz
/// until it is turned off.
pub fn turn_on(state: &mut State, name: &str) -> anyhow::Result<()> {
    let settings = state.output_override(name);
    let Backend::Headless(headless) = &mut state.backend else {
        return Ok(());
    };
    let monitor = headless
        .monitors
        .iter()
        .find(|monitor| monitor.name == name)
        .with_context(|| format!("no output {name:?}"))?;
    let created = create_output(
        &state.display_handle,
        &mut headless.renderer,
        monitor,
        &settings,
        &state.config.output,
    )?;
    let output = created.output.clone();
    headless.outputs.push(created);
    state.add_output(&output, &identity());
    state
        .loop_handle
        .insert_source(Timer::immediate(), move |_, _, state| {
            if render(state, &output) {
                TimeoutAction::ToDuration(FRAME_INTERVAL)
            } else {
                TimeoutAction::Drop
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to add the headless frame timer: {err}"))?;
    Ok(())
}

/// Unplugs the monitor called `name`; false if there is none.
pub fn remove_output(state: &mut State, name: &str) -> bool {
    let Backend::Headless(headless) = &mut state.backend else {
        return false;
    };
    let Some(index) = headless.monitors.iter().position(|m| m.name == name) else {
        return false;
    };
    headless.monitors.remove(index);
    let connected: Vec<String> = headless.monitors.iter().map(|m| m.name.clone()).collect();
    let mut outputs = headless.outputs.iter().map(|o| &o.output);
    let output = outputs.find(|output| output.name() == name).cloned();
    state.keep_overrides_of(&connected);
    if let Some(output) = output {
        state.output_unplugged(&output, identity());
        turn_off(state, &output);
    }
    for name in state.release_turned_off_outputs() {
        if let Err(err) = turn_on(state, &name) {
            warn!(%err, output = name, "failed to turn on the output");
        }
    }
    true
}

pub fn turn_off(state: &mut State, output: &Output) {
    let Backend::Headless(headless) = &mut state.backend else {
        return;
    };
    let Some(index) = headless.outputs.iter().position(|o| &o.output == output) else {
        return;
    };
    let removed = headless.outputs.remove(index);
    state.remove_output(&removed.output);
    state.display_handle.disable_global::<State>(removed.global);
}

/// Resizes the offscreen picture; false when the GPU has no memory for it.
pub fn set_mode(state: &mut State, output: &Output, mode: Mode) -> bool {
    let Backend::Headless(HeadlessData {
        renderer, outputs, ..
    }) = &mut state.backend
    else {
        return false;
    };
    let Some(target) = outputs.iter_mut().find(|o| &o.output == output) else {
        return false;
    };
    match create_buffer(renderer, mode) {
        Ok(buffer) => {
            target.buffer = buffer;
            output.change_current_state(Some(mode), None, None, None);
            true
        }
        Err(err) => {
            warn!(%err, "failed to change the mode");
            false
        }
    }
}

pub fn heads(headless: &HeadlessData, config: &OutputConfig) -> Vec<Head> {
    let head = |monitor: &HeadlessMonitor| {
        let mut outputs = headless.outputs.iter().map(|o| &o.output);
        let output = outputs.find(|output| output.name() == monitor.name);
        Head {
            name: monitor.name.clone(),
            identity: identity(),
            size_mm: (0, 0),
            modes: monitor.modes(),
            preferred: Some(monitor.own_mode()),
            default_scale: monitor.default_scale(config),
            can_rotate: true,
            active: output.and_then(output_layout::active),
        }
    };
    headless.monitors.iter().map(head).collect()
}

fn identity() -> Identity {
    Identity {
        make: "rustwm".into(),
        model: "headless".into(),
        serial: None,
    }
}

impl HeadlessMonitor {
    fn own_mode(&self) -> Mode {
        mode((self.spec.width, self.spec.height))
    }

    fn modes(&self) -> Vec<Mode> {
        let mut modes = vec![self.own_mode()];
        if !modes.contains(&mode(SECOND_MODE)) {
            modes.push(mode(SECOND_MODE));
        }
        modes
    }

    /// The config file's scale, or else the one it was plugged in with.
    fn default_scale(&self, config: &OutputConfig) -> f64 {
        config
            .scale_of(&self.name)
            .map_or(self.spec.scale, |scale| {
                scale.clamp(*SCALES.start(), *SCALES.end())
            })
    }
}

fn mode(size: (i32, i32)) -> Mode {
    Mode {
        size: size.into(),
        refresh: REFRESH_MHZ,
    }
}

fn create_buffer(renderer: &mut GlesRenderer, mode: Mode) -> anyhow::Result<GlesRenderbuffer> {
    renderer
        .create_buffer(Fourcc::Abgr8888, (mode.size.w, mode.size.h).into())
        .context("failed to create an offscreen buffer")
}

fn create_output(
    dh: &DisplayHandle,
    renderer: &mut GlesRenderer,
    monitor: &HeadlessMonitor,
    settings: &Override,
    config: &OutputConfig,
) -> anyhow::Result<HeadlessOutput> {
    let mode = settings.mode.unwrap_or(monitor.own_mode());
    let Identity { make, model, .. } = identity();
    let output = Output::new(
        monitor.name.clone(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make,
            model,
        },
    );
    let scale = settings.scale.unwrap_or(monitor.default_scale(config));
    output.change_current_state(
        Some(mode),
        Some(settings.transform.unwrap_or(Transform::Normal)),
        Some(Scale::Fractional(scale)),
        None,
    );
    output.set_preferred(monitor.own_mode());

    let buffer = create_buffer(renderer, mode)?;
    let damage_tracker = OutputDamageTracker::from_output(&output);
    let global = output.create_global::<State>(dh);
    Ok(HeadlessOutput {
        output,
        global,
        buffer,
        damage_tracker,
    })
}

/// Draws a frame on `output`; false once it was removed.
fn render(state: &mut State, output: &Output) -> bool {
    let Backend::Headless(headless) = &state.backend else {
        return false;
    };
    if headless.outputs.iter().all(|o| &o.output != output) {
        return false;
    }
    let content = FrameContent::gather(state, output);
    let hidden = content.hidden();
    let Backend::Headless(HeadlessData {
        renderer, outputs, ..
    }) = &mut state.backend
    else {
        return false;
    };
    let Some(target) = outputs.iter_mut().find(|o| &o.output == output) else {
        return false;
    };
    let rendered = match renderer.bind(&mut target.buffer) {
        Ok(mut framebuffer) => draw_frame(
            renderer,
            &mut framebuffer,
            &mut target.damage_tracker,
            &state.space,
            output,
            content,
        ),
        Err(err) => {
            warn!(%err, "failed to bind the offscreen buffer");
            false
        }
    };
    finish_frame(state, output, rendered && hidden);
    true
}

/// Parses a comma-separated list of `WIDTHxHEIGHT[@SCALE]`.
fn parse_outputs(text: &str) -> anyhow::Result<Vec<OutputSpec>> {
    text.split(',')
        .map(|spec| OutputSpec::parse(spec.trim()).map_err(anyhow::Error::msg))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(width: i32, height: i32, scale: f64) -> OutputSpec {
        OutputSpec {
            width,
            height,
            scale,
        }
    }

    #[test]
    fn output_lists() {
        assert_eq!(
            parse_outputs(DEFAULT_OUTPUTS).unwrap(),
            [spec(1920, 1080, 1.0)]
        );
        assert_eq!(
            parse_outputs("2560x1440@1.5, 1280x720").unwrap(),
            [spec(2560, 1440, 1.5), spec(1280, 720, 1.0)]
        );
    }

    #[test]
    fn bad_output_lists() {
        for text in [
            "",
            "1920",
            "1920x",
            "x1080",
            "0x1080",
            "1920x1080@0",
            "1920x1080@-1",
            "1920x1080@x",
            "1920x1080,",
        ] {
            assert!(parse_outputs(text).is_err(), "{text:?} was accepted");
        }
    }
}
