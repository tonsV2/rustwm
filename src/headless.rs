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
    state::{Backend, State},
    winit::{FrameContent, create_dmabuf_global, draw_frame, finish_frame},
};

const REFRESH_MHZ: i32 = 60_000;
const FRAME_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 60);
const DEFAULT_OUTPUTS: &str = "1920x1080@1";

pub struct HeadlessData {
    pub renderer: GlesRenderer,
    outputs: Vec<HeadlessOutput>,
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

/// Adds an output under the first free name and renders it at 60 Hz until it
/// is removed.
pub fn add_output(state: &mut State, spec: OutputSpec) -> anyhow::Result<()> {
    let Backend::Headless(headless) = &mut state.backend else {
        return Ok(());
    };
    let name = (1..)
        .map(|number| format!("HEADLESS-{number}"))
        .find(|name| headless.outputs.iter().all(|o| &o.output.name() != name))
        .context("no free output name")?;
    let created = create_output(&state.display_handle, &mut headless.renderer, name, spec)?;
    let output = created.output.clone();
    headless.outputs.push(created);
    state.add_output(&output);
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

/// Removes the output called `name`; false if there is none.
pub fn remove_output(state: &mut State, name: &str) -> bool {
    let Backend::Headless(headless) = &mut state.backend else {
        return false;
    };
    let Some(index) = headless
        .outputs
        .iter()
        .position(|o| o.output.name() == name)
    else {
        return false;
    };
    let removed = headless.outputs.remove(index);
    state.remove_output(&removed.output);
    state.display_handle.disable_global::<State>(removed.global);
    true
}

fn create_output(
    dh: &DisplayHandle,
    renderer: &mut GlesRenderer,
    name: String,
    spec: OutputSpec,
) -> anyhow::Result<HeadlessOutput> {
    let mode = Mode {
        size: (spec.width, spec.height).into(),
        refresh: REFRESH_MHZ,
    };
    let output = Output::new(
        name,
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "rustwm".into(),
            model: "headless".into(),
        },
    );
    let scale = if spec.scale.fract() == 0.0 {
        Scale::Integer(spec.scale as i32)
    } else {
        Scale::Fractional(spec.scale)
    };
    output.change_current_state(Some(mode), Some(Transform::Normal), Some(scale), None);
    output.set_preferred(mode);

    let buffer = renderer
        .create_buffer(Fourcc::Abgr8888, (spec.width, spec.height).into())
        .context("failed to create an offscreen buffer")?;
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
    let Backend::Headless(HeadlessData { renderer, outputs }) = &mut state.backend else {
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
