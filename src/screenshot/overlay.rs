//! The screenshot overlay on screen: Print freezes what every output shows,
//! and the area, screen or window to save is selected on the frozen picture.
//! The selecting is in `machine.rs`, the gliding of held arrow keys in
//! `glide.rs` and the drawing in `draw.rs`; this file connects them to the
//! compositor: captures, input, the glide's timer and render elements.

use std::time::Duration;

use anyhow::Context;
use serde::Serialize;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                Id, Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::SolidColorRenderElement,
                texture::{TextureBuffer, TextureRenderElement},
                utils::RescaleRenderElement,
            },
            gles::GlesTexture,
            utils::CommitCounter,
        },
    },
    input::pointer::CursorImageStatus,
    output::Output,
    reexports::calloop::{
        RegistrationToken,
        timer::{TimeoutAction, Timer},
    },
    utils::{Logical, Physical, Point, Rectangle, Transform},
};
use tracing::{info, warn};

use super::{
    Image, PointerImage,
    draw::{self, Bar, Button, Outline, View},
    glide::Glide,
    machine::{Machine, Mode, Screen, Selection, Step, Target},
};
use crate::{
    capture::{self, Subject},
    focus::WindowId,
    keyboard::Mods,
    layout::{Direction, Rect},
    overview::{BTN_LEFT, BTN_RIGHT},
    state::State,
    switcher::{SwitcherElement, image_src, load_font},
};

const DIM: [f32; 4] = [0.0, 0.0, 0.0, 0.5];
const LINE: [f32; 4] = [0.95, 0.95, 0.95, 1.0];

/// What one output showed when the overlay opened.
struct Frame {
    output: Output,
    /// The output's place in logical coordinates.
    area: Rect,
    scale: f64,
    image: Image,
    texture: TextureBuffer<GlesTexture>,
    /// `None` when it was not on this output.
    pointer: Option<Pointer>,
}

struct Pointer {
    picture: PointerImage,
    texture: TextureBuffer<GlesTexture>,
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
    /// The arrow keys held to move the area. It goes with the overlay, so
    /// a key still down when the overlay closes moves nothing in the next.
    glide: Glide,
    /// Moves the area while an arrow key is held, and only then.
    glide_timer: Option<RegistrationToken>,
    /// The output with the bar: the one the pointer was on.
    bar_output: Output,
    bar: Bar,
    /// The bar last drawn, for its view and the scale.
    bar_image: Option<((View, u64), MemoryRenderBuffer)>,
    shape_ids: ShapeIds,
    shape_commit: CommitCounter,
}

/// The overlay in `rustwmctl test state`.
#[derive(Serialize)]
pub struct OverlayState {
    mode: Mode,
    /// The area, also kept in the other modes: x, y, width and height in
    /// logical pixels.
    selection: Option<[i32; 4]>,
    pointer: bool,
}

impl Frame {
    fn size(&self) -> (i32, i32) {
        (self.image.width as i32, self.image.height as i32)
    }

    /// The part of the picture in `rect`, in logical coordinates.
    fn crop(&self, rect: Rect, with_pointer: bool) -> Image {
        let rect = self.to_physical(rect);
        let mut image = self.image.crop(rect);
        if let Some(Pointer { picture, .. }) = self.pointer.as_ref().filter(|_| with_pointer) {
            let (x, y) = picture.at;
            image.draw_over(&picture.image, (x - rect.x, y - rect.y));
        }
        image
    }

    /// The pointer if wanted, and the picture behind it.
    fn elements(&self, with_pointer: bool) -> impl Iterator<Item = SwitcherElement> {
        let pointer = self.pointer.as_ref().filter(|_| with_pointer);
        pointer
            .map(|pointer| self.element(&pointer.texture, pointer.picture.at))
            .into_iter()
            .chain([self.element(&self.texture, (0, 0))])
    }

    fn to_physical(&self, rect: Rect) -> Rect {
        draw::to_physical(rect, self.area, self.scale, self.size())
    }

    /// A texture at `at` in physical pixels, pixel for pixel. An element's size is in whole logical
    /// pixels, which are not always whole physical ones at a fractional scale,
    /// so the texture is given its size in physical pixels as if they were
    /// logical, and scaled back down.
    fn element(&self, texture: &TextureBuffer<GlesTexture>, at: (i32, i32)) -> SwitcherElement {
        let at = Point::<i32, Physical>::from(at);
        let picture = TextureRenderElement::from_texture_buffer(
            at.to_f64(),
            texture,
            None,
            None,
            None,
            Kind::Unspecified,
        );
        SwitcherElement::Frozen(RescaleRenderElement::from_element(
            picture,
            at,
            1.0 / self.scale,
        ))
    }
}

impl Overlay {
    fn state(&self) -> OverlayState {
        OverlayState {
            mode: self.machine.mode(),
            selection: self
                .machine
                .selection()
                .map(|Selection { rect, .. }| [rect.x, rect.y, rect.width, rect.height]),
            pointer: self.machine.with_pointer(),
        }
    }

