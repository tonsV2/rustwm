//! The picker of what to share: a grid of the monitors and the windows, drawn
//! as the Alt+Tab switcher is, with the desktop dimmed behind it.
//!
//! `xdg-desktop-portal-wlr` starts `rustwm-share-chooser` when an app wants to
//! share the screen, and that asks over the control socket. The picker keeps
//! the connection until the user picks or declines, answers with one line and
//! closes it. The choices only ever shrink while it is open, as the portal's
//! own list is from the moment it asked.

use std::{
    io::{ErrorKind, Read},
    os::unix::net::UnixStream,
};

use anyhow::{Context, anyhow, bail};
use rustwm::ipc::{ShareKinds, SharePicked};
use serde::Serialize;
use smithay::{
    backend::renderer::{
        element::{Id, Kind, solid::SolidColorRenderElement},
        utils::CommitCounter,
    },
    input::pointer::CursorImageStatus,
    output::Output,
    reexports::calloop::{Interest, Mode, PostAction, RegistrationToken, generic::Generic},
    utils::{Logical, Point},
};
use tracing::{debug, info};

use crate::{
    capture,
    control::write_reply,
    end_session::DIM,
    focus::WindowId,
    overview::{BTN_LEFT, BTN_RIGHT},
    state::State,
    switcher::{
        Entry, Hit, Panel, Shown, SwitcherElement, TITLE_HEIGHT, View, app_id_and_title,
        row_target, scroll_steps,
    },
};

/// Something that can be shared.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// The output with this name.
    Monitor(String),
    /// `identifier` is the window's in ext-foreign-toplevel-list, which the
    /// portal knows it by.
    Window { id: WindowId, identifier: String },
}

impl Target {
    fn picked(&self) -> SharePicked {
        match self {
            Target::Monitor(name) => SharePicked::Monitor(name.clone()),
            Target::Window { identifier, .. } => SharePicked::Window(identifier.clone()),
        }
    }
}

/// What is offered, and which one the keyboard is on.
#[derive(Debug)]
struct Choices {
    targets: Vec<Target>,
    selected: usize,
}

impl Choices {
    /// Drops the targets that are gone. The selection stays on its target, or
    /// goes to the next one, or the last, when that target is gone.
    fn retain(&mut self, alive: impl Fn(&Target) -> bool) {
        let gone_before = self.targets[..self.selected]
            .iter()
            .filter(|target| !alive(target))
            .count();
        self.targets.retain(|target| alive(target));
        self.selected = (self.selected - gone_before).min(self.targets.len().saturating_sub(1));
    }

    /// Selects the next target or the previous one, round the ends.
    fn step(&mut self, forward: bool) {
        let len = self.targets.len();
        if len > 0 {
            self.selected = (self.selected + if forward { 1 } else { len - 1 }) % len;
        }
    }
}

fn heading(kinds: ShareKinds) -> &'static str {
    match (kinds.monitors, kinds.windows) {
        (true, false) => "Share a screen",
        (false, true) => "Share a window",
        _ => "Share a screen or window",
    }
}

/// What a monitor is called under its preview.
fn monitor_label(name: &str, monitors: usize) -> String {
    if monitors == 1 {
        "Entire screen".to_string()
    } else {
        format!("Screen {name}")
    }
}

/// A monitor's make and model, or its name when neither is known.
fn monitor_title(output: &Output) -> String {
    let properties = output.physical_properties();
    let known: Vec<&str> = [properties.make.as_str(), properties.model.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty() && *part != "Unknown")
        .collect();
    if known.is_empty() {
        output.name()
    } else {
        known.join(" ")
    }
}

pub struct SharePicker {
    kinds: ShareKinds,
    choices: Choices,
    /// Whoever asked, waiting for the answer.
    stream: UnixStream,
    /// Notices when they stop waiting.
    watch: RegistrationToken,
    output: Option<Output>,
    /// Whether the pointer moved since the keyboard last moved the selection,
    /// so the choice under it is highlighted, as in Alt+Tab.
    hover: bool,
    /// Scrolling not yet turned into a step.
    scroll: f64,
    dim_id: Id,
    dim_commit: CommitCounter,
}

