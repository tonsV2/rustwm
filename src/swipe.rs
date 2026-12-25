//! Three-finger touchpad swipes: recognising one and what it does. No
//! Smithay types, so it can be unit tested in isolation.

use crate::{desktops::Desktop, keyboard::Action, layout::Direction};

pub const FINGERS: u32 = 3;

/// How far the fingers move before a swipe counts: about 9.5 mm. libinput's
/// unaccelerated units are 1000 dpi slowed down by its touchpad factor, 10.5
/// to a millimetre, whatever the touchpad's resolution and the finger speed.
/// Short enough for a flick, since speed is not looked at, and well above
/// the jitter of resting fingers.
pub const DISTANCE: f64 = 100.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SwipeInput {
    Begin {
        fingers: u32,
    },
    /// The movement since the last event, positive to the right and down.
    Update {
        dx: f64,
        dy: f64,
    },
    /// The fingers were lifted or the gesture was cancelled.
    End,
}

/// Recognises a swipe while the fingers still move, at most once per
/// gesture.
#[derive(Debug, Default)]
pub struct Swipe(Phase);

#[derive(Debug, Default)]
enum Phase {
    #[default]
    Idle,
    Moving {
        x: f64,
        y: f64,
    },
    /// The gesture has had its effect; the rest of it does nothing.
    Done,
}

impl Swipe {
    /// The way the fingers moved, once they have moved far enough.
    pub fn input(&mut self, input: SwipeInput) -> Option<Direction> {
        match input {
            SwipeInput::Begin { fingers: FINGERS } => {
                self.0 = Phase::Moving { x: 0.0, y: 0.0 };
                None
            }
            SwipeInput::Begin { .. } | SwipeInput::End => {
                self.0 = Phase::Idle;
                None
            }
            SwipeInput::Update { dx, dy } => self.update(dx, dy),
        }
    }

    fn update(&mut self, dx: f64, dy: f64) -> Option<Direction> {
        let Phase::Moving { x, y } = &mut self.0 else {
            return None;
        };
        *x += dx;
        *y += dy;
        let (x, y) = (*x, *y);
        if x.abs().max(y.abs()) < DISTANCE {
            return None;
        }
        self.0 = Phase::Done;
        Some(if x.abs() > y.abs() {
            if x < 0.0 {
                Direction::Left
            } else {
                Direction::Right
            }
        } else if y < 0.0 {
            Direction::Up
        } else {
            Direction::Down
        })
    }
}

/// What is on screen when a swipe is recognised.
#[derive(Debug, Clone, Copy)]
pub struct Scene {
    /// Something has the input that also keeps the shortcuts from working,
    /// such as the lock screen.
    pub blocked: bool,
    /// A menu of the panel is open in front of the overview.
    pub menu: bool,
    pub overview: bool,
    pub desktop: Desktop,
}

