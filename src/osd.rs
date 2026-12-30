//! The on-screen indicator: a small panel near the bottom of the screen that
//! hides itself again. After a brightness or volume key it shows an icon and
//! a level bar on one monitor, for [`HIDE_DELAY`]. After a desktop switch it
//! shows the desktops in use with the current one highlighted, on every
//! monitor since all switch together, for [`DESKTOPS_HIDE_DELAY`]. The newest
//! of the two replaces the other.
//!
//! The compositor does not compute the level. After a key's command has
//! finished, the thread that waited for it reads the level back with
//! `wpctl` or `brightnessctl` and hands it to the event loop through a
//! channel, so a slow read never holds up drawing. A custom command in
//! `[commands]` still shows the right level as long as it changes the
//! default device.

use std::{
    collections::HashMap,
    process::{self, Stdio},
    time::Duration,
};

use fontdue::Font;
use resvg::tiny_skia::Pixmap;
use serde::Serialize;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::element::{
            Kind,
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
        },
    },
    output::Output,
    reexports::calloop::{
        LoopHandle, RegistrationToken,
        channel::{self, Sender},
        timer::{TimeoutAction, Timer},
    },
    utils::{Logical, Point, Size, Transform},
};
use tracing::{debug, warn};

use crate::{
    apps, commands,
    desktops::Desktop,
    keyboard::Command,
    state::State,
    switcher::{
        BACKGROUND, Canvas, HIGHLIGHT, Image, NAME_COLOR, RADIUS, SwitcherElement, TEXT_COLOR,
        TextStyle, image_src, load_font, tint,
    },
};

/// How long the indicator stays after the last level read.
const HIDE_DELAY: Duration = Duration::from_millis(1500);
/// How long it stays after the last desktop switch.
const DESKTOPS_HIDE_DELAY: Duration = Duration::from_millis(1000);

// Sizes in logical pixels.
const WIDTH: i32 = 280;
const HEIGHT: i32 = 52;
const PADDING: i32 = 18;
const ICON_SIZE: i32 = 20;
/// Between the icon and the bar.
const GAP: i32 = 14;
const BAR_HEIGHT: i32 = 6;
/// From the bottom of the screen to the bottom of the panel.
const BOTTOM_MARGIN: i32 = 96;
/// The square around each desktop's number.
const CELL: i32 = 32;
const CELL_GAP: i32 = 4;
const CELL_RADIUS: f32 = 8.0;
/// From the panel's edges to the row of cells, the same on all sides.
const ROW_PADDING: i32 = (HEIGHT - CELL) / 2;
const NUMBER_SIZE: f32 = 17.0;
/// A desktop's dot when there is no font for its number.
const DOT: f32 = 10.0;
const DOT_LINE: f32 = 1.5;

/// The bar's filled part while muted, as straight (not premultiplied) RGBA.
const MUTED_BAR: [f32; 4] = [0.95, 0.95, 0.95, 0.3];

/// What a key changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Speakers,
    Microphone,
    Screen,
}

impl Device {
    /// The device `command` changes.
    fn of(command: Command) -> Self {
        match command {
            Command::BrightnessUp | Command::BrightnessDown => Device::Screen,
            Command::VolumeUp | Command::VolumeDown | Command::VolumeMute => Device::Speakers,
            Command::MicMute => Device::Microphone,
        }
    }

    /// Reads the default device's level. Blocks while the tool runs.
    fn read(self) -> Option<Level> {
        let (program, args): (&str, &[&str]) = match self {
            Device::Speakers => ("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]),
            Device::Microphone => ("wpctl", &["get-volume", "@DEFAULT_AUDIO_SOURCE@"]),
            // The raw value and maximum, not brightnessctl's percentage:
            // `parse_brightness` puts them on the perceptual curve itself so
            // that the dimmest lit level shows an empty bar.
            Device::Screen => ("brightnessctl", &["-m"]),
        };
        let output = process::Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success());
        let Some(output) = output else {
            debug!(program, "cannot read level");
            return None;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let (value, muted) = match self {
            Device::Screen => (parse_brightness(&text)?, false),
            Device::Speakers | Device::Microphone => parse_volume(&text)?,
        };
        Some(Level {
            device: self,
            value,
            muted,
        })
    }
}

/// A device's level as the indicator shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    device: Device,
    /// 0 to 1; volume can go above 1 when amplified.
    value: f64,
    muted: bool,
}

