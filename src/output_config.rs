//! Checks what display tools such as kanshi and wlr-randr ask of the outputs
//! and turns it into overrides of the config file. No calls to the GPU or to
//! clients here; [`crate::output_layout`] applies the overrides and
//! `crate::handlers` speaks the protocol.

use std::{collections::BTreeMap, fmt};

use smithay::{output::Mode, utils::Transform};

use crate::{
    config::{MAX_POSITION, OutputConfig},
    edid::Identity,
    layout::Rect,
    outputs::{Positions, any_overlap, connected, overlap},
};

/// The scales an output can have.
pub const SCALES: std::ops::RangeInclusive<f64> = 1.0..=4.0;

/// A connected monitor, on or off, as display tools see it.
#[derive(Debug, Clone, PartialEq)]
pub struct Head {
    /// The connector's name, such as `DP-1`.
    pub name: String,
    pub identity: Identity,
    pub size_mm: (i32, i32),
    pub modes: Vec<Mode>,
    pub preferred: Option<Mode>,
    /// The scale it gets when no tool sets one.
    pub default_scale: f64,
    /// False for the nested window, whose picture has to stay as it is.
    pub can_rotate: bool,
    /// `None` while it is off.
    pub active: Option<Active>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Active {
    pub mode: Mode,
    pub position: (i32, i32),
    pub scale: f64,
    pub transform: Transform,
}

/// What a tool asks of one head.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadRequest {
    pub name: String,
    /// `None` to turn it off.
    pub wanted: Option<Wanted>,
}

/// Anything the tool left out is `None`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Wanted {
    pub mode: Option<ModeRequest>,
    pub position: Option<(i32, i32)>,
    pub scale: Option<f64>,
    pub transform: Option<Transform>,
    pub adaptive_sync: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ModeRequest {
    Listed(Mode),
    /// One the monitor does not list.
    Custom,
}

/// What a tool changed about one output, which wins over the config file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Override {
    pub off: bool,
    pub mode: Option<Mode>,
    pub position: Option<(i32, i32)>,
    pub scale: Option<f64>,
    pub transform: Option<Transform>,
}

/// By output name.
pub type Overrides = BTreeMap<String, Override>;

/// A request that passed the checks.
#[derive(Debug, PartialEq)]
pub struct Plan {
    pub overrides: Overrides,
    /// The outputs to turn on.
    pub turn_on: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Refusal {
    NothingLeftOn,
    UnknownOutput,
    UnknownMode,
    CustomMode,
    AdaptiveSync,
    Scale,
    Rotation,
    TooFar,
    Overlap,
    Gap,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refusal::NothingLeftOn => "at least one output has to stay on",
            Refusal::UnknownOutput => "no such output",
            Refusal::UnknownMode => "the monitor does not have this mode",
            Refusal::CustomMode => "custom modes are not supported",
            Refusal::AdaptiveSync => "adaptive sync is not supported",
            Refusal::Scale => "the scale has to be from 1 to 4",
            Refusal::Rotation => "this output cannot be rotated",
            Refusal::TooFar => "the position is too far away",
            Refusal::Overlap => "the outputs would overlap",
            Refusal::Gap => "an output would touch none of the others along an edge",
        })
    }
}

/// Checks `requests`, one for each of `heads`, and works out the overrides
/// that carry them out, starting from the `current` ones. `stored` has the
/// positions from the config file and the current overrides.
///
/// Tools repeat every property they do not change, so only differences become
/// overrides: the rest keeps following the config file.
pub fn plan(
    heads: &[Head],
    current: &Overrides,
    stored: &Positions,
    requests: &[HeadRequest],
) -> Result<Plan, Refusal> {
    if requests.iter().all(|request| request.wanted.is_none()) {
        return Err(Refusal::NothingLeftOn);
    }
    let mut overrides = current.clone();
    let mut turn_on = Vec::new();
    let mut placements = Vec::new();
    for request in requests {
        let head = heads
            .iter()
            .find(|head| head.name == request.name)
            .ok_or(Refusal::UnknownOutput)?;
        let entry = overrides.entry(head.name.clone()).or_default();
        let Some(wanted) = &request.wanted else {
            // One that is off because the GPU cannot drive it stays free to
            // turn on by itself once it can.
            entry.off |= head.active.is_some();
            continue;
        };
        check(head, wanted)?;
        entry.off = false;
        entry.adopt(wanted, head.active);
        placements.push(Placement::new(head, wanted, entry));
        if head.active.is_none() {
            turn_on.push(head.name.clone());
        }
    }
    if let Some(positions) = place(&placements, stored)? {
        for (name, entry) in &mut overrides {
            entry.position = positions.get(name).copied();
        }
    }
    Ok(Plan { overrides, turn_on })
}

