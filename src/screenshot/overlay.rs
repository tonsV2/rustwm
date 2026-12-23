//! The screenshot overlay on screen: Print freezes what every output shows,
//! and the area to save is selected on the frozen picture. The selecting is
//! in `machine.rs` and the drawing in `draw.rs`; this file connects them to
//! the compositor: captures, input and render elements.

use serde::Serialize;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                Id, Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::SolidColorRenderElement,
                utils::RescaleRenderElement,
            },
            gles::{GlesError, GlesRenderer},
            utils::CommitCounter,
        },
    },
    input::pointer::CursorImageStatus,
    output::Output,
    utils::{Logical, Physical, Point, Rectangle, Transform},
};
use tracing::{info, warn};

use super::{
    Image,
    draw::{self, Bar, Hit},
    machine::{Machine, Screen, Selection, Step, Target},
};
use crate::{
    capture::{self, Subject},
    layout::Rect,
    overview::BTN_LEFT,
    state::State,
    switcher::{SwitcherElement, image_src, load_font},
};

const BTN_RIGHT: u32 = 0x111;

const DIM: [f32; 4] = [0.0, 0.0, 0.0, 0.5];
const LINE: [f32; 4] = [0.95, 0.95, 0.95, 1.0];

/// What one output showed when the overlay opened.
struct Frame {
    output: Output,
    /// The output's place in logical coordinates.
    area: Rect,
    scale: f64,
    image: Image,
    buffer: MemoryRenderBuffer,
}

/// Names the flat rectangles for the renderer, in the order of
/// [`draw::Shapes`].
struct ShapeIds {
    handles: [Id; 8],
    border: [Id; 4],
    dim: [Id; 4],
}

pub struct Overlay {
    /// The machine's screens are these, in the same order.
    frames: Vec<Frame>,
    machine: Machine,
    /// The output with the bar: the one the pointer was on.
    bar_output: Output,
    bar: Bar,
    /// The bar last drawn, for whether there is a selection and the scale.
    bar_image: Option<((bool, u64), MemoryRenderBuffer)>,
    shape_ids: ShapeIds,
    shape_commit: CommitCounter,
}

/// The overlay in `rustwmctl test state`.
#[derive(Serialize)]
pub struct OverlayState {
    mode: &'static str,
    /// x, y, width and height in logical pixels.
    selection: Option<[i32; 4]>,
    pointer: bool,
}

impl Frame {
    fn size(&self) -> (i32, i32) {
        (self.image.width as i32, self.image.height as i32)
    }

    fn to_physical(&self, rect: Rect) -> Rect {
        draw::to_physical(rect, self.area, self.scale, self.size())
    }

    /// The picture, pixel for pixel. An element's size is in whole logical
    /// pixels, which are not always whole physical ones at a fractional scale,
    /// so the picture is given its size in physical pixels as if they were
    /// logical, and scaled back down.
    fn element(&self, renderer: &mut GlesRenderer) -> Result<SwitcherElement, GlesError> {
        let picture = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            Point::<f64, Physical>::default(),
            &self.buffer,
            None,
            None,
            None,
            Kind::Unspecified,
        )?;
        let picture =
            RescaleRenderElement::from_element(picture, Point::default(), 1.0 / self.scale);
        Ok(SwitcherElement::Frozen(picture))
    }
}

impl Overlay {
    fn state(&self) -> OverlayState {
        OverlayState {
            mode: "area",
            selection: self
                .machine
                .selection()
                .map(|Selection { rect, .. }| [rect.x, rect.y, rect.width, rect.height]),
            pointer: false,
        }
    }

    /// The handles, the border and the dimming on the frame with this index,
    /// front to back.
    fn shape_elements(&self, index: usize) -> Vec<SwitcherElement> {
        let frame = &self.frames[index];
        let selection = self
            .machine
            .selection()
            .filter(|selection| selection.screen == index)
            .map(|selection| frame.to_physical(selection.rect));
        let shapes = draw::shapes(frame.size(), selection, frame.scale);
        let ids = &self.shape_ids;
        let handles = shapes.handles.iter().zip(&ids.handles);
        let border = shapes.border.iter().zip(&ids.border);
        let dim = shapes.dim.iter().zip(&ids.dim);
        handles
            .chain(border)
            .map(|shape| (shape, LINE))
            .chain(dim.map(|shape| (shape, DIM)))
            .filter(|((rect, _), _)| rect.width > 0 && rect.height > 0)
            .map(|((rect, id), color)| {
                SwitcherElement::Solid(SolidColorRenderElement::new(
                    id.clone(),
                    Rectangle::new((rect.x, rect.y).into(), (rect.width, rect.height).into()),
                    self.shape_commit,
                    color,
                    Kind::Unspecified,
                ))
            })
            .collect()
    }
}