impl Level {
    fn icon_name(&self) -> &'static str {
        let step = if self.value <= 0.0 {
            0
        } else if self.value < 1.0 / 3.0 {
            1
        } else if self.value < 2.0 / 3.0 {
            2
        } else {
            3
        };
        match self.device {
            Device::Screen => "display-brightness-symbolic",
            Device::Speakers if self.muted => "audio-volume-muted-symbolic",
            Device::Speakers => [
                "audio-volume-muted-symbolic",
                "audio-volume-low-symbolic",
                "audio-volume-medium-symbolic",
                "audio-volume-high-symbolic",
            ][step],
            Device::Microphone if self.muted => "microphone-sensitivity-muted-symbolic",
            Device::Microphone => [
                "microphone-sensitivity-muted-symbolic",
                "microphone-sensitivity-low-symbolic",
                "microphone-sensitivity-medium-symbolic",
                "microphone-sensitivity-high-symbolic",
            ][step],
        }
    }
}

/// The desktops as they were at a switch, so that a window closing while the
/// indicator shows does not reshape it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DesktopRow {
    /// In order, `current` among them.
    desktops: Vec<Desktop>,
    current: Desktop,
}

impl DesktopRow {
    /// The panel's width in logical pixels.
    fn width(&self) -> i32 {
        let count = self.desktops.len() as i32;
        2 * ROW_PADDING + count * CELL + (count - 1) * CELL_GAP
    }
}

/// What the indicator shows.
#[derive(Debug, Clone, PartialEq)]
enum Content {
    Level(Level),
    Desktops(DesktopRow),
}

impl Content {
    /// The panel's size.
    fn size(&self) -> Size<i32, Logical> {
        match self {
            Content::Level(_) => (WIDTH, HEIGHT).into(),
            Content::Desktops(row) => (row.width(), HEIGHT).into(),
        }
    }
}

/// The indicator in `rustwmctl test state`.
#[derive(Serialize)]
#[serde(untagged)]
pub enum IndicatorState {
    Level {
        level: f64,
    },
    /// The desktops' numbers, from 1.
    Desktops {
        desktops: Vec<usize>,
        current: usize,
    },
}

/// The level read after the command numbered `seq` finished.
pub struct Report {
    seq: u64,
    level: Level,
}

pub struct Osd {
    sender: Sender<Report>,
    /// Numbers the commands run, so reads finishing out of order during key
    /// repeat do not move the bar backwards.
    next_seq: u64,
    shown_seq: u64,
    /// The last command run before the desktops were last shown. Levels up to
    /// it are not shown, or a slow read would replace the newer desktops.
    dropped_through: u64,
    /// What is on screen; `None` while hidden.
    shown: Option<Content>,
    /// Where a level shows; the desktops show on every output.
    output: Option<Output>,
    hide_timer: Option<RegistrationToken>,
    /// The panel drawn for `shown`, by the bits of the scale, as outputs of
    /// different scales show it at once. Emptied when `shown` changes.
    buffers: HashMap<u64, MemoryRenderBuffer>,
    /// Loaded on first use; the inner `None` means no font was found.
    font: Option<Option<Font>>,
    /// Icons by name and pixel size; `None` when the icon was not found.
    icons: HashMap<(&'static str, u32), Option<Pixmap>>,
}

impl Osd {
    pub fn new(loop_handle: &LoopHandle<'static, State>) -> anyhow::Result<Self> {
        let (sender, receiver) = channel::channel();
        loop_handle
            .insert_source(receiver, |event, _, state| {
                if let channel::Event::Msg(report) = event {
                    state.show_level(report);
                }
            })
            .map_err(|err| anyhow::anyhow!("failed to listen for levels: {err}"))?;
        Ok(Self::with_sender(sender))
    }

