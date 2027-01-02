//! Where the outputs go in the space they share, and keeping the pointer on
//! them. No Smithay here; [`crate::state::State::arrange_outputs`] applies it.

use std::collections::BTreeMap;

use tracing::warn;

use crate::{config::MonitorConfig, layout::Rect};

/// How the connector names of built-in laptop panels start.
const BUILT_IN: [&str; 3] = ["eDP", "LVDS", "DSI"];

pub struct OutputInfo {
    /// The connector's name, such as `DP-1`.
    pub name: String,
    /// Width and height in logical pixels.
    pub size: (i32, i32),
}

/// The top left corner of each of `outputs`, in the same order: where
/// `monitors` puts it, or else in a row to the right of those. The whole
/// arrangement starts at (0, 0), so configured positions only matter relative
/// to each other and one output alone is always there.
pub fn arrange(
    outputs: &[OutputInfo],
    monitors: &BTreeMap<String, MonitorConfig>,
) -> Vec<(i32, i32)> {
    let positions = place(outputs, |output| monitors.get(&output.name)?.position());
    if fit_together(outputs, &positions) {
        return positions;
    }
    warn!("the configured monitor positions overlap or leave a gap; placing the monitors in a row");
    place(outputs, |_| None)
}

fn place(
    outputs: &[OutputInfo],
    configured: impl Fn(&OutputInfo) -> Option<(i32, i32)>,
) -> Vec<(i32, i32)> {
    let mut positions: Vec<Option<(i32, i32)>> = outputs.iter().map(configured).collect();
    let (mut x, y) = positions
        .iter()
        .zip(outputs)
        .filter_map(|(position, output)| position.map(|(x, y)| (x + output.size.0, y)))
        .max_by_key(|&(right, _)| right)
        .unwrap_or_default();

    let mut row: Vec<usize> = (0..outputs.len())
        .filter(|&index| positions[index].is_none())
        .collect();
    row.sort_by_key(|&index| {
        let name = &outputs[index].name;
        (!is_built_in(name), name)
    });
    for index in row {
        positions[index] = Some((x, y));
        x += outputs[index].size.0;
    }

    let positions: Vec<(i32, i32)> = positions.into_iter().flatten().collect();
    let left = positions.iter().map(|p| p.0).min().unwrap_or_default();
    let top = positions.iter().map(|p| p.1).min().unwrap_or_default();
    positions
        .into_iter()
        .map(|(x, y)| (x - left, y - top))
        .collect()
}

fn is_built_in(name: &str) -> bool {
    BUILT_IN.iter().any(|prefix| name.starts_with(prefix))
}

/// Whether no outputs overlap and the pointer can get from each to every
/// other across edges they share.
fn fit_together(outputs: &[OutputInfo], positions: &[(i32, i32)]) -> bool {
    let mut unreached: Vec<Rect> = outputs
        .iter()
        .zip(positions)
        .map(|(output, &(x, y))| Rect::new(x, y, output.size.0, output.size.1))
        .collect();
    let overlap = unreached.iter().enumerate().any(|(index, a)| {
        unreached[index + 1..].iter().any(|b| {
            let (width, height) = shared(a, b);
            width > 0 && height > 0
        })
    });
    if overlap {
        return false;
    }
    let mut reached: Vec<Rect> = unreached.pop().into_iter().collect();
    while let Some(from) = reached.pop() {
        let (next, rest) = unreached
            .into_iter()
            .partition(|output| share_an_edge(&from, output));
        unreached = rest;
        reached.extend::<Vec<Rect>>(next);
    }
    unreached.is_empty()
}

/// Outputs that meet only at a corner do not.
fn share_an_edge(a: &Rect, b: &Rect) -> bool {
    let (width, height) = shared(a, b);
    (width == 0 && height > 0) || (height == 0 && width > 0)
}

/// How far `a` and `b` overlap horizontally and vertically; negative is the
/// gap between them.
fn shared(a: &Rect, b: &Rect) -> (i32, i32) {
    (
        (a.x + a.width).min(b.x + b.width) - a.x.max(b.x),
        (a.y + a.height).min(b.y + b.height) - a.y.max(b.y),
    )
}

