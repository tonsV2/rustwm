//! What the screenshot overlay has selected and how the pointer changes it.
//! Pure logic with no Smithay types, so it can be unit tested in isolation.
//! Coordinates are logical and global.

use serde::Serialize;

use crate::{
    focus::WindowId,
    layout::{Direction, Rect},
};

/// How far from a handle's middle a press still takes it.
const HANDLE_REACH: f64 = 12.0;

/// How far an arrow key moves the area, alone and with Shift.
const NUDGE: i32 = 1;
const FAR_NUDGE: i32 = 10;

/// An output the overlay covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    pub name: String,
    pub area: Rect,
}

/// An area of the screen with this index in the list the machine was made
/// with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub screen: usize,
    pub rect: Rect,
}

/// What the overlay captures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Area,
    /// The output under the pointer.
    Screen,
    /// The window under the pointer.
    Window,
}

/// What the overlay was last set to, for the next time it opens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Remembered {
    mode: Mode,
    with_pointer: bool,
    area: Option<RememberedArea>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RememberedArea {
    output: String,
    /// Relative to the output.
    rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Area(Selection),
    /// The index of the screen in the list the machine was made with.
    Screen(usize),
    Window(WindowId),
}

/// What the caller has to do after an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    Redraw,
    Capture(Target),
    Cancel,
}

/// The first or the last edge along an axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Start,
    End,
}

/// The edges a drag moves: two at a corner, one at an edge's middle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Handle {
    x: Option<Side>,
    y: Option<Side>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Move,
    Resize(Handle),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Drag {
    press: (i32, i32),
    /// The selection the drag changes; empty for a new one.
    start: Selection,
    change: Change,
    /// What was selected before the press, kept when the drag comes to
    /// nothing.
    previous: Option<Selection>,
}

#[derive(Debug)]
pub struct Machine {
    screens: Vec<Screen>,
    /// Topmost first.
    windows: Vec<(WindowId, Rect)>,
    mode: Mode,
    /// The last mode the user picked or took a picture in.
    last_mode: Mode,
    /// Whether the picture includes the pointer.
    with_pointer: bool,
    pointer: (f64, f64),
    selection: Option<Selection>,
    drag: Option<Drag>,
}

impl Machine {
    /// `windows` are those on the screen, topmost first.
    pub fn new(
        screens: Vec<Screen>,
        windows: Vec<(WindowId, Rect)>,
        remembered: &Remembered,
        pointer: (f64, f64),
    ) -> Self {
        let area = remembered.area.as_ref();
        let selection = area.and_then(|area| restore(&screens, area));
        Self {
            screens,
            windows,
            mode: remembered.mode,
            last_mode: remembered.mode,
            with_pointer: remembered.with_pointer,
            pointer,
            selection,
            drag: None,
        }
    }

