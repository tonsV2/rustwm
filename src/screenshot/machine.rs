//! What the screenshot overlay has selected and how the pointer changes it.
//! Pure logic with no Smithay types, so it can be unit tested in isolation.
//! Coordinates are logical and global.

use crate::layout::Rect;

/// How far from a handle's middle a press still takes it.
const HANDLE_REACH: f64 = 12.0;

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

/// The last selected area, for the next time the overlay opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remembered {
    output: String,
    /// Relative to the output.
    rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Area(Selection),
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
    selection: Option<Selection>,
    drag: Option<Drag>,
}

impl Machine {
    pub fn new(screens: Vec<Screen>, remembered: Option<&Remembered>) -> Self {
        let selection = remembered.and_then(|remembered| restore(&screens, remembered));
        Self {
            screens,
            selection,
            drag: None,
        }
    }

    /// The selected area; `None` also while a drag has not covered any yet.
    pub fn selection(&self) -> Option<Selection> {
        self.selection
            .filter(|s| s.rect.width > 0 && s.rect.height > 0)
    }

    pub fn remembered(&self) -> Option<Remembered> {
        let Selection { screen, rect } = self.selection()?;
        let Screen { name, area } = &self.screens[screen];
        Some(Remembered {
            output: name.clone(),
            rect: Rect::new(rect.x - area.x, rect.y - area.y, rect.width, rect.height),
        })
    }

    /// A press on a handle resizes the selection, one inside it moves it, and
    /// one anywhere else starts a new one.
    pub fn press(&mut self, pos: (f64, f64)) -> Step {
        let Some(screen) = self.screens.iter().position(|s| s.area.contains(pos)) else {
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

    pub fn confirm(&self) -> Step {
        match self.selection() {
            Some(selection) => Step::Capture(Target::Area(selection)),
            None => Step::Nothing,
        }
    }

    pub fn cancel(&self) -> Step {
        Step::Cancel
    }
}

/// The remembered area where its output is now, cut to it.
fn restore(screens: &[Screen], remembered: &Remembered) -> Option<Selection> {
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

    fn drag(machine: &mut Machine, from: (f64, f64), to: (f64, f64)) {
        machine.press(from);
        machine.motion(to);
        machine.release(to);
    }

    fn selected(from: (f64, f64), to: (f64, f64)) -> Machine {
        let mut machine = Machine::new(screens(), None);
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
        let mut machine = Machine::new(screens(), None);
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
        assert_eq!(Machine::new(screens(), None).confirm(), Step::Nothing);
        let machine = square();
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
        let restored = |screens| Machine::new(screens, remembered.as_ref()).selection();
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
        assert_eq!(Machine::new(screens(), None).remembered(), None);
    }
}
