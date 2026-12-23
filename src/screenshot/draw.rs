//! What the screenshot overlay draws over the frozen screen and where: the
//! dimming, the selection's border and handles, and the bar with the capture
//! button. No Smithay, so the geometry can be unit tested in isolation.

use fontdue::Font;

use crate::{
    layout::Rect,
    switcher::{ACCENT, BACKGROUND, Canvas, HIGHLIGHT, Image, RADIUS, TEXT_COLOR, TextStyle},
};

// Sizes in logical pixels.
const BORDER: f64 = 2.0;
const HANDLE: f64 = 10.0;
const PADDING: i32 = 12;
const BUTTON_WIDTH: i32 = 128;
const BUTTON_HEIGHT: i32 = 40;
const BUTTON_RADIUS: f32 = 10.0;
const TEXT_SIZE: f32 = 14.0;
/// From the bottom of the output to the bottom of the bar.
const BOTTOM_MARGIN: i32 = 48;

const CAPTURE: &str = "Capture";

/// Flat rectangles in physical pixels relative to the output. Those not
/// needed are empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shapes {
    pub handles: [Rect; 8],
    pub border: [Rect; 4],
    pub dim: [Rect; 4],
}

/// The shapes on an output of `width` by `height` with `selection`, both in
/// physical pixels, undimmed. The border is outside the selection, so it
/// hides nothing of what is captured.
pub fn shapes((width, height): (i32, i32), selection: Option<Rect>, scale: f64) -> Shapes {
    let none = Rect::new(0, 0, 0, 0);
    let Some(Rect {
        x,
        y,
        width: w,
        height: h,
    }) = selection
    else {
        return Shapes {
            handles: [none; 8],
            border: [none; 4],
            dim: [Rect::new(0, 0, width, height), none, none, none],
        };
    };
    let (right, bottom) = (x + w, y + h);
    let line = (BORDER * scale).round() as i32;
    let size = (HANDLE * scale).round() as i32;
    let handle = |x: i32, y: i32| Rect::new(x - size / 2, y - size / 2, size, size);
    let (middle_x, middle_y) = (x + w / 2, y + h / 2);
    Shapes {
        handles: [
            handle(x, y),
            handle(middle_x, y),
            handle(right, y),
            handle(right, middle_y),
            handle(right, bottom),
            handle(middle_x, bottom),
            handle(x, bottom),
            handle(x, middle_y),
        ],
        border: [
            Rect::new(x - line, y - line, w + 2 * line, line),
            Rect::new(x - line, bottom, w + 2 * line, line),
            Rect::new(x - line, y, line, h),
            Rect::new(right, y, line, h),
        ],
        dim: [
            Rect::new(0, 0, width, y),
            Rect::new(0, bottom, width, height - bottom),
            Rect::new(0, y, x, h),
            Rect::new(right, y, width - right, h),
        ],
    }
}

/// `rect`, inside the output covering `area`, in the physical pixels of that
/// output's picture of `width` by `height`. An edge on the output's own edge
/// is the picture's edge, also where the logical size was rounded.
pub fn to_physical(rect: Rect, area: Rect, scale: f64, (width, height): (i32, i32)) -> Rect {
    let edge = |at: i32, length: i32, pixels: i32| {
        if at >= length {
            pixels
        } else {
            ((at as f64 * scale).round() as i32).clamp(0, pixels)
        }
    };
    let (x, y) = (rect.x - area.x, rect.y - area.y);
    let left = edge(x, area.width, width);
    let top = edge(y, area.height, height);
    let right = edge(x + rect.width, area.width, width);
    let bottom = edge(y + rect.height, area.height, height);
    Rect::new(left, top, right - left, bottom - top)
}

/// Where the bar and its button are, in logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bar {
    pub panel: Rect,
    capture: Rect,
}

/// What is under the pointer on the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Capture,
    Panel,
}

impl Bar {
    /// The bar at the bottom of an output covering `area`.
    pub fn new(area: Rect) -> Self {
        let width = BUTTON_WIDTH + 2 * PADDING;
        let height = BUTTON_HEIGHT + 2 * PADDING;
        let x = area.x + (area.width - width) / 2;
        let y = area.y + (area.height - BOTTOM_MARGIN - height).max(0);
        Self {
            panel: Rect::new(x, y, width, height),
            capture: Rect::new(x + PADDING, y + PADDING, BUTTON_WIDTH, BUTTON_HEIGHT),
        }
    }

    pub fn hit(&self, pos: (f64, f64)) -> Option<Hit> {
        if self.capture.contains(pos) {
            Some(Hit::Capture)
        } else if self.panel.contains(pos) {
            Some(Hit::Panel)
        } else {
            None
        }
    }

