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
    time::{Duration, Instant},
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
    utils::{Logical, Point, Rectangle},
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

/// How long the grid must have been on screen unchanged before anything on it
/// can be shared. A key or click before that was meant for the app that had
/// the focus, or for what was there before a choice went away.
const SETTLE_TIME: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// An output's name.
    Monitor(String),
    /// `identifier` is from ext-foreign-toplevel-list, the portal's name for
    /// the window.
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

/// What the pointer has done since the grid last changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pointer {
    /// Nothing: whatever is under it came there by itself, so it is neither
    /// highlighted nor clickable.
    Still,
    /// It moved, but the keyboard or the wheel moved the highlight later.
    Moved,
    /// It moved last, so the choice under it is highlighted.
    Leads,
}

/// The screen the grid is on and whether it wraps, which with the targets say
/// where the tiles are, short of scrolling.
type Place = (Rectangle<i32, Logical>, bool);

/// The grid as the user last saw it.
#[derive(Debug)]
struct Drawn {
    targets: Vec<Target>,
    place: Place,
    panel: Panel,
    highlighted: Option<Target>,
    /// When it was first drawn with these targets in this place.
    since: Instant,
}

/// What is offered and what of it is picked out. Nothing is until the user
/// does so, and only what was drawn is ever shared.
#[derive(Debug)]
struct Choices {
    targets: Vec<Target>,
    /// The one the keyboard is on.
    selected: Option<Target>,
    pointer: Pointer,
    /// `None` until the grid is drawn, and again when it changes.
    drawn: Option<Drawn>,
}

impl Choices {
    fn new(targets: Vec<Target>) -> Self {
        Self {
            targets,
            selected: None,
            pointer: Pointer::Still,
            drawn: None,
        }
    }

    /// Drops the targets that are gone. When that or a new `place` moves the
    /// tiles, the grid has to be drawn and settle again.
    fn update(&mut self, alive: impl Fn(&Target) -> bool, place: Option<Place>) {
        self.targets.retain(alive);
        if let Some(drawn) = &self.drawn
            && (drawn.targets != self.targets || Some(drawn.place) != place)
        {
            self.forget_drawn();
        }
    }

    /// The user no longer sees the grid as it was drawn. The highlight stays
    /// on its target, or goes with it, rather than moving to whatever is
    /// under the pointer when the grid is drawn again.
    fn forget_drawn(&mut self) {
        let Some(drawn) = self.drawn.take() else {
            return;
        };
        if self.pointer == Pointer::Leads {
            self.selected = drawn.highlighted;
        }
        self.pointer = Pointer::Still;
    }