/// The share picker in `rustwmctl test state`.
#[derive(Serialize)]
pub struct SharePickerState {
    output: Option<String>,
    heading: &'static str,
    selected: usize,
    /// The one drawn highlighted, which Return shares.
    highlighted: usize,
    targets: Vec<TargetState>,
}

#[derive(Serialize)]
struct TargetState {
    kind: &'static str,
    /// The output's name or the window's identifier.
    name: String,
}

impl State {
    pub fn share_picker_open(&self) -> bool {
        self.share_picker.is_some()
    }

    /// Shows the picker, which answers over `stream`. Fails when it cannot be
    /// shown now; the answer is then the caller's to give.
    pub fn open_share_picker(
        &mut self,
        kinds: ShareKinds,
        stream: &UnixStream,
    ) -> anyhow::Result<()> {
        if self.is_locked() {
            bail!("the screen is locked");
        }
        if self.end_session.is_modal() {
            bail!("the session is ending");
        }
        if self.share_picker_open() {
            bail!("another share request is open");
        }
        let targets = self.share_targets(kinds);
        if targets.is_empty() {
            bail!("nothing to share");
        }
        // Descriptors of its own: the control connection's closes when its
        // event source is removed, right after this.
        let stream = stream.try_clone().context("cannot keep the connection")?;
        let watch = self.watch_share_request(&stream)?;

        self.focus.cancel_switch();
        self.switcher.hide();
        self.close_overview();
        self.cancel_screenshot_overlay();
        self.sync_focus();
        info!(?kinds, choices = targets.len(), "share picker opened");
        self.share_picker = Some(SharePicker {
            kinds,
            choices: Choices {
                targets,
                selected: 0,
            },
            stream,
            watch,
            output: self.active_output(),
            hover: false,
            scroll: 0.0,
            dim_id: Id::new(),
            dim_commit: CommitCounter::default(),
        });
        self.release_pointer_constraint();
        self.cursor_status = CursorImageStatus::default_named();
        self.refresh_pointer_focus();
        Ok(())
    }

    /// Closes the picker when the other end of `stream` closes, such as when
    /// the chooser is killed. Nothing else is due from there, so anything it
    /// sends counts as breaking off too.
    fn watch_share_request(&self, stream: &UnixStream) -> anyhow::Result<RegistrationToken> {
        let stream = stream.try_clone().context("cannot watch the connection")?;
        self.loop_handle
            .insert_source(
                Generic::new(stream, Interest::READ, Mode::Level),
                |_, stream, state| {
                    let mut stream: &UnixStream = stream;
                    if let Err(err) = stream.read(&mut [0])
                        && err.kind() == ErrorKind::WouldBlock
                    {
                        return Ok(PostAction::Continue);
                    }
                    info!("share request withdrawn");
                    // `finish_share_picker` would remove this source while it
                    // runs; returning `Remove` leaves that to calloop. An
                    // answered request's source is gone, so the open picker is
                    // always the one this source belongs to.
                    state.share_picker = None;
                    state.share_picker_closed();
                    Ok(PostAction::Remove)
                },
            )
            .map_err(|err| anyhow!("cannot watch the connection: {}", err.error))
    }

    /// The monitors from left to right, then the windows: the current
    /// desktop's most recently used first, then the others.
    fn share_targets(&self, kinds: ShareKinds) -> Vec<Target> {
        let mut targets = Vec::new();
        if kinds.monitors {
            let mut outputs: Vec<&Output> = self.space.outputs().collect();
            outputs.sort_by_key(|output| {
                let location = output.current_location();
                (location.x, location.y)
            });
            targets.extend(outputs.iter().map(|output| Target::Monitor(output.name())));
        }
        if kinds.windows {
            let recent = self.focus.order();
            let others = self
                .windows
                .iter()
                .map(|window| window.id)
                .filter(|id| !recent.contains(id));
            targets.extend(recent.iter().copied().chain(others).filter_map(|id| {
                let identifier = self.window(id)?.foreign_toplevel.as_ref()?.identifier();
                Some(Target::Window { id, identifier })
            }));
        }
        targets
    }