/// The nearest of `outputs` that lies wholly to the right of `from`, or to its
/// left. Of several equally near, the one most level with it.
pub fn beside(from: Rect, outputs: &[Rect], right: bool) -> Option<usize> {
    let gap = |to: &Rect| {
        if right {
            to.x - (from.x + from.width)
        } else {
            from.x - (to.x + to.width)
        }
    };
    let middle = |output: &Rect| 2 * output.y + output.height;
    (0..outputs.len())
        .filter(|&index| gap(&outputs[index]) >= 0)
        .min_by_key(|&index| {
            let to = &outputs[index];
            (gap(to), middle(to).abs_diff(middle(&from)))
        })
}

/// The point nearest to (`x`, `y`) that is on one of `outputs`, or the point
/// itself without any.
pub fn clamp(x: f64, y: f64, outputs: &[Rect]) -> (f64, f64) {
    // The pointer stops on an output's last pixel, not between it and the
    // edge, unless another output goes on there: a slow movement crosses to
    // that one in steps smaller than a pixel.
    let on_output = |x: f64, y: f64| outputs.iter().any(|output| contains(output, x, y));
    if on_output(x, y) && on_output(x.ceil(), y.ceil()) {
        return (x, y);
    }
    outputs
        .iter()
        .map(|output| {
            let right = (output.x + output.width - 1) as f64;
            let bottom = (output.y + output.height - 1) as f64;
            (
                x.clamp(output.x as f64, right),
                y.clamp(output.y as f64, bottom),
            )
        })
        .min_by(|a, b| {
            let distance = |point: &(f64, f64)| (point.0 - x).hypot(point.1 - y);
            distance(a).total_cmp(&distance(b))
        })
        .unwrap_or((x, y))
}