    /// `None` as well when the selected target is gone.
    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.targets.iter().position(|target| target == selected)
    }

    /// The one drawn highlighted when the pointer is over `hovered`.
    fn highlighted(&self, hovered: Option<usize>) -> Option<usize> {
        hovered
            .filter(|_| self.pointer == Pointer::Leads)
            .or_else(|| self.selected_index())
    }

    fn select(&mut self, index: usize) {
        self.selected = self.targets.get(index).cloned();
        if self.pointer == Pointer::Leads {
            self.pointer = Pointer::Moved;
        }
    }

    /// Selects the next target or the previous one, round the ends; from
    /// nothing, the first or the last.
    fn step(&mut self, forward: bool) {
        let len = self.targets.len();
        let index = match (self.selected_index(), forward) {
            (Some(index), true) => (index + 1) % len,
            (Some(index), false) => (index + len - 1) % len,
            (None, true) => 0,
            (None, false) => len.saturating_sub(1),
        };
        self.select(index);
    }

    /// Selects the target `steps` on, up to the ends.
    fn scroll(&mut self, steps: f64) {
        let last = self.targets.len().saturating_sub(1) as f64;
        let from = self.selected_index().map_or(-1.0, |index| index as f64);
        self.select((from + steps).clamp(0.0, last) as usize);
    }

    /// The grid was drawn at `now` as `panel`, with `highlighted`.
    fn drew(&mut self, place: Place, panel: Panel, highlighted: Option<usize>, now: Instant) {
        self.drawn = Some(Drawn {
            targets: self.targets.clone(),
            place,
            panel,
            highlighted: highlighted.and_then(|index| self.targets.get(index).cloned()),
            since: self.drawn.as_ref().map_or(now, |drawn| drawn.since),
        });
    }

    /// The grid as last drawn, once it has settled.
    fn settled(&self, now: Instant) -> Option<&Drawn> {
        self.drawn
            .as_ref()
            .filter(|drawn| now.saturating_duration_since(drawn.since) >= SETTLE_TIME)
    }

    /// What Return shares when the pointer is over `hovered`: the highlighted
    /// target, if it was drawn highlighted.
    fn confirmed(&self, hovered: Option<usize>, now: Instant) -> Option<&Target> {
        let drawn = self.settled(now)?.highlighted.as_ref()?;
        let highlighted = self.targets.get(self.highlighted(hovered)?)?;
        (drawn == highlighted).then_some(highlighted)
    }

    /// What a click at `pos` in the layout does.
    fn clicked(&self, pos: Point<f64, Logical>, now: Instant) -> Click {
        let Some(drawn) = self.settled(now) else {
            return Click::Nothing;
        };
        let (screen, _) = drawn.place;
        match drawn.panel.hit_on_screen(pos - screen.loc.to_f64()) {
            Hit::Outside => Click::Decline,
            Hit::Entry(index) if self.pointer != Pointer::Still => {
                Click::Share(drawn.targets[index].clone())
            }
            Hit::More(index) => Click::Select(index),
            Hit::Entry(_) | Hit::Panel => Click::Nothing,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Click {
    Share(Target),
    Select(usize),
    Decline,
    Nothing,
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
    selected: Option<usize>,
    /// The one drawn highlighted, which Return shares.
    highlighted: Option<usize>,
    /// Whether the grid has been on screen long enough to share from.
    settled: bool,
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
            choices: Choices::new(targets),
            stream,
            watch,
            output: self.active_output(),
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
        picker.output = self.overlay_output(picker.output);
        let place = self.share_picker_place(picker.output.as_ref());
        picker.choices.update(
            |target| match target {
                Target::Monitor(name) => self.output_named(name).is_some(),
                Target::Window { id, identifier } => self
                    .window(*id)
                    .and_then(|window| window.foreign_toplevel.as_ref())
                    .is_some_and(|toplevel| &toplevel.identifier() == identifier),
            },
            place,
        );
        let empty = picker.choices.targets.is_empty();
        self.share_picker = Some(picker);
        if empty {
            self.cancel_share_picker();
        }
    }

    fn share_picker_place(&self, output: Option<&Output>) -> Option<Place> {
        let screen = self.space.output_geometry(output?)?;
        Some((screen, self.config.switcher.wrap))
    }

    fn share_picker_panel(&self) -> Option<(Panel, Place)> {
        let picker = self.share_picker.as_ref()?;
        let place = self.share_picker_place(picker.output.as_ref())?;
        let (screen, wrap) = place;
        let panel = Panel::with_top(
            picker.choices.targets.len(),
            picker.choices.selected_index().unwrap_or(0),
            (screen.size.w, screen.size.h),
            wrap,
            TITLE_HEIGHT,
        );
        Some((panel, place))
    }

    fn share_picker_hit(&self, pos: Point<f64, Logical>) -> Hit {
        self.share_picker_panel()
            .map_or(Hit::Outside, |(panel, (screen, _))| {
                panel.hit_on_screen(pos - screen.loc.to_f64())
            })
    }

    fn share_picker_hovered(&self) -> Option<usize> {
        match self.share_picker_hit(self.seat.get_pointer()?.current_location()) {
            Hit::Entry(index) => Some(index),
            Hit::Outside | Hit::Panel | Hit::More(_) => None,
        }
    }

    pub fn share_picker_step(&mut self, forward: bool) {
        self.refresh_share_picker();
        if let Some(picker) = &mut self.share_picker {
            picker.choices.step(forward);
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
        let Some(picker) = &mut self.share_picker else {
            return;
        };
        let choices = &mut picker.choices;
        picker.scroll = 0.0;
        match choices.selected_index() {
            Some(selected) if panel.rows() > 1 => {
                let len = choices.targets.len();
                if let Some(index) = row_target(len, selected, panel.columns, down) {
                    choices.select(index);
                }
            }
            _ => choices.step(down),
        }
    }

    /// Shares the highlighted choice, the one whose title shows. Unlike in
    /// Alt+Tab that is the one under the pointer even when the keyboard is on
    /// another: sharing the wrong window costs more than switching to it.
    pub fn share_picker_confirm(&mut self) {
        self.refresh_share_picker();
        let now = Instant::now();
        if self.end_session.just_woke(now) {
            return;
        }
        let hovered = self.share_picker_hovered();
        let target = self
            .share_picker
            .as_ref()
            .and_then(|picker| picker.choices.confirmed(hovered, now));
        if let Some(target) = target {
            self.finish_share_picker(target.picked());
        }
    }

    pub fn share_picker_pointer_moved(&mut self) {
        if let Some(picker) = &mut self.share_picker {
            picker.choices.pointer = Pointer::Leads;
        }
    }

    /// The screen went dark or to another virtual terminal: the picker counts
    /// as seen only once it is drawn again.
    pub fn forget_drawn_share_picker(&mut self) {
        if let Some(picker) = &mut self.share_picker {
            picker.choices.forget_drawn();
        }
    }

    /// A button press while the picker is open; returns whether it is, as
    /// every click is the picker's then.
    pub fn share_picker_click(&mut self, pos: Point<f64, Logical>, button: u32) -> bool {
        if !self.share_picker_open() {
            return false;
        }
        if button == BTN_RIGHT {
            self.cancel_share_picker();
            return true;
        }
        self.refresh_share_picker();
        let now = Instant::now();
        let Some(picker) = &mut self.share_picker else {
            return true;
        };
        if button != BTN_LEFT || self.end_session.just_woke(now) {
            return true;
        }
        match picker.choices.clicked(pos, now) {
            Click::Share(target) => self.finish_share_picker(target.picked()),
            Click::Select(index) => picker.choices.select(index),
            Click::Decline => self.cancel_share_picker(),
            Click::Nothing => {}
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
            picker.choices.scroll(steps);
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
        let selected = picker.choices.selected_index();
        let highlighted = picker.choices.highlighted(self.share_picker_hovered());
        let heading = heading(picker.kinds);
        let (panel, place) = self.share_picker_panel()?;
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
            hovered: highlighted,
            heading: Some(heading.to_string()),
        };
        let elements = self.grid_elements(&view, &panel, shown, output);
        // The modal dialog covers the grid.
        let seen = !elements.is_empty() && !self.end_session.is_modal();
        if let Some(picker) = &mut self.share_picker {
            if seen {
                let now = Instant::now();
                picker.choices.drew(place, panel, highlighted, now);
            } else {
                picker.choices.forget_drawn();
            }
        }
        Some(elements)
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
        let choices = &picker.choices;
        let targets = choices.targets.iter().map(|target| match target {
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
            selected: choices.selected_index(),
            highlighted: choices.highlighted(self.share_picker_hovered()),
            settled: choices.settled(Instant::now()).is_some(),
            targets: targets.collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str) -> Target {
        Target::Monitor(name.to_string())
    }

    const PLACE: ((i32, i32), bool) = ((1920, 1080), true);

    fn place() -> Place {
        (Rectangle::from_size(PLACE.0.into()), PLACE.1)
    }

    fn panel(choices: &Choices) -> Panel {
        let selected = choices.selected_index().unwrap_or(0);
        let (screen, wrap) = PLACE;
        Panel::with_top(choices.targets.len(), selected, screen, wrap, TITLE_HEIGHT)
    }

    /// The middle of the tile at `index`.
    fn tile(choices: &Choices, index: usize) -> Point<f64, Logical> {
        let panel = panel(choices);
        let thumb = panel.thumb_box(index - panel.first).to_f64();
        panel.origin().to_f64() + thumb.loc + thumb.size.downscale(2.0).to_point()
    }

    fn draw(choices: &mut Choices, hovered: Option<usize>, now: Instant) {
        let highlighted = choices.highlighted(hovered);
        choices.drew(place(), panel(choices), highlighted, now);
    }

    /// Choices drawn long enough ago to have settled at the returned time.
    fn settled(names: &[&str]) -> (Choices, Instant) {
        let mut choices = Choices::new(names.iter().map(|name| target(name)).collect());
        let opened = Instant::now();
        draw(&mut choices, None, opened);
        (choices, opened + SETTLE_TIME)
    }

    fn close(choices: &mut Choices, gone: &str) {
        choices.update(|t| *t != target(gone), Some(place()));
    }

    fn share(name: &str) -> Click {
        Click::Share(target(name))
    }

    #[test]
    fn nothing_is_picked_out_at_first() {
        let (mut choices, now) = settled(&["a", "b"]);
        // The pointer happens to be over a tile.
        assert_eq!(choices.highlighted(Some(1)), None);
        assert_eq!(choices.confirmed(Some(1), now), None);
        assert_eq!(choices.clicked(tile(&choices, 1), now), Click::Nothing);
        choices.pointer = Pointer::Leads;
        assert_eq!(choices.clicked(tile(&choices, 1), now), share("b"));
        draw(&mut choices, Some(1), now);
        assert_eq!(choices.confirmed(Some(1), now), Some(&target("b")));
    }

    #[test]
    fn nothing_is_shared_before_the_grid_was_drawn_and_settled() {
        let mut choices = Choices::new(vec![target("a"), target("b")]);
        choices.step(true);
        choices.pointer = Pointer::Moved;
        let pos = tile(&choices, 0);
        let opened = Instant::now();
        let late = opened + 10 * SETTLE_TIME;
        assert_eq!(choices.confirmed(None, late), None);
        assert_eq!(choices.clicked(pos, late), Click::Nothing);
        assert_eq!(choices.clicked((1.0, 1.0).into(), late), Click::Nothing);

        draw(&mut choices, None, opened);
        let early = opened + SETTLE_TIME - Duration::from_millis(1);
        draw(&mut choices, None, early);
        assert_eq!(choices.confirmed(None, early), None);
        assert_eq!(choices.clicked(pos, early), Click::Nothing);
        assert_eq!(choices.clicked((1.0, 1.0).into(), early), Click::Nothing);

        let now = opened + SETTLE_TIME;
        assert_eq!(choices.confirmed(None, now), Some(&target("a")));
        assert_eq!(choices.clicked(pos, now), share("a"));
        assert_eq!(choices.clicked((1.0, 1.0).into(), now), Click::Decline);
    }

    #[test]
    fn a_highlight_is_shared_only_once_drawn() {
        let (mut choices, now) = settled(&["a", "b"]);
        choices.step(true);
        assert_eq!(choices.confirmed(None, now), None);
        draw(&mut choices, None, now);
        assert_eq!(choices.confirmed(None, now), Some(&target("a")));
        choices.step(true);
        assert_eq!(choices.confirmed(None, now), None);
        // The pointer went on to another tile since the last frame.
        choices.pointer = Pointer::Leads;
        draw(&mut choices, Some(0), now);
        assert_eq!(choices.confirmed(Some(1), now), None);
    }

    #[test]
    fn a_selected_target_that_goes_takes_the_selection_along() {
        for index in 0..3 {
            let names = ["a", "b", "c"];
            let (mut choices, now) = settled(&names);
            choices.select(index);
            draw(&mut choices, None, now);
            close(&mut choices, names[index]);
            assert_eq!(choices.highlighted(None), None);
            assert_eq!(choices.confirmed(None, now), None);
            draw(&mut choices, None, now);
            assert_eq!(choices.confirmed(None, now + SETTLE_TIME), None);
        }
    }

    #[test]
    fn the_selection_stays_on_its_target() {
        for gone in ["a", "c"] {
            let (mut choices, now) = settled(&["a", "b", "c"]);
            choices.select(1);
            draw(&mut choices, None, now);
            close(&mut choices, gone);
            assert_eq!(choices.selected, Some(target("b")));
            // Shared only after the changed grid has settled too.
            assert_eq!(choices.confirmed(None, now), None);
            draw(&mut choices, None, now);
            assert_eq!(choices.confirmed(None, now), None);
            let now = now + SETTLE_TIME;
            assert_eq!(choices.confirmed(None, now), Some(&target("b")));
        }
    }

    #[test]
    fn a_target_that_goes_from_under_the_pointer_leaves_nothing_to_share() {
        let (mut choices, now) = settled(&["a", "b", "c"]);
        choices.select(0);
        choices.pointer = Pointer::Leads;
        draw(&mut choices, Some(1), now);
        let pos = tile(&choices, 1);
        close(&mut choices, "b");
        assert_eq!(choices.clicked(pos, now), Click::Nothing);
        draw(&mut choices, Some(1), now);
        // Neither what is now under the pointer nor what the keyboard was on.
        let now = now + SETTLE_TIME;
        assert_eq!(choices.highlighted(Some(1)), None);
        assert_eq!(choices.confirmed(Some(1), now), None);
        assert_eq!(choices.clicked(tile(&choices, 1), now), Click::Nothing);
        choices.pointer = Pointer::Leads;
        assert_eq!(choices.clicked(tile(&choices, 1), now), share("c"));
    }

    #[test]
    fn the_highlight_under_the_pointer_stays_on_its_target() {
        let (mut choices, now) = settled(&["a", "b", "c"]);
        choices.pointer = Pointer::Leads;
        draw(&mut choices, Some(1), now);
        close(&mut choices, "a");
        // The pointer is over "c" now.
        assert_eq!(choices.highlighted(Some(1)), Some(0));
        assert_eq!(choices.selected, Some(target("b")));
    }

    #[test]
    fn another_place_on_screen_has_to_settle_too() {
        let (mut choices, now) = settled(&["a", "b"]);
        choices.pointer = Pointer::Moved;
        let pos = tile(&choices, 0);
        choices.update(|_| true, Some(place()));
        assert_eq!(choices.clicked(pos, now), share("a"));
        let elsewhere = Rectangle::new((1920, 0).into(), PLACE.0.into());
        choices.update(|_| true, Some((elsewhere, true)));
        assert_eq!(choices.clicked(pos, now), Click::Nothing);
    }

    #[test]
    fn a_window_that_closes_on_a_dark_screen_leaves_nothing_to_share() {
        let (mut choices, now) = settled(&["a", "b", "c"]);
        choices.pointer = Pointer::Leads;
        draw(&mut choices, Some(1), now);
        choices.forget_drawn();
        assert_eq!(choices.confirmed(Some(1), now), None);
        close(&mut choices, "b");
        draw(&mut choices, Some(1), now);
        assert_eq!(choices.confirmed(Some(1), now + SETTLE_TIME), None);
    }

    #[test]
    fn clicks_follow_the_grid_as_it_was_drawn() {
        let names: Vec<String> = (0..100).map(|n| n.to_string()).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (mut choices, now) = settled(&names);
        choices.pointer = Pointer::Moved;
        let pos = tile(&choices, 0);
        choices.select(99);
        assert!(panel(&choices).first > 0);
        assert_eq!(choices.clicked(pos, now), share("0"));
        // Scrolling is the user's own doing, so nothing has to settle again.
        draw(&mut choices, None, now);
        let first = panel(&choices).first;
        let pos = tile(&choices, first);
        assert_eq!(choices.clicked(pos, now), share(names[first]));
    }

    #[test]
    fn every_target_can_go() {
        let (mut choices, now) = settled(&["a"]);
        choices.step(true);
        draw(&mut choices, None, now);
        close(&mut choices, "a");
        assert!(choices.targets.is_empty());
        assert_eq!(choices.confirmed(None, now), None);
    }

    #[test]
    fn stepping_starts_at_an_end_and_wraps_round() {
        let (mut choices, _) = settled(&["a", "b", "c"]);
        let mut step = |forward| {
            choices.step(forward);
            choices.selected_index()
        };
        assert_eq!(step(true), Some(0));
        assert_eq!(step(false), Some(2));
        assert_eq!(step(true), Some(0));
        assert_eq!(step(true), Some(1));
        let (mut choices, _) = settled(&["a", "b", "c"]);
        choices.step(false);
        assert_eq!(choices.selected_index(), Some(2));
    }

    #[test]
    fn scrolling_stops_at_the_ends() {
        let (mut choices, _) = settled(&["a", "b", "c"]);
        let mut scroll = |steps| {
            choices.scroll(steps);
            choices.selected_index()
        };
        assert_eq!(scroll(1.0), Some(0));
        assert_eq!(scroll(1.0), Some(1));
        assert_eq!(scroll(9.0), Some(2));
        assert_eq!(scroll(-9.0), Some(0));
    }

    #[test]
    fn the_keyboard_takes_the_highlight_from_the_pointer() {
        let (mut choices, now) = settled(&["a", "b", "c"]);
        choices.pointer = Pointer::Leads;
        choices.step(true);
        assert_eq!(choices.highlighted(Some(2)), Some(0));
        // A click still picks what it points at.
        assert_eq!(choices.clicked(tile(&choices, 2), now), share("c"));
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