    /// Answers the request with `picked` and closes the picker.
    fn finish_share_picker(&mut self, picked: SharePicked) {
        let Some(picker) = self.share_picker.take() else {
            return;
        };
        self.loop_handle.remove(picker.watch);
        let kind = match picked {
            SharePicked::Monitor(_) => "monitor",
            SharePicked::Window(_) => "window",
            SharePicked::Nothing => "nothing",
        };
        info!(kind, "share picker closed");
        if let Err(err) = write_reply(&picker.stream, &picked.to_line()) {
            debug!(%err, "failed to answer the share request");
        }
        self.share_picker_closed();
    }

    fn share_picker_closed(&mut self) {
        // Frees the drawing, which the switcher keeps.
        self.switcher.hide();
        self.refresh_pointer_focus();
    }

    /// Closes the picker with nothing shared.
    pub fn cancel_share_picker(&mut self) {
        self.finish_share_picker(SharePicked::Nothing);
    }

    /// Drops the choices that are gone and moves off an output that is.
    /// Everything that reads the choices starts with this, rather than each
    /// place where a window or an output goes away telling the picker.
    fn refresh_share_picker(&mut self) {
        let Some(mut picker) = self.share_picker.take() else {
            return;
        };
        picker.choices.retain(|target| match target {
            Target::Monitor(name) => self.space.outputs().any(|output| &output.name() == name),
            Target::Window { id, identifier } => self
                .window(*id)
                .and_then(|window| window.foreign_toplevel.as_ref())
                .is_some_and(|toplevel| &toplevel.identifier() == identifier),
        });
        picker.output = self.overlay_output(picker.output);
        let empty = picker.choices.targets.is_empty();
        self.share_picker = Some(picker);
        if empty {
            self.cancel_share_picker();
        }
    }

    /// Where the grid goes, and its output's place.
    fn share_picker_panel(&self) -> Option<(Panel, Point<i32, Logical>)> {
        let picker = self.share_picker.as_ref()?;
        let geometry = self.space.output_geometry(picker.output.as_ref()?)?;
        let panel = Panel::with_top(
            picker.choices.targets.len(),
            picker.choices.selected,
            (geometry.size.w, geometry.size.h),
            self.config.switcher.wrap,
            TITLE_HEIGHT,
        );
        Some((panel, geometry.loc))
    }

    fn share_picker_hit(&self, pos: Point<f64, Logical>) -> Hit {
        self.share_picker_panel()
            .map_or(Hit::Outside, |(panel, output)| {
                panel.hit(pos - (output + panel.origin()).to_f64())
            })
    }

    /// The choice under the pointer, once the pointer has moved.
    fn share_picker_hovered(&self) -> Option<usize> {
        self.share_picker.as_ref().filter(|picker| picker.hover)?;
        match self.share_picker_hit(self.seat.get_pointer()?.current_location()) {
            Hit::Entry(index) => Some(index),
            Hit::Outside | Hit::Panel | Hit::More(_) => None,
        }
    }

    fn share_picker_select(&mut self, index: usize) {
        if let Some(picker) = &mut self.share_picker {
            picker.choices.selected = index;
            picker.hover = false;
            picker.scroll = 0.0;
        }
    }

    pub fn share_picker_step(&mut self, forward: bool) {
        self.refresh_share_picker();
        if let Some(picker) = &mut self.share_picker {
            picker.choices.step(forward);
            picker.hover = false;
            picker.scroll = 0.0;
        }
    }

    /// Moves the selection a row down or up, or with one row to the next or
    /// previous choice, as in Alt+Tab.
    pub fn share_picker_row(&mut self, down: bool) {
        self.refresh_share_picker();
        let Some((panel, _)) = self.share_picker_panel() else {
            return;
        };
        if panel.rows() <= 1 {
            self.share_picker_step(down);
            return;
        }
        let Some(picker) = &self.share_picker else {
            return;
        };
        let Choices { targets, selected } = &picker.choices;
        if let Some(index) = row_target(targets.len(), *selected, panel.columns, down) {
            self.share_picker_select(index);
        }
    }

    /// Shares the highlighted choice, the one whose title shows. Unlike in
    /// Alt+Tab that is the one under the pointer even when the keyboard is on
    /// another: sharing the wrong window costs more than switching to it.
    pub fn share_picker_confirm(&mut self) {
        self.refresh_share_picker();
        let hovered = self.share_picker_hovered();
        if let Some(picker) = &self.share_picker {
            self.share_picker_pick(hovered.unwrap_or(picker.choices.selected));
        }
    }

