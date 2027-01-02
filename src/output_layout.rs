//! Makes the outputs match the config file and what display tools changed on
//! top of it: which are on, and each one's mode, scale, orientation and
//! position. The checks are in [`crate::output_config`].

use smithay::{
    output::{Mode, Output, Scale},
    utils::Transform,
};
use tracing::{error, info, warn};

use crate::{
    headless,
    output_config::{Active, Head, Override, Plan},
    outputs::Positions,
    state::{Backend, State},
    udev, winit,
};

impl State {
    /// Every connected monitor, also those that are off.
    pub fn output_heads(&self) -> Vec<Head> {
        match &self.backend {
            Backend::Winit(winit) => vec![winit::head(winit)],
            Backend::Udev(udev) => udev::heads(udev, &self.config.output),
            Backend::Headless(headless) => headless::heads(headless, &self.config.output),
        }
    }

    /// False while another VT has the GPU.
    pub fn can_configure_outputs(&self) -> bool {
        match &self.backend {
            Backend::Udev(udev) => udev.is_active(),
            Backend::Winit(_) | Backend::Headless(_) => true,
        }
    }

    /// Carries out a checked request until each output is unplugged or
    /// rustwm exits. When the GPU refuses part of it, everything goes back to
    /// how it was, except that windows of an output that was turned off stay
    /// where they went, and this returns false.
    pub fn configure_outputs(&mut self, plan: Plan) -> bool {
        let were_on: Vec<String> = self.space.outputs().map(Output::name).collect();
        let old = std::mem::replace(&mut self.output_overrides, plan.overrides);
        if self.apply_output_layout(&plan.turn_on) {
            return true;
        }
        warn!("the outputs could not be configured as asked; going back");
        self.output_overrides = old;
        if !self.apply_output_layout(&were_on) {
            error!("not every output could be put back");
        }
        false
    }

    /// Applies the config file and `output_overrides` to every output that is
    /// on, and turns on those named in `turn_on`. Stops and returns false when
    /// the GPU refuses something.
    pub fn apply_output_layout(&mut self, turn_on: &[String]) -> bool {
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        let (off, on): (Vec<Output>, Vec<Output>) = outputs
            .into_iter()
            .partition(|output| self.output_override(&output.name()).off);
        // First, since the others may need the bandwidth or the display
        // controller.
        for output in &off {
            self.turn_off_output(output);
        }
        let applied = on.iter().all(|output| self.apply_output_settings(output))
            && turn_on.iter().all(|name| self.turn_on_output(name));
        self.arrange_outputs();
        applied
    }

    pub fn output_override(&self, name: &str) -> Override {
        self.output_overrides.get(name).cloned().unwrap_or_default()
    }

    /// Where the outputs that have a position of their own go.
    pub fn output_positions(&self) -> Positions {
        let config = self.config.output.monitor.iter();
        let mut positions: Positions = config
            .filter_map(|(name, monitor)| Some((name.clone(), monitor.position()?)))
            .collect();
        let overrides = self.output_overrides.iter();
        positions.extend(overrides.filter_map(|(name, o)| Some((name.clone(), o.position?))));
        positions
    }

    /// Forgets the overrides of outputs that were unplugged.
    pub fn keep_overrides_of(&mut self, connected: &[String]) {
        self.output_overrides
            .retain(|name, _| connected.contains(name));
    }

    /// Lets outputs turn on again that a tool turned off, when no other is
    /// left: unplugging the only monitor in use must not leave a laptop dark.
    /// Returns their names.
    pub fn release_turned_off_outputs(&mut self) -> Vec<String> {
        if self.space.outputs().next().is_some() {
            return Vec::new();
        }
        let off = self.output_overrides.iter_mut().filter(|(_, o)| o.off);
        off.map(|(name, entry)| {
            info!(output = name, "no other output is left; turning it on");
            entry.off = false;
            name.clone()
        })
        .collect()
    }

    fn turn_off_output(&mut self, output: &Output) {
        info!(output = output.name(), "output turned off");
        match self.backend {
            Backend::Udev(_) => udev::turn_off(self, output),
            Backend::Headless(_) => headless::turn_off(self, output),
            // The only output, which has to stay on.
            Backend::Winit(_) => {}
        }
    }

    fn turn_on_output(&mut self, name: &str) -> bool {
        if self.space.outputs().any(|output| output.name() == name) {
            return true;
        }
        match self.backend {
            Backend::Udev(_) => udev::turn_on(self, name),
            Backend::Headless(_) => headless::turn_on(self, name)
                .inspect_err(|err| error!(%err, output = name, "failed to turn on the output"))
                .is_ok(),
            Backend::Winit(_) => false,
        }
    }

    /// Gives `output`, which is on, its mode, scale and orientation.
    fn apply_output_settings(&mut self, output: &Output) -> bool {
        let name = output.name();
        let heads = self.output_heads();
        let Some((head, now)) = heads
            .iter()
            .find(|head| head.name == name)
            .and_then(|head| Some((head, head.active?)))
        else {
            return true;
        };
        let wanted = self.output_override(&name);

        let mode = wanted.mode.or(head.preferred).unwrap_or(now.mode);
        if mode != now.mode && !self.set_output_mode(output, mode) {
            return false;
        }
        let scale = wanted
            .scale
            .unwrap_or_else(|| self.default_output_scale(head, mode));
        let transform = wanted.transform.unwrap_or(match self.backend {
            Backend::Winit(_) => now.transform,
            _ => Transform::Normal,
        });
        let settings = Active {
            mode,
            scale,
            transform,
            ..now
        };
        if settings == now {
            return true;
        }
        info!(
            output = name,
            width = mode.size.w,
            height = mode.size.h,
            refresh_mhz = mode.refresh,
            scale,
            ?transform,
            "output changed"
        );
        output.change_current_state(None, Some(transform), Some(Scale::Fractional(scale)), None);
        if let Backend::Udev(udev) = &mut self.backend {
            udev.load_cursors();
        }
        self.output_rescaled(output);
        true
    }

    fn set_output_mode(&mut self, output: &Output, mode: Mode) -> bool {
        match self.backend {
            Backend::Udev(_) => udev::set_mode(self, output, mode),
            Backend::Headless(_) => headless::set_mode(self, output, mode),
            // The host decides the window's size.
            Backend::Winit(_) => false,
        }
    }

    /// The scale from the config file, or a guess for `mode`.
    fn default_output_scale(&self, head: &Head, mode: Mode) -> f64 {
        match self.backend {
            Backend::Udev(_) => udev::output_scale(
                &self.config.output,
                &head.name,
                mode,
                head.size_mm.0.max(0) as u32,
            ),
            Backend::Winit(_) | Backend::Headless(_) => head.default_scale,
        }
    }
}

/// The settings of an output that is on, as display tools see them.
pub fn active(output: &Output) -> Option<Active> {
    let position = output.current_location();
    Some(Active {
        mode: output.current_mode()?,
        position: (position.x, position.y),
        scale: output.current_scale().fractional_scale(),
        transform: output.current_transform(),
    })
}