fn check(head: &Head, wanted: &Wanted) -> Result<(), Refusal> {
    match wanted.mode {
        Some(ModeRequest::Custom) => return Err(Refusal::CustomMode),
        Some(ModeRequest::Listed(mode)) if !head.modes.contains(&mode) => {
            return Err(Refusal::UnknownMode);
        }
        _ => {}
    }
    if wanted.adaptive_sync == Some(true) {
        return Err(Refusal::AdaptiveSync);
    }
    if wanted.scale.is_some_and(|scale| !SCALES.contains(&scale)) {
        return Err(Refusal::Scale);
    }
    let turned = head.active.map(|active| active.transform);
    if !head.can_rotate && wanted.transform.is_some() && wanted.transform != turned {
        return Err(Refusal::Rotation);
    }
    let far = |n: i32| !(-MAX_POSITION..=MAX_POSITION).contains(&n);
    if wanted.position.is_some_and(|(x, y)| far(x) || far(y)) {
        return Err(Refusal::TooFar);
    }
    Ok(())
}

impl Override {
    fn adopt(&mut self, wanted: &Wanted, active: Option<Active>) {
        let new_mode = match wanted.mode {
            Some(ModeRequest::Listed(mode)) if active.is_none_or(|now| now.mode != mode) => {
                Some(mode)
            }
            _ => None,
        };
        self.mode = new_mode.or(self.mode);

        if let Some(scale) = wanted.scale {
            let unchanged = active
                .map(|now| now.scale)
                .filter(|&now| same_scale(now, scale));
            // The scale guessed from the pixel density changes with the mode,
            // so one that has to stay is written down.
            if unchanged.is_none() || new_mode.is_some() {
                self.scale = Some(unchanged.unwrap_or_else(|| client_scale(scale)));
            }
        }
        if active.is_none_or(|now| wanted.transform != Some(now.transform)) {
            self.transform = wanted.transform.or(self.transform);
        }
    }
}

/// Goes back to the config file for what `new` says differently from `old`
/// about the `connected` outputs: a scale for each on its own, but positions
/// all together, since those of a tool and those in the file do not have to
/// start from the same point.
pub fn follow_config(
    overrides: &mut Overrides,
    connected: &[String],
    old: &OutputConfig,
    new: &OutputConfig,
) {
    let rearranged = connected
        .iter()
        .any(|name| old.position_of(name) != new.position_of(name));
    for (name, entry) in overrides {
        if old.scale_of(name) != new.scale_of(name) {
            entry.scale = None;
        }
        if rearranged {
            entry.position = None;
        }
    }
}

/// Scales travel in steps of 1/256, so 1.1 comes back as 1.1016.
fn same_scale(a: f64, b: f64) -> bool {
    (a - b).abs() < 1.0 / 256.0
}

/// Undoes that rounding: clients are told their scale in steps of 1/120, and
/// the nearest one is what the user typed.
fn client_scale(scale: f64) -> f64 {
    (scale * 120.0).round() / 120.0
}

/// Where an output that will be on is asked to go.
struct Placement<'a> {
    name: &'a str,
    size: (i32, i32),
    asked: Option<(i32, i32)>,
    /// Where it is now, unless it is off.
    now: Option<(i32, i32)>,
}