    fn with_sender(sender: Sender<Report>) -> Self {
        Self {
            sender,
            next_seq: 0,
            shown_seq: 0,
            dropped_through: 0,
            shown: None,
            output: None,
            hide_timer: None,
            buffers: HashMap::new(),
            font: None,
            icons: HashMap::new(),
        }
    }

    /// Whether to show the level read for command `seq`: not when a later
    /// command's level or a later desktop switch has been shown.
    fn accept_level(&mut self, seq: u64) -> bool {
        if seq < self.shown_seq || seq <= self.dropped_through {
            return false;
        }
        self.shown_seq = seq;
        true
    }

    /// Drops the levels of the commands run so far, still being read.
    fn drop_pending_levels(&mut self) {
        self.dropped_through = self.next_seq;
    }

    pub fn state(&self) -> Option<IndicatorState> {
        self.shown.as_ref().map(|content| match content {
            Content::Level(level) => IndicatorState::Level { level: level.value },
            Content::Desktops(row) => IndicatorState::Desktops {
                desktops: row.desktops.iter().map(|d| d.number()).collect(),
                current: row.current.number(),
            },
        })
    }

    /// The panel at `scale` and its logical size, drawn now or reused from
    /// the last time; `None` while hidden.
    fn image(&mut self, scale: f64) -> Option<(Size<i32, Logical>, &MemoryRenderBuffer)> {
        let content = self.shown.as_ref()?;
        let buffer = self.buffers.entry(scale.to_bits()).or_insert_with(|| {
            let image = match content {
                Content::Level(level) => {
                    draw_level(*level, level_icon(&mut self.icons, level, scale), scale)
                }
                Content::Desktops(row) => {
                    let font = self.font.get_or_insert_with(load_font).as_ref();
                    draw_desktops(row, font, scale)
                }
            };
            MemoryRenderBuffer::from_slice(
                &image.pixels,
                Fourcc::Argb8888,
                (image.width, image.height),
                1,
                Transform::Normal,
                None,
            )
        });
        Some((content.size(), buffer))
    }
}

/// The icon for `level` at `scale`, loaded into `icons` on first use.
fn level_icon<'a>(
    icons: &'a mut HashMap<(&'static str, u32), Option<Pixmap>>,
    level: &Level,
    scale: f64,
) -> Option<&'a Pixmap> {
    let icon_px = (ICON_SIZE as f64 * scale).round() as u32;
    icons
        .entry((level.icon_name(), icon_px))
        .or_insert_with(|| {
            let icon = apps::load_status_icon(level.icon_name(), icon_px);
            if icon.is_none() {
                debug!(name = level.icon_name(), "no indicator icon");
            }
            icon.map(|icon| tint(icon, TEXT_COLOR))
        })
        .as_ref()
}

impl State {
    /// Runs the command bound to a brightness or volume key and, once it has
    /// finished, shows the new level.
    pub fn run_command(&mut self, command: Command) {
        let device = Device::of(command);
        let reader = self.config.osd.enabled.then(|| {
            self.osd.next_seq += 1;
            (self.osd.sender.clone(), self.osd.next_seq)
        });
        commands::run(
            self.config.commands.get(command),
            &self.child_env(),
            move || {
                let Some((sender, seq)) = reader else {
                    return;
                };
                if let Some(level) = device.read() {
                    // Fails only when the compositor is shutting down.
                    let _ = sender.send(Report { seq, level });
                }
            },
        );
    }

    fn show_level(&mut self, report: Report) {
        if self.osd.accept_level(report.seq) {
            self.show_indicator(Content::Level(report.level), HIDE_DELAY);
        }
    }

