//! wlr-virtual-pointer: lets tools such as `wlrctl` move the pointer, click
//! and scroll.
//!
//! Smithay has no helper for this protocol, so its two interfaces are
//! implemented here. Everything goes through the same functions as a real
//! mouse, so it wakes the screen and reaches the overview, the switcher and
//! the dialogs. Motion and buttons act at once, each as a frame of its own,
//! as a real mouse's do; only the parts of a scroll are collected until the
//! client's `frame`. The client's timestamps are not used: they can be on
//! any clock, and applications compare them with those of real input.

use smithay::{
    backend::input::{AxisSource, ButtonState},
    output::Output,
    reexports::{
        wayland_protocols_wlr::virtual_pointer::v1::server::{
            zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
            zwlr_virtual_pointer_v1::{self, ZwlrVirtualPointerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
            backend::ClientId,
            protocol::{wl_output::WlOutput, wl_pointer},
        },
    },
    utils::{Logical, Point, Rectangle},
};

use crate::{input::AxisInput, state::State};

/// The virtual pointers clients have created.
#[derive(Debug, Default)]
pub struct VirtualPointers {
    pointers: Vec<VirtualPointer>,
}

#[derive(Debug)]
struct VirtualPointer {
    resource: ZwlrVirtualPointerV1,
    /// The output absolute positions are on; the primary one if `None`.
    output: Option<Output>,
    /// Buttons it holds down.
    held: Vec<u32>,
    scroll: PendingScroll,
}

/// The scroll requests since the last `frame`.
#[derive(Debug, Default)]
struct PendingScroll {
    source: Option<AxisSource>,
    /// Horizontal first, as in [`AxisInput`].
    axes: [PendingAxis; 2],
}

#[derive(Debug, Default)]
struct PendingAxis {
    amount: Option<f64>,
    notches: Option<i32>,
    stop: bool,
}

impl PendingScroll {
    /// The scroll event these requests add up to, if they scroll or stop.
    fn finish(self) -> Option<AxisInput> {
        let scrolls = |axis: &PendingAxis| axis.amount.is_some() || axis.notches.is_some();
        if !self.axes.iter().any(|axis| scrolls(axis) || axis.stop) {
            return None;
        }
        Some(AxisInput {
            // A client that names no source gets the usual one of a mouse.
            source: self.source.unwrap_or(AxisSource::Wheel),
            amount: [0, 1].map(|i| self.axes[i].amount),
            v120: [0, 1].map(|i| self.axes[i].notches.map(|n| f64::from(n) * 120.0)),
            stop: [0, 1].map(|i| self.axes[i].stop),
        })
    }
}

impl VirtualPointers {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<State, ZwlrVirtualPointerManagerV1, _>(2, ());
        Self::default()
    }

    fn get_mut(&mut self, resource: &ZwlrVirtualPointerV1) -> Option<&mut VirtualPointer> {
        self.pointers.iter_mut().find(|p| &p.resource == resource)
    }
}

impl VirtualPointer {
    /// Records a button; false if it already was in that state.
    fn track_button(&mut self, button: u32, state: ButtonState) -> bool {
        let held = self.held.contains(&button);
        match state {
            ButtonState::Pressed if !held => self.held.push(button),
            ButtonState::Released if held => self.held.retain(|&b| b != button),
            _ => return false,
        }
        true
    }
}

impl State {
    fn add_virtual_pointer(&mut self, resource: ZwlrVirtualPointerV1, output: Option<WlOutput>) {
        self.virtual_pointers.pointers.push(VirtualPointer {
            resource,
            output: output.and_then(|output| Output::from_resource(&output)),
            held: Vec::new(),
            scroll: PendingScroll::default(),
        });
    }

    /// Where absolute positions are: on `output`, the one the virtual pointer
    /// was made for, or the primary one if it has none or that one went away.
    fn virtual_pointer_area(&self, output: Option<&Output>) -> Option<Rectangle<i32, Logical>> {
        output
            .and_then(|output| self.space.output_geometry(output))
            .or_else(|| self.space.output_geometry(&self.primary_output()?))
    }
}

/// The point as far into `area` as `position` is into `extent`; `None` for an
/// empty extent.
fn absolute_position(
    position: (u32, u32),
    extent: (u32, u32),
    area: Rectangle<i32, Logical>,
) -> Option<Point<f64, Logical>> {
    if extent.0 == 0 || extent.1 == 0 {
        return None;
    }
    let area = area.to_f64();
    let x = f64::from(position.0) / f64::from(extent.0) * area.size.w;
    let y = f64::from(position.1) / f64::from(extent.1) * area.size.h;
    Some(area.loc + Point::from((x, y)))
}

/// The index of `axis` in [`PendingScroll::axes`].
fn axis_index(axis: WEnum<wl_pointer::Axis>) -> Option<usize> {
    match axis {
        WEnum::Value(wl_pointer::Axis::HorizontalScroll) => Some(0),
        WEnum::Value(wl_pointer::Axis::VerticalScroll) => Some(1),
        _ => None,
    }
}

fn axis_source(source: WEnum<wl_pointer::AxisSource>) -> Option<AxisSource> {
    match source {
        WEnum::Value(wl_pointer::AxisSource::Wheel) => Some(AxisSource::Wheel),
        WEnum::Value(wl_pointer::AxisSource::Finger) => Some(AxisSource::Finger),
        WEnum::Value(wl_pointer::AxisSource::Continuous) => Some(AxisSource::Continuous),
        WEnum::Value(wl_pointer::AxisSource::WheelTilt) => Some(AxisSource::WheelTilt),
        _ => None,
    }
}

