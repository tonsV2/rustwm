//! What the screenshot overlay draws over the frozen screen and where: the
//! dimming, the selection's border and handles, and the bar with the modes,
//! the pointer toggle and the capture button. No Smithay, so the geometry can be unit tested in isolation.

use fontdue::Font;

use super::machine::Mode;
use crate::{
    layout::Rect,
    switcher::{ACCENT, BACKGROUND, Canvas, HIGHLIGHT, Image, RADIUS, TEXT_COLOR, TextStyle},
};

// Sizes in logical pixels.
const BORDER: f64 = 2.0;
const HANDLE: f64 = 10.0;
const PADDING: i32 = 12;
const MODE_WIDTH: i32 = 84;
const POINTER_WIDTH: i32 = 112;
const CAPTURE_WIDTH: i32 = 128;
/// Between the modes, the pointer toggle and the capture button.
const GAP: i32 = 16;
const BUTTON_HEIGHT: i32 = 40;
const BUTTON_RADIUS: f32 = 10.0;
const TEXT_SIZE: f32 = 14.0;
const SWITCH_WIDTH: f32 = 32.0;
const SWITCH_HEIGHT: f32 = 18.0;
/// Between the switch and its knob.
const SWITCH_INSET: f32 = 3.0;
/// From the bottom of the output to the bottom of the bar.
const BOTTOM_MARGIN: i32 = 48;

const MODES: [(Mode, &str); 3] = [
    (Mode::Area, "Area"),
    (Mode::Screen, "Screen"),
    (Mode::Window, "Window"),
];

/// Flat rectangles in physical pixels relative to the output. Those not
/// needed are empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shapes {
    pub handles: [Rect; 8],
    pub border: [Rect; 4],
    pub dim: [Rect; 4],
}

/// How the undimmed part of the screen is marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outline {
    /// Handles, and a border outside it that hides nothing of an area.
    Area,
    /// A border inside it, so it also shows on a window filling the screen.
    Window,
    None,
}

/// The shapes on an output of `width` by `height` with `selection`, both in
/// physical pixels, undimmed.
pub fn shapes(
    (width, height): (i32, i32),
    selection: Option<Rect>,
    outline: Outline,
    scale: f64,
) -> Shapes {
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
    let border = (BORDER * scale).round() as i32;
    let (line, inset, size) = match outline {
        Outline::Area => (border, 0, (HANDLE * scale).round() as i32),
        Outline::Window => (border, border, 0),
        Outline::None => (0, 0, 0),
    };
    let inner_height = (h - 2 * inset).max(0);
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
            Rect::new(
                x - line + inset,
                y - line + inset,
                w + 2 * (line - inset),
                line,
            ),
            Rect::new(
                x - line + inset,
                bottom - inset,
                w + 2 * (line - inset),
                line,
            ),
            Rect::new(x - line + inset, y + inset, line, inner_height),
            Rect::new(right - inset, y + inset, line, inner_height),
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

/// The part of `rect` inside `area`.
pub fn intersection(rect: Rect, area: Rect) -> Option<Rect> {
    let left = rect.x.max(area.x);
    let top = rect.y.max(area.y);
    let right = (rect.x + rect.width).min(area.x + area.width);
    let bottom = (rect.y + rect.height).min(area.y + area.height);
    (left < right && top < bottom).then(|| Rect::new(left, top, right - left, bottom - top))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Mode(Mode),
    /// Whether the picture includes the pointer.
    Pointer,
    Capture,
}

/// What the bar shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub mode: Mode,
    pub with_pointer: bool,
    /// Whether there is something to capture, which lights the button up.
    pub ready: bool,
}

/// Where the bar and its buttons are, in logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bar {
    pub panel: Rect,
    modes: [Rect; MODES.len()],
    pointer: Rect,
    capture: Rect,
}