    fn share_picker_pick(&mut self, index: usize) {
        let target = self
            .share_picker
            .as_ref()
            .and_then(|picker| picker.choices.targets.get(index));
        if let Some(target) = target {
            self.finish_share_picker(target.picked());
        }
    }

    pub fn share_picker_pointer_moved(&mut self) {
        if let Some(picker) = &mut self.share_picker {
            picker.hover = true;
        }
    }

    /// A button press while the picker is open; returns whether it is, as
    /// every click is the picker's then.
    pub fn share_picker_click(&mut self, pos: Point<f64, Logical>, button: u32) -> bool {
        if !self.share_picker_open() {
            return false;
        }
        self.refresh_share_picker();
        match (button, self.share_picker_hit(pos)) {
            (BTN_RIGHT, _) | (BTN_LEFT, Hit::Outside) => self.cancel_share_picker(),
            (BTN_LEFT, Hit::Entry(index)) => self.share_picker_pick(index),
            (BTN_LEFT, Hit::More(index)) => self.share_picker_select(index),
            _ => {}
        }
        true
    }

    /// Scrolling over the grid moves the selection, up to its ends.
    pub fn share_picker_scroll(&mut self, pos: Point<f64, Logical>, delta: f64) {
        self.refresh_share_picker();
        if self.share_picker_hit(pos) == Hit::Outside {
            return;
        }
        let Some(picker) = &mut self.share_picker else {
            return;
        };
        let steps = scroll_steps(&mut picker.scroll, delta);
        if steps != 0.0 {
            let last = picker.choices.targets.len() - 1;
            let index = (picker.choices.selected as f64 + steps).clamp(0.0, last as f64);
            self.share_picker_select(index as usize);
        }
    }

    /// The picker for `output`, front to back: the grid if it is on that
    /// output, then the dimming, which every output gets.
    pub fn share_picker_elements(&mut self, output: &Output) -> Vec<SwitcherElement> {
        self.refresh_share_picker();
        let mut elements = self.share_picker_grid(output).unwrap_or_default();
        if let Some(picker) = &self.share_picker
            && let Some(area) = capture::output_rect(output)
        {
            elements.push(SwitcherElement::Solid(SolidColorRenderElement::new(
                picker.dim_id.clone(),
                area,
                picker.dim_commit,
                DIM,
                Kind::Unspecified,
            )));
        }
        elements
    }

    fn share_picker_grid(&mut self, output: &Output) -> Option<Vec<SwitcherElement>> {
        let picker = self.share_picker.as_ref()?;
        if picker.output.as_ref() != Some(output) {
            return None;
        }
        let targets = picker.choices.targets.clone();
        let selected = picker.choices.selected;
        let heading = heading(picker.kinds);
        let hovered = self.share_picker_hovered();
        let (panel, _) = self.share_picker_panel()?;
        let monitors = targets
            .iter()
            .filter(|target| matches!(target, Target::Monitor(_)))
            .count();
        let entries = targets
            .iter()
            .map(|target| self.share_entry(target, monitors))
            .collect::<Option<Vec<_>>>()?;
        let shown = targets[panel.first..panel.first + panel.count]
            .iter()
            .map(|target| self.share_preview(target))
            .collect();
        let view = View {
            entries,
            selected,
            hovered,
            heading: Some(heading.to_string()),
        };
        Some(self.grid_elements(&view, &panel, shown, output))
    }

    fn output_named(&self, name: &str) -> Option<&Output> {
        self.space.outputs().find(|output| output.name() == name)
    }

    fn share_entry(&mut self, target: &Target, monitors: usize) -> Option<Entry> {
        match target {
            Target::Monitor(name) => Some(Entry {
                windows: Vec::new(),
                app: None,
                icon: None,
                name: monitor_label(name, monitors),
                title: monitor_title(self.output_named(name)?),
            }),
            Target::Window { id, .. } => {
                let (app_id, title) = app_id_and_title(self.window(*id)?.wl_surface()?);
                let app = self.switcher.app(&app_id);
                let icon = self.own_icon(&[*id]);
                Some(Entry::new(vec![*id], vec![app], vec![title]).with_icon(icon))
            }
        }
    }

