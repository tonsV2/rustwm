//! Headless backend: renders offscreen on the GPU's render node, with no
//! window, monitor or input device, so tests can drive rustwm through the
//! control socket (`rustwmctl test ...`) and look at it with screen capture.

use std::time::Duration;

use anyhow::{Context, bail};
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
        calloop::{
            EventLoop,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::DisplayHandle,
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
    pub outputs: Vec<HeadlessOutput>,
}

pub struct HeadlessOutput {
    pub output: Output,
    buffer: GlesRenderbuffer,
    damage_tracker: OutputDamageTracker,
}

/// One output from `RUSTWM_HEADLESS_OUTPUTS`: its size in pixels and scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputSpec {
    pub width: i32,
    pub height: i32,
    pub scale: f64,
}

/// Creates the renderer, the outputs and the dmabuf global.
pub fn init_backend(dh: &DisplayHandle) -> anyhow::Result<(HeadlessData, DmabufState)> {
    let mut renderer = create_renderer()?;
    let specs =
        std::env::var("RUSTWM_HEADLESS_OUTPUTS").unwrap_or_else(|_| DEFAULT_OUTPUTS.to_string());
    let specs = parse_outputs(&specs).context("bad RUSTWM_HEADLESS_OUTPUTS")?;
    if specs.len() > 1 {
        info!(
            ignored = specs.len() - 1,
            "only the first headless output is used for now"
        );
    }
    let mut outputs = Vec::new();
    for (index, spec) in specs.iter().take(1).enumerate() {
        outputs.push(create_output(dh, &mut renderer, index, *spec)?);
    }
    let dmabuf_state = create_dmabuf_global(dh, &renderer);
    Ok((HeadlessData { renderer, outputs }, dmabuf_state))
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

fn create_output(
    dh: &DisplayHandle,
    renderer: &mut GlesRenderer,
    index: usize,
    spec: OutputSpec,
) -> anyhow::Result<HeadlessOutput> {
    let mode = Mode {
        size: (spec.width, spec.height).into(),
        refresh: REFRESH_MHZ,
    };
    let output = Output::new(
        format!("HEADLESS-{}", index + 1),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "rustwm".into(),
            model: "headless".into(),
        },
    );
    output.create_global::<State>(dh);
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
    Ok(HeadlessOutput {
        output,
        buffer,
        damage_tracker,
    })
}

/// Maps the outputs side by side and renders each at 60 Hz.
pub fn run(event_loop: &mut EventLoop<'static, State>, state: &mut State) -> anyhow::Result<()> {
    let Backend::Headless(headless) = &state.backend else {
        return Ok(());
    };
    let outputs: Vec<Output> = headless.outputs.iter().map(|o| o.output.clone()).collect();
    let mut x = 0;
    for (index, output) in outputs.iter().enumerate() {
        state.space.map_output(output, (x, 0));
        x += state
            .space
            .output_geometry(output)
            .map_or(0, |geo| geo.size.w);
        event_loop
            .handle()
            .insert_source(Timer::immediate(), move |_, _, state| {
                render(state, index);
                TimeoutAction::ToDuration(FRAME_INTERVAL)
            })
            .map_err(|err| anyhow::anyhow!("failed to add the headless frame timer: {err}"))?;
    }
    Ok(())
}

fn render(state: &mut State, index: usize) {
    let Backend::Headless(headless) = &state.backend else {
        return;
    };
    let Some(output) = headless.outputs.get(index).map(|o| o.output.clone()) else {
        return;
    };
    let content = FrameContent::gather(state, &output);
    let hidden = content.hidden();
    let Backend::Headless(HeadlessData { renderer, outputs }) = &mut state.backend else {
        return;
    };
    let target = &mut outputs[index];
    let rendered = match renderer.bind(&mut target.buffer) {
        Ok(mut framebuffer) => draw_frame(
            renderer,
            &mut framebuffer,
            &mut target.damage_tracker,
            &state.space,
            &output,
            content,
        ),
        Err(err) => {
            warn!(%err, "failed to bind the offscreen buffer");
            false
        }
    };
    finish_frame(state, &output, rendered && hidden);
}

/// Parses a comma-separated list of `WIDTHxHEIGHT[@SCALE]`.
pub fn parse_outputs(text: &str) -> anyhow::Result<Vec<OutputSpec>> {
    let specs = text
        .split(',')
        .map(|spec| parse_output(spec.trim()))
        .collect::<anyhow::Result<Vec<OutputSpec>>>()?;
    if specs.is_empty() {
        bail!("no outputs");
    }
    Ok(specs)
}

fn parse_output(text: &str) -> anyhow::Result<OutputSpec> {
    let (size, scale) = match text.split_once('@') {
        Some((size, scale)) => (size, scale),
        None => (text, "1"),
    };
    let (width, height) = size
        .split_once('x')
        .with_context(|| format!("{text:?} is not WIDTHxHEIGHT[@SCALE]"))?;
    let width: i32 = width
        .parse()
        .with_context(|| format!("bad width in {text:?}"))?;
    let height: i32 = height
        .parse()
        .with_context(|| format!("bad height in {text:?}"))?;
    let scale: f64 = scale
        .parse()
        .with_context(|| format!("bad scale in {text:?}"))?;
    if width <= 0 || height <= 0 {
        bail!("{text:?} has no area");
    }
    if !scale.is_finite() || scale <= 0.0 {
        bail!("scale in {text:?} must be positive");
    }
    Ok(OutputSpec {
        width,
        height,
        scale,
    })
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