    /// The handles, the border and the dimming on the frame with this index,
    /// front to back.
    fn shape_elements(&self, index: usize) -> Vec<SwitcherElement> {
        let frame = &self.frames[index];
        let highlight = self
            .machine
            .highlight()
            .and_then(|rect| draw::intersection(rect, frame.area))
            .map(|rect| frame.to_physical(rect));
        let outline = match self.machine.mode() {
            Mode::Area => Outline::Area,
            Mode::Screen => Outline::None,
            Mode::Window => Outline::Window,
        };
        let shapes = draw::shapes(frame.size(), highlight, outline, frame.scale);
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

    /// Freezes the screen and shows the overlay over it, to select an area or
    /// else in the mode it was last in. An open menu is left open, so it can
    /// be in the picture.
    pub fn open_screenshot_overlay(&mut self, area: bool) {
        if self.end_session.is_modal() || self.screenshot_overlay_open() {
            return;
        }
        self.focus.cancel_switch();
        self.switcher.hide();
        self.close_overview();
        self.hide_indicator();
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
        let mut machine = Machine::new(
            screens,
            self.windows_on_screen(),
            &self.screenshots.remembered,
            (pointer.x, pointer.y),
        );
        if area {
            machine.start_in_area();
        }
        let repeat_delay = Duration::from_millis(self.config.keyboard.repeat_delay as u64);
        self.screenshots.overlay = Some(Overlay {
            frames,
            machine,
            glide: Glide::new(repeat_delay),
            glide_timer: None,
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

    /// The windows that can be picked and where they are, topmost first.
    fn windows_on_screen(&self) -> Vec<(WindowId, Rect)> {
        self.space
            .elements()
            .rev()
            .filter_map(|element| {
                let window = self.windows.iter().find(|w| &w.window == element)?;
                let geometry = self.space.element_geometry(element)?;
                let (loc, size) = (geometry.loc, geometry.size);
                window
                    .on_screen()
                    .then(|| (window.id, Rect::new(loc.x, loc.y, size.w, size.h)))
            })
            .collect()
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
            let texture = self.upload(&image, true)?;
            let pointer = match self.capture_pointer(&output)? {
                Some(picture) => Some(Pointer {
                    texture: self.upload(&picture.image, false)?,
                    picture,
                }),
                None => None,
            };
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
                texture,
                pointer,
            });
        }
        Ok(frames)
    }

    fn upload(
        &mut self,
        image: &Image,
        opaque: bool,
    ) -> anyhow::Result<TextureBuffer<GlesTexture>> {
        let size = (image.width as i32, image.height as i32).into();
        TextureBuffer::from_memory(
            self.backend.renderer(),
            &image.pixels,
            // Red, green, blue, alpha in memory.
            Fourcc::Abgr8888,
            size,
            false,
            1,
            Transform::Normal,
            opaque.then(|| vec![Rectangle::from_size(size)]),
        )
        .context("cannot keep the frozen screen")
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
        if let Some(timer) = overlay.glide_timer {
            self.loop_handle.remove(timer);
        }
        self.screenshots.remembered = overlay.machine.remembered();
        self.refresh_pointer_focus();
        Some(overlay)
    }

    pub fn screenshot_overlay_confirm(&mut self) {
        self.screenshot_overlay_input(|machine| machine.confirm());
    }

    /// The press of an arrow key: one step. What holding it does follows in
    /// [`Self::screenshot_overlay_key`].
    pub fn screenshot_overlay_move(&mut self, direction: Direction, far: bool) {
        self.screenshot_overlay_input(|machine| machine.nudge(direction, far));
    }

    /// Every key that goes down or up, after what it does by itself, for
    /// the arrow keys held to glide the area: `arrow` is the direction of a
    /// press that moved it, and `mods` are the modifiers after the key.
    /// Shift changes the speed from here on. Ctrl, Alt and Super end the
    /// hold, as the arrows mean nothing with them, and so that the keys of
    /// a shortcut that takes the keyboard elsewhere, whose releases may not
    /// arrive, do not go on moving the area.
    pub fn screenshot_overlay_key(
        &mut self,
        keycode: u32,
        arrow: Option<Direction>,
        pressed: bool,
        mods: Mods,
    ) {
        // Up to now the area glided with the keys as they were.
        self.screenshot_overlay_glide();
        let now = self.start_time.elapsed();
        let Some(overlay) = &mut self.screenshots.overlay else {
            return;
        };
        match arrow {
            // Without an area to move there is nothing to hold the key for.
            Some(direction) if overlay.machine.movable().is_some() => {
                overlay.glide.press(keycode, direction, now);
            }
            _ if !pressed => overlay.glide.release(keycode, now),
            _ => {}
        }
        overlay.glide.set_far(mods.shift);
        if mods.ctrl || mods.alt || mods.logo {
            overlay.glide.clear();
        }
        self.sync_glide_timer();
    }

    /// Forgets the held arrow keys, which move the area again once pressed
    /// again: the pointer takes over, or their releases may not arrive.
    pub fn screenshot_overlay_stop_glide(&mut self) {
        if let Some(overlay) = &mut self.screenshots.overlay {
            overlay.glide.clear();
        }
        self.sync_glide_timer();
    }

    /// Moves the area as far as the held arrow keys have taken it by now.
    fn screenshot_overlay_glide(&mut self) {
        let now = self.start_time.elapsed();
        let Some(overlay) = &mut self.screenshots.overlay else {
            return;
        };
        let by = overlay.glide.advance(now);
        if by == (0, 0) {
            return;
        }
        match overlay.machine.shift(by) {
            Step::Redraw => overlay.shape_commit.increment(),
            // Against the edges of its screen: the speed must not build up
            // there for when another arrow takes the area along the edge.
            _ => overlay.glide.stopped(now),
        }
    }

    /// Runs the glide's timer while an arrow key is held and stops it when
    /// none is, so that nothing wakes the event loop for an idle overlay.
    fn sync_glide_timer(&mut self) {
        let now = self.start_time.elapsed();
        let Some(overlay) = &mut self.screenshots.overlay else {
            return;
        };
        match (overlay.glide.wait(now), overlay.glide_timer) {
            (Some(wait), None) => {
                let timer = Timer::from_duration(wait);
                let inserted = self
                    .loop_handle
                    .insert_source(timer, |_, _, state| state.screenshot_glide_tick());
                match inserted {
                    Ok(token) => overlay.glide_timer = Some(token),
                    Err(err) => warn!(%err, "failed to schedule the screenshot area's glide"),
                }
            }
            (None, Some(timer)) => {
                overlay.glide_timer = None;
                self.loop_handle.remove(timer);
            }
            _ => {}
        }
    }

    fn screenshot_glide_tick(&mut self) -> TimeoutAction {
        self.screenshot_overlay_glide();
        let now = self.start_time.elapsed();
        let Some(overlay) = &mut self.screenshots.overlay else {
            return TimeoutAction::Drop;
        };
        match overlay.glide.wait(now) {
            Some(wait) => TimeoutAction::ToDuration(wait),
            // The timer is removed when the last key goes up, so this is
            // only to be sure it never runs for nothing.
            None => {
                overlay.glide_timer = None;
                TimeoutAction::Drop
            }
        }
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
        // The pointer takes over from the arrow keys: a drag moves the area
        // from where it was pressed, and a held key must not carry the area
        // off once the button is up.
        self.screenshot_overlay_stop_glide();
        let Some(overlay) = &self.screenshots.overlay else {
            return false;
        };
        let pos = (pos.x, pos.y);
        let on_button = overlay.bar.button_at(pos);
        // A selection can start under the rest of the bar, but a click there
        // that just missed a button must not take a picture.
        let missed = overlay.bar.panel.contains(pos) && overlay.machine.mode() != Mode::Area;
        match (button, on_button) {
            (BTN_RIGHT, _) => self.screenshot_overlay_cancel(),
            (BTN_LEFT, Some(Button::Mode(mode))) => {
                self.screenshot_overlay_input(|machine| machine.select_mode(mode));
            }
            (BTN_LEFT, Some(Button::Pointer)) => {
                self.screenshot_overlay_input(|machine| machine.toggle_pointer());
            }
            (BTN_LEFT, Some(Button::Capture)) => self.screenshot_overlay_confirm(),
            (BTN_LEFT, None) if !missed => {
                self.screenshot_overlay_input(|machine| machine.press(pos));
            }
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
            Step::Capture(target) => {
                if let Some(overlay) = self.close_screenshot_overlay() {
                    self.capture_target(&overlay, target);
                }
            }
        }
    }

    /// Areas and screens are cut from the frozen picture. A window is drawn as
    /// it is now, since freezing every window when the overlay opens would
    /// take a picture of each.
    fn capture_target(&mut self, overlay: &Overlay, target: Target) {
        let with_pointer = overlay.machine.with_pointer();
        let (frame, rect) = match target {
            Target::Area(Selection { screen, rect }) => (&overlay.frames[screen], rect),
            Target::Screen(screen) => (&overlay.frames[screen], overlay.frames[screen].area),
            Target::Window(id) => return self.screenshot_window(id, with_pointer),
        };
        self.save_screenshot(frame.crop(rect, with_pointer));
    }

    /// The overlay on `output`, front to back: the bar, the highlight's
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
        elements.extend(overlay.frames[index].elements(overlay.machine.with_pointer()));
        elements
    }

    fn screenshot_bar_element(&mut self, output: &Output) -> Option<SwitcherElement> {
        let overlay = self.screenshots.overlay.as_mut()?;
        if &overlay.bar_output != output {
            return None;
        }
        let geometry = self.space.output_geometry(output)?;
        let scale = output.current_scale().fractional_scale();
        let view = View {
            mode: overlay.machine.mode(),
            with_pointer: overlay.machine.with_pointer(),
            ready: overlay.machine.target().is_some(),
        };
        let key = (view, scale.to_bits());
        if overlay
            .bar_image
            .as_ref()
            .is_none_or(|(drawn, _)| *drawn != key)
        {
            let font = self.screenshots.font.get_or_insert_with(load_font).as_ref();
            let image = overlay.bar.draw(font, view, scale);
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