    /// A monitor is drawn as the windows on it, like a desktop in the
    /// overview; those on other monitors fall outside its picture.
    fn share_preview(&self, target: &Target) -> Shown {
        match target {
            Target::Monitor(name) => {
                let mut places = self.desktop_places(self.desktops.current());
                places.retain(|(id, _)| self.window(*id).is_some_and(|w| w.on_screen()));
                Shown {
                    places,
                    screen: self
                        .output_named(name)
                        .and_then(|output| self.space.output_geometry(output)),
                }
            }
            Target::Window { id, .. } => Shown {
                places: self.thumbnail_places(&[*id]),
                screen: None,
            },
        }
    }

    pub fn share_picker_state(&self) -> Option<SharePickerState> {
        let picker = self.share_picker.as_ref()?;
        let selected = picker.choices.selected;
        let targets = picker.choices.targets.iter().map(|target| match target {
            Target::Monitor(name) => TargetState {
                kind: "monitor",
                name: name.clone(),
            },
            Target::Window { identifier, .. } => TargetState {
                kind: "window",
                name: identifier.clone(),
            },
        });
        Some(SharePickerState {
            output: picker.output.as_ref().map(Output::name),
            heading: heading(picker.kinds),
            selected,
            highlighted: self.share_picker_hovered().unwrap_or(selected),
            targets: targets.collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(names: &[&str], selected: usize) -> Choices {
        Choices {
            targets: names
                .iter()
                .map(|name| Target::Monitor(name.to_string()))
                .collect(),
            selected,
        }
    }

    /// The names left without `gone`, and the selected one.
    fn without(mut choices: Choices, gone: &[&str]) -> (Vec<String>, Option<String>) {
        choices.retain(
            |target| !matches!(target, Target::Monitor(name) if gone.contains(&name.as_str())),
        );
        let names: Vec<String> = choices
            .targets
            .iter()
            .map(|target| match target {
                Target::Monitor(name) => name.clone(),
                Target::Window { identifier, .. } => identifier.clone(),
            })
            .collect();
        let selected = names.get(choices.selected).cloned();
        (names, selected)
    }

    #[test]
    fn the_selection_follows_its_target() {
        let selected = |index, gone| without(choices(&["a", "b", "c"], index), gone).1;
        assert_eq!(selected(1, &["a"]).as_deref(), Some("b"));
        assert_eq!(selected(1, &["c"]).as_deref(), Some("b"));
        assert_eq!(selected(2, &["a", "b"]).as_deref(), Some("c"));
    }

    #[test]
    fn a_selected_target_that_goes_leaves_the_next_one() {
        let selected = |index, gone| without(choices(&["a", "b", "c"], index), gone).1;
        assert_eq!(selected(1, &["b"]).as_deref(), Some("c"));
        assert_eq!(selected(1, &["a", "b"]).as_deref(), Some("c"));
        assert_eq!(selected(2, &["c"]).as_deref(), Some("b"));
    }

    #[test]
    fn every_target_can_go() {
        let (names, selected) = without(choices(&["a", "b"], 1), &["a", "b"]);
        assert!(names.is_empty());
        assert_eq!(selected, None);
    }

    #[test]
    fn stepping_wraps_round() {
        let mut choices = choices(&["a", "b", "c"], 0);
        let mut step = |forward| {
            choices.step(forward);
            choices.selected
        };
        assert_eq!(step(false), 2);
        assert_eq!(step(true), 0);
        assert_eq!(step(true), 1);
        assert_eq!(step(false), 0);
    }

    #[test]
    fn heading_names_what_was_asked_for() {
        let heading = |monitors, windows| heading(ShareKinds { monitors, windows });
        assert_eq!(heading(true, true), "Share a screen or window");
        assert_eq!(heading(true, false), "Share a screen");
        assert_eq!(heading(false, true), "Share a window");
    }

    #[test]
    fn one_monitor_is_the_entire_screen() {
        assert_eq!(monitor_label("DP-1", 1), "Entire screen");
        assert_eq!(monitor_label("DP-1", 2), "Screen DP-1");
    }
}