impl State {
    pub fn screenshot_overlay_open(&self) -> bool {
        self.screenshots.overlay.is_some()
    }

    pub fn screenshot_overlay_state(&self) -> Option<OverlayState> {
        self.screenshots.overlay.as_ref().map(Overlay::state)
    }

    /// Freezes the screen and shows the overlay over it. An open menu is left
    /// open, so it can be in the picture.
    pub fn open_screenshot_overlay(&mut self) {
        if self.end_session.is_modal() || self.screenshot_overlay_open() {
            return;
        }
        self.focus.cancel_switch();
        self.switcher.hide();
        self.close_overview();
        self.sync_focus();
        let frames = match self.freeze_outputs() {
            Ok(frames) => frames,
            Err(err) => return self.screenshot_failed(&err),
        };
        let pointer = self
            .seat
            .get_pointer()
            .map(|pointer| pointer.current_location())
            .unwrap_or_default();
        let on_pointer = frames
            .iter()
            .find(|frame| frame.area.contains((pointer.x, pointer.y)));
        let Some(bar_frame) = on_pointer.or(frames.first()) else {
            return;
        };
        let bar_output = bar_frame.output.clone();
        let bar = Bar::new(bar_frame.area);
        let screens = frames
            .iter()
            .map(|frame| Screen {
                name: frame.output.name(),
                area: frame.area,
            })
            .collect();
        let machine = Machine::new(screens, self.screenshots.remembered.as_ref());
        self.screenshots.overlay = Some(Overlay {
            frames,
            machine,
            bar_output,
            bar,
            bar_image: None,
            shape_ids: ShapeIds {
                handles: std::array::from_fn(|_| Id::new()),
                border: std::array::from_fn(|_| Id::new()),
                dim: std::array::from_fn(|_| Id::new()),
            },
            shape_commit: CommitCounter::default(),
        });
        info!("screenshot overlay opened");
        self.release_pointer_constraint();
        self.cursor_status = CursorImageStatus::default_named();
        self.refresh_pointer_focus();
    }

    fn freeze_outputs(&mut self) -> anyhow::Result<Vec<Frame>> {
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        let mut frames = Vec::new();
        for output in outputs {
            let (Some(geometry), Some(region)) = (
                self.space.output_geometry(&output),
                capture::output_rect(&output),
            ) else {
                continue;
            };
            let subject = Subject::Region {
                output: &output,
                region,
            };
            let mut image = self.capture_image(subject, false)?;
            image.make_opaque();
            let size = region.size.to_logical(1).to_buffer(1, Transform::Normal);
            let buffer = MemoryRenderBuffer::from_slice(
                &image.pixels,
                // Red, green, blue, alpha in memory.
                Fourcc::Abgr8888,
                size,
                1,
                Transform::Normal,
                Some(vec![Rectangle::from_size(size)]),
            );
            frames.push(Frame {
                area: Rect::new(
                    geometry.loc.x,
                    geometry.loc.y,
                    geometry.size.w,
                    geometry.size.h,
                ),
                scale: output.current_scale().fractional_scale(),
                output,
                image,
                buffer,
            });
        }
        Ok(frames)
    }

    /// Closes the overlay without a picture: the user cancelled it, or the
    /// screen it froze is no longer what the outputs show.
    pub fn cancel_screenshot_overlay(&mut self) {
        if self.close_screenshot_overlay().is_some() {
            info!("screenshot overlay cancelled");
        }
    }

    fn close_screenshot_overlay(&mut self) -> Option<Overlay> {
        let overlay = self.screenshots.overlay.take()?;
        self.screenshots.remembered = overlay.machine.remembered();
        self.refresh_pointer_focus();
        Some(overlay)
    }

    pub fn screenshot_overlay_confirm(&mut self) {
        self.screenshot_overlay_input(|machine| machine.confirm());
    }

    pub fn screenshot_overlay_cancel(&mut self) {
        self.screenshot_overlay_input(|machine| machine.cancel());
    }

