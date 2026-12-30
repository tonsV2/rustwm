//! How far held arrow keys move the screenshot overlay's area. A press moves
//! it one step at once (`Machine::nudge`); this is what holding adds: after a
//! delay the area glides, slowly at first so that a short hold stays
//! controllable, then faster. Pure logic with no Smithay types, so it can be
//! unit tested in isolation. Times are since any fixed moment, distances in
//! logical pixels.
//!
//! The distance depends only on how long the keys have been held, not on how
//! often [`Glide::advance`] is called.

use std::time::Duration;

use crate::layout::Direction;

/// The shortest delay before a held arrow glides, whatever the key repeat
/// delay is set to, so that a tap is always one step.
const MIN_DELAY: Duration = Duration::from_millis(150);

/// The speed when the glide starts, in pixels a second.
const START_SPEED: f64 = 60.0;
/// How much faster it gets each second, in pixels a second.
const ACCELERATION: f64 = 2000.0;
/// The top speed, in pixels a second, reached after a bit over a second.
const MAX_SPEED: f64 = 2400.0;
/// With Shift the glide is this many times faster, up to the same top speed.
const FAR_FACTOR: f64 = 4.0;

/// How often to move the area while it glides.
const TICK: Duration = Duration::from_millis(8);
/// The longest time one [`Glide::advance`] moves the area for, so that it
/// does not leap after the event loop was held up.
const MAX_STEP: Duration = Duration::from_millis(100);

/// The arrow keys held in the overlay.
#[derive(Debug)]
pub struct Glide {
    /// How long the arrows are held before the area glides.
    delay: Duration,
    /// The held arrows by keycode. The keypad's arrow and the normal one of
    /// the same direction are two keys here but one direction.
    held: Vec<(u32, Direction)>,
    /// Shift is down.
    far: bool,
    /// When an arrow last went down or up while the area was not gliding
    /// yet. The delay counts from here, so that keys tapped one after the
    /// other, each going down before the last is up, never add up to a hold.
    changed: Duration,
    /// When the area set off; `None` while the delay runs or no arrow is
    /// held. The speed counts from here, so a second arrow joins the first
    /// at its speed.
    began: Option<Duration>,
    /// Up to when the glide has been handed out by `advance`.
    moved_until: Duration,
    /// The parts of a pixel not handed out yet, along x and y.
    rest: (f64, f64),
}

impl Glide {
    /// `repeat_delay` is the keyboard's: a held arrow starts to glide when
    /// any other held key would start to repeat.
    pub fn new(repeat_delay: Duration) -> Self {
        Self {
            delay: repeat_delay.max(MIN_DELAY),
            held: Vec::new(),
            far: false,
            changed: Duration::ZERO,
            began: None,
            moved_until: Duration::ZERO,
            rest: (0.0, 0.0),
        }
    }

    pub fn press(&mut self, keycode: u32, direction: Direction, now: Duration) {
        if self.held.iter().all(|&(held, _)| held != keycode) {
            self.held.push((keycode, direction));
        }
        self.changed = now;
    }

    /// A key went up; any but a held arrow, such as Shift, changes nothing.
    pub fn release(&mut self, keycode: u32, now: Duration) {
        if self.held.iter().all(|&(held, _)| held != keycode) {
            return;
        }
        self.held.retain(|&(held, _)| held != keycode);
        self.changed = now;
        if self.held.is_empty() {
            self.began = None;
        }
    }

    /// Forgets the held arrows: they do nothing more until pressed again.
    pub fn clear(&mut self) {
        self.held.clear();
        self.began = None;
    }

    pub fn set_far(&mut self, far: bool) {
        self.far = far;
    }

    pub fn is_held(&self) -> bool {
        !self.held.is_empty()
    }

    /// How long from `now` until `advance` has something to say; `None`
    /// while no arrow is held, when nothing needs to run.
    pub fn wait(&self, now: Duration) -> Option<Duration> {
        if !self.is_held() {
            return None;
        }
        let wait = match self.began {
            Some(_) => TICK,
            None => (self.changed + self.delay).saturating_sub(now).max(TICK),
        };
        Some(wait)
    }

