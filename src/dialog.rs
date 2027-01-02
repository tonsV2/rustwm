//! Dialogs: windows with a parent. They open centred over their parent and
//! follow it when it is snapped or laid out again. A modal dialog
//! (xdg-dialog) also stays above its parent and takes the focus whenever
//! the parent would get it, as in GNOME, so clicking a window that waits on
//! a dialog brings the dialog forward.

use smithay::{
    delegate_xdg_dialog,
    desktop::Window,
    utils::{Logical, Point, Rectangle, Size},
    wayland::{
        compositor::with_states,
        shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData, dialog::XdgDialogHandler},
    },
};
use tracing::{debug, info};

use crate::{focus::WindowId, layout::Rect, state::State, window::ManagedWindow};

impl State {
    /// The window that `id` is a dialog of.
    pub fn parent_of(&self, id: WindowId) -> Option<WindowId> {
        let parent = self.window(id)?.window.toplevel()?.parent()?;
        self.window_for_surface(&parent).map(|w| w.id)
    }

    /// The shown dialogs of window `id`, modal or not.
    fn dialogs_of(&self, id: WindowId) -> Vec<WindowId> {
        self.windows
            .iter()
            .filter(|w| w.on_screen() && w.id != id && self.parent_of(w.id) == Some(id))
            .map(|w| w.id)
            .collect()
    }

    /// Window `id`'s shown modal dialogs, least recently used first.
    fn modal_dialogs_of(&self, id: WindowId) -> Vec<WindowId> {
        let mut dialogs: Vec<WindowId> = self
            .dialogs_of(id)
            .into_iter()
            .filter(|&dialog| self.window(dialog).is_some_and(is_modal))
            .collect();
        let recency = |dialog: &WindowId| {
            let order = self.focus.order();
            order
                .iter()
                .position(|w| w == dialog)
                .unwrap_or(order.len())
        };
        dialogs.sort_by_key(|dialog| std::cmp::Reverse(recency(dialog)));
        dialogs
    }

    /// The modal dialog that window `id` waits on, the most recently used
    /// if there are several, and the one that dialog waits on in turn: the
    /// window that should have the focus instead.
    pub fn modal_dialog_of(&self, id: WindowId) -> Option<WindowId> {
        let mut found = None;
        let mut current = id;
        // Bounded, so a client making a loop of parents cannot hang us.
        for _ in 0..self.windows.len() {
            let Some(modal) = self.modal_dialogs_of(current).pop() else {
                break;
            };
            found = Some(modal);
            current = modal;
        }
        found
    }

    /// The window that window `id` stands in for: itself, or for a modal
    /// dialog the window that waits on it (and so on up). Alt+Tab shows a
    /// window and the modal dialog it waits on as one entry.
    pub fn modal_root_of(&self, id: WindowId) -> WindowId {
        let mut current = id;
        for _ in 0..self.windows.len() {
            let Some(parent) = self.parent_of(current) else {
                break;
            };
            if !self.window(current).is_some_and(is_modal) {
                break;
            }
            current = parent;
        }
        current
    }

    /// Window `id` if it is in a group, or else the nearest window it is a
    /// dialog of that is: the group a focused dialog acts for.
    pub fn grouped_window_of(&self, id: WindowId) -> Option<WindowId> {
        std::iter::once(id)
            .chain(self.ancestors_of(id))
            .find(|&w| self.groups.group_of(w).is_some())
    }

    /// The windows that window `id` is a dialog of, its parent first.
    pub fn ancestors_of(&self, id: WindowId) -> Vec<WindowId> {
        let mut ancestors = Vec::new();
        let mut current = id;
        while let Some(parent) = self.parent_of(current) {
            if parent == id || ancestors.contains(&parent) {
                break;
            }
            ancestors.push(parent);
            current = parent;
        }
        ancestors
    }

    /// Raises window `id` and then its modal dialogs, the most recently
    /// used last, so they stay above it.
    pub fn raise_with_dialogs(&mut self, id: WindowId, activate: bool) {
        let Some(element) = self
            .window(id)
            .filter(|w| w.on_screen())
            .map(|w| w.window.clone())
        else {
            return;
        };
        self.space.raise_element(&element, activate);
        let mut raised = vec![id];
        let mut pending = self.modal_dialogs_of(id);
        pending.reverse();
        // Each once, so a client making a loop of parents cannot hang us.
        while let Some(dialog) = pending.pop() {
            if raised.contains(&dialog) {
                continue;
            }
            raised.push(dialog);
            if let Some(element) = self.window(dialog).map(|w| w.window.clone()) {
                self.space.raise_element(&element, false);
            }
            let mut inner = self.modal_dialogs_of(dialog);
            inner.reverse();
            pending.extend(inner);
        }
    }

    /// Where floating dialog `window` goes: centred over its parent, kept
    /// inside the usable area. `None` without a shown parent.
    pub fn dialog_location(&self, window: &ManagedWindow) -> Option<Point<i32, Logical>> {
        let parent = self.window(self.parent_of(window.id)?)?;
        let parent_geometry = self.space.element_geometry(&parent.window)?;
        // The parent's output, where the dialog is shown.
        let area = self.usable_area(&parent.output)?;
        Some(centred_over(
            parent_geometry,
            window.window.geometry().size,
            area,
        ))
    }