/// Each direction does what its key does: Ctrl+Super+Right for left,
/// Ctrl+Super+Left for right, and the Super tap for up and down.
pub fn action(direction: Direction, scene: Scene) -> Option<Action> {
    if scene.blocked {
        return None;
    }
    match direction {
        Direction::Left | Direction::Right if scene.menu => None,
        Direction::Left => scene.desktop.next().map(Action::SwitchDesktop),
        Direction::Right => scene.desktop.previous().map(Action::SwitchDesktop),
        Direction::Up => (!scene.overview).then_some(Action::ToggleOverview),
        Direction::Down => scene.overview.then_some(Action::CloseOverview),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIRECTIONS: [Direction; 4] = [
        Direction::Left,
        Direction::Right,
        Direction::Up,
        Direction::Down,
    ];

    fn begun(fingers: u32) -> Swipe {
        let mut swipe = Swipe::default();
        assert_eq!(swipe.input(SwipeInput::Begin { fingers }), None);
        swipe
    }

    fn update(swipe: &mut Swipe, dx: f64, dy: f64) -> Option<Direction> {
        swipe.input(SwipeInput::Update { dx, dy })
    }

    #[test]
    fn fires_once_when_the_distance_is_reached() {
        let mut swipe = begun(3);
        assert_eq!(update(&mut swipe, -40.0, 0.0), None);
        assert_eq!(update(&mut swipe, -40.0, 0.0), None);
        assert_eq!(update(&mut swipe, -40.0, 0.0), Some(Direction::Left));
        assert_eq!(update(&mut swipe, -40.0, 0.0), None);
        assert_eq!(update(&mut swipe, -400.0, 0.0), None);
    }

    #[test]
    fn a_short_swipe_does_nothing() {
        let mut swipe = begun(3);
        assert_eq!(update(&mut swipe, 99.0, 0.0), None);
        assert_eq!(swipe.input(SwipeInput::End), None);
        assert_eq!(update(&mut swipe, 99.0, 0.0), None);
    }

    #[test]
    fn a_flick_fires_in_one_update() {
        assert_eq!(update(&mut begun(3), -300.0, 0.0), Some(Direction::Left));
    }

    #[test]
    fn each_direction() {
        for (dx, dy, direction) in [
            (-DISTANCE, 0.0, Direction::Left),
            (DISTANCE, 0.0, Direction::Right),
            (0.0, -DISTANCE, Direction::Up),
            (0.0, DISTANCE, Direction::Down),
        ] {
            assert_eq!(update(&mut begun(3), dx, dy), Some(direction));
        }
    }

    #[test]
    fn other_finger_counts_never_fire() {
        for fingers in [2, 4] {
            assert_eq!(update(&mut begun(fingers), -300.0, 0.0), None);
        }
    }

    #[test]
    fn the_larger_axis_wins() {
        assert_eq!(update(&mut begun(3), 150.0, -200.0), Some(Direction::Up));
        assert_eq!(update(&mut begun(3), 200.0, -150.0), Some(Direction::Right));

        let mut swipe = begun(3);
        assert_eq!(update(&mut swipe, 10.0, 30.0), None);
        assert_eq!(update(&mut swipe, 60.0, 30.0), None);
        assert_eq!(update(&mut swipe, 40.0, 30.0), Some(Direction::Right));
    }

    #[test]
    fn going_back_before_the_distance_cancels() {
        let mut swipe = begun(3);
        assert_eq!(update(&mut swipe, -80.0, 0.0), None);
        assert_eq!(update(&mut swipe, 80.0, 0.0), None);
        assert_eq!(update(&mut swipe, 100.0, 0.0), Some(Direction::Right));
    }

    #[test]
    fn going_back_after_firing_waits_for_the_next_gesture() {
        let mut swipe = begun(3);
        assert_eq!(update(&mut swipe, -120.0, 0.0), Some(Direction::Left));
        assert_eq!(update(&mut swipe, 300.0, 0.0), None);
        swipe.input(SwipeInput::End);
        swipe.input(SwipeInput::Begin { fingers: 3 });
        assert_eq!(update(&mut swipe, 120.0, 0.0), Some(Direction::Right));
    }

    #[test]
    fn begin_without_an_end_starts_over() {
        let mut swipe = begun(3);
        assert_eq!(update(&mut swipe, -80.0, 0.0), None);
        swipe.input(SwipeInput::Begin { fingers: 3 });
        assert_eq!(update(&mut swipe, -80.0, 0.0), None);
    }

    #[test]
    fn update_without_a_begin_does_nothing() {
        assert_eq!(update(&mut Swipe::default(), -300.0, 0.0), None);
    }

    fn desktop(number: u8) -> Desktop {
        Desktop::from_number(number).unwrap()
    }

    fn scene(number: u8) -> Scene {
        Scene {
            blocked: false,
            menu: false,
            overview: false,
            desktop: desktop(number),
        }
    }

    fn switch_to(number: u8) -> Option<Action> {
        Some(Action::SwitchDesktop(desktop(number)))
    }

    #[test]
    fn nothing_happens_while_blocked() {
        for overview in [false, true] {
            let scene = Scene {
                blocked: true,
                overview,
                ..scene(4)
            };
            for direction in DIRECTIONS {
                assert_eq!(action(direction, scene), None);
            }
        }
    }

    #[test]
    fn left_and_right_change_desktop() {
        assert_eq!(action(Direction::Left, scene(4)), switch_to(5));
        assert_eq!(action(Direction::Right, scene(4)), switch_to(3));
        assert_eq!(action(Direction::Right, scene(1)), None);
        assert_eq!(action(Direction::Left, scene(9)), None);
    }

    #[test]
    fn up_opens_the_overview() {
        assert_eq!(
            action(Direction::Up, scene(4)),
            Some(Action::ToggleOverview)
        );
        assert_eq!(action(Direction::Down, scene(4)), None);
    }

    #[test]
    fn with_the_overview_open() {
        let scene = Scene {
            overview: true,
            ..scene(4)
        };
        assert_eq!(action(Direction::Up, scene), None);
        assert_eq!(action(Direction::Down, scene), Some(Action::CloseOverview));
        assert_eq!(action(Direction::Left, scene), switch_to(5));
        assert_eq!(action(Direction::Right, scene), switch_to(3));
    }

    #[test]
    fn with_a_panel_menu_in_front_of_the_overview() {
        let scene = Scene {
            menu: true,
            overview: true,
            ..scene(4)
        };
        assert_eq!(action(Direction::Left, scene), None);
        assert_eq!(action(Direction::Right, scene), None);
        assert_eq!(action(Direction::Down, scene), Some(Action::CloseOverview));
    }
}
