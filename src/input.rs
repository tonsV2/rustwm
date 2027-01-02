//! Routes input events to keybindings and clients.

use std::time::Duration;

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, DeviceCapability, Event,
        InputBackend, InputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
        PointerMotionEvent,
    },
    desktop::layer_map_for_output,
    input::{
        keyboard::{FilterResult, KeyboardTarget, Keycode, Keysym, KeysymHandle, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, MotionEvent, RelativeMotionEvent},
    },
    reexports::calloop::timer::{TimeoutAction, Timer},
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::shell::wlr_layer::Layer,
};

use crate::{
    commands,
    end_session::DialogKey,
    focus::WindowId,
    keyboard::{Action, App, Command, Key, Mods, Shot},
    layout::{Direction, Layout, Rect},
    outputs,
    state::State,
    swipe::{self, SwipeInput},
    switcher::SCROLL_STEP,
    udev,
};
use tracing::{info, warn};

impl State {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        let activity = match &event {
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. } => None,
            InputEvent::Keyboard { event } => Some(Activity::Key(event.state())),
            InputEvent::PointerButton { event } if event.state() == ButtonState::Pressed => {
                Some(Activity::ButtonPress(event.button_code()))
            }
            _ => Some(Activity::Other),
        };
        let delivery = match activity {
            Some(activity) => self.user_activity(activity),
            None => Delivery::Normal,
        };
        if delivery == Delivery::Drop {
            return;
        }
        match event {
            InputEvent::Keyboard { event } => self.handle_key(
                event.key_code(),
                event.state(),
                Event::time_msec(&event),
                delivery == Delivery::SwallowKey,
            ),
            InputEvent::PointerMotion { event } => self.on_pointer_motion::<I>(event),
            InputEvent::PointerMotionAbsolute { event } => {
                self.on_pointer_motion_absolute::<I>(event)
            }
            InputEvent::PointerButton { event } => {
                self.handle_pointer_button(event.button_code(), event.state(), event.time_msec())
            }
            InputEvent::PointerAxis { event } => {
                self.handle_pointer_axis(AxisInput::from_event::<I>(&event), event.time_msec())
            }
            // The releases of the keys held on it may never come.
            InputEvent::DeviceRemoved { device }
                if device.has_capability(DeviceCapability::Keyboard) =>
            {
                self.screenshot_overlay_stop_glide();
            }
            _ => {}
        }
    }

    /// Input from the control socket (`rustwmctl test key`), handled as if
    /// a keyboard had sent it. `keycode` is the xkb keycode.
    pub fn inject_key(&mut self, keycode: Keycode, state: KeyState) {
        let delivery = self.user_activity(Activity::Key(state));
        let time = self.input_time();
        self.handle_key(keycode, state, time, delivery == Delivery::SwallowKey);
    }

    /// Moves the pointer to `pos`, as if a mouse had moved it there.
    pub fn inject_pointer_motion(&mut self, pos: Point<f64, Logical>) {
        self.user_activity(Activity::Other);
        let time = self.input_time();
        let pos = self.clamp_to_screen(pos);
        self.move_pointer(pos, None, time);
    }

    /// Moves the pointer by `delta`, as if a mouse had, raw motion included.
    pub fn inject_relative_motion(&mut self, delta: Point<f64, Logical>) {
        self.user_activity(Activity::Other);
        let relative = RelativeMotionEvent {
            delta,
            delta_unaccel: delta,
            utime: self.start_time.elapsed().as_micros() as u64,
        };
        let time = self.input_time();
        self.move_pointer_by(relative, time);
    }

    /// `pos` moved onto the nearest output, as a mouse cannot leave them.
    pub fn clamp_to_screen(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        let areas: Vec<Rect> = self
            .space
            .outputs()
            .filter_map(|output| self.space.output_geometry(output))
            .map(|geo| Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h))
            .collect();
        outputs::clamp(pos.x, pos.y, &areas).into()
    }

    pub fn inject_pointer_button(&mut self, button: u32, state: ButtonState) {
        let activity = match state {
            ButtonState::Pressed => Activity::ButtonPress(button),
            ButtonState::Released => Activity::Other,
        };
        if self.user_activity(activity) == Delivery::Drop {
            return;
        }
        let time = self.input_time();
        self.handle_pointer_button(button, state, time);
    }

    /// Scrolls a mouse wheel by `dy` logical pixels, 15 to a notch.
    pub fn inject_scroll(&mut self, dy: f64) {
        self.inject_axis(AxisInput {
            source: AxisSource::Wheel,
            amount: [None, None],
            v120: [None, Some(dy * 120.0 / 15.0)],
            stop: [false, false],
        });
    }

    pub fn inject_axis(&mut self, input: AxisInput) {
        self.user_activity(Activity::Other);
        let time = self.input_time();
        self.handle_pointer_axis(input, time);
    }

    /// A touchpad swipe, from libinput or the control socket.
    pub fn inject_swipe(&mut self, input: SwipeInput) {
        self.user_activity(Activity::Other);
        let Some(direction) = self.swipe.input(input) else {
            return;
        };
        // Super held meanwhile is a modifier, so letting it go must not
        // toggle the overview.
        self.bindings.pointer_button();
        if let Some(action) = swipe::action(direction, self.swipe_scene()) {
            info!(?direction, "swipe");
            self.run_action(action);
        }
    }

    fn swipe_scene(&self) -> swipe::Scene {
        swipe::Scene {
            blocked: self.is_locked()
                || self.end_session.is_modal()
                || self.screenshot_overlay_open()
                || self.focus.is_switching()
                || (self.can_inhibit_shortcuts() && self.shortcuts_inhibited()),
            menu: self.overview.open && self.layer_menu_open(),
            overview: self.overview.open,
            desktop: self.desktops.current(),
        }
    }

    /// Counts a virtual keyboard's key as user activity and says whether it
    /// may reach a window. It never reaches the bindings.
    pub fn virtual_key_activity(&mut self, state: KeyState) -> bool {
        self.user_activity(Activity::Key(state)) == Delivery::Normal
    }

    pub fn input_time(&self) -> u32 {
        self.start_time.elapsed().as_millis() as u32
    }

    /// The user is here: the idle timers restart, the monitor wakes and a
    /// dark screen lights up. Runs before every input event, real or
    /// injected, and says what becomes of the event.
    fn user_activity(&mut self, activity: Activity) -> Delivery {
        self.idle_activity();
        let woke = self.any_output_off();
        self.power_on_outputs();
        // A click that turns a dark screen on was aimed at nothing the user
        // could see, such as a button of the panel waiting for windows to
        // close, so it goes nowhere. Its release is dropped too.
        if woke && let Activity::ButtonPress(button) = activity {
            self.suppressed_buttons.insert(button);
            self.wake_screen();
            return Delivery::Drop;
        }
        // A key's release says nothing new, so it does not light the
        // screen: after Super+l the lock stays dark until the next press.
        if activity != Activity::Key(KeyState::Released) {
            self.wake_screen();
        }
        // Likewise a key that wakes a dark screen while windows are being
        // closed: Space or Return could answer a save prompt the user
        // cannot see and let the action go ahead. Only this very event is
        // swallowed; a pointer motion that wakes the screen must not cost
        // the next key press.
        if woke
            && activity == Activity::Key(KeyState::Pressed)
            && self.end_session.machine.waiting_for_windows()
        {
            return Delivery::SwallowKey;
        }
        Delivery::Normal
    }

    /// Handles a key; `swallow` drops a press, and later its release, from
    /// the bindings and the windows alike.
    fn handle_key(&mut self, keycode: Keycode, key_state: KeyState, time: u32, swallow: bool) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let pressed = key_state == KeyState::Pressed;
        let serial = SERIAL_COUNTER.next_serial();

        // Any other key, or releasing the held one, stops a repeating key.
        if pressed
            || self
                .key_repeat
                .is_some_and(|(held, _)| held == keycode.raw())
        {
            self.stop_key_repeat();
        }

        // Read here because the filter below runs with the keyboard locked.
        self.bindings.overview_menu = self.layer_menu_open();
        let can_inhibit = self.can_inhibit_shortcuts();
        let inhibited = can_inhibit && self.shortcuts_inhibited();
        let has_inhibitor = can_inhibit && self.has_shortcuts_inhibitor();

        // The filter runs after xkb has applied this key, so `mods` already
        // reflects it: on Super's release, `logo` is false.
        let mut action = None;
        let mut typed = None;
        let mods_before = keyboard.modifier_state();
        let intercepted = keyboard.input::<(), _>(
            self,
            keycode,
            key_state,
            serial,
            time,
            |state, mods, handle| {
                let mods = binding_mods(mods);
                let commands = &state.config.commands;
                let key = match classify_with_shift(&handle) {
                    // An empty command leaves the key to the client.
                    key if key
                        .outside_command()
                        .is_some_and(|command| commands.get(command).is_empty()) =>
                    {
                        Key::Other
                    }
                    key if mods.logo
                        && App::for_key(key).is_some_and(|app| commands.app(app).is_empty()) =>
                    {
                        Key::Other
                    }
                    key => key,
                };
                state.bindings.switching = state.focus.is_switching();
                state.bindings.grouped = state
                    .focused_window()
                    .is_some_and(|id| state.grouped_window_of(id).is_some());
                state.bindings.locked = state.is_locked();
                state.bindings.time = time;
                state.bindings.overview = state.overview.open;
                state.bindings.overview_desktops = state.overview.shows_desktops();
                state.bindings.overview_text = state.overview.has_text();
                state.bindings.desktop = state.desktops.current();
                state.bindings.dialog = state.end_session.is_modal();
                state.bindings.screenshot = state.screenshot_overlay_open();
                state.bindings.share = state.share_picker_open();
                state.bindings.inhibited = inhibited;
                state.bindings.has_inhibitor = has_inhibitor;
                let outcome = if swallow && pressed {
                    state.bindings.swallow(keycode.raw())
                } else {
                    state.bindings.key(keycode.raw(), key, pressed, mods)
                };
                action = outcome.action;
                if action == Some(Action::OverviewType) {
                    typed = handle.modified_sym().key_char();
                }
                if outcome.forward {
                    FilterResult::Forward
                } else {
                    FilterResult::Intercept(())
                }
            },
        );

        // Smithay keeps an intercepted key's modifiers from the client too.
        // The client has to know them, or a Shift pressed in the screenshot
        // overlay and still held when it closes would do nothing in the
        // window, and one released there would stay down.
        let mods = keyboard.modifier_state();
        if intercepted.is_some()
            && mods != mods_before
            && let Some(focus) = keyboard.current_focus()
        {
            let seat = self.seat.clone();
            KeyboardTarget::modifiers(&focus, &seat, self, mods, serial);
        }

        if let Some(action) = action {
            self.perform(action, typed);
            if action.repeats() {
                self.start_key_repeat(keycode.raw(), action, typed);
            }
        }

        // The overlay's held arrows glide the area on a timer of their own
        // rather than repeating: two of them combine, and the releases and
        // the modifiers matter, so it hears of every key.
        let arrow = match action {
            Some(Action::ScreenshotMove { direction, .. }) => Some(direction),
            _ => None,
        };
        self.screenshot_overlay_key(keycode.raw(), arrow, pressed, binding_mods(&mods));
    }

    /// Runs `action`; `typed` is the character of a key typed into the
    /// overview's search.
    fn perform(&mut self, action: Action, typed: Option<char>) {
        match (action, typed) {
            (Action::OverviewType, Some(c)) => self.overview_type(c),
            (Action::OverviewType, None) => {}
            (action, _) => self.run_action(action),
        }
    }

    /// Runs `action` again at the key repeat rate while its key is held,
    /// after the usual repeat delay. Clients repeat keys themselves, but
    /// these never reach one.
    fn start_key_repeat(&mut self, keycode: u32, action: Action, typed: Option<char>) {
        let delay = Duration::from_millis(self.config.keyboard.repeat_delay as u64);
        let interval = Duration::from_millis(1000 / self.config.keyboard.repeat_rate as u64);
        let timer = Timer::from_duration(delay);
        let inserted = self.loop_handle.insert_source(timer, move |_, _, state| {
            state.perform(action, typed);
            TimeoutAction::ToDuration(interval)
        });
        match inserted {
            Ok(token) => self.key_repeat = Some((keycode, token)),
            Err(err) => warn!(%err, "failed to schedule key repeat"),
        }
    }

    /// Stops repeating a held key, if one repeats.
    pub fn stop_key_repeat(&mut self) {
        if let Some((_, token)) = self.key_repeat.take() {
            self.loop_handle.remove(token);
        }
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::ToggleOverview => self.toggle_overview(),
            Action::ZoomOverview => self.zoom_overview(),
            Action::CloseOverview => self.close_overview(),
            Action::OverviewActivate => self.overview_activate(),
            Action::OverviewMove(direction) => self.overview_move(direction),
            Action::OverviewEdit(edit) => self.overview_edit(edit),
            // Handled above, where the key's character is known.
            Action::OverviewType => {}
            Action::Snap {
                direction,
                first_in_hold,
            } => {
                if let Some(id) = self.shortcut_window() {
                    self.bring_forward_in_overview(id);
                    self.snap_window(id, direction, first_in_hold);
                }
            }
            Action::Switch { forward } => {
                self.step_switch(forward);
                self.release_pointer_constraint();
            }
            Action::SwitchRow { down } => self.switch_row(down),
            Action::FinishSwitch => {
                if self.focus.is_switching() {
                    self.finish_switch();
                    self.update_pointer_constraint();
                }
            }
            Action::CancelSwitch => self.cancel_switch(),
            Action::SwitchVt(vt) => udev::change_vt(self, vt),
            Action::Run(command) => self.run_command(command),
            Action::Screenshot(Shot::Screen) => self.screenshot_screen(),
            Action::Screenshot(Shot::Window) => {
                if let Some(id) = self.shortcut_window() {
                    self.screenshot_window(id, false);
                }
            }
            Action::ScreenshotOverlay { area } => self.open_screenshot_overlay(area),
            Action::ScreenshotConfirm => self.screenshot_overlay_confirm(),
            Action::ScreenshotMove { direction, far } => {
                self.screenshot_overlay_move(direction, far);
            }
            Action::ScreenshotCancel => self.screenshot_overlay_cancel(),
            Action::SharePickMove { forward } => self.share_picker_step(forward),
            Action::SharePickRow { down } => self.share_picker_row(down),
            Action::SharePickConfirm => self.share_picker_confirm(),
            Action::SharePickCancel => self.cancel_share_picker(),
            Action::Spawn(app) => {
                // As if the overview had not been open.
                self.close_overview();
                info!(?app, "starting from shortcut");
                commands::run(self.config.commands.app(app), &self.child_env(), || {});
            }
            Action::Close => {
                if let Some(id) = self.shortcut_window() {
                    self.close_window(id);
                }
            }
            Action::Minimize => {
                if let Some(id) = self.shortcut_window() {
                    self.minimize_window(id);
                }
            }
            Action::SwitchDesktop(desktop) => self.switch_desktop(desktop),
            Action::ShowDesktopIndicator => self.show_desktop_indicator(),
            Action::MoveToDesktop(desktop) => {
                if let Some(id) = self.shortcut_window() {
                    self.move_to_desktop(id, desktop);
                }
            }
            Action::MoveToOutput { right } => {
                if let Some(id) = self.shortcut_window() {
                    self.move_to_output(id, right);
                }
            }
            Action::TogglePin => {
                if let Some(id) = self.shortcut_window() {
                    self.toggle_pin(id);
                }
            }
            Action::Group => match self.shortcut_window() {
                Some(id) => {
                    self.bring_forward_in_overview(id);
                    self.group_visible(Some(id));
                }
                // In the overview, only with a window highlighted.
                None if !self.overview.open => self.group_visible(None),
                None => {}
            },
            Action::Ungroup => {
                if let Some(id) = self.shortcut_window() {
                    self.ungroup(id);
                }
            }
            Action::CycleGroup { forward } => self.cycle_group(forward),
            Action::ToggleNightLight => self.toggle_night_light(),
            Action::ToggleShortcutsInhibit => self.toggle_shortcuts_inhibit(),
            Action::Quit => {
                info!("quit requested");
                self.loop_signal.stop();
            }
            Action::DialogMove { forward } => self.end_session_key(DialogKey::Move { forward }),
            Action::DialogPress => self.end_session_key(DialogKey::Press),
            Action::DialogCancel => self.end_session_key(DialogKey::Cancel),
        }
    }

    /// The window a window shortcut such as Super+q acts on: the focused
    /// one, or in the overview the highlighted one, since that is the window
    /// the user is looking at. None in the overview when the highlight is on
    /// a search result or a desktop.
    fn shortcut_window(&self) -> Option<WindowId> {
        if self.overview.open {
            self.overview.highlighted_window()
        } else {
            self.focused_window()
        }
    }

    /// Focuses window `id`, picked in the overview, the way a desktop
    /// shortcut acts on the focused window: on the screen again if it was
    /// minimized, and raised, so a snap shows and Super+g
    /// groups it with what is on screen. Its keyboard focus waits for the
    /// overview to close, and the overview's highlight follows it to the
    /// front of the grid.
    fn bring_forward_in_overview(&mut self, id: WindowId) {
        if self.overview.open && self.focused_window() != Some(id) {
            self.focus_window(id);
        }
    }

    /// Snaps window `id`. A group member snapped to full screen is zoomed: the first Super+arrow of a later hold puts it back in the tile it had when the zooming hold began.
    fn snap_window(&mut self, id: WindowId, direction: Direction, first_in_hold: bool) {
        let Some(window) = self.window(id) else {
            return;
        };
        let (id, zoomed_from) = (window.id, window.unzoomed);
        // A hold belongs to one window: moving to another, by a click or the
        // overview's highlight, while Super is held starts afresh.
        let first_in_hold = first_in_hold || self.snap_hold.is_none_or(|(held, _)| held != id);
        // Floating dialogs snap as if they were fullscreen.
        let current = window.layout.unwrap_or(Layout::Fullscreen);
        let grouped = self.groups.group_of(id).is_some();
        if first_in_hold {
            self.snap_hold = Some((id, current));
        }
        let next = match zoomed_from {
            Some(tile) if grouped && first_in_hold && current == Layout::Fullscreen => tile,
            _ => current.after_direction(direction, first_in_hold),
        };
        let unzoomed = if grouped && next == Layout::Fullscreen {
            self.snap_hold
                .filter(|&(held, layout)| held == id && layout != Layout::Fullscreen)
                .map(|(_, layout)| layout)
                .or(zoomed_from)
        } else {
            None
        };
        if let Some(window) = self.windows.iter_mut().find(|w| w.id == id) {
            window.unzoomed = unzoomed;
        }
        self.set_layout(id, next);
    }

    /// Relative motion from a real mouse or touchpad (DRM backend).
    fn on_pointer_motion<I: InputBackend>(&mut self, event: I::PointerMotionEvent) {
        let relative = RelativeMotionEvent {
            delta: event.delta(),
            delta_unaccel: event.delta_unaccel(),
            utime: event.time(),
        };
        self.move_pointer_by(relative, event.time_msec());
    }

    fn move_pointer_by(&mut self, relative: RelativeMotionEvent, time: u32) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let pos = self.clamp_to_screen(pointer.current_location() + relative.delta);
        self.move_pointer(pos, Some(relative), time);
    }

    fn on_pointer_motion_absolute<I: InputBackend>(
        &mut self,
        event: I::PointerMotionAbsoluteEvent,
    ) {
        let Some(output) = self.first_output() else {
            return;
        };
        let Some(output_geo) = self.space.output_geometry(&output) else {
            return;
        };
        let pos = event.position_transformed(output_geo.size) + output_geo.loc.to_f64();
        self.move_pointer(pos, None, event.time_msec());
    }

    /// Moves the pointer to `pos`, as far as a pointer constraint lets it,
    /// and sends `relative`, the raw motion of a mouse, to clients that use
    /// relative-pointer.
    fn move_pointer(
        &mut self,
        pos: Point<f64, Logical>,
        relative: Option<RelativeMotionEvent>,
        time: u32,
    ) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let held = self.held_pointer();
        if let Some(held) = held.as_ref().filter(|h| h.locked) {
            // Held in place: the client only gets the raw motion.
            self.send_relative_motion(Some(held.focus()), relative);
            pointer.frame(self);
            return;
        }
        let (pos, under) = match &held {
            // The pointer keeps to the confining surface, even where the
            // panel or a notification covers it.
            Some(held) => (
                self.confine(held, pointer.current_location(), pos),
                Some(held.focus()),
            ),
            None if self.screenshot_overlay_open() => {
                self.end_session_pointer_moved(pos);
                self.screenshot_overlay_pointer_moved(pos);
                (pos, self.surface_under(pos))
            }
            None if self.share_picker_open() => {
                self.end_session_pointer_moved(pos);
                if pos != pointer.current_location() {
                    self.share_picker_pointer_moved();
                }
                (pos, self.surface_under(pos))
            }
            None => {
                self.panel_pointer_moved(pos);
                self.end_session_pointer_moved(pos);
                self.overview_pointer_moved(pos);
                self.switcher_pointer_moved();
                (pos, self.surface_under(pos))
            }
        };
        pointer.motion(
            self,
            under.clone(),
            &MotionEvent {
                location: pos,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        self.send_relative_motion(under, relative);
        pointer.frame(self);
        if held.is_none() {
            self.hot_corner_moved(pos);
        }
        self.update_pointer_constraint();
    }

    fn handle_pointer_button(&mut self, button: u32, state: ButtonState, time: u32) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();

        if state == ButtonState::Released && self.suppressed_buttons.remove(&button) {
            self.screenshot_overlay_released(pointer.current_location(), button);
            return;
        }
        if state == ButtonState::Pressed {
            // A new press means the release of any earlier swallowed press
            // was lost, such as when the mouse was unplugged mid-click.
            self.suppressed_buttons.remove(&button);
            self.bindings.pointer_button();
            if self.is_locked() {
                // The keyboard goes to the lock surface that was clicked.
                self.sync_focus();
            }
            if self.end_session_click(pointer.current_location())
                || self.screenshot_overlay_click(pointer.current_location(), button)
                || self.share_picker_click(pointer.current_location(), button)
                || self.overview_click(pointer.current_location(), button)
                || self.switcher_click(pointer.current_location())
            {
                self.suppressed_buttons.insert(button);
                return;
            }
            if !self.is_locked()
                && !pointer.is_grabbed()
                && let Some(id) = self.window_under(pointer.current_location())
            {
                if self.focus.current() != Some(id) {
                    info!(window = id.0, "window clicked");
                }
                self.focus_window(id);
            }
        }

        pointer.button(
            self,
            &ButtonEvent {
                button,
                state,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    fn handle_pointer_axis(&mut self, input: AxisInput, time: u32) {
        let source = input.source;
        let mut frame = AxisFrame::new(time).source(source);
        // How far the switcher scrolls along each axis, down and right
        // being forwards.
        let mut scrolled = [0.0; 2];

        for (i, axis) in [Axis::Horizontal, Axis::Vertical].into_iter().enumerate() {
            let discrete = input.v120[i];
            // Wheels report only discrete steps; 15 logical pixels per
            // notch matches what other compositors send.
            let amount = input.amount[i].unwrap_or_else(|| discrete.unwrap_or(0.0) * 15.0 / 120.0);
            // A wheel's amount is in degrees, and a notch is 10, 15 or 20
            // of them depending on the mouse, so the switcher counts
            // notches instead: one window each.
            scrolled[i] = match (source, discrete) {
                (AxisSource::Wheel | AxisSource::WheelTilt, Some(discrete)) => {
                    discrete * SCROLL_STEP / 120.0
                }
                _ => amount,
            };
            if amount != 0.0 {
                frame = frame.value(axis, amount);
                if let Some(discrete) = discrete {
                    frame = frame.v120(axis, discrete as i32);
                }
            }
            if input.stop[i] {
                frame = frame.stop(axis);
            }
        }

        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        // The axis scrolled further, so a diagonal touchpad scroll does
        // not cancel itself out.
        let [horizontal, vertical] = scrolled;
        let delta = if horizontal.abs() > vertical.abs() {
            horizontal
        } else {
            vertical
        };
        // Nothing behind the dialog or the screenshot overlay scrolls.
        if self.end_session.is_modal() || self.screenshot_overlay_open() {
            return;
        }
        if self.share_picker_open() {
            self.share_picker_scroll(pointer.current_location(), delta);
            return;
        }
        if self.switcher_scroll(pointer.current_location(), delta) {
            return;
        }
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// The window under `pos`, unless a top or overlay layer surface such as
    /// the panel covers that spot.
    fn window_under(&self, pos: Point<f64, Logical>) -> Option<WindowId> {
        let output = self.space.output_under(pos).next()?;
        let output_geo = self.space.output_geometry(output)?;
        let layers = layer_map_for_output(output);
        let pos_in_output = pos - output_geo.loc.to_f64();
        if layers.layer_under(Layer::Overlay, pos_in_output).is_some()
            || layers.layer_under(Layer::Top, pos_in_output).is_some()
        {
            return None;
        }

        let (element, _) = self.space.element_under(pos)?;
        self.windows
            .iter()
            .find(|w| &w.window == element)
            .map(|w| w.id)
    }
}

/// What an input event says about the user, for [`State::user_activity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activity {
    Key(KeyState),
    ButtonPress(u32),
    Other,
}

/// What becomes of an input event after [`State::user_activity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Normal,
    /// The key press is kept from the bindings and the windows.
    SwallowKey,
    /// The event goes nowhere.
    Drop,
}

/// One scroll event, horizontal axis first, as plain values.
#[derive(Debug, PartialEq)]
pub struct AxisInput {
    pub source: AxisSource,
    /// The distance in logical pixels, when the device reports one.
    pub amount: [Option<f64>; 2],
    /// Wheel notches in 120ths.
    pub v120: [Option<f64>; 2],
    /// The scrolling ended, as when the fingers leave a touchpad.
    pub stop: [bool; 2],
}

impl AxisInput {
    fn from_event<I: InputBackend>(event: &I::PointerAxisEvent) -> Self {
        let axes = [Axis::Horizontal, Axis::Vertical];
        let source = event.source();
        let amount = axes.map(|axis| event.amount(axis));
        Self {
            source,
            amount,
            v120: axes.map(|axis| event.amount_v120(axis)),
            // libinput ends a touchpad scroll with a distance of zero.
            stop: amount.map(|amount| source == AxisSource::Finger && amount == Some(0.0)),
        }
    }
}

/// The key, as [`classify`] names it. A digit key is a digit also when
/// Shift turns it into a symbol, as on a US keyboard, so that
/// Super+Shift+1 to 9 work.
fn classify_with_shift(handle: &KeysymHandle<'_>) -> Key {
    match classify(handle.modified_sym()) {
        Key::Other => match handle.raw_syms().first().copied().map(classify) {
            Some(digit @ Key::Digit(_)) => digit,
            _ => Key::Other,
        },
        key => key,
    }
}

/// The modifiers the bindings look at.
fn binding_mods(mods: &ModifiersState) -> Mods {
    Mods {
        logo: mods.logo,
        alt: mods.alt,
        ctrl: mods.ctrl,
        shift: mods.shift,
    }
}

fn classify(sym: Keysym) -> Key {
    match sym {
        Keysym::Super_L | Keysym::Super_R => Key::Super,
        Keysym::Alt_L | Keysym::Alt_R => Key::Alt,
        Keysym::Tab | Keysym::ISO_Left_Tab => Key::Tab,
        Keysym::Escape => Key::Escape,
        Keysym::Left | Keysym::KP_Left => Key::Arrow(Direction::Left),
        Keysym::Right | Keysym::KP_Right => Key::Arrow(Direction::Right),
        Keysym::Up | Keysym::KP_Up => Key::Arrow(Direction::Up),
        Keysym::Down | Keysym::KP_Down => Key::Arrow(Direction::Down),
        Keysym::BackSpace => Key::Backspace,
        Keysym::Delete | Keysym::KP_Delete => Key::Delete,
        Keysym::Home | Keysym::KP_Home => Key::Home,
        Keysym::End | Keysym::KP_End => Key::End,
        Keysym::F4 => Key::F4,
        Keysym::Return | Keysym::KP_Enter => Key::Return,
        Keysym::space => Key::Space,
        // Letters as lowercase, so Caps Lock makes no difference.
        sym if (Keysym::a.raw()..=Keysym::z.raw()).contains(&sym.raw()) => {
            Key::Char(sym.raw() as u8 as char)
        }
        sym if (Keysym::A.raw()..=Keysym::Z.raw()).contains(&sym.raw()) => {
            Key::Char((sym.raw() as u8 as char).to_ascii_lowercase())
        }
        sym if (Keysym::_1.raw()..=Keysym::_9.raw()).contains(&sym.raw()) => {
            Key::Digit((sym.raw() - Keysym::_0.raw()) as u8)
        }
        Keysym::XF86_MonBrightnessUp => Key::Command(Command::BrightnessUp),
        Keysym::XF86_MonBrightnessDown => Key::Command(Command::BrightnessDown),
        Keysym::XF86_AudioRaiseVolume => Key::Command(Command::VolumeUp),
        Keysym::XF86_AudioLowerVolume => Key::Command(Command::VolumeDown),
        Keysym::XF86_AudioMute => Key::Command(Command::VolumeMute),
        Keysym::XF86_AudioMicMute => Key::Command(Command::MicMute),
        // The standard keymaps turn Alt+Print into SysRq.
        Keysym::Print | Keysym::Sys_Req => Key::Print,
        sym if (Keysym::XF86_Switch_VT_1.raw()..=Keysym::XF86_Switch_VT_12.raw())
            .contains(&sym.raw()) =>
        {
            Key::SwitchVt((sym.raw() - Keysym::XF86_Switch_VT_1.raw() + 1) as i32)
        }
        _ => Key::Other,
    }
}