    /// Shows the desktops in use and which one is the current one for a
    /// moment, unless that is turned off or the screen is locked.
    pub fn show_desktop_indicator(&mut self) {
        if !self.config.osd.desktops || self.is_locked() {
            return;
        }
        self.osd.drop_pending_levels();
        let row = DesktopRow {
            desktops: self.desktops.used(),
            current: self.desktops.current(),
        };
        self.show_indicator(Content::Desktops(row), DESKTOPS_HIDE_DELAY);
    }

    /// Shows `content` in place of what the indicator shows now, and hides it
    /// after `delay`.
    fn show_indicator(&mut self, content: Content, delay: Duration) {
        // The same content again keeps its drawing.
        if self.osd.shown.as_ref() != Some(&content) {
            self.osd.buffers.clear();
            self.osd.shown = Some(content);
        }
        if let Some(token) = self.osd.hide_timer.take() {
            self.loop_handle.remove(token);
        }
        let timer = Timer::from_duration(delay);
        let inserted = self.loop_handle.insert_source(timer, |_, _, state| {
            // Dropping the timer removes it.
            state.osd.hide_timer = None;
            state.hide_indicator();
            TimeoutAction::Drop
        });
        match inserted {
            Ok(token) => self.osd.hide_timer = Some(token),
            Err(err) => {
                // Better no indicator than one that never goes away.
                warn!(%err, "failed to schedule hiding the indicator");
                self.hide_indicator();
            }
        }
    }

    /// Hides the indicator, if it shows, before its time is up.
    pub fn hide_indicator(&mut self) {
        self.osd.shown = None;
        self.osd.buffers.clear();
        if let Some(token) = self.osd.hide_timer.take() {
            self.loop_handle.remove(token);
        }
    }

    /// Everything drawn over the windows on `output`, front to back: the
    /// end-session dialog, the screenshot overlay, the panel while it slides, the level or
    /// desktop indicator, the Alt+Tab switcher, the panel's popups over the
    /// overview, then the overview.
    pub fn overlay_elements(&mut self, output: &Output) -> Vec<SwitcherElement> {
        let mut elements = self.end_session_elements(output);
        elements.extend(self.screenshot_elements(output));
        elements.extend(self.panel_slide_elements(output));
        elements.extend(self.osd_elements(output));
        elements.extend(self.switcher_elements(output));
        elements.extend(self.layer_popup_elements(output));
        elements.extend(self.overview_elements(output));
        // Behind the other overlays, in front of the windows.
        elements.extend(
            self.bell_elements(output)
                .into_iter()
                .map(SwitcherElement::Solid),
        );
        elements
    }

    /// The indicator for `output`; empty while it is hidden or, for a level,
    /// on another.
    fn osd_elements(&mut self, output: &Output) -> Vec<SwitcherElement> {
        let current = self.osd.output.take();
        if let Some(Content::Level(_)) = self.osd.shown {
            self.osd.output = self.overlay_output(current);
            if self.osd.output.as_ref() != Some(output) {
                return Vec::new();
            }
        }
        let Some(geometry) = self.space.output_geometry(output) else {
            return Vec::new();
        };
        let scale = output.current_scale().fractional_scale();
        let Some((size, buffer)) = self.osd.image(scale) else {
            return Vec::new();
        };
        // Whole physical pixels, so the image is not blurred.
        let origin = Point::<i32, Logical>::from((
            (geometry.size.w - size.w) / 2,
            (geometry.size.h - BOTTOM_MARGIN - size.h).max(0),
        ))
        .to_f64()
        .to_physical(scale)
        .to_i32_round::<i32>();

        MemoryRenderBufferRenderElement::from_buffer(
            self.backend.renderer(),
            origin.to_f64(),
            buffer,
            None,
            Some(image_src(size, scale)),
            Some(size),
            Kind::Unspecified,
        )
        .map_err(|err| warn!(?err, "failed to draw indicator"))
        .ok()
        .map(SwitcherElement::Image)
        .into_iter()
        .collect()
    }
}