    /// Where window `id` goes on the screen: the corner of its output while
    /// it is full screen, or of its layout's slot; a floating dialog goes
    /// over its parent, or in the middle without one. Worked out without the
    /// space, so it also holds for windows not in it, such as minimized ones.
    pub fn resting_location(&self, id: WindowId) -> Option<Point<i32, Logical>> {
        // From the outermost window in, since each dialog's place follows
        // from its parent's.
        let mut chain = self.ancestors_of(id);
        chain.reverse();
        chain.push(id);

        let mut parent: Option<(&ManagedWindow, Rectangle<i32, Logical>)> = None;
        let mut location = None;
        for window in chain.into_iter().filter_map(|w| self.window(w)) {
            if !window.mapped {
                parent = None;
                continue;
            }
            let mut size = window.window.geometry().size;
            let place = match (window.fullscreen, window.layout, parent) {
                // The client may not have taken on the size of its place yet.
                (true, _, _) => {
                    let geometry = self.space.output_geometry(&window.output)?;
                    size = geometry.size;
                    geometry.loc
                }
                (false, Some(layout), _) => {
                    let slot = layout.geometry(self.usable_area(&window.output)?);
                    size = (slot.width, slot.height).into();
                    (slot.x, slot.y).into()
                }
                (false, None, Some((parent, geometry))) => {
                    centred_over(geometry, size, self.usable_area(&parent.output)?)
                }
                (false, None, None) => {
                    let area = self.usable_area(&window.output)?;
                    (
                        area.x + (area.width - size.w).max(0) / 2,
                        area.y + (area.height - size.h).max(0) / 2,
                    )
                        .into()
                }
            };
            parent = Some((window, Rectangle::new(place, size)));
            location = Some(place);
        }
        location
    }

    /// Puts window `id` in the space at its place, in front of the others.
    pub fn place_window(&mut self, id: WindowId) {
        let Some(location) = self.resting_location(id) else {
            return;
        };
        let Some(element) = self.window(id).map(|w| w.window.clone()) else {
            return;
        };
        debug!(
            window = id.0,
            ?location,
            size = ?element.geometry().size,
            "window placed"
        );
        self.space.map_element(element, location, false);
    }

    /// Centres window `id`'s floating dialogs, and theirs, over it again,
    /// after it moved.
    pub fn place_dialogs_of(&mut self, id: WindowId) {
        let mut placed = vec![id];
        let mut pending = self.dialogs_of(id);
        while let Some(dialog) = pending.pop() {
            // Each once, so a client making a loop of parents cannot hang us.
            if placed.contains(&dialog) {
                continue;
            }
            placed.push(dialog);
            // Snapped and full-screen dialogs have places of their own.
            if let Some(window) = self
                .window(dialog)
                .filter(|w| w.layout.is_none() && !w.fullscreen)
                .cloned()
                && let Some(location) = self.dialog_location(&window)
            {
                self.move_element(window.window, location);
            }
            pending.extend(self.dialogs_of(dialog));
        }
    }

    /// Moves a shown window to `location` without changing which windows
    /// are in front of it.
    pub fn move_element(&mut self, element: Window, location: Point<i32, Logical>) {
        // Mapping moves the window to the top, so the windows that were
        // above it are raised again in their order.
        let above: Vec<Window> = self
            .space
            .elements()
            .skip_while(|e| *e != &element)
            .skip(1)
            .cloned()
            .collect();
        self.space.map_element(element, location, false);
        for window in above {
            self.space.raise_element(&window, false);
        }
    }
}

/// Where something of `size` goes to be centred over `parent`, as far as
/// `area` has the room.
fn centred_over(
    parent: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
    area: Rect,
) -> Point<i32, Logical> {
    let centre = parent.loc + parent.size.downscale(2).to_point();
    let x = (centre.x - size.w / 2).clamp(area.x, (area.x + area.width - size.w).max(area.x));
    let y = (centre.y - size.h / 2).clamp(area.y, (area.y + area.height - size.h).max(area.y));
    (x, y).into()
}

/// Whether `window` is a modal dialog.
fn is_modal(window: &ManagedWindow) -> bool {
    window.mapped
        && window.wl_surface().is_some_and(|surface| {
            with_states(surface, |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .and_then(|data| data.lock().ok())
                    .is_some_and(|data| data.modal)
            })
        })
}

impl XdgDialogHandler for State {
    /// A dialog that becomes modal while its parent has the focus takes it.
    fn modal_changed(&mut self, toplevel: ToplevelSurface, is_modal: bool) {
        let Some(id) = self.window_for_surface(toplevel.wl_surface()).map(|w| w.id) else {
            return;
        };
        info!(window = id.0, is_modal, "dialog modality changed");
        if is_modal && self.parent_of(id).is_some() && self.parent_of(id) == self.focused_window() {
            self.sync_focus();
        }
    }
}
delegate_xdg_dialog!(State);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialogs_are_centred_but_stay_in_the_area() {
        let area = Rect::new(0, 30, 1920, 1050);
        let centred = |parent: (i32, i32, i32, i32), size: (i32, i32)| {
            let (x, y, width, height) = parent;
            let parent = Rectangle::new((x, y).into(), (width, height).into());
            let location = centred_over(parent, size.into(), area);
            (location.x, location.y)
        };
        assert_eq!(centred((960, 30, 960, 1050), (400, 200)), (1240, 455));
        // Wider than its parent, at the screen's edge.
        assert_eq!(centred((0, 30, 200, 100), (400, 200)), (0, 30));
        // Larger than the area: its top left corner stays visible.
        assert_eq!(centred((0, 30, 1920, 1050), (3000, 2000)), (0, 30));
    }
}