    /// The whole pixels to move the area by, along x and y, for the time
    /// since the last call. Opposite arrows cancel out. The caller says
    /// [`Self::stopped`] when the area could not move by them at all.
    pub fn advance(&mut self, now: Duration) -> (i32, i32) {
        if !self.is_held() {
            return (0, 0);
        }
        let began = match self.began {
            Some(began) => began,
            None => {
                let start = self.changed + self.delay;
                if now <= start {
                    return (0, 0);
                }
                self.began = Some(start);
                self.moved_until = start;
                self.rest = (0.0, 0.0);
                start
            }
        };
        let step = now.saturating_sub(self.moved_until).min(MAX_STEP);
        self.moved_until = now;
        let (x, y) = self.direction();
        if (x, y) == (0, 0) {
            self.stopped(now);
            return (0, 0);
        }
        // The speed grows evenly, so the speed halfway through the step is
        // its average.
        let halfway = now.saturating_sub(began).saturating_sub(step / 2);
        let distance = self.speed(halfway) * step.as_secs_f64();
        (
            whole_pixels(&mut self.rest.0, f64::from(x) * distance),
            whole_pixels(&mut self.rest.1, f64::from(y) * distance),
        )
    }

    /// The area stands still with arrows held: opposite ones cancel out, or
    /// it is against the edges of its screen. It sets off slowly again from
    /// there, at once, rather than at the speed the time held would give.
    pub fn stopped(&mut self, now: Duration) {
        if self.began.is_some() {
            self.began = Some(now);
            self.rest = (0.0, 0.0);
        }
    }

    /// The speed in pixels a second after gliding for `time`.
    fn speed(&self, time: Duration) -> f64 {
        let factor = if self.far { FAR_FACTOR } else { 1.0 };
        let speed = (START_SPEED + ACCELERATION * time.as_secs_f64()) * factor;
        speed.min(MAX_SPEED)
    }

    /// Where the held arrows point along x and y: -1, 0 or 1 each.
    fn direction(&self) -> (i32, i32) {
        let held = |direction| i32::from(self.held.iter().any(|&(_, d)| d == direction));
        (
            held(Direction::Right) - held(Direction::Left),
            held(Direction::Down) - held(Direction::Up),
        )
    }
}