/// Parses `wpctl get-volume` output such as `Volume: 0.45` or
/// `Volume: 0.45 [MUTED]` into the volume and whether it is muted.
fn parse_volume(text: &str) -> Option<(f64, bool)> {
    let mut words = text.trim().strip_prefix("Volume:")?.split_whitespace();
    let value = words.next()?.parse::<f64>().ok()?;
    let muted = words.any(|word| word == "[MUTED]");
    Some((value.max(0.0), muted))
}

/// The curve `brightnessctl -e` steps along: its percentage is
/// (value / max)^(1/4), which the eye sees as even steps.
const BRIGHTNESS_EXPONENT: f64 = 4.0;

/// Parses `brightnessctl -m` output such as
/// `intel_backlight,backlight,25070,65%,38787` into a fraction on the
/// perceptual curve the default keys step along, so each press moves the
/// bar evenly.
///
/// The curve is stretched so that raw value 1, the dimmest level that keeps
/// the panel lit and the floor the default keys stop at (`-n1`), shows an
/// empty bar. On the plain curve it would show about 7% on a 38787-step
/// backlight, though the screen cannot go any dimmer without turning off.
fn parse_brightness(text: &str) -> Option<f64> {
    let mut fields = text.lines().next()?.split(',');
    let value = fields.nth(2)?.parse::<f64>().ok()?;
    let max = fields.nth(1)?.parse::<f64>().ok()?;
    if max <= 1.0 {
        return Some(if value >= max { 1.0 } else { 0.0 });
    }
    let curve = |raw: f64| (raw / max).powf(1.0 / BRIGHTNESS_EXPONENT);
    let floor = curve(1.0);
    Some(((curve(value) - floor) / (1.0 - floor)).clamp(0.0, 1.0))
}

/// Draws the level panel: the background, `icon` on the left if there is one, and
/// the level bar, dimmed while muted.
fn draw_level(level: Level, icon: Option<&Pixmap>, scale: f64) -> Image {
    let width = (WIDTH as f64 * scale).round() as i32;
    let height = (HEIGHT as f64 * scale).round() as i32;
    let mut canvas = Canvas::new(width, height);
    // Scale from logical to image pixels, exact for this image's size.
    let s = width as f32 / WIDTH as f32;

    canvas.rounded_rect(
        (0.0, 0.0, width as f32, height as f32),
        RADIUS * s,
        BACKGROUND,
    );

    let mut bar_left = PADDING as f32 * s;
    if let Some(icon) = icon {
        let top = (height as f32 - icon.height() as f32) / 2.0;
        canvas.pixmap(icon, bar_left.round() as i32, top.round() as i32);
        bar_left += (ICON_SIZE + GAP) as f32 * s;
    }
    let bar_width = width as f32 - PADDING as f32 * s - bar_left;
    let bar_height = BAR_HEIGHT as f32 * s;
    let bar_top = (height as f32 - bar_height) / 2.0;
    let radius = bar_height / 2.0;
    canvas.rounded_rect(
        (bar_left, bar_top, bar_width, bar_height),
        radius,
        HIGHLIGHT,
    );
    let filled = bar_width * level.value.clamp(0.0, 1.0) as f32;
    if filled > 0.0 {
        let color = if level.muted { MUTED_BAR } else { TEXT_COLOR };
        canvas.rounded_rect((bar_left, bar_top, filled, bar_height), radius, color);
    }

    canvas.into_image()
}