impl Bar {
    /// The bar at the bottom of an output covering `area`.
    pub fn new(area: Rect) -> Self {
        let modes_width = MODES.len() as i32 * MODE_WIDTH;
        let width = modes_width + POINTER_WIDTH + CAPTURE_WIDTH + 2 * (GAP + PADDING);
        let height = BUTTON_HEIGHT + 2 * PADDING;
        let x = area.x + (area.width - width) / 2;
        let y = area.y + (area.height - BOTTOM_MARGIN - height).max(0);
        let button = |x: i32, width: i32| Rect::new(x, y + PADDING, width, BUTTON_HEIGHT);
        let modes_x = x + PADDING;
        let pointer_x = modes_x + modes_width + GAP;
        let capture_x = pointer_x + POINTER_WIDTH + GAP;
        Self {
            panel: Rect::new(x, y, width, height),
            modes: std::array::from_fn(|i| button(modes_x + i as i32 * MODE_WIDTH, MODE_WIDTH)),
            pointer: button(pointer_x, POINTER_WIDTH),
            capture: button(capture_x, CAPTURE_WIDTH),
        }
    }

    pub fn button_at(&self, pos: (f64, f64)) -> Option<Button> {
        let modes = MODES.map(|(mode, _)| Button::Mode(mode));
        modes
            .into_iter()
            .zip(self.modes)
            .chain([
                (Button::Pointer, self.pointer),
                (Button::Capture, self.capture),
            ])
            .find(|(_, rect)| rect.contains(pos))
            .map(|(button, _)| button)
    }

    pub fn draw(&self, font: Option<&Font>, view: View, scale: f64) -> Image {
        let panel = self.panel;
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
        let placed = |rect: Rect| {
            let x = (rect.x - panel.x) as f32 * s;
            let y = (rect.y - panel.y) as f32 * s;
            (x, y, rect.width as f32 * s, rect.height as f32 * s)
        };
        let label = |canvas: &mut Canvas, text: &str, (x, y, w, h): (f32, f32, f32, f32)| {
            if let Some(font) = font {
                let style = TextStyle {
                    size: TEXT_SIZE * s,
                    color: TEXT_COLOR,
                };
                canvas.centred_text(font, text, style, x + w / 2.0, w, y + h / 2.0);
            }
        };

        for ((mode, name), rect) in MODES.into_iter().zip(self.modes) {
            let rect = placed(rect);
            if mode == view.mode {
                canvas.rounded_rect(rect, BUTTON_RADIUS * s, HIGHLIGHT);
            }
            label(&mut canvas, name, rect);
        }

        let (x, y, w, h) = placed(self.pointer);
        let switch = SWITCH_WIDTH * s;
        draw_switch(&mut canvas, (x, y + h / 2.0), view.with_pointer, s);
        label(&mut canvas, "Pointer", (x + switch, y, w - switch, h));

        let rect = placed(self.capture);
        let color = if view.ready { ACCENT } else { HIGHLIGHT };
        canvas.rounded_rect(rect, BUTTON_RADIUS * s, color);
        label(&mut canvas, "Capture", rect);
        canvas.into_image()
    }
}