impl<'a> Placement<'a> {
    fn new(head: &'a Head, wanted: &Wanted, entry: &Override) -> Self {
        let now = head.active;
        let mode = match wanted.mode {
            Some(ModeRequest::Listed(mode)) => Some(mode),
            _ => now.map(|now| now.mode).or(entry.mode).or(head.preferred),
        };
        let scale = entry
            .scale
            .or(now.map(|now| now.scale))
            .unwrap_or(head.default_scale);
        let transform = entry
            .transform
            .or(now.map(|now| now.transform))
            .unwrap_or(Transform::Normal);
        Self {
            name: &head.name,
            size: mode.map_or((0, 0), |mode| logical_size(mode, scale, transform)),
            asked: wanted.position,
            now: now.map(|now| now.position),
        }
    }

    fn area(&self, (x, y): (i32, i32)) -> Rect {
        Rect::new(x, y, self.size.0, self.size.1)
    }
}

/// The size of an output in the space, as Smithay works it out.
fn logical_size(mode: Mode, scale: f64, transform: Transform) -> (i32, i32) {
    let size = transform
        .transform_size(mode.size)
        .to_f64()
        .to_logical(scale)
        .to_i32_ceil::<i32>();
    (size.w, size.h)
}

/// The positions to keep to from now on, or `None` to leave the `stored` ones,
/// from the config file and earlier requests, as they are.
///
/// Tools repeat the positions they do not change, so what counts as a move is
/// a position other than the current one. The outputs may also be away from
/// their stored positions, because those did not fit together. A tool that then
/// names the current positions wants to keep them, if they still fit once the
/// sizes have changed; otherwise the outputs make room for each other.
///
/// A tool cannot know where an output that is off would go, and wlr-randr says
/// (0, 0). So one that is turned on on top of another gets no position, which
/// puts it to the right of the others.
fn place(placements: &[Placement<'_>], stored: &Positions) -> Result<Option<Positions>, Refusal> {
    let mut moved = false;
    let mut positions = Positions::new();
    let mut areas: Vec<Rect> = Vec::new();
    for placement in placements {
        if let Some(now) = placement.now {
            let position = placement.asked.unwrap_or(now);
            moved |= position != now;
            positions.insert(placement.name.to_string(), position);
            areas.push(placement.area(position));
        }
    }
    let overlaps = any_overlap(&areas);
    let mut unplaced = false;
    for placement in placements.iter().filter(|p| p.now.is_none()) {
        let free = placement.asked.filter(|&position| {
            let area = placement.area(position);
            !areas.iter().any(|other| overlap(&area, other))
        });
        if let Some(position) = free {
            moved = true;
            positions.insert(placement.name.to_string(), position);
            areas.push(placement.area(position));
        } else {
            unplaced = true;
        }
    }
    let fits = !overlaps && connected(&areas);
    if !moved {
        let keep = fits && !unplaced && !same_arrangement(&positions, stored);
        return Ok(keep.then_some(positions));
    }
    if overlaps {
        return Err(Refusal::Overlap);
    }
    if !fits {
        return Err(Refusal::Gap);
    }
    Ok(Some(positions))
}

/// Whether the outputs with a stored position are where it puts them relative
/// to each other: the arrangement as a whole always starts at (0, 0).
fn same_arrangement(positions: &Positions, stored: &Positions) -> bool {
    let mut shifts = positions.iter().filter_map(|(name, (x, y))| {
        let (stored_x, stored_y) = stored.get(name)?;
        Some((x - stored_x, y - stored_y))
    });
    let first = shifts.next();
    shifts.all(|shift| Some(shift) == first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: i32, height: i32) -> Mode {
        Mode {
            size: (width, height).into(),
            refresh: 60_000,
        }
    }

    fn off(name: &str) -> Head {
        Head {
            name: name.into(),
            identity: Identity::unknown(),
            size_mm: (0, 0),
            modes: vec![mode(1920, 1080), mode(1280, 720)],
            preferred: Some(mode(1920, 1080)),
            default_scale: 1.0,
            can_rotate: true,
            active: None,
        }
    }

    fn on(name: &str, position: (i32, i32)) -> Head {
        Head {
            active: Some(Active {
                mode: mode(1920, 1080),
                position,
                scale: 1.0,
                transform: Transform::Normal,
            }),
            ..off(name)
        }
    }

    fn row() -> [Head; 2] {
        [on("A", (0, 0)), on("B", (1920, 0))]
    }

    /// What wlr-randr sends for an output it does not change.
    fn repeat(head: &Head) -> Wanted {
        let active = head.active.unwrap_or(Active {
            mode: mode(1920, 1080),
            position: (0, 0),
            scale: 1.0,
            transform: Transform::Normal,
        });
        Wanted {
            mode: Some(ModeRequest::Listed(active.mode)),
            position: Some(active.position),
            scale: Some(active.scale),
            transform: Some(active.transform),
            adaptive_sync: Some(false),
        }
    }

    fn request(head: &Head, change: impl FnOnce(&mut Wanted)) -> HeadRequest {
        let mut wanted = repeat(head);
        change(&mut wanted);
        HeadRequest {
            name: head.name.clone(),
            wanted: Some(wanted),
        }
    }

    fn turn_off(head: &Head) -> HeadRequest {
        HeadRequest {
            name: head.name.clone(),
            wanted: None,
        }
    }

    fn plan(
        heads: &[Head],
        current: &Overrides,
        requests: &[HeadRequest],
    ) -> Result<Plan, Refusal> {
        super::plan(heads, current, &Positions::new(), requests)
    }

    fn plan_first(heads: &[Head], change: impl FnOnce(&mut Wanted)) -> Result<Plan, Refusal> {
        let mut requests = vec![request(&heads[0], change)];
        requests.extend(heads[1..].iter().map(|head| request(head, |_| {})));
        plan(heads, &Overrides::new(), &requests)
    }

    fn positions(overrides: &Overrides) -> Vec<Option<(i32, i32)>> {
        overrides.values().map(|entry| entry.position).collect()
    }

    #[test]
    fn repeating_everything_overrides_nothing() {
        let plan = plan_first(&row(), |_| {}).unwrap();
        assert!(plan.overrides.values().all(|o| *o == Override::default()));
        assert!(plan.turn_on.is_empty());
    }

    #[test]
    fn each_change_becomes_an_override() {
        let heads = row();
        let scaled = plan_first(&heads, |a| a.scale = Some(1.5)).unwrap();
        assert_eq!(
            scaled.overrides["A"],
            Override {
                scale: Some(1.5),
                ..Override::default()
            }
        );
        let turned = plan_first(&heads, |a| a.transform = Some(Transform::_90)).unwrap();
        assert_eq!(turned.overrides["A"].transform, Some(Transform::_90));
        assert_eq!(turned.overrides["B"], Override::default());
    }

    #[test]
    fn the_scale_survives_the_protocols_rounding() {
        let fixed = |scale: f64| (scale * 256.0).round() / 256.0;
        for typed in [1.1, 1.2, 1.25, 4.0 / 3.0, 1.7] {
            let plan = plan_first(&row(), |a| a.scale = Some(fixed(typed))).unwrap();
            let scale = plan.overrides["A"].scale.unwrap();
            assert!((scale - typed).abs() < 1e-9, "{typed} became {scale}");

            let mut heads = row();
            heads[0].active.as_mut().unwrap().scale = typed;
            let plan = plan_first(&heads, |a| a.scale = Some(fixed(typed))).unwrap();
            assert_eq!(plan.overrides["A"].scale, None, "{typed} was not changed");
        }
    }

    #[test]
    fn a_new_mode_keeps_the_scale_that_was_asked_for() {
        let mut heads = row();
        heads[0].active.as_mut().unwrap().scale = 1.75;
        let plan = plan_first(&heads, |a| {
            a.mode = Some(ModeRequest::Listed(mode(1280, 720)))
        })
        .unwrap();
        assert_eq!(plan.overrides["A"].mode, Some(mode(1280, 720)));
        assert_eq!(plan.overrides["A"].scale, Some(1.75));
    }

    #[test]
    fn unsupported_requests_are_refused() {
        let refused = |change: fn(&mut Wanted)| plan_first(&row(), change).unwrap_err();
        let other = |a: &mut Wanted| a.mode = Some(ModeRequest::Listed(mode(800, 600)));
        assert_eq!(refused(other), Refusal::UnknownMode);
        let custom = |a: &mut Wanted| a.mode = Some(ModeRequest::Custom);
        assert_eq!(refused(custom), Refusal::CustomMode);
        assert_eq!(
            refused(|a| a.adaptive_sync = Some(true)),
            Refusal::AdaptiveSync
        );
        assert_eq!(refused(|a| a.scale = Some(0.5)), Refusal::Scale);
        assert_eq!(refused(|a| a.scale = Some(4.5)), Refusal::Scale);
        assert_eq!(
            refused(|a| a.position = Some((i32::MAX, 0))),
            Refusal::TooFar
        );
    }

    #[test]
    fn the_nested_window_keeps_its_orientation() {
        let mut head = on("winit", (0, 0));
        head.can_rotate = false;
        head.active.as_mut().unwrap().transform = Transform::Flipped180;
        let heads = [head];
        assert!(plan_first(&heads, |_| {}).is_ok());
        let turned = plan_first(&heads, |a| a.transform = Some(Transform::Normal));
        assert_eq!(turned, Err(Refusal::Rotation));
    }

    #[test]
    fn one_output_stays_on() {
        let heads = row();
        let one_off = [request(&heads[0], |_| {}), turn_off(&heads[1])];
        let plan_off = plan(&heads, &Overrides::new(), &one_off).unwrap();
        assert!(!plan_off.overrides["A"].off && plan_off.overrides["B"].off);

        let all_off = [turn_off(&heads[0]), turn_off(&heads[1])];
        assert_eq!(
            plan(&heads, &Overrides::new(), &all_off),
            Err(Refusal::NothingLeftOn)
        );
    }

    #[test]
    fn an_output_the_gpu_cannot_drive_is_not_turned_off_for_good() {
        let heads = [on("A", (0, 0)), off("B")];
        let requests = [request(&heads[0], |_| {}), turn_off(&heads[1])];
        let plan = plan(&heads, &Overrides::new(), &requests).unwrap();
        assert!(!plan.overrides["B"].off);
    }

    #[test]
    fn moving_one_output_fixes_all_positions() {
        let heads = row();
        let requests = [
            request(&heads[0], |_| {}),
            request(&heads[1], |b| b.position = Some((0, 1080))),
        ];
        let plan = plan(&heads, &Overrides::new(), &requests).unwrap();
        assert_eq!(positions(&plan.overrides), [Some((0, 0)), Some((0, 1080))]);
    }

    /// Rotating A put B, which belongs below it, on its right.
    fn b_pushed_aside() -> ([Head; 2], Positions) {
        let mut heads = [on("A", (0, 0)), on("B", (1080, 0))];
        heads[0].active.as_mut().unwrap().transform = Transform::_90;
        let stored = [("A".into(), (0, 0)), ("B".into(), (0, 1080))].into();
        (heads, stored)
    }

    #[test]
    fn asking_for_the_current_position_replaces_the_stored_one() {
        let (heads, stored) = b_pushed_aside();
        let requests = [request(&heads[0], |_| {}), request(&heads[1], |_| {})];
        let plan = super::plan(&heads, &Overrides::new(), &stored, &requests).unwrap();
        assert_eq!(positions(&plan.overrides), [Some((0, 0)), Some((1080, 0))]);
    }

    #[test]
    fn rotating_back_returns_to_the_stored_positions() {
        let (heads, stored) = b_pushed_aside();
        let requests = [
            request(&heads[0], |a| a.transform = Some(Transform::Normal)),
            request(&heads[1], |_| {}),
        ];
        let plan = super::plan(&heads, &Overrides::new(), &stored, &requests).unwrap();
        assert_eq!(positions(&plan.overrides), [None, None]);
    }

    #[test]
    fn stored_positions_count_relative_to_each_other() {
        let heads = row();
        let requests = [request(&heads[0], |_| {}), request(&heads[1], |_| {})];
        let stored = [("A".into(), (-1920, 0)), ("B".into(), (0, 0))].into();
        let plan = super::plan(&heads, &Overrides::new(), &stored, &requests).unwrap();
        assert_eq!(positions(&plan.overrides), [None, None]);
    }

    #[test]
    fn a_position_that_leaves_a_gap_is_refused() {
        for apart in [(3000, 0), (-1921, 0), (1920, 1080)] {
            let heads = row();
            let requests = [
                request(&heads[0], |_| {}),
                request(&heads[1], |b| b.position = Some(apart)),
            ];
            let plan = plan(&heads, &Overrides::new(), &requests);
            assert_eq!(plan, Err(Refusal::Gap), "{apart:?}");
        }
        let heads = [on("A", (0, 0)), off("B")];
        let requests = [
            request(&heads[0], |_| {}),
            request(&heads[1], |b| b.position = Some((3000, 0))),
        ];
        let turned_on = plan(&heads, &Overrides::new(), &requests);
        assert_eq!(turned_on, Err(Refusal::Gap));
    }

    /// Each move on its own would leave a gap or an overlap.
    #[test]
    fn outputs_that_move_together_are_judged_together() {
        let heads = [on("A", (0, 0)), on("B", (1920, 0)), on("C", (3840, 0))];
        let to = |head: &Head, position| request(head, |wanted| wanted.position = Some(position));
        let requests = [
            to(&heads[0], (1920, 2160)),
            to(&heads[1], (1920, 1080)),
            to(&heads[2], (1920, 0)),
        ];
        let plan = plan(&heads, &Overrides::new(), &requests).unwrap();
        assert_eq!(
            positions(&plan.overrides),
            [Some((1920, 2160)), Some((1920, 1080)), Some((1920, 0))]
        );
    }

    #[test]
    fn turning_off_the_middle_one_is_not_a_gap() {
        let heads = [on("A", (0, 0)), on("B", (1920, 0)), on("C", (3840, 0))];
        let requests = [
            request(&heads[0], |_| {}),
            turn_off(&heads[1]),
            request(&heads[2], |_| {}),
        ];
        let plan = plan(&heads, &Overrides::new(), &requests).unwrap();
        assert_eq!(positions(&plan.overrides), [None, None, None]);
    }

    #[test]
    fn overlapping_positions_are_refused() {
        let onto_b = plan_first(&row(), |a| a.position = Some((1, 0)));
        assert_eq!(onto_b, Err(Refusal::Overlap));
        // Rotated, it is only 1080 wide.
        let turned = plan_first(&row(), |a| {
            a.position = Some((840, 0));
            a.transform = Some(Transform::_90);
        });
        assert!(turned.is_ok());
    }

    #[test]
    fn growing_without_moving_leaves_the_arrangement_to_make_room() {
        let mut heads = row();
        heads[0].active.as_mut().unwrap().scale = 1.5;
        heads[1].active.as_mut().unwrap().position = (1280, 0);
        let plan = plan_first(&heads, |a| a.scale = Some(1.0)).unwrap();
        assert_eq!(positions(&plan.overrides), [None, None]);
    }

    #[test]
    fn turning_on_at_the_origin_goes_next_to_the_others() {
        let heads = [on("A", (0, 0)), off("B")];
        let mut current = Overrides::new();
        current.entry("B".into()).or_default().off = true;
        let requests = [request(&heads[0], |_| {}), request(&heads[1], |_| {})];
        let plan = plan(&heads, &current, &requests).unwrap();
        assert_eq!(plan.turn_on, ["B"]);
        assert!(!plan.overrides["B"].off);
        assert_eq!(positions(&plan.overrides), [None, None]);
    }

    #[test]
    fn turning_on_at_a_free_position_goes_there() {
        let heads = [on("A", (0, 0)), off("B")];
        let requests = [
            request(&heads[0], |_| {}),
            request(&heads[1], |b| b.position = Some((0, 1080))),
        ];
        let plan = plan(&heads, &Overrides::new(), &requests).unwrap();
        assert_eq!(positions(&plan.overrides), [Some((0, 0)), Some((0, 1080))]);
    }

    /// Docking with a tool that says only where the outputs go.
    #[test]
    fn swapping_places_with_one_that_turns_on() {
        let mut laptop = off("eDP-1");
        laptop.default_scale = 1.5;
        let heads = [on("DP-1", (0, 0)), laptop];
        let at = |head: &Head, position| HeadRequest {
            name: head.name.clone(),
            wanted: Some(Wanted {
                position: Some(position),
                ..Wanted::default()
            }),
        };
        let requests = [at(&heads[0], (1280, 0)), at(&heads[1], (0, 0))];
        let plan = plan(&heads, &Overrides::new(), &requests).unwrap();
        assert_eq!(positions(&plan.overrides), [Some((1280, 0)), Some((0, 0))]);
    }

    /// What is left of a tool's settings for A and B when the config file
    /// changes from `old` to `new`.
    fn after_saving(old: &str, new: &str) -> Overrides {
        let entry = |position| Override {
            off: true,
            mode: Some(mode(1280, 720)),
            position: Some(position),
            scale: Some(2.0),
            transform: Some(Transform::_90),
        };
        let mut overrides =
            Overrides::from([("A".into(), entry((0, 0))), ("B".into(), entry((0, 720)))]);
        let [old, new] = [old, new].map(|text| toml::from_str(text).unwrap());
        follow_config(&mut overrides, &["A".into(), "B".into()], &old, &new);
        for entry in overrides.values() {
            assert!(entry.off && entry.mode.is_some() && entry.transform.is_some());
        }
        overrides
    }

    fn scales(overrides: &Overrides) -> Vec<Option<f64>> {
        overrides.values().map(|entry| entry.scale).collect()
    }

    const PLACED: [Option<(i32, i32)>; 2] = [Some((0, 0)), Some((0, 720))];

    #[test]
    fn a_scale_saved_in_the_config_replaces_only_that_scale() {
        let one = after_saving("", "monitor.A.scale = 1.5");
        assert_eq!(scales(&one), [None, Some(2.0)]);
        assert_eq!(positions(&one), PLACED);

        let general = after_saving(
            "monitor.A.scale = 1.5",
            "scale = 1.25\nmonitor.A.scale = 1.5",
        );
        assert_eq!(scales(&general), [Some(2.0), None]);
        assert_eq!(positions(&general), PLACED);
    }

    #[test]
    fn a_position_saved_in_the_config_replaces_all_positions_but_no_scale() {
        let left_of =
            |y| format!("monitor.A = {{ x = -1920, y = 0 }}\nmonitor.B = {{ x = 0, y = {y} }}");
        let moved = after_saving(&left_of(0), &left_of(200));
        assert_eq!(positions(&moved), [None, None]);
        assert_eq!(scales(&moved), [Some(2.0), Some(2.0)]);
    }

    #[test]
    fn a_value_removed_from_the_config_is_a_change_too() {
        let scale = after_saving("monitor.A.scale = 1.5", "");
        assert_eq!(scales(&scale), [None, Some(2.0)]);
        assert_eq!(positions(&scale), PLACED);

        let position = after_saving("monitor.A = { x = 0, y = 0 }", "");
        assert_eq!(positions(&position), [None, None]);
        assert_eq!(scales(&position), [Some(2.0), Some(2.0)]);
    }

    #[test]
    fn saving_the_position_of_an_unplugged_monitor_changes_nothing() {
        let kept = after_saving("", "monitor.C = { x = 0, y = 0, scale = 1.5 }");
        assert_eq!(positions(&kept), PLACED);
        assert_eq!(scales(&kept), [Some(2.0), Some(2.0)]);
    }
}