    /// Draws the bar at `scale`; `ready` lights the button up.
    pub fn draw(&self, font: Option<&Font>, ready: bool, scale: f64) -> Image {
        let Bar { panel, capture } = self;
        let width = (panel.width as f64 * scale).round() as i32;
        let height = (panel.height as f64 * scale).round() as i32;
        let mut canvas = Canvas::new(width, height);
        // Scale from logical to image pixels, exact for this image's size.
        let s = width as f32 / panel.width as f32;
        canvas.rounded_rect(
            (0.0, 0.0, width as f32, height as f32),
            RADIUS * s,
            BACKGROUND,
        );
        let x = (capture.x - panel.x) as f32 * s;
        let y = (capture.y - panel.y) as f32 * s;
        let (w, h) = (capture.width as f32 * s, capture.height as f32 * s);
        let color = if ready { ACCENT } else { HIGHLIGHT };
        canvas.rounded_rect((x, y, w, h), BUTTON_RADIUS * s, color);
        if let Some(font) = font {
            let style = TextStyle {
                size: TEXT_SIZE * s,
                color: TEXT_COLOR,
            };
            canvas.centred_text(font, CAPTURE, style, x + w / 2.0, w, y + h / 2.0);
        }
        canvas.into_image()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: (i32, i32) = (100, 80);

    fn covering(rects: &[Rect], x: i32, y: i32) -> usize {
        let pos = (x as f64, y as f64);
        rects.iter().filter(|rect| rect.contains(pos)).count()
    }

    #[test]
    fn the_dimming_covers_all_but_the_selection_once() {
        let selections = [
            None,
            Some(Rect::new(20, 30, 40, 10)),
            Some(Rect::new(0, 0, 100, 80)),
            Some(Rect::new(0, 50, 30, 30)),
            Some(Rect::new(70, 0, 30, 20)),
        ];
        for selection in selections {
            let dim = shapes(SCREEN, selection, 1.0).dim;
            for (x, y) in (0..SCREEN.1).flat_map(|y| (0..SCREEN.0).map(move |x| (x, y))) {
                let selected = selection.is_some_and(|s| covering(&[s], x, y) == 1);
                let expected = usize::from(!selected);
                assert_eq!(covering(&dim, x, y), expected, "{selection:?} {x},{y}");
            }
        }
    }

    #[test]
    fn the_border_surrounds_the_selection_without_covering_it() {
        let selection = Rect::new(20, 30, 40, 10);
        let border = shapes(SCREEN, Some(selection), 1.5).border;
        for (x, y) in (30..40).flat_map(|y| (20..60).map(move |x| (x, y))) {
            assert_eq!(covering(&border, x, y), 0);
        }
        for (x, y) in [(17, 27), (19, 29), (60, 40), (62, 42), (40, 27), (62, 35)] {
            assert_eq!(covering(&border, x, y), 1, "{x},{y}");
        }
        assert_eq!(covering(&border, 63, 35), 0);
    }

    #[test]
    fn handles_are_centred_on_corners_and_edges() {
        let handles = shapes(SCREEN, Some(Rect::new(20, 30, 40, 10)), 1.0).handles;
        assert_eq!(handles[0], Rect::new(15, 25, 10, 10));
        assert_eq!(handles[1], Rect::new(35, 25, 10, 10));
        assert_eq!(handles[4], Rect::new(55, 35, 10, 10));
        assert!(
            shapes(SCREEN, None, 1.0)
                .handles
                .iter()
                .all(|h| h.width == 0)
        );
    }

    #[test]
    fn physical_edges_are_rounded_one_by_one() {
        let area = Rect::new(0, 0, 1280, 720);
        let at = |rect| to_physical(rect, area, 1.5, (1920, 1080));
        assert_eq!(
            at(Rect::new(200, 200, 400, 300)),
            Rect::new(300, 300, 600, 450)
        );
        // Neighbours share an edge: 1.5 rounds to 2 for both.
        assert_eq!(at(Rect::new(0, 0, 1, 1)), Rect::new(0, 0, 2, 2));
        assert_eq!(at(Rect::new(1, 1, 1, 1)), Rect::new(2, 2, 1, 1));
    }

    #[test]
    fn the_whole_output_is_the_whole_picture() {
        // 2560x1440 at 1.5 is 1706.67 logical pixels wide, rounded up.
        let area = Rect::new(100, 0, 1707, 960);
        let picture = (2560, 1440);
        assert_eq!(
            to_physical(area, area, 1.5, picture),
            Rect::new(0, 0, 2560, 1440)
        );
        // 1.25 leaves the rounded size short of the picture.
        let area = Rect::new(0, 0, 1097, 960);
        assert_eq!(to_physical(area, area, 1.25, (1372, 1200)).width, 1372);
    }

    #[test]
    fn hits_on_the_bar() {
        let bar = Bar::new(Rect::new(1000, 0, 1280, 800));
        assert_eq!(bar.hit((1640.0, 720.0)), Some(Hit::Capture));
        let Rect { x, y, .. } = bar.panel;
        assert_eq!(bar.hit((x as f64 + 2.0, y as f64 + 2.0)), Some(Hit::Panel));
        assert_eq!(bar.hit((x as f64 - 1.0, y as f64)), None);
        assert_eq!(bar.hit((1640.0, 780.0)), None);
    }

    #[test]
    fn the_button_lights_up_when_there_is_something_to_capture() {
        let bar = Bar::new(Rect::new(0, 0, 1280, 800));
        let pixel = |ready| {
            let image = bar.draw(None, ready, 1.5);
            assert_eq!((image.width, image.height), (228, 96));
            let i = ((image.height / 2 * image.width + image.width / 2) * 4) as usize;
            image.pixels[i..i + 4].to_vec()
        };
        assert_ne!(pixel(true), pixel(false));
    }
}
