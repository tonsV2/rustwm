//! Tooltips and menus of layer surfaces, such as the panel's, while the
//! overview is open. They are `xdg_popup`s, which Smithay draws with their
//! layer surface in the space, behind the overview, so they are drawn again
//! in front of it, and a menu takes the input before the overview does.

use smithay::{
    backend::renderer::element::{
        Kind,
        surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
        utils::CropRenderElement,
    },
    desktop::{PopupGrab, PopupManager, PopupUngrabStrategy, layer_map_for_output},
    output::Output,
    reexports::wayland_server::Resource,
    utils::SERIAL_COUNTER,
    wayland::shell::wlr_layer::Layer,
};

use crate::{state::State, switcher::SwitcherElement};

impl State {
    /// The popups to draw in front of the overview on `output`, front to
    /// back. Empty while no overview covers it, when the space already
    /// shows them. They are cut to the overview's area: beside it, over the
    /// panel, the space's copy shows, and drawing a translucent popup twice
    /// there would make it darker.
    pub fn layer_popup_elements(&mut self, output: &Output) -> Vec<SwitcherElement> {
        if !self.overview.covers(output) {
            return Vec::new();
        }
        let renderer = self.backend.renderer();
        let scale = output.current_scale().fractional_scale();
        let layers = layer_map_for_output(output);
        let overview_area = layers
            .non_exclusive_zone()
            .to_f64()
            .to_physical(scale)
            .to_i32_round();

        let mut elements = Vec::new();
        for layer in layers
            .layers()
            .rev()
            .filter(|layer| matches!(layer.layer(), Layer::Top | Layer::Overlay))
        {
            let Some(geometry) = layers.layer_geometry(layer) else {
                continue;
            };
            // Rounded in two steps, as Smithay does, so both copies of a
            // popup line up at fractional scales.
            let layer_location = geometry.loc.to_physical_precise_round::<f64, i32>(scale);
            for (popup, location) in PopupManager::popups_for_surface(layer.wl_surface()) {
                let offset = (location - popup.geometry().loc).to_physical_precise_round(scale);
                let surfaces: Vec<WaylandSurfaceRenderElement<_>> =
                    render_elements_from_surface_tree(
                        renderer,
                        popup.wl_surface(),
                        layer_location + offset,
                        scale,
                        1.0,
                        Kind::Unspecified,
                    );
                elements.extend(surfaces.into_iter().filter_map(|surface| {
                    CropRenderElement::from_element(surface, scale, overview_area)
                        .map(SwitcherElement::Cropped)
                }));
            }
        }
        elements
    }

    /// Whether an open menu of a layer surface holds the keyboard and the
    /// pointer. Must not be called from inside the keyboard's input filter,
    /// which runs with the keyboard locked.
    pub fn layer_menu_open(&self) -> bool {
        self.layer_menu
            .as_ref()
            .is_some_and(|grab| !grab.has_ended() && self.holds_keyboard(grab))
    }

    fn holds_keyboard(&self, grab: &PopupGrab<State>) -> bool {
        self.seat
            .get_keyboard()
            .is_some_and(|keyboard| keyboard.has_grab(grab.serial()))
    }

    /// Closes the open menu of a layer surface, if there is one, and ends
    /// its grab. The caller sets the keyboard focus afterwards.
    pub fn close_layer_menu(&mut self) {
        let Some(mut grab) = self.layer_menu.take() else {
            return;
        };
        // Also when something else already took the keyboard grab away,
        // so the menu does not stay on screen without one.
        grab.ungrab(PopupUngrabStrategy::All);
        if self.holds_keyboard(&grab) {
            self.release_grabs();
        }
    }

    /// Puts the keyboard focus back after a menu of a layer surface has
    /// closed, by a pick, Escape or a click outside it. Smithay hands the
    /// focus to the menu's layer surface, but the panel does not take keys:
    /// they belong to the overview or the focused window.
    pub fn after_layer_menu(&mut self) {
        if self.layer_menu.is_some() && !self.layer_menu_open() {
            self.focus_layer_menu_root();
            self.end_layer_menu_pointer_grab();
            self.close_layer_menu();
            self.sync_focus();
            self.refresh_pointer_focus();
        }
    }

    /// Smithay ends a finished menu's pointer grab only on the next pointer
    /// event, and swallows that event: the next move would not reach the
    /// panel, which would take the click after it at the old position.
    fn end_layer_menu_pointer_grab(&mut self) {
        let Some(serial) = self.layer_menu.as_ref().map(|grab| grab.serial()) else {
            return;
        };
        if let Some(pointer) = self.seat.get_pointer()
            && pointer.has_grab(serial)
        {
            let time = self.start_time.elapsed().as_millis() as u32;
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
        }
    }

    /// Gives the keyboard to the closed menu's layer surface for a moment,
    /// as Smithay does on the next key. No leave is sent for a destroyed
    /// popup, so without this enter and the leave that follows it GTK 3
    /// keeps the dead menu as its keyboard focus and closes every later menu
    /// as soon as it opens.
    fn focus_layer_menu_root(&mut self) {
        let Some(root) = self
            .layer_menu
            .as_ref()
            .filter(|grab| grab.has_ended())
            .and_then(|grab| grab.current_grab())
            .filter(|root| root.is_alive())
        else {
            return;
        };
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, Some(root), SERIAL_COUNTER.next_serial());
        }
    }
}