    /// Area mode for this time only, unless a picture is taken in it.
    pub fn start_in_area(&mut self) {
        self.mode = Mode::Area;
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn with_pointer(&self) -> bool {
        self.with_pointer
    }

    /// The selected area; `None` also while a drag has not covered any yet.
    pub fn selection(&self) -> Option<Selection> {
        self.selection
            .filter(|s| s.rect.width > 0 && s.rect.height > 0)
    }

    pub fn remembered(&self) -> Remembered {
        let area = self.selection().map(|Selection { screen, rect }| {
            let Screen { name, area } = &self.screens[screen];
            RememberedArea {
                output: name.clone(),
                rect: Rect::new(rect.x - area.x, rect.y - area.y, rect.width, rect.height),
            }
        });
        Remembered {
            mode: self.last_mode,
            with_pointer: self.with_pointer,
            area,
        }
    }

    /// What confirming captures.
    pub fn target(&self) -> Option<Target> {
        match self.mode {
            Mode::Area => self.selection().map(Target::Area),
            Mode::Screen => self.screen_at(self.pointer).map(Target::Screen),
            Mode::Window => self
                .windows
                .iter()
                .find(|(_, rect)| rect.contains(self.pointer))
                .map(|&(id, _)| Target::Window(id)),
        }
    }

    /// The part of the screen not dimmed: the target's.
    pub fn highlight(&self) -> Option<Rect> {
        match self.target()? {
            Target::Area(selection) => Some(selection.rect),
            Target::Screen(screen) => Some(self.screens[screen].area),
            Target::Window(target) => self
                .windows
                .iter()
                .find(|(id, _)| *id == target)
                .map(|&(_, rect)| rect),
        }
    }

    fn screen_at(&self, pos: (f64, f64)) -> Option<usize> {
        self.screens.iter().position(|s| s.area.contains(pos))
    }

    pub fn select_mode(&mut self, mode: Mode) -> Step {
        self.last_mode = mode;
        if mode == self.mode {
            return Step::Nothing;
        }
        self.drag = None;
        self.mode = mode;
        Step::Redraw
    }

    pub fn toggle_pointer(&mut self) -> Step {
        self.with_pointer = !self.with_pointer;
        Step::Redraw
    }

    /// A press on a screen or window captures it in those modes.
    pub fn press(&mut self, pos: (f64, f64)) -> Step {
        self.pointer = pos;
        match self.mode {
            Mode::Area => self.start_drag(pos),
            Mode::Screen | Mode::Window => self.confirm(),
        }
    }

    /// A press on a handle resizes the selection, one inside it moves it, and
    /// one anywhere else starts a new one.
    fn start_drag(&mut self, pos: (f64, f64)) -> Step {
        let Some(screen) = self.screen_at(pos) else {
            return Step::Nothing;
        };
        let press = rounded(pos);
        let previous = self.selection();
        let (start, change) = match previous {
            Some(selection) if let Some(handle) = handle_at(selection.rect, pos) => {
                (selection, Change::Resize(handle))
            }
            Some(selection) if selection.rect.contains(pos) => (selection, Change::Move),
            _ => {
                let area = self.screens[screen].area;
                let x = to_edge(press.0, area.x, area.x + area.width);
                let y = to_edge(press.1, area.y, area.y + area.height);
                let rect = Rect::new(x, y, 0, 0);
                let corner = Handle {
                    x: Some(Side::End),
                    y: Some(Side::End),
                };
                (Selection { screen, rect }, Change::Resize(corner))
            }
        };
        self.drag = Some(Drag {
            press,
            start,
            change,
            previous,
        });
        Step::Nothing
    }

    pub fn motion(&mut self, pos: (f64, f64)) -> Step {
        let before = self.target();
        self.pointer = pos;
        match self.mode {
            Mode::Area => self.drag_to(pos),
            Mode::Screen | Mode::Window if self.target() != before => Step::Redraw,
            Mode::Screen | Mode::Window => Step::Nothing,
        }
    }

    fn drag_to(&mut self, pos: (f64, f64)) -> Step {
        let Some(drag) = self.drag else {
            return Step::Nothing;
        };
        let pos = rounded(pos);
        let Selection { screen, rect } = drag.start;
        let area = self.screens[screen].area;
        let dragged = |rect| Some(Selection { screen, rect });
        let selection = match drag.change {
            _ if pos == drag.press => drag.previous,
            Change::Move => dragged(moved(rect, drag.press, pos, area)),
            Change::Resize(handle) => dragged(resized(rect, handle, drag.press, pos, area)),
        };
        if selection == self.selection {
            return Step::Nothing;
        }
        self.selection = selection;
        Step::Redraw
    }

    /// Ends the drag. A click without movement, or a drag that ends with an
    /// empty area, leaves the selection as it was before the press.
    pub fn release(&mut self, pos: (f64, f64)) -> Step {
        let step = self.motion(pos);
        let Some(drag) = self.drag.take() else {
            return Step::Nothing;
        };
        if self.selection().is_none() {
            self.selection = drag.previous;
            return Step::Redraw;
        }
        step
    }

    /// The area the arrow keys can move. A drag goes on from where it
    /// started, so there is none during one.
    pub fn movable(&self) -> Option<Selection> {
        if self.mode != Mode::Area || self.drag.is_some() {
            return None;
        }
        self.selection()
    }

    /// Moves the selected area one step, as a press of an arrow key does.
    pub fn nudge(&mut self, direction: Direction, far: bool) -> Step {
        let distance = if far { FAR_NUDGE } else { NUDGE };
        self.shift(match direction {
            Direction::Left => (-distance, 0),
            Direction::Right => (distance, 0),
            Direction::Up => (0, -distance),
            Direction::Down => (0, distance),
        })
    }

    /// Moves the selected area by `by`, up to the edges of its screen. Each
    /// axis stops at its own edge, so the area slides along one.
    pub fn shift(&mut self, by: (i32, i32)) -> Step {
        let Some(Selection { screen, rect }) = self.movable() else {
            return Step::Nothing;
        };
        let to = moved(rect, (0, 0), by, self.screens[screen].area);
        if to == rect {
            return Step::Nothing;
        }
        self.selection = Some(Selection { screen, rect: to });
        Step::Redraw
    }

    pub fn confirm(&mut self) -> Step {
        let Some(target) = self.target() else {
            return Step::Nothing;
        };
        self.last_mode = self.mode;
        Step::Capture(target)
    }

    pub fn cancel(&self) -> Step {
        Step::Cancel
    }
}

/// The remembered area where its output is now, cut to it.
fn restore(screens: &[Screen], remembered: &RememberedArea) -> Option<Selection> {
    let screen = screens.iter().position(|s| s.name == remembered.output)?;
    let area = screens[screen].area;
    let rect = remembered.rect;
    let width = rect.width.min(area.width - rect.x);
    let height = rect.height.min(area.height - rect.y);
    (width > 0 && height > 0).then(|| Selection {
        screen,
        rect: Rect::new(area.x + rect.x, area.y + rect.y, width, height),
    })
}

fn rounded((x, y): (f64, f64)) -> (i32, i32) {
    (x.round() as i32, y.round() as i32)
}

/// The handle nearest to `pos` within reach.
fn handle_at(rect: Rect, pos: (f64, f64)) -> Option<Handle> {
    let sides = [Some(Side::Start), None, Some(Side::End)];
    let place = |side: Option<Side>, start: i32, length: i32| match side {
        Some(Side::Start) => start as f64,
        None => start as f64 + length as f64 / 2.0,
        Some(Side::End) => (start + length) as f64,
    };
    let distance = |handle: Handle| {
        let x = place(handle.x, rect.x, rect.width);
        let y = place(handle.y, rect.y, rect.height);
        (pos.0 - x).hypot(pos.1 - y)
    };
    sides
        .into_iter()
        .flat_map(|x| sides.map(|y| Handle { x, y }))
        .filter(|handle| handle.x.is_some() || handle.y.is_some())
        .filter(|&handle| distance(handle) <= HANDLE_REACH)
        .min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
}

/// `at`, or the bound it touches. The pointer stops on the last pixel, one
/// short of the output's end, so without this a drag could never take in the
/// last row and column.
fn to_edge(at: i32, start: i32, end: i32) -> i32 {
    if at >= end - 1 { end } else { at.max(start) }
}

fn moved(rect: Rect, press: (i32, i32), pos: (i32, i32), area: Rect) -> Rect {
    let along = |at: i32, by: i32, length: i32, start: i32, room: i32| {
        (at + by).clamp(start, start + room - length)
    };
    Rect {
        x: along(rect.x, pos.0 - press.0, rect.width, area.x, area.width),
        y: along(rect.y, pos.1 - press.1, rect.height, area.y, area.height),
        ..rect
    }
}

fn resized(rect: Rect, handle: Handle, press: (i32, i32), pos: (i32, i32), area: Rect) -> Rect {
    let (left, right) = resized_span(
        (rect.x, rect.x + rect.width),
        handle.x,
        (press.0, pos.0),
        (area.x, area.x + area.width),
    );
    let (top, bottom) = resized_span(
        (rect.y, rect.y + rect.height),
        handle.y,
        (press.1, pos.1),
        (area.y, area.y + area.height),
    );
    Rect::new(left, top, right - left, bottom - top)
}

/// The span with its `side` dragged from `press` to `pos` inside `bounds`,
/// turned round when it was dragged past the other side.
fn resized_span(
    (start, end): (i32, i32),
    side: Option<Side>,
    (press, pos): (i32, i32),
    bounds: (i32, i32),
) -> (i32, i32) {
    let dragged = |edge: i32| {
        let pos = to_edge(pos, bounds.0, bounds.1);
        if pos == bounds.0 || pos == bounds.1 {
            return pos;
        }
        (edge + pos - to_edge(press, bounds.0, bounds.1)).clamp(bounds.0, bounds.1)
    };
    let (start, end) = match side {
        None => (start, end),
        Some(Side::Start) => (dragged(start), end),
        Some(Side::End) => (start, dragged(end)),
    };
    (start.min(end), start.max(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screens() -> Vec<Screen> {
        vec![
            Screen {
                name: "one".into(),
                area: Rect::new(0, 0, 1000, 800),
            },
            Screen {
                name: "two".into(),
                area: Rect::new(1000, 0, 500, 400),
            },
        ]
    }

    fn machine() -> Machine {
        opened(&Remembered::default())
    }

    /// With window 1 partly covering window 2, which reaches onto the second
    /// screen.
    fn opened(remembered: &Remembered) -> Machine {
        let windows = vec![
            (WindowId(1), Rect::new(0, 0, 500, 800)),
            (WindowId(2), Rect::new(400, 100, 700, 200)),
        ];
        Machine::new(screens(), windows, remembered, (450.0, 150.0))
    }

    fn drag(machine: &mut Machine, from: (f64, f64), to: (f64, f64)) {
        machine.press(from);
        machine.motion(to);
        machine.release(to);
    }

    fn selected(from: (f64, f64), to: (f64, f64)) -> Machine {
        let mut machine = machine();
        drag(&mut machine, from, to);
        machine
    }

    fn rect(machine: &Machine) -> Rect {
        machine.selection().unwrap().rect
    }

    /// 200x200 at 300,300.
    fn square() -> Machine {
        selected((300.0, 300.0), (500.0, 500.0))
    }

    #[test]
    fn a_drag_selects_an_area() {
        let mut machine = machine();
        assert_eq!(machine.press((200.0, 200.0)), Step::Nothing);
        assert_eq!(machine.motion((600.0, 500.0)), Step::Redraw);
        assert_eq!(machine.motion((600.0, 500.0)), Step::Nothing);
        assert_eq!(machine.release((600.0, 500.0)), Step::Nothing);
        assert_eq!(rect(&machine), Rect::new(200, 200, 400, 300));
        assert_eq!(machine.motion((700.0, 700.0)), Step::Nothing);
        assert_eq!(rect(&machine), Rect::new(200, 200, 400, 300));
    }

    #[test]
    fn a_drag_up_and_left_selects_the_same_area() {
        let machine = selected((600.0, 500.0), (200.0, 200.0));
        assert_eq!(rect(&machine), Rect::new(200, 200, 400, 300));
    }

    #[test]
    fn an_area_stays_on_the_output_it_started_on() {
        let machine = selected((900.0, 700.0), (1300.0, 100.0));
        assert_eq!(
            machine.selection(),
            Some(Selection {
                screen: 0,
                rect: Rect::new(900, 100, 100, 600),
            })
        );
        let machine = selected((1100.0, 100.0), (900.0, 200.0));
        assert_eq!(
            machine.selection(),
            Some(Selection {
                screen: 1,
                rect: Rect::new(1000, 100, 100, 100),
            })
        );
    }

    #[test]
    fn a_drag_between_the_last_pixels_takes_in_the_whole_output() {
        let whole = Rect::new(0, 0, 1000, 800);
        assert_eq!(rect(&selected((0.0, 0.0), (999.0, 799.0))), whole);
        assert_eq!(rect(&selected((999.0, 799.0), (0.0, 0.0))), whole);
        let machine = selected((999.0, 799.0), (900.0, 700.0));
        assert_eq!(rect(&machine), Rect::new(900, 700, 100, 100));
    }

    #[test]
    fn a_press_inside_moves_the_area_up_to_the_edges() {
        let mut machine = square();
        drag(&mut machine, (400.0, 350.0), (450.0, 340.0));
        assert_eq!(rect(&machine), Rect::new(350, 290, 200, 200));
        drag(&mut machine, (400.0, 350.0), (999.0, 799.0));
        assert_eq!(rect(&machine), Rect::new(800, 600, 200, 200));
        drag(&mut machine, (900.0, 650.0), (0.0, 0.0));
        assert_eq!(rect(&machine), Rect::new(0, 0, 200, 200));
    }

    #[test]
    fn every_handle_resizes_its_edges() {
        let cases = [
            ((300.0, 300.0), Rect::new(310, 320, 190, 180)),
            ((400.0, 300.0), Rect::new(300, 320, 200, 180)),
            ((500.0, 300.0), Rect::new(300, 320, 210, 180)),
            ((500.0, 400.0), Rect::new(300, 300, 210, 200)),
            ((500.0, 500.0), Rect::new(300, 300, 210, 220)),
            ((400.0, 500.0), Rect::new(300, 300, 200, 220)),
            ((300.0, 500.0), Rect::new(310, 300, 190, 220)),
            ((300.0, 400.0), Rect::new(310, 300, 190, 200)),
        ];
        for (from, expected) in cases {
            let mut machine = square();
            drag(&mut machine, from, (from.0 + 10.0, from.1 + 20.0));
            assert_eq!(rect(&machine), expected, "{from:?}");
        }
    }

    #[test]
    fn a_handle_pressed_off_its_middle_does_not_jump() {
        let mut machine = square();
        drag(&mut machine, (508.0, 505.0), (509.0, 505.0));
        assert_eq!(rect(&machine), Rect::new(300, 300, 201, 200));
    }

    #[test]
    fn an_edge_dragged_past_the_opposite_one_turns_the_area_round() {
        let mut machine = square();
        drag(&mut machine, (300.0, 400.0), (600.0, 400.0));
        assert_eq!(rect(&machine), Rect::new(500, 300, 100, 200));
    }

    #[test]
    fn a_click_keeps_the_selection() {
        for pos in [(50.0, 50.0), (400.0, 350.0), (505.0, 505.0)] {
            let mut machine = square();
            machine.press(pos);
            machine.release(pos);
            assert_eq!(rect(&machine), Rect::new(300, 300, 200, 200), "{pos:?}");
        }
    }

    #[test]
    fn a_drag_that_comes_to_nothing_keeps_the_selection() {
        let mut machine = square();
        machine.press((50.0, 50.0));
        machine.motion((90.0, 90.0));
        assert_eq!(rect(&machine), Rect::new(50, 50, 40, 40));
        machine.motion((90.0, 50.0));
        assert_eq!(machine.selection(), None);
        assert_eq!(machine.release((90.0, 50.0)), Step::Redraw);
        assert_eq!(rect(&machine), Rect::new(300, 300, 200, 200));
    }

    #[test]
    fn confirm_captures_the_selection_if_there_is_one() {
        assert_eq!(machine().confirm(), Step::Nothing);
        let mut machine = square();
        assert_eq!(
            machine.confirm(),
            Step::Capture(Target::Area(Selection {
                screen: 0,
                rect: Rect::new(300, 300, 200, 200),
            }))
        );
        assert_eq!(machine.cancel(), Step::Cancel);
    }

    #[test]
    fn the_area_is_remembered_with_its_output() {
        let remembered = selected((1100.0, 100.0), (1400.0, 300.0)).remembered();
        let restored =
            |screens| Machine::new(screens, Vec::new(), &remembered, (0.0, 0.0)).selection();
        assert_eq!(
            restored(screens()),
            Some(Selection {
                screen: 1,
                rect: Rect::new(1100, 100, 300, 200),
            })
        );
        let two = |x, width, height| {
            vec![Screen {
                name: "two".into(),
                area: Rect::new(x, 0, width, height),
            }]
        };
        assert_eq!(
            restored(two(0, 200, 150)),
            Some(Selection {
                screen: 0,
                rect: Rect::new(100, 100, 100, 50),
            })
        );
        assert_eq!(restored(two(0, 100, 400)), None);
        assert_eq!(restored(screens()[..1].to_vec()), None);
        assert_eq!(machine().remembered(), Remembered::default());
    }

    #[test]
    fn screen_mode_captures_the_screen_under_the_pointer() {
        let mut machine = machine();
        assert_eq!(machine.select_mode(Mode::Screen), Step::Redraw);
        assert_eq!(machine.select_mode(Mode::Screen), Step::Nothing);
        assert_eq!(machine.highlight(), Some(Rect::new(0, 0, 1000, 800)));
        assert_eq!(machine.confirm(), Step::Capture(Target::Screen(0)));
        assert_eq!(machine.motion((999.0, 300.0)), Step::Nothing);
        assert_eq!(machine.motion((1000.0, 300.0)), Step::Redraw);
        assert_eq!(machine.highlight(), Some(Rect::new(1000, 0, 500, 400)));
        assert_eq!(
            machine.press((1200.0, 300.0)),
            Step::Capture(Target::Screen(1))
        );
    }

    #[test]
    fn window_mode_captures_the_topmost_window_under_the_pointer() {
        let mut machine = machine();
        machine.select_mode(Mode::Window);
        assert_eq!(
            machine.confirm(),
            Step::Capture(Target::Window(WindowId(1)))
        );
        assert_eq!(machine.motion((499.0, 150.0)), Step::Nothing);
        assert_eq!(machine.motion((500.0, 150.0)), Step::Redraw);
        assert_eq!(machine.highlight(), Some(Rect::new(400, 100, 700, 200)));
        assert_eq!(
            machine.press((1050.0, 150.0)),
            Step::Capture(Target::Window(WindowId(2)))
        );
        assert_eq!(machine.motion((1050.0, 350.0)), Step::Redraw);
        assert_eq!(machine.highlight(), None);
        assert_eq!(machine.press((1050.0, 350.0)), Step::Nothing);
        assert_eq!(machine.confirm(), Step::Nothing);
    }

    #[test]
    fn the_arrow_keys_move_the_area_up_to_the_screens_edges() {
        let mut machine = square();
        assert_eq!(machine.nudge(Direction::Right, false), Step::Redraw);
        assert_eq!(machine.nudge(Direction::Down, true), Step::Redraw);
        assert_eq!(rect(&machine), Rect::new(301, 310, 200, 200));
        assert_eq!(machine.nudge(Direction::Left, false), Step::Redraw);
        assert_eq!(machine.nudge(Direction::Up, true), Step::Redraw);
        assert_eq!(rect(&machine), Rect::new(300, 300, 200, 200));

        for (direction, edge) in [
            (Direction::Left, (0, 300)),
            (Direction::Up, (0, 0)),
            (Direction::Right, (800, 0)),
            (Direction::Down, (800, 600)),
        ] {
            while machine.nudge(direction, true) == Step::Redraw {}
            assert_eq!(rect(&machine), Rect::new(edge.0, edge.1, 200, 200));
        }
    }

    #[test]
    fn the_area_slides_along_an_edge() {
        let mut machine = square();
        assert_eq!(machine.shift((600, 50)), Step::Redraw);
        assert_eq!(rect(&machine), Rect::new(800, 350, 200, 200));
        assert_eq!(machine.shift((30, 30)), Step::Redraw);
        assert_eq!(rect(&machine), Rect::new(800, 380, 200, 200));
        assert_eq!(machine.shift((30, 900)), Step::Redraw);
        assert_eq!(rect(&machine), Rect::new(800, 600, 200, 200));
        assert_eq!(machine.shift((30, 30)), Step::Nothing);
        assert_eq!(machine.shift((0, 0)), Step::Nothing);
    }

    #[test]
    fn the_arrow_keys_do_nothing_without_an_area_to_move() {
        let mut machine = machine();
        assert_eq!(machine.movable(), None);
        assert_eq!(machine.nudge(Direction::Left, false), Step::Nothing);

        let mut machine = square();
        machine.press((400.0, 400.0));
        machine.motion((410.0, 400.0));
        assert_eq!(machine.movable(), None);
        assert_eq!(machine.nudge(Direction::Down, false), Step::Nothing);
        assert_eq!(machine.shift((5, 5)), Step::Nothing);
        machine.release((410.0, 400.0));
        assert_eq!(rect(&machine), Rect::new(310, 300, 200, 200));

        machine.select_mode(Mode::Window);
        assert_eq!(machine.movable(), None);
        assert_eq!(machine.nudge(Direction::Left, false), Step::Nothing);
        machine.select_mode(Mode::Area);
        assert!(machine.movable().is_some());
        assert_eq!(rect(&machine), Rect::new(310, 300, 200, 200));
    }

    #[test]
    fn changing_the_mode_keeps_the_area() {
        let mut machine = square();
        machine.select_mode(Mode::Window);
        drag(&mut machine, (900.0, 700.0), (950.0, 750.0));
        assert_eq!(machine.highlight(), None);
        machine.select_mode(Mode::Area);
        assert_eq!(machine.highlight(), Some(Rect::new(300, 300, 200, 200)));
    }

    #[test]
    fn starting_in_area_mode_is_remembered_once_it_is_used() {
        let mut machine = square();
        machine.select_mode(Mode::Screen);
        let remembered = machine.remembered();
        let next_mode = |change: fn(&mut Machine)| {
            let mut machine = opened(&remembered);
            machine.start_in_area();
            assert_eq!(machine.mode(), Mode::Area);
            change(&mut machine);
            opened(&machine.remembered()).mode()
        };
        assert_eq!(next_mode(|_| {}), Mode::Screen);
        assert_eq!(
            next_mode(|m| drag(m, (10.0, 10.0), (50.0, 50.0))),
            Mode::Screen
        );
        assert_eq!(
            next_mode(|m| {
                m.confirm();
            }),
            Mode::Area
        );
        assert_eq!(
            next_mode(|m| {
                m.select_mode(Mode::Area);
            }),
            Mode::Area
        );
        assert_eq!(
            next_mode(|m| {
                m.select_mode(Mode::Window);
            }),
            Mode::Window
        );
    }

    #[test]
    fn the_mode_and_the_pointer_toggle_are_remembered() {
        let mut machine = square();
        assert_eq!(
            (machine.mode(), machine.with_pointer()),
            (Mode::Area, false)
        );
        machine.select_mode(Mode::Window);
        assert_eq!(machine.toggle_pointer(), Step::Redraw);
        let mut machine = opened(&machine.remembered());
        assert_eq!(
            (machine.mode(), machine.with_pointer()),
            (Mode::Window, true)
        );
        machine.select_mode(Mode::Area);
        assert_eq!(rect(&machine), Rect::new(300, 300, 200, 200));
        machine.toggle_pointer();
        assert!(!machine.with_pointer());
    }
}