impl GlobalDispatch<ZwlrVirtualPointerManagerV1, ()> for State {
    /// Hidden from sandboxed clients.
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security::is_privileged(&client)
    }

    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrVirtualPointerManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &ZwlrVirtualPointerManagerV1,
        request: zwlr_virtual_pointer_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        // There is only one seat, so the suggested one is not looked at.
        match request {
            zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointer { id, .. } => {
                state.add_virtual_pointer(data_init.init(id, ()), None);
            }
            zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointerWithOutput {
                output,
                id,
                ..
            } => state.add_virtual_pointer(data_init.init(id, ()), output),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrVirtualPointerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrVirtualPointerV1,
        request: zwlr_virtual_pointer_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_virtual_pointer_v1::{Error, Request};

        let Some(pointer) = state.virtual_pointers.get_mut(resource) else {
            return;
        };
        let invalid_axis = || resource.post_error(Error::InvalidAxis, "unknown axis");
        match request {
            Request::Motion { dx, dy, .. } => state.inject_relative_motion((dx, dy).into()),
            Request::MotionAbsolute {
                x,
                y,
                x_extent,
                y_extent,
                ..
            } => {
                let output = pointer.output.clone();
                let position = state
                    .virtual_pointer_area(output.as_ref())
                    .and_then(|area| absolute_position((x, y), (x_extent, y_extent), area));
                if let Some(position) = position {
                    state.inject_pointer_motion(position);
                }
            }
            Request::Button {
                button,
                state: WEnum::Value(button_state),
                ..
            } => {
                let button_state = match button_state {
                    wl_pointer::ButtonState::Pressed => ButtonState::Pressed,
                    _ => ButtonState::Released,
                };
                if pointer.track_button(button, button_state) {
                    state.inject_pointer_button(button, button_state);
                }
            }
            Request::Axis { axis, value, .. } => match axis_index(axis) {
                Some(i) => pointer.scroll.axes[i].amount = Some(value),
                None => invalid_axis(),
            },
            Request::AxisDiscrete {
                axis,
                value,
                discrete,
                ..
            } => match axis_index(axis) {
                Some(i) => {
                    let axis = &mut pointer.scroll.axes[i];
                    // Without a distance, the notches decide it.
                    axis.amount = (value != 0.0).then_some(value);
                    axis.notches = Some(discrete);
                }
                None => invalid_axis(),
            },
            Request::AxisStop { axis, .. } => match axis_index(axis) {
                Some(i) => pointer.scroll.axes[i].stop = true,
                None => invalid_axis(),
            },
            Request::AxisSource {
                axis_source: source,
            } => match axis_source(source) {
                Some(source) => pointer.scroll.source = Some(source),
                None => resource.post_error(Error::InvalidAxisSource, "unknown axis source"),
            },
            Request::Frame => {
                if let Some(input) = std::mem::take(&mut pointer.scroll).finish() {
                    state.inject_axis(input);
                }
            }
            _ => {}
        }
    }

    /// Releases the buttons the pointer still held, also when its client
    /// died, or a window would stay in a drag.
    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZwlrVirtualPointerV1, _data: &()) {
        let pointers = &mut state.virtual_pointers.pointers;
        let Some(index) = pointers.iter().position(|p| &p.resource == resource) else {
            return;
        };
        for button in pointers.swap_remove(index).held {
            state.inject_pointer_button(button, ButtonState::Released);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> Rectangle<i32, Logical> {
        Rectangle::new((1920, 0).into(), (1280, 720).into())
    }

    #[test]
    fn absolute_position_scales_the_extent_to_the_output() {
        assert_eq!(
            absolute_position((50, 25), (100, 100), screen()),
            Some((2560.0, 180.0).into())
        );
        assert_eq!(
            absolute_position((u32::MAX, 0), (u32::MAX, u32::MAX), screen()),
            Some((3200.0, 0.0).into())
        );
    }

    #[test]
    fn absolute_position_needs_an_extent() {
        assert_eq!(absolute_position((1, 1), (0, 100), screen()), None);
        assert_eq!(absolute_position((1, 1), (100, 0), screen()), None);
    }

    #[test]
    fn frame_without_a_scroll_sends_nothing() {
        assert_eq!(PendingScroll::default().finish(), None);
        let only_source = PendingScroll {
            source: Some(AxisSource::Finger),
            ..PendingScroll::default()
        };
        assert_eq!(only_source.finish(), None);
    }

    #[test]
    fn notches_become_120ths_and_the_source_defaults_to_a_wheel() {
        let mut scroll = PendingScroll::default();
        scroll.axes[1].notches = Some(-2);
        let expected = AxisInput {
            source: AxisSource::Wheel,
            amount: [None, None],
            v120: [None, Some(-240.0)],
            stop: [false, false],
        };
        assert_eq!(scroll.finish(), Some(expected));
    }

    #[test]
    fn a_stop_alone_is_sent() {
        let mut scroll = PendingScroll {
            source: Some(AxisSource::Finger),
            ..PendingScroll::default()
        };
        scroll.axes[0].stop = true;
        let expected = AxisInput {
            source: AxisSource::Finger,
            amount: [None, None],
            v120: [None, None],
            stop: [true, false],
        };
        assert_eq!(scroll.finish(), Some(expected));
    }
}