/// Draws the desktop panel: a number per desktop, the current one's dark on a
/// light cell, or without a font a dot per desktop, the current one filled.
fn draw_desktops(row: &DesktopRow, font: Option<&Font>, scale: f64) -> Image {
    let width = (row.width() as f64 * scale).round() as i32;
    let height = (HEIGHT as f64 * scale).round() as i32;
    let mut canvas = Canvas::new(width, height);
    let s = height as f32 / HEIGHT as f32;
    canvas.rounded_rect(
        (0.0, 0.0, width as f32, height as f32),
        RADIUS * s,
        BACKGROUND,
    );

    // Cells on whole pixels, so that their edges are sharp and all look the
    // same: an odd pixel left over goes to the panel's padding.
    let cell = (CELL as f32 * s).round() as i32;
    let step = cell + (CELL_GAP as f32 * s).round() as i32;
    let row_width = row.desktops.len() as i32 * step - (step - cell);
    let left = (width - row_width) / 2;
    let top = (height - cell) / 2;
    for (i, &desktop) in row.desktops.iter().enumerate() {
        let x = (left + i as i32 * step) as f32;
        let area = (x, top as f32, cell as f32, cell as f32);
        let current = desktop == row.current;
        match font {
            Some(font) => draw_number(&mut canvas, font, desktop, current, area, s),
            None => draw_dot(&mut canvas, current, area, s),
        }
    }
    canvas.into_image()
}

/// Draws `desktop`'s number in the cell `area` (x, y, width, height).
fn draw_number(
    canvas: &mut Canvas,
    font: &Font,
    desktop: Desktop,
    current: bool,
    area: (f32, f32, f32, f32),
    s: f32,
) {
    let (x, y, w, h) = area;
    if current {
        canvas.rounded_rect(area, CELL_RADIUS * s, TEXT_COLOR);
    }
    let size = NUMBER_SIZE * s;
    // The text helpers centre the font's line, which leaves room below for
    // descenders. Digits have none and would sit low in the cell. The height
    // of the flat 1 for all of them keeps them on one baseline.
    let digit_height = font.metrics('1', size).bounds.height;
    let line = font.horizontal_line_metrics(size);
    let line_middle = line.map_or(0.0, |line| (line.ascent + line.descent) / 2.0);
    let middle = y + h / 2.0 + digit_height / 2.0 - line_middle;
    let style = TextStyle {
        size,
        color: if current { BACKGROUND } else { NAME_COLOR },
    };
    let number = desktop.number().to_string();
    canvas.centred_text(font, &number, style, x + w / 2.0, w, middle);
}