/// A switch with its left edge's middle at (`x`, `middle`), at scale `s`.
fn draw_switch(canvas: &mut Canvas, (x, middle): (f32, f32), on: bool, s: f32) {
    let (width, height) = (SWITCH_WIDTH * s, SWITCH_HEIGHT * s);
    let top = middle - height / 2.0;
    let color = if on { ACCENT } else { HIGHLIGHT };
    canvas.rounded_rect((x, top, width, height), height / 2.0, color);
    let inset = SWITCH_INSET * s;
    let knob = height - 2.0 * inset;
    let knob_x = if on {
        x + width - inset - knob
    } else {
        x + inset
    };
    canvas.rounded_rect((knob_x, top + inset, knob, knob), knob / 2.0, TEXT_COLOR);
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
            let dim = shapes(SCREEN, selection, Outline::Area, 1.0).dim;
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
        let border = shapes(SCREEN, Some(selection), Outline::Area, 1.5).border;
        for (x, y) in (30..40).flat_map(|y| (20..60).map(move |x| (x, y))) {
            assert_eq!(covering(&border, x, y), 0);
        }
        for (x, y) in [(17, 27), (19, 29), (60, 40), (62, 42), (40, 27), (62, 35)] {
            assert_eq!(covering(&border, x, y), 1, "{x},{y}");
        }
        assert_eq!(covering(&border, 63, 35), 0);
    }

    #[test]
    fn a_window_filling_the_screen_has_a_border_inside_it() {
        let whole = Some(Rect::new(0, 0, 100, 80));
        let border = shapes(SCREEN, whole, Outline::Window, 1.0).border;
        for (x, y) in (0..80).flat_map(|y| (0..100).map(move |x| (x, y))) {
            let edge = !(2..98).contains(&x) || !(2..78).contains(&y);
            assert_eq!(covering(&border, x, y), usize::from(edge), "{x},{y}");
        }
        let border = shapes(SCREEN, whole, Outline::None, 1.0).border;
        assert!(
            border
                .iter()
                .all(|line| line.width == 0 || line.height == 0)
        );
    }

    #[test]
    fn handles_are_centred_on_corners_and_edges() {
        let selection = Some(Rect::new(20, 30, 40, 10));
        let handles = shapes(SCREEN, selection, Outline::Area, 1.0).handles;
        assert_eq!(handles[0], Rect::new(15, 25, 10, 10));
        assert_eq!(handles[1], Rect::new(35, 25, 10, 10));
        assert_eq!(handles[4], Rect::new(55, 35, 10, 10));
        for (selection, outline) in [(None, Outline::Area), (selection, Outline::Window)] {
            let handles = shapes(SCREEN, selection, outline, 1.0).handles;
            assert!(handles.iter().all(|h| h.width == 0));
        }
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
    fn a_window_over_two_outputs_shows_a_part_on_each() {
        let window = Rect::new(900, -10, 300, 100);
        let part = |x| intersection(window, Rect::new(x, 0, 1000, 800));
        assert_eq!(part(0), Some(Rect::new(900, 0, 100, 90)));
        assert_eq!(part(1000), Some(Rect::new(1000, 0, 200, 90)));
        assert_eq!(part(1200), None);
    }

    #[test]
    fn every_button_is_hit_where_it_is_drawn() {
        let bar = Bar::new(Rect::new(1000, 0, 1280, 800));
        assert_eq!(bar.panel, Rect::new(1366, 688, 548, 64));
        let at = |x: i32| bar.button_at((x as f64, 720.0));
        for (first, last, button) in [
            (1378, 1461, Button::Mode(Mode::Area)),
            (1462, 1545, Button::Mode(Mode::Screen)),
            (1546, 1629, Button::Mode(Mode::Window)),
            (1646, 1757, Button::Pointer),
            (1774, 1901, Button::Capture),
        ] {
            assert_eq!(at(first), Some(button));
            assert_eq!(at(last), Some(button));
        }
        for gap in [1377, 1630, 1645, 1758, 1773, 1902] {
            assert_eq!(at(gap), None, "{gap}");
        }
        assert_eq!(bar.button_at((1400.0, 699.0)), None);
        assert_eq!(bar.button_at((1400.0, 740.0)), None);
    }

    #[test]
    fn the_bar_shows_the_mode_the_toggle_and_whether_it_is_ready() {
        let bar = Bar::new(Rect::new(0, 0, 1280, 800));
        let view = View {
            mode: Mode::Area,
            with_pointer: false,
            ready: false,
        };
        let image = |view| {
            let image = bar.draw(None, view, 1.5);
            assert_eq!((image.width, image.height), (822, 96));
            image.pixels
        };
        let views = [
            view,
            View {
                mode: Mode::Window,
                ..view
            },
            View {
                with_pointer: true,
                ..view
            },
            View {
                ready: true,
                ..view
            },
        ];
        for (i, &a) in views.iter().enumerate() {
            for &b in &views[i + 1..] {
                assert!(image(a) != image(b), "{a:?} {b:?}");
            }
        }
    }
}