    pub fn screenshot_overlay_pointer_moved(&mut self, pos: Point<f64, Logical>) {
        self.screenshot_overlay_input(|machine| machine.motion((pos.x, pos.y)));
    }

    /// A button press while the overlay is open; returns whether it is, as
    /// every click is the overlay's then.
    pub fn screenshot_overlay_click(&mut self, pos: Point<f64, Logical>, button: u32) -> bool {
        let Some(overlay) = &self.screenshots.overlay else {
            return false;
        };
        let pos = (pos.x, pos.y);
        match (button, overlay.bar.hit(pos)) {
            (BTN_RIGHT, _) => self.screenshot_overlay_cancel(),
            (BTN_LEFT, Some(Hit::Capture)) => self.screenshot_overlay_confirm(),
            (BTN_LEFT, None) => self.screenshot_overlay_input(|machine| machine.press(pos)),
            _ => {}
        }
        true
    }

    /// The release of a press that never reached a window.
    pub fn screenshot_overlay_released(&mut self, pos: Point<f64, Logical>, button: u32) {
        if button == BTN_LEFT {
            self.screenshot_overlay_input(|machine| machine.release((pos.x, pos.y)));
        }
    }

    fn screenshot_overlay_input(&mut self, input: impl FnOnce(&mut Machine) -> Step) {
        let Some(overlay) = &mut self.screenshots.overlay else {
            return;
        };
        match input(&mut overlay.machine) {
            Step::Nothing => {}
            Step::Redraw => overlay.shape_commit.increment(),
            Step::Cancel => self.cancel_screenshot_overlay(),
            Step::Capture(Target::Area(Selection { screen, rect })) => {
                if let Some(overlay) = self.close_screenshot_overlay() {
                    let frame = &overlay.frames[screen];
                    self.save_screenshot(frame.image.crop(frame.to_physical(rect)));
                }
            }
        }
    }

    /// The overlay on `output`, front to back: the bar, the selection's
    /// handles and border, the dimming and the frozen screen.
    pub fn screenshot_elements(&mut self, output: &Output) -> Vec<SwitcherElement> {
        let mut elements = Vec::new();
        elements.extend(self.screenshot_bar_element(output));
        let Some(overlay) = &self.screenshots.overlay else {
            return elements;
        };
        let Some(index) = overlay.frames.iter().position(|f| &f.output == output) else {
            return elements;
        };
        elements.extend(overlay.shape_elements(index));
        match overlay.frames[index].element(self.backend.renderer()) {
            Ok(frame) => elements.push(frame),
            Err(err) => warn!(?err, "failed to draw the frozen screen"),
        }
        elements
    }

    fn screenshot_bar_element(&mut self, output: &Output) -> Option<SwitcherElement> {
        let overlay = self.screenshots.overlay.as_mut()?;
        if &overlay.bar_output != output {
            return None;
        }
        let geometry = self.space.output_geometry(output)?;
        let scale = output.current_scale().fractional_scale();
        let ready = overlay.machine.selection().is_some();
        let key = (ready, scale.to_bits());
        if overlay
            .bar_image
            .as_ref()
            .is_none_or(|(drawn, _)| *drawn != key)
        {
            let font = self.screenshots.font.get_or_insert_with(load_font).as_ref();
            let image = overlay.bar.draw(font, ready, scale);
            let buffer = MemoryRenderBuffer::from_slice(
                &image.pixels,
                Fourcc::Argb8888,
                (image.width, image.height),
                1,
                Transform::Normal,
                None,
            );
            overlay.bar_image = Some((key, buffer));
        }
        let (_, buffer) = overlay.bar_image.as_ref()?;
        let panel = overlay.bar.panel;
        let size = (panel.width, panel.height).into();
        // Whole physical pixels, so the image is not blurred.
        let origin = (Point::<i32, Logical>::from((panel.x, panel.y)) - geometry.loc)
            .to_f64()
            .to_physical(scale)
            .to_i32_round::<i32>();
        MemoryRenderBufferRenderElement::from_buffer(
            self.backend.renderer(),
            origin.to_f64(),
            buffer,
            None,
            Some(image_src(size, scale)),
            Some(size),
            Kind::Unspecified,
        )
        .map_err(|err| warn!(?err, "failed to draw the screenshot bar"))
        .ok()
        .map(SwitcherElement::Image)
    }
}