/// Adds `distance` to `rest` and takes the whole pixels out of it. Standing
/// still drops the rest, so it does not show up in a later move.
fn whole_pixels(rest: &mut f64, distance: f64) -> i32 {
    if distance == 0.0 {
        *rest = 0.0;
        return 0;
    }
    let total = *rest + distance;
    let whole = total.trunc();
    *rest = total - whole;
    whole as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: u32 = 113;
    const RIGHT: u32 = 114;
    const UP: u32 = 111;
    const DOWN: u32 = 116;
    const KP_RIGHT: u32 = 85;

    const DELAY: Duration = Duration::from_millis(500);

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn glide() -> Glide {
        Glide::new(DELAY)
    }

    /// The distance moved from `from` to `to`, asked every `every`.
    fn run(glide: &mut Glide, from: u64, to: u64, every: u64) -> (i32, i32) {
        let mut moved = (0, 0);
        let mut now = from;
        while now < to {
            now = (now + every).min(to);
            let (x, y) = glide.advance(ms(now));
            moved = (moved.0 + x, moved.1 + y);
        }
        moved
    }

    #[test]
    fn nothing_moves_before_the_delay_or_without_a_key() {
        let mut glide = glide();
        assert_eq!(glide.advance(ms(1000)), (0, 0));
        assert_eq!(glide.wait(ms(1000)), None);

        glide.press(RIGHT, Direction::Right, ms(1000));
        assert_eq!(run(&mut glide, 1000, 1500, 8), (0, 0));
        assert!(run(&mut glide, 1500, 1600, 8).0 > 0);
    }

    #[test]
    fn a_tap_never_glides_even_with_no_repeat_delay() {
        let mut glide = Glide::new(Duration::ZERO);
        glide.press(RIGHT, Direction::Right, ms(0));
        assert_eq!(run(&mut glide, 0, 150, 8), (0, 0));
    }

    #[test]
    fn the_glide_starts_slowly_and_crosses_a_screen_in_under_two_seconds() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        // 60 px/s growing by 2000 px/s a second: 60 t + 1000 t².
        let after_100ms = run(&mut glide, 0, 600, 8).0;
        assert!((15..=17).contains(&after_100ms), "{after_100ms}");
        let after_500ms = after_100ms + run(&mut glide, 600, 1000, 8).0;
        assert!((278..=282).contains(&after_500ms), "{after_500ms}");
        let after_1400ms = after_500ms + run(&mut glide, 1000, 1900, 8).0;
        assert!(after_1400ms >= 1920, "{after_1400ms}");
    }

    #[test]
    fn the_speed_stops_growing_at_the_top_speed() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        run(&mut glide, 0, 3000, 8);
        let in_a_second = run(&mut glide, 3000, 4000, 8).0;
        assert!((2399..=2401).contains(&in_a_second), "{in_a_second}");
    }

    #[test]
    fn the_distance_does_not_depend_on_how_often_it_is_asked() {
        let distance = |every| {
            let mut glide = glide();
            glide.press(RIGHT, Direction::Right, ms(0));
            run(&mut glide, 0, 1500, every).0
        };
        let often = distance(1);
        for every in [4, 8, 16, 33, 100] {
            assert!((often - distance(every)).abs() <= 1, "every {every} ms");
        }
    }

    #[test]
    fn a_held_up_event_loop_does_not_make_the_area_leap() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        run(&mut glide, 0, 3000, 8);
        // Five seconds late, at the top speed: a tenth of a second's worth.
        assert_eq!(glide.advance(ms(8000)).0, 240);
    }

    #[test]
    fn two_arrows_glide_diagonally_whichever_came_first() {
        for (first, second) in [
            ((RIGHT, Direction::Right), (DOWN, Direction::Down)),
            ((DOWN, Direction::Down), (RIGHT, Direction::Right)),
        ] {
            let mut glide = glide();
            glide.press(first.0, first.1, ms(0));
            glide.press(second.0, second.1, ms(100));
            // The delay counts from the second.
            assert_eq!(run(&mut glide, 0, 600, 8), (0, 0));
            let (x, y) = run(&mut glide, 600, 1100, 8);
            assert!(x > 200, "{x}");
            assert_eq!(x, y);
        }
    }

    #[test]
    fn a_second_arrow_joins_at_the_speed_of_the_first() {
        let mut glide = glide();
        glide.press(LEFT, Direction::Left, ms(0));
        run(&mut glide, 0, 3000, 8);
        glide.press(UP, Direction::Up, ms(3000));
        let (x, y) = run(&mut glide, 3000, 3500, 8);
        assert!((-1201..=-1199).contains(&x), "{x}");
        // But for the part of a pixel the first had left over.
        assert!((x - y).abs() <= 1, "{x} {y}");
    }

    #[test]
    fn overlapping_taps_never_add_up_to_a_hold() {
        // Right and Down in turn, each down for 120 ms and the next one
        // down 40 ms before it is up, for four seconds.
        let mut glide = glide();
        let keys = [(RIGHT, Direction::Right), (DOWN, Direction::Down)];
        let mut moved = (0, 0);
        let mut add = |(x, y): (i32, i32)| moved = (moved.0 + x, moved.1 + y);
        for tap in 0..50u64 {
            let (keycode, direction) = keys[tap as usize % 2];
            let down = tap * 80;
            add(run(&mut glide, down.saturating_sub(40), down, 8));
            glide.press(keycode, direction, ms(down));
            add(run(&mut glide, down, down + 40, 8));
            if tap > 0 {
                glide.release(keys[(tap as usize + 1) % 2].0, ms(down + 40));
            }
        }
        assert_eq!(moved, (0, 0));
    }

    #[test]
    fn rolling_onto_another_arrow_starts_its_delay_from_there() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        glide.press(LEFT, Direction::Left, ms(400));
        glide.release(RIGHT, ms(450));
        // Left has to be held for the delay by itself.
        assert_eq!(run(&mut glide, 0, 950, 8), (0, 0));
        let after_100ms = run(&mut glide, 950, 1050, 8).0;
        assert!((-17..=-15).contains(&after_100ms), "{after_100ms}");
    }

    #[test]
    fn releasing_another_key_does_not_restart_the_delay() {
        const SHIFT: u32 = 50;
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        glide.release(SHIFT, ms(400));
        assert!(run(&mut glide, 400, 600, 8).0 > 0);
    }

    #[test]
    fn an_area_that_cannot_move_sets_off_slowly_again() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        // Against the right edge for two and a half seconds.
        for now in (508..=3000).step_by(8) {
            if glide.advance(ms(now)) != (0, 0) {
                glide.stopped(ms(now));
            }
        }
        glide.press(DOWN, Direction::Down, ms(3000));
        let after_100ms = run(&mut glide, 3000, 3100, 8).1;
        assert!((15..=17).contains(&after_100ms), "{after_100ms}");
    }

    #[test]
    fn sliding_along_an_edge_keeps_the_speed() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        glide.press(DOWN, Direction::Down, ms(0));
        // Only Down moves the area, and a step of no whole pixel is not
        // the area standing still: the caller reports neither.
        let slid = run(&mut glide, 0, 3000, 8).1;
        assert!(slid > 2400, "{slid}");
        assert_eq!(run(&mut glide, 3000, 3500, 8), (1200, 1200));
    }

    #[test]
    fn releasing_one_arrow_goes_on_with_the_other() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        glide.press(DOWN, Direction::Down, ms(0));
        run(&mut glide, 0, 3000, 8);
        glide.release(RIGHT, ms(3000));
        assert_eq!(run(&mut glide, 3000, 3500, 8), (0, 1200));
        glide.release(DOWN, ms(3500));
        assert_eq!(run(&mut glide, 3500, 4000, 8), (0, 0));
        assert_eq!(glide.wait(ms(4000)), None);
    }

    #[test]
    fn opposite_arrows_cancel_out() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        glide.press(LEFT, Direction::Left, ms(0));
        glide.press(DOWN, Direction::Down, ms(0));
        let (x, y) = run(&mut glide, 0, 1000, 8);
        assert_eq!(x, 0);
        assert!(y > 200, "{y}");

        glide.release(DOWN, ms(1000));
        assert_eq!(run(&mut glide, 1000, 3000, 8), (0, 0));

        // From standing still it sets off slowly, at once.
        glide.release(LEFT, ms(3000));
        let after_100ms = run(&mut glide, 3000, 3100, 8).0;
        assert!((15..=17).contains(&after_100ms), "{after_100ms}");
    }

    #[test]
    fn the_keypad_arrow_and_the_normal_one_count_once() {
        let mut one = glide();
        one.press(RIGHT, Direction::Right, ms(0));
        let mut both = glide();
        both.press(RIGHT, Direction::Right, ms(0));
        assert_eq!(run(&mut one, 0, 600, 8), run(&mut both, 0, 600, 8));
        both.press(KP_RIGHT, Direction::Right, ms(600));
        assert_eq!(run(&mut one, 600, 1000, 8), run(&mut both, 600, 1000, 8));

        // The direction is held until both are up.
        both.release(RIGHT, ms(1000));
        assert!(run(&mut both, 1000, 1100, 8).0 > 0);
        both.release(KP_RIGHT, ms(1100));
        assert_eq!(run(&mut both, 1100, 1200, 8), (0, 0));
        assert!(!both.is_held());
    }

    #[test]
    fn a_key_pressed_twice_is_released_once() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        glide.press(RIGHT, Direction::Right, ms(10));
        glide.release(RIGHT, ms(20));
        assert!(!glide.is_held());
    }

    #[test]
    fn shift_speeds_the_glide_up_from_when_it_changes() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        let slow = run(&mut glide, 0, 600, 8).0;
        glide.set_far(true);
        // Four times 260 to 460 px/s for a tenth of a second.
        let fast = run(&mut glide, 600, 700, 8).0;
        assert!((15..=17).contains(&slow), "{slow}");
        assert!((143..=145).contains(&fast), "{fast}");
        glide.set_far(false);
        let slow_again = run(&mut glide, 700, 800, 8).0;
        assert!((55..=57).contains(&slow_again), "{slow_again}");

        // Not past the top speed.
        glide.set_far(true);
        run(&mut glide, 800, 3000, 8);
        let in_a_second = run(&mut glide, 3000, 4000, 8).0;
        assert!((2399..=2401).contains(&in_a_second), "{in_a_second}");
    }

    #[test]
    fn a_new_hold_starts_over() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        run(&mut glide, 0, 3000, 8);
        glide.release(RIGHT, ms(3000));

        glide.press(RIGHT, Direction::Right, ms(3100));
        assert_eq!(run(&mut glide, 3100, 3600, 8), (0, 0));
        let after_100ms = run(&mut glide, 3600, 3700, 8).0;
        assert!((15..=17).contains(&after_100ms), "{after_100ms}");
    }

    #[test]
    fn cleared_arrows_do_nothing_until_pressed_again() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        run(&mut glide, 0, 1000, 8);
        glide.clear();
        assert_eq!(run(&mut glide, 1000, 2000, 8), (0, 0));
        assert_eq!(glide.wait(ms(2000)), None);
        // The release of the forgotten key changes nothing.
        glide.release(RIGHT, ms(2000));
        assert!(!glide.is_held());
    }

    #[test]
    fn it_waits_for_the_delay_and_then_a_tick_at_a_time() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(1000));
        assert_eq!(glide.wait(ms(1000)), Some(DELAY));
        assert_eq!(glide.wait(ms(1400)), Some(ms(100)));
        assert_eq!(glide.wait(ms(1500)), Some(TICK));
        assert_eq!(glide.wait(ms(9000)), Some(TICK));
    }

    #[test]
    fn parts_of_a_pixel_add_up() {
        let mut glide = glide();
        glide.press(RIGHT, Direction::Right, ms(0));
        // At 60 px/s a millisecond is a sixteenth of a pixel.
        let steps: Vec<i32> = (501..=520).map(|now| glide.advance(ms(now)).0).collect();
        assert!(steps.iter().all(|&step| step == 0 || step == 1));
        assert_eq!(steps.iter().sum::<i32>(), 1);
    }
}