fn contains(output: &Rect, x: f64, y: f64) -> bool {
    x >= output.x as f64
        && x < (output.x + output.width) as f64
        && y >= output.y as f64
        && y < (output.y + output.height) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outputs(list: &[(&str, (i32, i32))]) -> Vec<OutputInfo> {
        list.iter()
            .map(|&(name, size)| OutputInfo {
                name: name.into(),
                size,
            })
            .collect()
    }

    fn monitors(list: &[(&str, (i32, i32))]) -> BTreeMap<String, MonitorConfig> {
        list.iter()
            .map(|&(name, (x, y))| {
                let monitor = MonitorConfig {
                    x: Some(x),
                    y: Some(y),
                    ..MonitorConfig::default()
                };
                (name.to_string(), monitor)
            })
            .collect()
    }

    const FULL_HD: (i32, i32) = (1920, 1080);

    #[test]
    fn a_row_with_the_built_in_panel_first_then_by_name() {
        let outputs = outputs(&[
            ("HDMI-A-1", (1280, 1024)),
            ("DP-2", FULL_HD),
            ("eDP-1", (1600, 1000)),
        ]);
        assert_eq!(
            arrange(&outputs, &BTreeMap::new()),
            [(3520, 0), (1600, 0), (0, 0)]
        );
    }

    #[test]
    fn configured_positions_with_the_others_to_the_right() {
        let outputs = outputs(&[("DP-1", FULL_HD), ("eDP-1", FULL_HD), ("DP-2", FULL_HD)]);
        let monitors = monitors(&[("DP-1", (0, 0)), ("DP-2", (0, 1080)), ("DP-9", (0, 0))]);
        assert_eq!(arrange(&outputs, &monitors)[0], (0, 0));
        assert_eq!(arrange(&outputs, &monitors)[1].0, 1920);
        assert_eq!(arrange(&outputs, &monitors)[2], (0, 1080));
    }

    #[test]
    fn the_arrangement_starts_at_the_origin() {
        let left_of = monitors(&[("DP-1", (-1920, 0)), ("eDP-1", (0, 200))]);
        let both = outputs(&[("eDP-1", FULL_HD), ("DP-1", FULL_HD)]);
        assert_eq!(arrange(&both, &left_of), [(1920, 200), (0, 0)]);
        assert_eq!(arrange(&both[..1], &left_of), [(0, 0)]);
        assert_eq!(arrange(&[], &left_of), []);
    }

    #[test]
    fn overlapping_positions_fall_back_to_the_row() {
        let outputs = outputs(&[("DP-1", FULL_HD), ("eDP-1", FULL_HD)]);
        let monitors = monitors(&[("DP-1", (0, 0)), ("eDP-1", (1919, 0))]);
        assert_eq!(arrange(&outputs, &monitors), [(1920, 0), (0, 0)]);
    }

    #[test]
    fn positions_with_a_gap_fall_back_to_the_row() {
        let two = outputs(&[("DP-1", FULL_HD), ("DP-2", FULL_HD)]);
        for apart in [(1921, 0), (0, 1081), (1920, 1080), (1920, -1080)] {
            let monitors = monitors(&[("DP-1", (0, 0)), ("DP-2", apart)]);
            assert_eq!(arrange(&two, &monitors), [(0, 0), (1920, 0)], "{apart:?}");
        }
        let touching = monitors(&[("DP-1", (0, 0)), ("DP-2", (1920, 1079))]);
        assert_eq!(arrange(&two, &touching), [(0, 0), (1920, 1079)]);
    }

    #[test]
    fn unplugging_the_middle_one_closes_the_gap() {
        let monitors = monitors(&[("A", (0, 0)), ("B", (1920, 0)), ("C", (3840, 0))]);
        let all = outputs(&[("A", FULL_HD), ("C", FULL_HD), ("B", FULL_HD)]);
        assert_eq!(arrange(&all, &monitors), [(0, 0), (3840, 0), (1920, 0)]);
        assert_eq!(arrange(&all[..2], &monitors), [(0, 0), (1920, 0)]);
    }

    #[test]
    fn the_output_beside_another() {
        let row = [
            Rect::new(0, 0, 1920, 1080),
            Rect::new(1920, 0, 1280, 1024),
            Rect::new(3200, 0, 2560, 1440),
        ];
        assert_eq!(beside(row[0], &row, true), Some(1));
        assert_eq!(beside(row[1], &row, true), Some(2));
        assert_eq!(beside(row[2], &row, true), None);
        assert_eq!(beside(row[2], &row, false), Some(1));
        assert_eq!(beside(row[0], &row, false), None);
        assert_eq!(beside(row[0], &row[..1], true), None);
    }

    #[test]
    fn the_most_level_of_two_outputs_beside_another() {
        let outputs = [
            Rect::new(0, 1080, 1920, 1080),
            Rect::new(1920, 0, 1920, 1080),
            Rect::new(1920, 1080, 1920, 1080),
        ];
        assert_eq!(beside(outputs[0], &outputs, true), Some(2));
        assert_eq!(beside(outputs[1], &outputs, false), Some(0));
        assert_eq!(beside(outputs[1], &outputs, true), None);
    }

    #[test]
    fn the_pointer_stays_on_a_single_output() {
        let single = [Rect::new(0, 0, 1920, 1080)];
        assert_eq!(clamp(10.5, 20.25, &single), (10.5, 20.25));
        assert_eq!(clamp(1919.5, 1079.5, &single), (1919.0, 1079.0));
        assert_eq!(clamp(-5.0, 3000.0, &single), (0.0, 1079.0));
        assert_eq!(clamp(-5.0, 3000.0, &[]), (-5.0, 3000.0));
    }

    #[test]
    fn the_pointer_crosses_only_where_outputs_touch() {
        let row = [Rect::new(0, 0, 1920, 1080), Rect::new(1920, 0, 1280, 1024)];
        assert_eq!(clamp(1919.5, 500.0, &row), (1919.5, 500.0));
        assert_eq!(clamp(2500.0, 500.0, &row), (2500.0, 500.0));
        // Below the second output's bottom edge.
        assert_eq!(clamp(1919.5, 1050.0, &row), (1919.0, 1050.0));
        assert_eq!(clamp(1930.0, 1050.0, &row), (1919.0, 1050.0));
        assert_eq!(clamp(2500.0, 1050.0, &row), (2500.0, 1023.0));
        assert_eq!(clamp(5000.0, 500.0, &row), (3199.0, 500.0));
    }
}