/// Draws a dot in the middle of the cell `area`: filled for the current
/// desktop, a ring for another.
fn draw_dot(canvas: &mut Canvas, current: bool, area: (f32, f32, f32, f32), s: f32) {
    let (x, y, w, h) = area;
    let mut disc = |size: f32, color| {
        let place = (x + (w - size) / 2.0, y + (h - size) / 2.0, size, size);
        canvas.rounded_rect(place, size / 2.0, color);
    };
    if current {
        disc(DOT * s, TEXT_COLOR);
    } else {
        disc(DOT * s, NAME_COLOR);
        disc((DOT - 2.0 * DOT_LINE) * s, BACKGROUND);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(device: Device, value: f64, muted: bool) -> Level {
        Level {
            device,
            value,
            muted,
        }
    }

    fn pixel(image: &Image, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * image.width + x) * 4) as usize;
        image.pixels[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn volume_parses() {
        assert_eq!(parse_volume("Volume: 0.45\n"), Some((0.45, false)));
        assert_eq!(parse_volume("Volume: 0.45 [MUTED]\n"), Some((0.45, true)));
        assert_eq!(parse_volume("Volume: 1.20"), Some((1.2, false)));
        assert_eq!(parse_volume(""), None);
        assert_eq!(parse_volume("Translate ID error"), None);
    }

    #[test]
    fn brightness_parses() {
        let parse = |text| parse_brightness(text).map(|v| (v * 1000.0).round() / 1000.0);
        assert_eq!(parse("amdgpu_bl0,backlight,255,100%,255"), Some(1.0));
        assert_eq!(
            parse("intel_backlight,backlight,38787,100%,38787\n"),
            Some(1.0)
        );
        // Midway on the perceptual curve: (19394 / 38787)^(1/4) is 0.841,
        // stretched over the 0.071 floor.
        assert_eq!(
            parse("intel_backlight,backlight,19394,50%,38787"),
            Some(0.829)
        );
        assert_eq!(parse("intel_backlight,backlight,25070"), None);
        assert_eq!(parse("intel_backlight,backlight,x,0%,38787"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn dimmest_lit_brightness_shows_an_empty_bar() {
        assert_eq!(
            parse_brightness("intel_backlight,backlight,1,7%,38787"),
            Some(0.0)
        );
        assert_eq!(
            parse_brightness("intel_backlight,backlight,0,0%,38787"),
            Some(0.0)
        );
        assert!(parse_brightness("intel_backlight,backlight,2,8%,38787").unwrap() > 0.0);
        // A backlight that is only on or off.
        assert_eq!(parse_brightness("tpacpi,backlight,0,0%,1"), Some(0.0));
        assert_eq!(parse_brightness("tpacpi,backlight,1,100%,1"), Some(1.0));
    }

    #[test]
    fn commands_map_to_devices() {
        assert_eq!(Device::of(Command::BrightnessDown), Device::Screen);
        assert_eq!(Device::of(Command::VolumeMute), Device::Speakers);
        assert_eq!(Device::of(Command::MicMute), Device::Microphone);
    }

    #[test]
    fn icons_follow_level_and_mute() {
        let name = |device, value, muted| level(device, value, muted).icon_name();
        assert_eq!(
            name(Device::Speakers, 0.2, false),
            "audio-volume-low-symbolic"
        );
        assert_eq!(
            name(Device::Speakers, 0.5, false),
            "audio-volume-medium-symbolic"
        );
        assert_eq!(
            name(Device::Speakers, 1.2, false),
            "audio-volume-high-symbolic"
        );
        assert_eq!(
            name(Device::Speakers, 0.0, false),
            "audio-volume-muted-symbolic"
        );
        assert_eq!(
            name(Device::Speakers, 0.8, true),
            "audio-volume-muted-symbolic"
        );
        assert_eq!(
            name(Device::Microphone, 0.8, true),
            "microphone-sensitivity-muted-symbolic"
        );
        assert_eq!(
            name(Device::Screen, 0.8, false),
            "display-brightness-symbolic"
        );
    }

    #[test]
    fn panel_follows_scale() {
        let image = draw_level(level(Device::Screen, 0.5, false), None, 1.25);
        assert_eq!(image.width, (WIDTH as f64 * 1.25).round() as i32);
        assert_eq!(image.height, (HEIGHT as f64 * 1.25).round() as i32);
        assert_eq!(pixel(&image, 0, 0)[3], 0);
    }

    #[test]
    fn bar_fills_to_the_level_and_dims_when_muted() {
        let middle = HEIGHT / 2;
        let bar_at = |value, muted, x| {
            let image = draw_level(level(Device::Speakers, value, muted), None, 1.0);
            pixel(&image, x, middle)[0]
        };
        let left = PADDING + 10;
        let right = WIDTH - PADDING - 10;
        // Filled on the left, only the track on the right.
        assert!(bar_at(0.5, false, left) > bar_at(0.5, false, right));
        // A full bar reaches the right end.
        assert!(bar_at(1.0, false, right) > bar_at(0.5, false, right));
        // Muted, the filled part is dimmer.
        assert!(bar_at(0.5, false, left) > bar_at(0.5, true, left));
    }

    #[test]
    fn icon_is_tinted_and_moves_the_bar() {
        let mut icon = Pixmap::new(ICON_SIZE as u32, ICON_SIZE as u32).unwrap();
        icon.fill(resvg::tiny_skia::Color::from_rgba8(46, 52, 54, 255));
        let icon = tint(icon, [1.0, 1.0, 1.0, 1.0]);
        let image = draw_level(level(Device::Screen, 1.0, false), Some(&icon), 1.0);
        let at_icon = pixel(&image, PADDING + ICON_SIZE / 2, HEIGHT / 2);
        assert_eq!(at_icon, [255, 255, 255, 255]);
        // Between the icon and the bar there is only background.
        let in_gap = pixel(&image, PADDING + ICON_SIZE + GAP / 2, HEIGHT / 2);
        assert!(in_gap[0] < 60);
    }

    fn row(desktops: &[u8], current: u8) -> DesktopRow {
        let desktop = |&number| Desktop::from_number(number).unwrap();
        DesktopRow {
            desktops: desktops.iter().map(desktop).collect(),
            current: desktop(&current),
        }
    }

    #[test]
    fn desktop_panel_follows_the_count_and_scale() {
        for (desktops, width) in [
            (&[4][..], 52),
            (&[1, 2, 5], 124),
            (&[1, 2, 3, 4, 5, 6, 7, 8, 9], 340),
        ] {
            let row = row(desktops, desktops[0]);
            assert_eq!(row.width(), width);
            for scale in [1.0, 1.25] {
                let image = draw_desktops(&row, None, scale);
                assert_eq!(image.width, (width as f64 * scale).round() as i32);
                assert_eq!(image.height, (HEIGHT as f64 * scale).round() as i32);
                assert_eq!(pixel(&image, 0, 0)[3], 0);
            }
        }
    }

    #[test]
    fn only_the_current_desktops_cell_is_light() {
        // As the text itself, this needs a font on the system.
        let font = load_font().expect("a sans-serif font");
        for current in [1, 2, 5] {
            let image = draw_desktops(&row(&[1, 2, 5], current), Some(&font), 1.0);
            for (i, number) in [1, 2, 5].into_iter().enumerate() {
                // Inside the cell's left edge, clear of the number.
                let x = ROW_PADDING + i as i32 * (CELL + CELL_GAP) + 2;
                let light = pixel(&image, x, HEIGHT / 2)[0] > 200;
                assert_eq!(light, number == current, "{number} with {current} shown");
            }
        }
    }

    #[test]
    fn numbers_are_in_the_middle_of_their_cells() {
        let font = load_font().expect("a sans-serif font");
        for scale in [1.0, 1.25, 1.5] {
            let image = draw_desktops(&row(&[1], 1), Some(&font), scale);
            // The dark rows of the number inside the light cell.
            let inside = (12.0 * scale) as i32..image.height - (12.0 * scale) as i32;
            let dark: Vec<i32> = inside
                .filter(|&y| {
                    (0..image.width).any(|x| x_in_cell(x, &image) && pixel(&image, x, y)[0] < 120)
                })
                .collect();
            let above = dark[0];
            let below = image.height - 1 - dark[dark.len() - 1];
            assert!((above - below).abs() <= 1, "{above} {below} at {scale}");
        }
    }

    /// Whether column `x` is in the middle half of a panel with one cell.
    fn x_in_cell(x: i32, image: &Image) -> bool {
        (image.width / 4..image.width * 3 / 4).contains(&x)
    }

    #[test]
    fn without_a_font_the_current_desktops_dot_is_filled() {
        let image = draw_desktops(&row(&[1, 2, 5], 2), None, 1.0);
        let middle = |i| {
            let x = ROW_PADDING + i * (CELL + CELL_GAP) + CELL / 2;
            pixel(&image, x, HEIGHT / 2)[0]
        };
        assert!(middle(1) > 200);
        assert!(middle(0) < 60 && middle(2) < 60);
        // The others have a ring around the middle.
        let ring = pixel(&image, ROW_PADDING + CELL / 2 - 5, HEIGHT / 2)[0];
        assert!(ring > 100, "{ring}");
    }

    #[test]
    fn levels_from_before_the_desktops_showed_are_dropped() {
        let mut osd = Osd::with_sender(channel::channel().0);
        osd.next_seq = 3;
        assert!(osd.accept_level(2));
        // Out of order, as key repeat can bring them.
        assert!(!osd.accept_level(1));
        osd.drop_pending_levels();
        assert!(!osd.accept_level(3));
        assert!(osd.accept_level(4));
    }
}
