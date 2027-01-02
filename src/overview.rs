//! The overview, opened with a Super tap or the top left hot corner and
//! modelled on GNOME's: the panel stays at the top, and under it are a
//! search field and the open windows as live previews in a grid. Typing
//! searches the installed applications and, through an outside command,
//! files. The arrow keys or the pointer pick a window or a result, Return
//! or a click takes it, and Escape, another Super tap or the corner closes
//! the overview. The highlighted window shows a close button, and a middle
//! click on a preview closes that window too; the overview stays open while
//! windows close.
//!
//! A second Super tap right after the first zooms out to the desktops, each
//! drawn as its screen scaled down, to pick one to switch to. Typing goes
//! back to searching.
//!
//! Beside the windows, the desktops before and after the current one peek in
//! at the sides of the screen, each drawn as its screen scaled down with
//! most of it beyond the side. A click on one switches to it.
//!
//! A window group is one tile, drawn as the switcher draws it: its screen
//! scaled down with the members where they sit on it. Picking it focuses
//! its most recently used member, which brings the group forward, and
//! closing it asks every member to close. A modal dialog stays a tile of
//! its own rather than joining its window's.
//!
//! While it is open no key reaches a window. The windows stay where they
//! are underneath; the overview is only a picture of them.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use fontdue::Font;
use resvg::tiny_skia::Pixmap;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            },
            gles::GlesRenderer,
        },
    },
    desktop::layer_map_for_output,
    output::Output,
    reexports::calloop::{
        LoopHandle, RegistrationToken,
        channel::{self, Sender},
        timer::{TimeoutAction, Timer},
    },
    utils::{Logical, Point, Rectangle, Size, Transform},
};
use tracing::{debug, info, warn};

use crate::{
    apps::{self, AppInfo, DesktopApp},
    commands,
    desktops::Desktop,
    focus::{WindowId, entries},
    group::Groups,
    icon::IconCache,
    keyboard::Edit,
    layout::Direction,
    session::ChildEnv,
    state::State,
    switcher::{
        BACKGROUND, Canvas, Entry, HIGHLIGHT, Image, NAME_COLOR, PLACEHOLDER, SwitcherElement,
        TEXT_COLOR, TextStyle, Thumbnail, app_id_and_title, entry_thumbnails, image_src, load_font,
        text_width, tint,
    },
    system::SystemAction,
    window::ManagedWindow,
};

// Sizes in logical pixels.
const MARGIN: i32 = 48;
const SEARCH_TOP: i32 = 40;
const SEARCH_WIDTH: i32 = 640;
const SEARCH_HEIGHT: i32 = 48;
const SEARCH_PADDING: i32 = 20;
const SEARCH_SIZE: f32 = 17.0;
const CARET_WIDTH: i32 = 2;
const CARET_HEIGHT: i32 = 22;
/// How long the caret is on, then off.
const BLINK: Duration = Duration::from_millis(530);
/// Between the search field and the windows or results.
const CONTENT_GAP: i32 = 40;
const GRID_GAP: i32 = 28;
const NAME_HEIGHT: i32 = 36;
const NAME_SIZE: f32 = 14.0;
const MAX_THUMB_WIDTH: i32 = 560;
/// Around a window's thumbnail and name, inside its highlight.
const TILE_PADDING: i32 = 10;
const ICON_SIZE: i32 = 48;
/// How far the icon reaches past the thumbnail's lower right corner.
const ICON_OVERHANG: i32 = 8;
/// The round close button on the highlighted window's thumbnail.
const CLOSE_SIZE: i32 = 28;
/// How far the close button reaches past the thumbnail's upper right
/// corner, staying inside the tile's padding.
const CLOSE_OVERHANG: i32 = 8;
/// How much of a neighbouring desktop shows at a side of the window grid.
const EDGE_WIDTH: i32 = 72;
/// Between a neighbouring desktop and the window grid.
const EDGE_GAP: i32 = 40;
const THUMB_RADIUS: i32 = 6;
const ROW_HEIGHT: i32 = 56;
const RESULTS_WIDTH: i32 = 720;
const ROW_ICON: i32 = 32;
const ROW_PADDING: i32 = 16;
const ROW_SIZE: f32 = 16.0;
const DETAIL_SIZE: f32 = 13.0;
const KIND_SIZE: f32 = 9.0;
const MAX_APP_RESULTS: usize = 6;
const MAX_RESULTS: usize = 12;
const PLACEHOLDER_TEXT: &str = "Search applications and files";

// Colours as straight (not premultiplied) RGBA.
const BACKDROP: [f32; 4] = [0.10, 0.10, 0.11, 0.97];
const FIELD: [f32; 4] = [1.0, 1.0, 1.0, 0.10];
const HINT_COLOR: [f32; 4] = [0.95, 0.95, 0.95, 0.45];
/// Behind a thumbnail that does not fill its box.
const THUMB_BACKGROUND: [f32; 4] = [0.0, 0.0, 0.0, 0.5];
const CLOSE_BACKGROUND: [f32; 4] = [0.22, 0.22, 0.24, 0.95];

/// Linux input event codes for the mouse buttons the overview tells apart.
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// The overview in `rustwmctl test state`.
#[derive(serde::Serialize)]
pub struct OverviewState {
    open: bool,
    query: String,
    /// The desktops shown while zoomed out.
    desktops: Vec<usize>,
    highlighted_desktop: Option<usize>,
    /// The neighbouring desktops peeking in at the sides, left first.
    edges: Vec<usize>,
}

pub struct Overview {
    pub open: bool,
    /// Where it is shown while open; the other outputs keep their windows.
    pub output: Option<Output>,
    query: String,
    /// Where typing goes, as a character index into the query.
    caret: usize,
    /// Whether the caret is in the on phase of its blink.
    caret_on: bool,
    blink_timer: Option<RegistrationToken>,
    /// The caret image for the current scale.
    caret_image: Option<(u64, MemoryRenderBuffer)>,
    /// The highlighted window or result.
    selected: usize,
    /// The highlighted tile's windows, front first, so the highlight stays
    /// on them when a newly opened window, such as a save dialog, moves
    /// them in the grid, and on what is left of a group when `Super+q`
    /// closes its front window. When all of them go away, the highlight
    /// stays at the same position instead.
    selected_windows: Vec<WindowId>,
    /// The highlighted desktop while zoomed out to all desktops, `None`
    /// while not. The highlight stays on it when the desktops shown change,
    /// and goes to the current one when it is no longer among them.
    selected_desktop: Option<Desktop>,
    /// The installed applications, read when the overview opens.
    apps: Vec<DesktopApp>,
    /// The last file search's results.
    files: Vec<FileHit>,
    /// Numbers the file searches, so a slow one finishing after a newer
    /// one does not replace its results.
    search_seq: u64,
    sender: Sender<FileResults>,
    /// Loaded on first use; the inner `None` means no font was found.
    font: Option<Option<Font>>,
    app_infos: HashMap<String, AppInfo>,
    icons: IconCache,
    /// What is on screen, for pointer hit tests.
    scene: Option<Scene>,
    /// The images last drawn, reused while the scene and scale are the
    /// same. Thumbnails are not cached; they show the windows as they are.
    cache: Option<(Scene, u64, Images)>,
    hot_corner: HotCorner,
}

/// How far from the corner, in logical pixels, the pointer must go before
/// the corner can fire again. A mouse pushed into the corner jitters a pixel
/// or two away and back, which must not toggle the overview twice.
const HOT_CORNER_REARM: f64 = 16.0;

/// The screen's top left corner, which opens or closes the overview when
/// the pointer reaches it. It fires once on the way in and again only after
/// the pointer has gone some way off, so resting in the corner, or a shaky
/// hand there, does not keep toggling.
#[derive(Debug, Default)]
struct HotCorner {
    /// The corner has fired and the pointer has not gone far enough away
    /// since.
    fired: bool,
}

impl HotCorner {
    /// Whether moving the pointer to `pos` fires the corner of a screen
    /// with the given geometry.
    fn moved(&mut self, pos: Point<f64, Logical>, screen: Rectangle<i32, Logical>) -> bool {
        let (x, y) = (pos.x - screen.loc.x as f64, pos.y - screen.loc.y as f64);
        if x >= HOT_CORNER_REARM || y >= HOT_CORNER_REARM {
            self.fired = false;
        }
        if x < 1.0 && y < 1.0 && !self.fired {
            self.fired = true;
            return true;
        }
        false
    }
}

/// A file the outside search command found.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileHit {
    path: PathBuf,
    name: String,
    /// The folder it is in, with the home directory as `~`.
    folder: String,
    /// A short label for its icon: the extension, or "DIR".
    kind: String,
}

struct FileResults {
    seq: u64,
    files: Vec<FileHit>,
}

/// The backdrop, text and row icons drawn under the thumbnails, and the
/// window icons drawn over them.
struct Images {
    below: MemoryRenderBuffer,
    above: MemoryRenderBuffer,
}

/// Where everything is, in logical pixels relative to the output.
#[derive(Debug, Clone, PartialEq)]
struct Scene {
    /// The output's position, so pointer positions can be made relative.
    output: Point<i32, Logical>,
    /// The overview's area: the output minus the panel.
    area: Rectangle<i32, Logical>,
    query: String,
    search: Rectangle<i32, Logical>,
    /// Where the caret goes, from the left of the output.
    caret_x: i32,
    /// Where the windows or results go.
    content: Rectangle<i32, Logical>,
    items: Vec<Placed>,
    /// Left first; none beside the results or the desktops.
    edges: Vec<Edge>,
    /// Columns in the window grid, for Up and Down; 1 for a results list.
    columns: usize,
    selected: usize,
    /// Shown in the middle when there are no items.
    empty: Option<&'static str>,
}

impl Scene {
    /// The desktop whose edge is under `pos`.
    fn edge_at(&self, pos: Point<f64, Logical>) -> Option<Desktop> {
        let pos = pos - self.output.to_f64();
        self.edges
            .iter()
            .find(|edge| edge.strip.to_f64().contains(pos))
            .map(|edge| edge.desktop)
    }
}

/// A neighbouring desktop peeking in at a side of the window grid.
#[derive(Debug, Clone, PartialEq)]
struct Edge {
    desktop: Desktop,
    /// The whole desktop scaled down; most of it lies beyond the area's side.
    picture: Rectangle<i32, Logical>,
    /// The part of it inside the area: what is seen and clicked.
    strip: Rectangle<i32, Logical>,
}

impl Edge {
    /// The windows of the desktop at `places` on `screen`, cut to the strip
    /// so they do not cover a panel at that side.
    fn thumbnail(
        &self,
        places: Vec<(WindowId, Option<Point<i32, Logical>>)>,
        screen: Option<Rectangle<i32, Logical>>,
    ) -> Thumbnail {
        Thumbnail {
            places,
            screen,
            thumb: self.picture,
            clip: Some(self.strip),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Placed {
    /// The whole tile, which the highlight and the pointer use.
    tile: Rectangle<i32, Logical>,
    item: Item,
}

#[derive(Debug, Clone, PartialEq)]
enum Item {
    /// A window, or a window group as one tile.
    Window {
        /// The window or the group's members, most recently used first.
        entry: Entry,
        /// The box the live preview is fitted into.
        thumb: Rectangle<i32, Logical>,
    },
    Desktop {
        desktop: Desktop,
        thumb: Rectangle<i32, Logical>,
    },
    App {
        index: usize,
        name: String,
        detail: String,
        icon: Option<String>,
    },
    File {
        index: usize,
        name: String,
        folder: String,
        kind: String,
    },
    /// Suspend, Log Out, Restart or Power Off.
    System { action: SystemAction },
}

/// A search result before it is laid out: a system action, or an
/// application by its index in the list of installed ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ranked {
    System(SystemAction),
    App(usize),
}

/// Ranks the matching system actions and applications, each with its
/// score, together: best score first. On equal scores the actions with a
/// dialog come first, so "pow" puts Power Off ahead of Power Statistics,
/// but Suspend, which acts at once, comes after the applications. Equal
/// applications keep their order, which is by name. At most `max` are kept.
fn ranked(system: Vec<(u8, SystemAction)>, apps: Vec<(u8, usize)>, max: usize) -> Vec<Ranked> {
    let system = system
        .into_iter()
        .enumerate()
        .map(|(order, (score, action))| {
            let kind = if action.wins_ties() { 0 } else { 2 };
            ((score, kind, order), Ranked::System(action))
        });
    let apps = apps
        .into_iter()
        .map(|(score, index)| ((score, 1, index), Ranked::App(index)));
    let mut all: Vec<((u8, u8, usize), Ranked)> = system.chain(apps).collect();
    all.sort_by_key(|(key, _)| *key);
    all.truncate(max);
    all.into_iter().map(|(_, ranked)| ranked).collect()
}

impl Item {
    fn desktop(&self) -> Option<Desktop> {
        match self {
            Item::Desktop { desktop, .. } => Some(*desktop),
            _ => None,
        }
    }
}

impl Overview {
    pub fn new(loop_handle: &LoopHandle<'static, State>) -> anyhow::Result<Self> {
        let (sender, receiver) = channel::channel();
        loop_handle
            .insert_source(receiver, |event, _, state| {
                if let channel::Event::Msg(results) = event {
                    state.file_results(results);
                }
            })
            .map_err(|err| anyhow::anyhow!("failed to listen for file search results: {err}"))?;
        Ok(Self {
            open: false,
            output: None,
            query: String::new(),
            caret: 0,
            caret_on: true,
            blink_timer: None,
            caret_image: None,
            selected: 0,
            selected_windows: Vec::new(),
            selected_desktop: None,
            apps: Vec::new(),
            files: Vec::new(),
            search_seq: 0,
            sender,
            font: None,
            app_infos: HashMap::new(),
            icons: IconCache::default(),
            scene: None,
            cache: None,
            hot_corner: HotCorner::default(),
        })
    }

    pub fn state(&self) -> OverviewState {
        let items = self.scene.iter().flat_map(|scene| &scene.items);
        OverviewState {
            open: self.open,
            query: self.query.clone(),
            desktops: items
                .filter_map(|placed| placed.item.desktop())
                .map(Desktop::number)
                .collect(),
            highlighted_desktop: self.selected_desktop.map(Desktop::number),
            edges: self
                .scene
                .iter()
                .flat_map(|scene| &scene.edges)
                .map(|edge| edge.desktop.number())
                .collect(),
        }
    }

    pub fn shows_desktops(&self) -> bool {
        self.selected_desktop.is_some()
    }

    pub fn covers(&self, output: &Output) -> bool {
        self.open && self.output.as_ref() == Some(output)
    }

    pub fn has_text(&self) -> bool {
        !self.query.is_empty()
    }

    fn app_info(&mut self, app_id: &str) -> AppInfo {
        self.app_infos
            .entry(app_id.to_string())
            .or_insert_with(|| apps::app_info(app_id))
            .clone()
    }

    /// Loads a system action's symbolic icon, painted in the text colour
    /// since symbolic icons are drawn dark.
    fn load_action_icon(&mut self, name: &str, size: u32) -> Option<Pixmap> {
        self.icons.get_or_load(name, size, |name, size| {
            apps::load_action_icon(name, size).map(|icon| tint(icon, TEXT_COLOR))
        })
    }

    /// The icon drawn for `item` at `scale`; `None` for one without, such
    /// as a group or a file.
    fn item_icon(&mut self, item: &Item, scale: f64) -> Option<Pixmap> {
        let px = |size: i32| (size as f64 * scale).round() as u32;
        match item {
            Item::Window { entry, .. } => entry.load_icon(&mut self.icons, px(ICON_SIZE)),
            Item::App { icon, .. } => self.icons.themed(icon.as_deref()?, px(ROW_ICON)),
            Item::System { action } => self.load_action_icon(action.icon_name(), px(ROW_ICON)),
            Item::File { .. } | Item::Desktop { .. } => None,
        }
    }

    /// The `system` actions and applications matching the query, best
    /// first, then the files.
    fn results(&self, system: &[SystemAction]) -> Vec<Item> {
        let query = self.query.trim().to_lowercase();
        let system: Vec<(u8, SystemAction)> = system
            .iter()
            .filter_map(|&action| action.score(&query).map(|score| (score, action)))
            .collect();
        let apps: Vec<(u8, usize)> = self
            .apps
            .iter()
            .enumerate()
            .filter_map(|(index, app)| app.score(&query).map(|score| (score, index)))
            .collect();
        let mut items: Vec<Item> = ranked(system, apps, MAX_APP_RESULTS)
            .into_iter()
            .map(|ranked| match ranked {
                Ranked::System(action) => Item::System { action },
                Ranked::App(index) => {
                    let app = &self.apps[index];
                    Item::App {
                        index,
                        name: app.name.clone(),
                        detail: app.detail.clone(),
                        icon: app.icon.clone(),
                    }
                }
            })
            .collect();
        for (index, file) in self.files.iter().enumerate() {
            if items.len() >= MAX_RESULTS {
                break;
            }
            items.push(Item::File {
                index,
                name: file.name.clone(),
                folder: file.folder.clone(),
                kind: file.kind.clone(),
            });
        }
        items
    }

    /// Draws the images for `scene`, or reuses the last drawing.
    fn images(&mut self, scene: &Scene, scale: f64) -> &Images {
        let stale = self.cache.as_ref().is_none_or(|(cached, cached_scale, _)| {
            cached != scene || *cached_scale != scale.to_bits()
        });
        if stale {
            let icons: Vec<Option<Pixmap>> = scene
                .items
                .iter()
                .map(|placed| self.item_icon(&placed.item, scale))
                .collect();
            let icons: Vec<Option<&Pixmap>> = icons.iter().map(Option::as_ref).collect();
            let font = self.font.get_or_insert_with(load_font).as_ref();
            let (below, above) = draw(font, scene, &icons, scale);
            let buffer = |image: Image| {
                MemoryRenderBuffer::from_slice(
                    &image.pixels,
                    Fourcc::Argb8888,
                    (image.width, image.height),
                    1,
                    Transform::Normal,
                    None,
                )
            };
            let images = Images {
                below: buffer(below),
                above: buffer(above),
            };
            self.cache = Some((scene.clone(), scale.to_bits(), images));
        }
        &self.cache.as_ref().expect("cache was just filled").2
    }

    /// The caret, a bar in the text colour, drawn once per scale.
    fn caret_image(&mut self, scale: f64) -> &MemoryRenderBuffer {
        if self
            .caret_image
            .as_ref()
            .is_none_or(|(cached, _)| *cached != scale.to_bits())
        {
            let width = (CARET_WIDTH as f64 * scale).round() as i32;
            let height = (CARET_HEIGHT as f64 * scale).round() as i32;
            let mut canvas = Canvas::new(width, height);
            canvas.fill(TEXT_COLOR);
            let image = canvas.into_image();
            let buffer = MemoryRenderBuffer::from_slice(
                &image.pixels,
                Fourcc::Argb8888,
                (image.width, image.height),
                1,
                Transform::Normal,
                None,
            );
            self.caret_image = Some((scale.to_bits(), buffer));
        }
        &self.caret_image.as_ref().expect("cache was just filled").1
    }

    /// The highlighted window, or None when the highlight is on a search
    /// result or a desktop, or nothing is shown. For a group's tile it is
    /// the most recently used member, the one in front, which the window
    /// shortcuts such as `Super+q` act on. Uses the highlight as last moved,
    /// which may not have been drawn yet.
    pub fn highlighted_window(&self) -> Option<WindowId> {
        // The windows show only without a query; the last drawn scene may
        // still have them for a moment after typing.
        if !self.query.trim().is_empty() {
            return None;
        }
        let items = &self.scene.as_ref()?.items;
        let selected = self.selected.min(items.len().checked_sub(1)?);
        match &items[selected].item {
            Item::Window { entry, .. } => entry.windows.first().copied(),
            _ => None,
        }
    }

    /// Highlights item `index` of the last drawn scene.
    fn select(&mut self, index: usize) {
        self.selected = index;
        self.selected_windows = self
            .scene
            .as_ref()
            .and_then(|scene| match &scene.items.get(index)?.item {
                Item::Window { entry, .. } => Some(entry.windows.clone()),
                _ => None,
            })
            .unwrap_or_default();
        self.selected_desktop = self
            .scene
            .as_ref()
            .and_then(|scene| scene.items.get(index)?.item.desktop());
    }

    /// The highlighted tile's windows, all of a group's, if `pos` is on its
    /// close button. Only the highlighted tile shows one. Uses the highlight
    /// as last moved, which may not have been drawn yet: the pointer moving
    /// onto a window highlights it before a click in the same moment is
    /// handled.
    fn close_button_at(&self, pos: Point<f64, Logical>) -> Option<Vec<WindowId>> {
        let scene = self.scene.as_ref()?;
        let selected = self.selected.min(scene.items.len().checked_sub(1)?);
        let Item::Window { entry, thumb } = &scene.items[selected].item else {
            return None;
        };
        let pos = pos - scene.output.to_f64();
        let button = close_button(*thumb).to_f64();
        let centre = button.loc + button.size.downscale(2.0).to_point();
        // The button is round; its square's corners are the thumbnail's.
        let reach = (pos.x - centre.x).hypot(pos.y - centre.y);
        (reach <= button.size.w / 2.0).then(|| entry.windows.clone())
    }

    /// The item under `pos`.
    fn item_at(&self, pos: Point<f64, Logical>) -> Option<usize> {
        let scene = self.scene.as_ref()?;
        let pos = pos - scene.output.to_f64();
        scene
            .items
            .iter()
            .position(|placed| placed.tile.to_f64().contains(pos))
    }
}

impl State {
    pub fn toggle_overview(&mut self) {
        if self.overview.open {
            self.close_overview();
        } else {
            self.open_overview();
        }
    }

    pub fn open_overview(&mut self) {
        if self.overview.open
            || self.is_locked()
            || self.end_session.is_modal()
            || self.share_picker_open()
        {
            return;
        }
        let Some(output) = self.active_output() else {
            return;
        };
        info!(output = output.name(), "overview opened");
        // An Alt+Tab switch in progress ends with nothing changed.
        self.focus.cancel_switch();
        self.switcher.hide();
        self.overview.open = true;
        self.overview.output = Some(output);
        self.overview.query.clear();
        self.overview.caret = 0;
        self.overview.selected = 0;
        self.overview.selected_windows.clear();
        self.overview.selected_desktop = None;
        self.overview.files.clear();
        self.overview.apps = apps::all_apps();
        self.overview.cache = None;
        // What logind allows can change, so the search asks each time.
        self.refresh_system_actions();
        self.restart_blink();
        self.overview_panel(true);
        // Windows get no keys while the overview is open.
        self.set_keyboard_focus(None);
        self.refresh_pointer_focus();
    }

    /// Zooms the open overview out to all desktops, with the current one
    /// highlighted.
    pub fn zoom_overview(&mut self) {
        if !self.overview.open {
            return;
        }
        info!("overview zoomed out to the desktops");
        self.overview.selected_desktop = Some(self.desktops.current());
        self.overview.selected_windows.clear();
        // No key or click may act on the windows it showed.
        self.overview.scene = None;
    }

    pub fn close_overview(&mut self) {
        if !self.overview.open {
            return;
        }
        info!("overview closed");
        self.overview.open = false;
        self.overview.query.clear();
        self.overview.caret = 0;
        self.overview.selected = 0;
        self.overview.selected_windows.clear();
        self.overview.selected_desktop = None;
        self.stop_blink();
        // Before the panel, which stays on screen while it has a menu.
        self.close_layer_menu();
        self.overview.files.clear();
        self.overview.search_seq += 1;
        self.overview.scene = None;
        self.overview.cache = None;
        self.overview_panel(false);
        self.overview.output = None;
        self.sync_focus();
        self.refresh_pointer_focus();
    }

    pub fn overview_type(&mut self, c: char) {
        if !self.overview.open || c.is_control() {
            return;
        }
        let overview = &mut self.overview;
        let at = char_to_byte(&overview.query, overview.caret);
        overview.query.insert(at, c);
        overview.caret += 1;
        self.query_changed();
    }

    pub fn overview_edit(&mut self, edit: Edit) {
        if !self.overview.open {
            return;
        }
        let overview = &mut self.overview;
        if apply_edit(&mut overview.query, &mut overview.caret, edit) {
            self.query_changed();
        } else {
            self.restart_blink();
        }
    }

    fn query_changed(&mut self) {
        self.overview.selected = 0;
        self.overview.selected_windows.clear();
        if self.overview.selected_desktop.take().is_some() {
            // The pointer or Return must not act on the desktops it showed.
            self.overview.scene = None;
        }
        self.restart_blink();
        self.search_files();
    }

    /// Shows the caret and starts its blinking over, so it is on right
    /// after typing.
    fn restart_blink(&mut self) {
        self.stop_blink();
        self.overview.caret_on = true;
        let timer = Timer::from_duration(BLINK);
        let inserted = self.loop_handle.insert_source(timer, |_, _, state| {
            state.overview.caret_on = !state.overview.caret_on;
            TimeoutAction::ToDuration(BLINK)
        });
        match inserted {
            Ok(token) => self.overview.blink_timer = Some(token),
            Err(err) => warn!(%err, "failed to schedule the caret blinking"),
        }
    }

    fn stop_blink(&mut self) {
        if let Some(token) = self.overview.blink_timer.take() {
            self.loop_handle.remove(token);
        }
    }

    /// Runs the configured file search command with the query as `$1` on a
    /// thread, so a slow search never holds up drawing. Single characters
    /// match too much to be worth a search.
    fn search_files(&mut self) {
        self.overview.search_seq += 1;
        let seq = self.overview.search_seq;
        let query = self.overview.query.trim().to_string();
        let command = self.config.overview.file_search.clone();
        if query.chars().count() < 2 || command.is_empty() {
            self.overview.files.clear();
            return;
        }
        let sender = self.overview.sender.clone();
        let child_env = self.child_env();
        let spawned = thread::Builder::new()
            .name("file search".into())
            .spawn(move || {
                let files = run_file_search(&command, &query, &child_env);
                // Fails only when the compositor is shutting down.
                let _ = sender.send(FileResults { seq, files });
            });
        if let Err(err) = spawned {
            warn!(%err, "failed to start the file search");
        }
    }

    fn file_results(&mut self, results: FileResults) {
        if results.seq != self.overview.search_seq || !self.overview.open {
            return;
        }
        self.overview.files = results.files;
    }

    /// Moves the highlight: Left and Right step through the items, Up and
    /// Down move a row in the window grid.
    pub fn overview_move(&mut self, direction: Direction) {
        let Some(scene) = &self.overview.scene else {
            return;
        };
        let count = scene.items.len();
        if count == 0 {
            return;
        }
        let selected = scene.selected.min(count - 1);
        let columns = scene.columns.max(1);
        let index = match direction {
            Direction::Left => (selected + count - 1) % count,
            Direction::Right => (selected + 1) % count,
            Direction::Up if columns == 1 => selected.saturating_sub(1),
            Direction::Down if columns == 1 => (selected + 1).min(count - 1),
            Direction::Up => selected.checked_sub(columns).unwrap_or(selected),
            Direction::Down => {
                let below = selected + columns;
                if below < count { below } else { selected }
            }
        };
        self.overview.select(index);
    }

    /// Focuses the highlighted window, or starts the highlighted result.
    pub fn overview_activate(&mut self) {
        let item = self
            .overview
            .scene
            .as_ref()
            .and_then(|scene| scene.items.get(scene.selected))
            .map(|placed| placed.item.clone());
        if let Some(item) = item {
            self.activate_item(item);
        }
    }

    /// Opens or closes the overview when the pointer reaches the hot
    /// corner. Called after the pointer has moved to `pos`, so closing the
    /// overview sees the pointer where it now is, on the panel for one. The
    /// corner does nothing while a button is held, so dragging a window or
    /// selecting text into it does not set it off, nor over a full screen
    /// window, such as a video, nor while the screen is locked.
    pub fn hot_corner_moved(&mut self, pos: Point<f64, Logical>) {
        let Some(output) = self.first_output() else {
            return;
        };
        let Some(screen) = self.space.output_geometry(&output) else {
            return;
        };
        // Updated first, whatever else holds the corner back, so it does
        // not fire later for a visit that started while it could not.
        if !self.overview.hot_corner.moved(pos, screen) {
            return;
        }
        // A press the overview or the switcher took never reaches the
        // seat, so it leaves no grab behind and is checked on its own.
        let button_held = self.seat.get_pointer().is_some_and(|p| p.is_grabbed())
            || !self.suppressed_buttons.is_empty();
        // Any full screen window, not just the focused one, since its dialog
        // can have the focus while it still covers the corner. The open
        // overview covers it in turn, so the corner can close that.
        let covers_corner = |w: &ManagedWindow| w.fullscreen && w.on_screen() && w.output == output;
        let fullscreen = !self.overview.open && self.windows.iter().any(covers_corner);
        // Whatever holds the corner back here, the visit was used up above, so
        // the corner does not fire the moment that ends.
        if !self.config.overview.hot_corner
            || button_held
            || fullscreen
            || self.is_locked()
            || self.end_session.is_modal()
            || self.screenshot_overlay_open()
            || self.share_picker_open()
        {
            return;
        }
        info!("hot corner");
        // Super held on the way in is a modifier, so letting it go must
        // not toggle the overview straight back.
        self.bindings.pointer_button();
        self.toggle_overview();
        self.overview_pointer_moved(pos);
    }

    /// Highlights the item under the pointer, unless the panel or one of its
    /// popups covers it there.
    pub fn overview_pointer_moved(&mut self, pos: Point<f64, Logical>) {
        if !self.overview.open || self.surface_under(pos).is_some() {
            return;
        }
        if let Some(index) = self.overview.item_at(pos) {
            self.overview.select(index);
        }
    }

    /// A left click in the overview takes the item under the pointer, or
    /// closes the highlighted tile's windows when it is on its close button;
    /// a middle click on a tile closes its windows. A left click on a
    /// neighbouring desktop's edge shows that desktop. A click on another
    /// output closes the overview. Returns whether the click was the overview's;
    /// clicks on the panel are not, nor is any click while a menu of the
    /// panel is open, since one outside the menu only closes it.
    pub fn overview_click(&mut self, pos: Point<f64, Logical>, button: u32) -> bool {
        if !self.overview.open || self.surface_under(pos).is_some() || self.layer_menu_open() {
            return false;
        }
        if self.space.output_under(pos).next() != self.overview.output.as_ref() {
            self.close_overview();
            return true;
        }
        if button == BTN_LEFT
            && let Some(windows) = self.overview.close_button_at(pos)
        {
            self.close_from_overview(&windows);
            return true;
        }
        if button == BTN_LEFT
            && let Some(desktop) = self
                .overview
                .scene
                .as_ref()
                .and_then(|scene| scene.edge_at(pos))
        {
            info!(
                desktop = desktop.number(),
                "desktop edge clicked in the overview"
            );
            self.switch_desktop(desktop);
            return true;
        }
        let item = self
            .overview
            .item_at(pos)
            .and_then(|index| self.overview.scene.as_ref()?.items.get(index))
            .map(|placed| placed.item.clone());
        match (button, item) {
            (BTN_LEFT, Some(item)) => self.activate_item(item),
            (BTN_MIDDLE, Some(Item::Window { entry, .. })) => {
                self.close_from_overview(&entry.windows);
            }
            _ => {}
        }
        true
    }

    /// Asks each of a tile's windows, one or a whole group, to close.
    fn close_from_overview(&mut self, windows: &[WindowId]) {
        // A group's windows go away one at a time. Forget the highlighted
        // tile's windows so the highlight stays where the tile was, under
        // the pointer, instead of following the last member to close to
        // another place in the grid.
        if windows
            .iter()
            .any(|id| self.overview.selected_windows.contains(id))
        {
            self.overview.selected_windows.clear();
        }
        for &id in windows {
            info!(window = id.0, "window closed from the overview");
            self.close_window(id);
        }
    }

    fn activate_item(&mut self, item: Item) {
        let child_env = self.child_env();
        // Switching desktop closes the overview itself, once no window of the
        // desktop left behind can get the keyboard.
        if item.desktop().is_none() {
            self.close_overview();
        }
        match item {
            Item::Desktop { desktop, .. } => {
                info!(desktop = desktop.number(), "desktop picked in the overview");
                self.switch_desktop(desktop);
            }
            Item::Window { entry, .. } => {
                // Focusing a group's most recently used member raises the
                // rest of the group with it.
                let Some(&id) = entry.windows.first() else {
                    return;
                };
                info!(window = id.0, "window picked in the overview");
                self.pick_entry(&entry.windows);
            }
            Item::App { index, name, .. } => {
                let Some(app) = self.overview.apps.get(index) else {
                    return;
                };
                info!(name, path = %app.path.display(), "starting from the overview");
                let command = match &app.desktop {
                    Some(desktop) => format!(
                        "XDG_CURRENT_DESKTOP={} gio launch {}",
                        quote(desktop),
                        quote(app.path.display())
                    ),
                    None => format!("gio launch {}", quote(app.path.display())),
                };
                commands::run(&command, &child_env, || {});
            }
            Item::File { index, .. } => {
                let Some(file) = self.overview.files.get(index) else {
                    return;
                };
                info!(path = %file.path.display(), "opening from the overview");
                let command = format!("xdg-open {}", quote(file.path.display()));
                commands::run(&command, &child_env, || {});
            }
            Item::System { action } => {
                info!(?action, "system action picked in the overview");
                self.start_system_action(action);
            }
        }
    }

    /// The area the outputs cover together, which a desktop spans.
    fn desktop_screen(&self) -> Option<Rectangle<i32, Logical>> {
        self.space
            .outputs()
            .filter_map(|output| self.space.output_geometry(output))
            .reduce(Rectangle::merge)
    }

    /// Lays the desktops to choose from out in `content`, and returns them
    /// with the number of columns.
    fn desktop_items(
        &mut self,
        content: Rectangle<i32, Logical>,
        screen: Size<i32, Logical>,
    ) -> (Vec<Placed>, usize) {
        let desktops = self.desktops.choices();
        let position = |desktop| desktops.iter().position(|&d| d == desktop);
        self.overview.selected = self
            .overview
            .selected_desktop
            .and_then(position)
            .or_else(|| position(self.desktops.current()))
            .unwrap_or(0);
        let (boxes, columns) = grid(desktops.len(), content, (screen.w, screen.h));
        let items = desktops
            .into_iter()
            .zip(boxes)
            .map(|(desktop, thumb)| Placed {
                tile: tile_around(thumb),
                item: Item::Desktop { desktop, thumb },
            })
            .collect();
        (items, columns)
    }

    /// Lays the overview out for `output`: the date, the search field and
    /// either the windows, most recently used first, between the edges of the
    /// neighbouring desktops, the desktops or the results.
    fn overview_scene(&mut self, output: &Output) -> Option<Scene> {
        let geometry = self.space.output_geometry(output)?;
        let area = layer_map_for_output(output).non_exclusive_zone();
        let screen = (geometry.size.w, geometry.size.h);
        let query = self.overview.query.clone();
        let system = self.offered_system_actions();
        let mut edges = Vec::new();
        let (items, columns, empty) = if self.overview.shows_desktops() {
            let (items, columns) =
                self.desktop_items(content_area(area), self.desktop_screen()?.size);
            (items, columns, None)
        } else if query.trim().is_empty() {
            // Unmapped windows are left out before the groups are found, so
            // a group whose most recent member is not shown yet still gets
            // its tile, at its most recent shown member.
            let ids: Vec<WindowId> = self
                .focus
                .order()
                .iter()
                .copied()
                .filter(|id| self.window(*id).is_some_and(|w| w.mapped))
                .collect();
            let mut tiles = Vec::new();
            for tile in tile_windows(&ids, &self.groups) {
                let mut windows = Vec::new();
                let mut apps = Vec::new();
                let mut titles = Vec::new();
                for id in tile {
                    let Some(surface) = self.window(id).and_then(|w| w.wl_surface()) else {
                        continue;
                    };
                    let (app_id, title) = app_id_and_title(surface);
                    windows.push(id);
                    apps.push(self.overview.app_info(&app_id));
                    titles.push(title);
                }
                if !windows.is_empty() {
                    let icon = self.own_icon(&windows);
                    tiles.push(Entry::new(windows, apps, titles).with_icon(icon));
                }
            }
            // Keep the highlight on its windows when the order changed.
            let shown: Vec<Vec<WindowId>> = tiles.iter().map(|e| e.windows.clone()).collect();
            if let Some(index) = tile_of(&shown, &self.overview.selected_windows) {
                self.overview.selected = index;
            }
            edges = desktop_edges(
                area,
                content_area(area),
                geometry.size,
                self.desktops.neighbours(),
            );
            let (boxes, columns) = grid(tiles.len(), window_area(area), screen);
            let items = tiles
                .into_iter()
                .zip(boxes)
                .map(|(entry, thumb)| Placed {
                    tile: tile_around(thumb),
                    item: Item::Window { entry, thumb },
                })
                .collect::<Vec<_>>();
            let empty = items.is_empty().then_some("No open windows");
            (items, columns, empty)
        } else {
            let content = content_area(area);
            let width = RESULTS_WIDTH.min(content.size.w);
            let left = area.loc.x + (area.size.w - width) / 2;
            let rows = (content.size.h / ROW_HEIGHT).max(0) as usize;
            let items: Vec<Placed> = self
                .overview
                .results(&system)
                .into_iter()
                .take(rows)
                .enumerate()
                .map(|(row, item)| Placed {
                    tile: Rectangle::new(
                        (left, content.loc.y + row as i32 * ROW_HEIGHT).into(),
                        (width, ROW_HEIGHT).into(),
                    ),
                    item,
                })
                .collect();
            let empty = items.is_empty().then_some("No matches");
            (items, 1, empty)
        };
        let search_width = SEARCH_WIDTH.min(area.size.w - 2 * MARGIN).max(0);
        let search = Rectangle::new(
            (
                area.loc.x + (area.size.w - search_width) / 2,
                area.loc.y + SEARCH_TOP,
            )
                .into(),
            (search_width, SEARCH_HEIGHT).into(),
        );
        // The text is drawn at the output's scale, so the caret's place is
        // measured there too.
        let scale = output.current_scale().fractional_scale() as f32;
        let before: String = query.chars().take(self.overview.caret).collect();
        let typed = match self.overview.font.get_or_insert_with(load_font) {
            Some(font) => text_width(font, &before, SEARCH_SIZE * scale) / scale,
            None => 0.0,
        };
        let caret_x = (search.loc.x + SEARCH_PADDING + typed.round() as i32)
            .min(search.loc.x + search.size.w - SEARCH_PADDING);
        Some(Scene {
            output: geometry.loc,
            area,
            query,
            search,
            caret_x,
            content: content_area(area),
            selected: self.overview.selected.min(items.len().saturating_sub(1)),
            items,
            edges,
            columns,
            empty,
        })
    }

    /// The overview for `output`, front to back, ready to draw over the
    /// windows. Empty while it is closed or on another output.
    pub fn overview_elements(&mut self, output: &Output) -> Vec<SwitcherElement> {
        if !self.overview.covers(output) {
            return Vec::new();
        }
        let Some(scene) = self.overview_scene(output) else {
            return Vec::new();
        };
        self.overview.selected = scene.selected;
        // Windows that all went away leave the highlight at their position,
        // on the tile that took their place.
        self.overview.selected_windows = match scene.items.get(scene.selected) {
            Some(Placed {
                item: Item::Window { entry, .. },
                ..
            }) => entry.windows.clone(),
            _ => Vec::new(),
        };
        self.overview.selected_desktop = scene
            .items
            .get(scene.selected)
            .and_then(|placed| placed.item.desktop());
        let scale = output.current_scale().fractional_scale();
        // Whole physical pixels, so the images are not blurred.
        let origin = scene
            .area
            .loc
            .to_f64()
            .to_physical(scale)
            .to_i32_round::<i32>();
        let desktop_screen = self.desktop_screen();
        // The neighbours' part on this output only: all outputs together
        // would show another monitor's windows at the side.
        let output_screen = self.space.output_geometry(output);
        let edges = scene
            .edges
            .iter()
            .map(|edge| edge.thumbnail(self.desktop_places(edge.desktop), output_screen));
        let thumbnails: Vec<Thumbnail> = scene
            .items
            .iter()
            .filter_map(|placed| match &placed.item {
                Item::Window { entry, thumb } => Some(Thumbnail {
                    places: self.thumbnail_places(&entry.windows),
                    screen: None,
                    thumb: *thumb,
                    clip: None,
                }),
                Item::Desktop { desktop, thumb } => Some(Thumbnail {
                    places: self.desktop_places(*desktop),
                    screen: desktop_screen,
                    thumb: *thumb,
                    clip: None,
                }),
                _ => None,
            })
            .chain(edges)
            .collect();
        let images = self.overview.images(&scene, scale);
        let renderer = self.backend.renderer();
        let image_element = |renderer: &mut GlesRenderer, buffer: &MemoryRenderBuffer| {
            MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                origin.to_f64(),
                buffer,
                None,
                Some(image_src(scene.area.size, scale)),
                Some(scene.area.size),
                Kind::Unspecified,
            )
            .map_err(|err| warn!(?err, "failed to draw the overview"))
            .ok()
        };
        let Some(above) = image_element(renderer, &images.above) else {
            return Vec::new();
        };
        let Some(below) = image_element(renderer, &images.below) else {
            return Vec::new();
        };

        let mut elements = Vec::new();
        if self.overview.caret_on {
            let caret = self.overview.caret_image(scale);
            let caret_top = scene.search.loc.y + (SEARCH_HEIGHT - CARET_HEIGHT) / 2;
            let location = Point::<i32, Logical>::from((scene.caret_x, caret_top))
                .to_f64()
                .to_physical(scale)
                .to_i32_round::<i32>();
            let element = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                location.to_f64(),
                caret,
                None,
                Some(image_src((CARET_WIDTH, CARET_HEIGHT).into(), scale)),
                Some((CARET_WIDTH, CARET_HEIGHT).into()),
                Kind::Unspecified,
            );
            match element {
                Ok(element) => elements.push(SwitcherElement::Image(element)),
                Err(err) => warn!(?err, "failed to draw the caret"),
            }
        }
        elements.push(SwitcherElement::Image(above));
        for thumbnail in &thumbnails {
            // The thumbnail boxes are relative to the output already.
            elements.extend(entry_thumbnails(
                renderer,
                &self.space,
                &self.windows,
                thumbnail,
                Point::default(),
                output,
            ));
        }
        elements.push(SwitcherElement::Image(below));
        self.overview.scene = Some(scene);
        elements
    }
}

/// The windows of each tile, from the shown windows in `order` (most
/// recently used first): a window alone, or a group with its members in
/// that order, at the place of its most recent member. Plain groups, not
/// the switcher's modal dialog roots: a modal dialog keeps a tile of its
/// own here.
fn tile_windows(order: &[WindowId], groups: &Groups) -> Vec<Vec<WindowId>> {
    entries(order, |id| groups.group_of(id))
        .into_iter()
        .map(|first| groups.entry_windows(first, order))
        .collect()
}

/// The tile, of `tiles` given by their windows, to keep highlighted: the
/// one showing the first of `remembered`, the highlighted tile's windows
/// from before, that is still shown. So the highlight follows a window
/// into a group or out of one, and stays on a group whose front window
/// closed. `None` when none of them is shown any more.
fn tile_of(tiles: &[Vec<WindowId>], remembered: &[WindowId]) -> Option<usize> {
    remembered
        .iter()
        .find_map(|id| tiles.iter().position(|tile| tile.contains(id)))
}

/// The tile of a window or desktop drawn in `thumb`: with room around it and
/// for the name under it.
fn tile_around(thumb: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    Rectangle::new(
        thumb.loc - Point::from((TILE_PADDING, TILE_PADDING)),
        (
            thumb.size.w + 2 * TILE_PADDING,
            thumb.size.h + NAME_HEIGHT + TILE_PADDING,
        )
            .into(),
    )
}

/// The name under a window's tile: its title, or a group's titles, or the
/// application's name when there is no title.
fn label(entry: &Entry) -> &str {
    if entry.title.is_empty() {
        &entry.name
    } else {
        &entry.title
    }
}

/// Where the windows or results go: under the search field, inside the
/// margins.
fn content_area(area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let top = SEARCH_TOP + SEARCH_HEIGHT + CONTENT_GAP;
    Rectangle::new(
        (area.loc.x + MARGIN, area.loc.y + top).into(),
        (
            (area.size.w - 2 * MARGIN).max(0),
            (area.size.h - top - MARGIN).max(0),
        )
            .into(),
    )
}

/// Where the windows go: the content area, clear of the neighbouring
/// desktops' edges. The same with and without neighbours, so the windows sit
/// alike on every desktop.
fn window_area(area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let content = content_area(area);
    let inset = EDGE_WIDTH + EDGE_GAP - MARGIN;
    Rectangle::new(
        content.loc + Point::from((inset, 0)),
        ((content.size.w - 2 * inset).max(0), content.size.h).into(),
    )
}

/// Places the `previous` and `next` desktops, pictured as a `screen` as tall
/// as `content`, so that [`EDGE_WIDTH`] of each reaches into `area`.
fn desktop_edges(
    area: Rectangle<i32, Logical>,
    content: Rectangle<i32, Logical>,
    screen: Size<i32, Logical>,
    (previous, next): (Option<Desktop>, Option<Desktop>),
) -> Vec<Edge> {
    let height = content.size.h;
    if height <= 0 || screen.w <= 0 || screen.h <= 0 {
        return Vec::new();
    }
    let width = (height as f64 * screen.w as f64 / screen.h as f64).round() as i32;
    let left = area.loc.x + EDGE_WIDTH - width;
    let right = area.loc.x + area.size.w - EDGE_WIDTH;
    [(previous, left), (next, right)]
        .into_iter()
        .filter_map(|(desktop, x)| {
            let picture = Rectangle::new((x, content.loc.y).into(), (width, height).into());
            Some(Edge {
                desktop: desktop?,
                picture,
                strip: picture.intersection(area)?,
            })
        })
        .collect()
}

/// Lays `count` screen-shaped thumbnail boxes out in `area`, with as many
/// columns as make them biggest and, at the same size, as few rows as
/// possible, each row centred. Returns the boxes and the number of columns.
fn grid(
    count: usize,
    area: Rectangle<i32, Logical>,
    screen: (i32, i32),
) -> (Vec<Rectangle<i32, Logical>>, usize) {
    if count == 0 || screen.0 <= 0 || screen.1 <= 0 {
        return (Vec::new(), 1);
    }
    let aspect = screen.0 as f64 / screen.1 as f64;
    let mut best = (0, 1);
    for columns in 1..=count {
        let rows = count.div_ceil(columns);
        let cell_width = (area.size.w - (columns as i32 - 1) * GRID_GAP) / columns as i32;
        let cell_height = (area.size.h - (rows as i32 - 1) * GRID_GAP) / rows as i32 - NAME_HEIGHT;
        if cell_width <= 0 || cell_height <= 0 {
            continue;
        }
        let width = cell_width
            .min((cell_height as f64 * aspect) as i32)
            .min(MAX_THUMB_WIDTH);
        // At the same width, more columns means fewer rows.
        if width >= best.0 {
            best = (width, columns);
        }
    }
    let (width, columns) = best;
    let width = width.max(1);
    let height = ((width as f64 / aspect) as i32).max(1);
    let rows = count.div_ceil(columns);
    let total_height = rows as i32 * (height + NAME_HEIGHT) + (rows as i32 - 1) * GRID_GAP;
    let top = area.loc.y + ((area.size.h - total_height) / 2).max(0);
    let boxes = (0..count)
        .map(|index| {
            let (row, column) = (index / columns, index % columns);
            let in_row = columns.min(count - row * columns) as i32;
            let row_width = in_row * width + (in_row - 1) * GRID_GAP;
            let left = area.loc.x + (area.size.w - row_width) / 2;
            Rectangle::new(
                (
                    left + column as i32 * (width + GRID_GAP),
                    top + row as i32 * (height + NAME_HEIGHT + GRID_GAP),
                )
                    .into(),
                (width, height).into(),
            )
        })
        .collect();
    (boxes, columns)
}

/// Draws the backdrop, search field, highlight, names and row icons,
/// and separately the icons that go over the window thumbnails. `icons` has
/// one entry per item.
fn draw(
    font: Option<&Font>,
    scene: &Scene,
    icons: &[Option<&Pixmap>],
    scale: f64,
) -> (Image, Image) {
    let width = (scene.area.size.w as f64 * scale).round() as i32;
    let height = (scene.area.size.h as f64 * scale).round() as i32;
    let mut below = Canvas::new(width, height);
    let mut above = Canvas::new(width, height);
    // Scale from logical to image pixels, exact for this image's size.
    let s = width as f32 / scene.area.size.w.max(1) as f32;
    let origin = scene.area.loc;
    let rect = |r: Rectangle<i32, Logical>| {
        (
            (r.loc.x - origin.x) as f32 * s,
            (r.loc.y - origin.y) as f32 * s,
            r.size.w as f32 * s,
            r.size.h as f32 * s,
        )
    };
    let style = |size: f32, color| TextStyle {
        size: size * s,
        color,
    };

    below.fill(BACKDROP);

    let search = rect(scene.search);
    below.rounded_rect(search, search.3 / 2.0, FIELD);
    if let Some(font) = font {
        let left = search.0 + SEARCH_PADDING as f32 * s;
        let max_width = search.2 - 2.0 * SEARCH_PADDING as f32 * s;
        let middle = search.1 + search.3 / 2.0;
        if scene.query.is_empty() {
            below.left_text(
                font,
                PLACEHOLDER_TEXT,
                style(SEARCH_SIZE, HINT_COLOR),
                left,
                max_width,
                middle,
            );
        } else {
            below.left_text(
                font,
                &scene.query,
                style(SEARCH_SIZE, TEXT_COLOR),
                left,
                max_width,
                middle,
            );
        }
    }

    if let (Some(font), Some(message)) = (font, scene.empty) {
        let content = rect(scene.content);
        below.centred_text(
            font,
            message,
            style(ROW_SIZE, NAME_COLOR),
            content.0 + content.2 / 2.0,
            content.2,
            content.1 + content.3 / 2.0,
        );
    }

    let draw_name = |below: &mut Canvas, thumb: (f32, f32, f32, f32), name: &str| {
        if let Some(font) = font {
            let middle = thumb.1 + thumb.3 + (ICON_OVERHANG + NAME_HEIGHT) as f32 * s / 2.0;
            below.centred_text(
                font,
                name,
                style(NAME_SIZE, NAME_COLOR),
                thumb.0 + thumb.2 / 2.0,
                thumb.2,
                middle,
            );
        }
    };

    // Drawing visits every pixel of a shape, also those off the image, so the
    // pictures are cut a little outside it, where their round corners do not
    // show.
    let overhang = 2 * THUMB_RADIUS;
    let around = Rectangle::new(
        scene.area.loc - Point::from((overhang, overhang)),
        scene.area.size + Size::from((2 * overhang, 2 * overhang)),
    );
    for picture in scene
        .edges
        .iter()
        .filter_map(|edge| edge.picture.intersection(around))
    {
        below.rounded_rect(rect(picture), THUMB_RADIUS as f32 * s, THUMB_BACKGROUND);
    }

    for (index, placed) in scene.items.iter().enumerate() {
        let tile = rect(placed.tile);
        if index == scene.selected {
            below.rounded_rect(tile, 12.0 * s, HIGHLIGHT);
        }
        let icon = icons.get(index).copied().flatten();
        match &placed.item {
            Item::Window {
                thumb: thumb_box,
                entry,
            } => {
                let thumb = rect(*thumb_box);
                below.rounded_rect(thumb, THUMB_RADIUS as f32 * s, THUMB_BACKGROUND);
                // A group has no single application, so no icon.
                if let Some(app) = &entry.app {
                    let icon_size = ICON_SIZE as f32 * s;
                    let icon_box = (
                        thumb.0 + thumb.2 + ICON_OVERHANG as f32 * s - icon_size,
                        thumb.1 + thumb.3 + ICON_OVERHANG as f32 * s - icon_size,
                        icon_size,
                        icon_size,
                    );
                    draw_icon(&mut above, font, icon, icon_box, &app.name);
                }
                if index == scene.selected {
                    let button = rect(close_button(*thumb_box));
                    draw_close_button(&mut above, button);
                }
                draw_name(&mut below, thumb, label(entry));
            }
            Item::Desktop { desktop, thumb } => {
                let thumb = rect(*thumb);
                below.rounded_rect(thumb, THUMB_RADIUS as f32 * s, THUMB_BACKGROUND);
                let name = format!("Desktop {}", desktop.number());
                draw_name(&mut below, thumb, &name);
            }
            Item::App { name, detail, .. } => {
                let icon_box = row_icon_box(tile, s);
                draw_icon(&mut below, font, icon, icon_box, name);
                draw_row_text(&mut below, font, tile, name, detail, s);
            }
            Item::System { action } => {
                let icon_box = row_icon_box(tile, s);
                draw_icon(&mut below, font, icon, icon_box, action.name());
                draw_row_text(&mut below, font, tile, action.name(), action.detail(), s);
            }
            Item::File {
                name, folder, kind, ..
            } => {
                let icon_box = row_icon_box(tile, s);
                below.rounded_rect(icon_box, 6.0 * s, BACKGROUND);
                if let Some(font) = font {
                    below.centred_text(
                        font,
                        kind,
                        style(KIND_SIZE, TEXT_COLOR),
                        icon_box.0 + icon_box.2 / 2.0,
                        icon_box.2 - 4.0 * s,
                        icon_box.1 + icon_box.3 / 2.0,
                    );
                }
                draw_row_text(&mut below, font, tile, name, folder, s);
            }
        }
    }

    (below.into_image(), above.into_image())
}

/// Where the close button goes on a window thumbnail: over its upper right
/// corner.
fn close_button(thumb: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (
            thumb.loc.x + thumb.size.w + CLOSE_OVERHANG - CLOSE_SIZE,
            thumb.loc.y - CLOSE_OVERHANG,
        )
            .into(),
        (CLOSE_SIZE, CLOSE_SIZE).into(),
    )
}

/// A dark circle with a white cross, like GNOME's.
fn draw_close_button(canvas: &mut Canvas, (x, y, size, _): (f32, f32, f32, f32)) {
    canvas.rounded_rect((x, y, size, size), size / 2.0, CLOSE_BACKGROUND);
    let (cx, cy) = (x + size / 2.0, y + size / 2.0);
    // Half the length of each stroke along each axis, and half its width
    // split over both axes, since the strokes run diagonally.
    let reach = size * 0.2;
    let half_width = size * 0.05 / std::f32::consts::SQRT_2;
    for (dx, dy) in [(1.0, 1.0), (1.0, -1.0)] {
        let (ex, ey) = (reach * dx, reach * dy);
        // Perpendicular to the stroke.
        let (nx, ny) = (half_width * dy, -half_width * dx);
        canvas.convex_polygon(
            &[
                (cx - ex + nx, cy - ey + ny),
                (cx + ex + nx, cy + ey + ny),
                (cx + ex - nx, cy + ey - ny),
                (cx - ex - nx, cy - ey - ny),
            ],
            TEXT_COLOR,
        );
    }
}

fn row_icon_box((x, y, _, h): (f32, f32, f32, f32), s: f32) -> (f32, f32, f32, f32) {
    let size = ROW_ICON as f32 * s;
    (x + ROW_PADDING as f32 * s, y + (h - size) / 2.0, size, size)
}

/// Draws `icon` in `icon_box`, or a placeholder with the first letter of
/// `name` when there is none.
pub(crate) fn draw_icon(
    canvas: &mut Canvas,
    font: Option<&Font>,
    icon: Option<&Pixmap>,
    icon_box: (f32, f32, f32, f32),
    name: &str,
) {
    match icon {
        Some(pixmap) => canvas.pixmap(pixmap, icon_box.0.round() as i32, icon_box.1.round() as i32),
        None => {
            canvas.rounded_rect(icon_box, icon_box.2 / 6.0, PLACEHOLDER);
            if let Some(font) = font {
                let letter: String = name.chars().take(1).collect();
                let style = TextStyle {
                    size: icon_box.2 * 0.5,
                    color: TEXT_COLOR,
                };
                canvas.centred_text(
                    font,
                    &letter,
                    style,
                    icon_box.0 + icon_box.2 / 2.0,
                    icon_box.2,
                    icon_box.1 + icon_box.3 / 2.0,
                );
            }
        }
    }
}

/// The name and, dimmer under it, the detail of a result row.
fn draw_row_text(
    canvas: &mut Canvas,
    font: Option<&Font>,
    tile: (f32, f32, f32, f32),
    name: &str,
    detail: &str,
    s: f32,
) {
    let Some(font) = font else {
        return;
    };
    let left = tile.0 + (ROW_PADDING + ROW_ICON + 14) as f32 * s;
    let max_width = tile.0 + tile.2 - ROW_PADDING as f32 * s - left;
    let name_style = TextStyle {
        size: ROW_SIZE * s,
        color: TEXT_COLOR,
    };
    let detail_style = TextStyle {
        size: DETAIL_SIZE * s,
        color: NAME_COLOR,
    };
    if detail.is_empty() {
        canvas.left_text(
            font,
            name,
            name_style,
            left,
            max_width,
            tile.1 + tile.3 / 2.0,
        );
    } else {
        canvas.left_text(font, name, name_style, left, max_width, tile.1 + 20.0 * s);
        canvas.left_text(
            font,
            detail,
            detail_style,
            left,
            max_width,
            tile.1 + 38.0 * s,
        );
    }
}

/// Runs the file search command with `query` as `$1` and reads one path
/// per line from what it prints.
fn run_file_search(command: &str, query: &str, child_env: &ChildEnv) -> Vec<FileHit> {
    let mut sh = Command::new("sh");
    sh.arg("-c")
        .arg(command)
        .arg("rustwm-overview")
        .arg(query)
        .stdin(Stdio::null());
    child_env.apply(&mut sh);
    let output = match sh.output() {
        Ok(output) => output,
        Err(err) => {
            warn!(command, %err, "failed to run the file search");
            return Vec::new();
        }
    };
    if !output.status.success() && output.stdout.is_empty() {
        debug!(command, status = %output.status, "file search found nothing");
    }
    let home = std::env::var("HOME").unwrap_or_default();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| file_hit(Path::new(line), &home))
        .collect()
}

fn file_hit(path: &Path, home: &str) -> FileHit {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let folder = path
        .parent()
        .map(|parent| parent.display().to_string())
        .unwrap_or_default();
    let folder = match folder.strip_prefix(home).filter(|_| !home.is_empty()) {
        Some(rest) => format!("~{rest}"),
        None => folder,
    };
    let kind = if path.is_dir() {
        "DIR".to_string()
    } else {
        path.extension()
            .map(|ext| ext.to_string_lossy().to_uppercase())
            .filter(|ext| ext.chars().count() <= 4)
            .unwrap_or_else(|| "FILE".to_string())
    };
    FileHit {
        path: path.to_path_buf(),
        name,
        folder,
        kind,
    }
}

/// The byte index of character `index` in `text`, or the end.
fn char_to_byte(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len())
}

/// Applies `edit` to `text` at `caret`, a character index, which it moves.
/// Returns whether the text changed.
fn apply_edit(text: &mut String, caret: &mut usize, edit: Edit) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    *caret = (*caret).min(len);
    let (start, end) = match edit {
        Edit::Left => {
            *caret = caret.saturating_sub(1);
            return false;
        }
        Edit::Right => {
            *caret = (*caret + 1).min(len);
            return false;
        }
        Edit::Home => {
            *caret = 0;
            return false;
        }
        Edit::End => {
            *caret = len;
            return false;
        }
        Edit::WordLeft => {
            *caret = word_start(&chars, *caret);
            return false;
        }
        Edit::WordRight => {
            *caret = word_end(&chars, *caret);
            return false;
        }
        Edit::Backspace => (caret.saturating_sub(1), *caret),
        Edit::Delete => (*caret, (*caret + 1).min(len)),
        Edit::DeleteWordBack => (word_start(&chars, *caret), *caret),
        Edit::DeleteWordForward => (*caret, word_end(&chars, *caret)),
        Edit::Clear => (0, len),
    };
    if start == end {
        return false;
    }
    *text = chars[..start].iter().chain(&chars[end..]).collect();
    *caret = start;
    true
}

/// The start of the word before `index`: back over spaces, then over the
/// word.
fn word_start(chars: &[char], index: usize) -> usize {
    let mut i = index;
    while i > 0 && chars[i - 1].is_whitespace() {
        i -= 1;
    }
    while i > 0 && !chars[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

/// The end of the word after `index`: forward over spaces, then over the
/// word.
fn word_end(chars: &[char], index: usize) -> usize {
    let mut i = index;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    while i < chars.len() && !chars[i].is_whitespace() {
        i += 1;
    }
    i
}

/// `text` quoted for `sh -c`.
fn quote(text: impl std::fmt::Display) -> String {
    format!("'{}'", text.to_string().replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_corner_fires_once_per_visit() {
        let screen = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let mut corner = HotCorner::default();
        assert!(!corner.moved((10.0, 0.0).into(), screen));
        assert!(!corner.moved((0.0, 10.0).into(), screen));
        assert!(corner.moved((0.0, 0.0).into(), screen));
        assert!(!corner.moved((0.5, 0.0).into(), screen));
        // A jitter a few pixels off and back does not fire it again...
        assert!(!corner.moved((3.0, 2.0).into(), screen));
        assert!(!corner.moved((0.0, 0.0).into(), screen));
        // ...but going away and coming back does.
        assert!(!corner.moved((40.0, 5.0).into(), screen));
        assert!(corner.moved((0.0, 0.0).into(), screen));
    }

    fn area(w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((0, 0).into(), (w, h).into())
    }

    #[test]
    fn close_button_sits_on_the_corner_inside_the_tile() {
        let thumb = Rectangle::new((100, 100).into(), (320, 200).into());
        let button = close_button(thumb);
        // Over the thumbnail's upper right corner...
        assert!(button.contains((420, 100)));
        // ...but inside the tile, so hovering it keeps the window highlighted.
        let tile = Rectangle::new(
            thumb.loc - Point::from((TILE_PADDING, TILE_PADDING)),
            (
                thumb.size.w + 2 * TILE_PADDING,
                thumb.size.h + 2 * TILE_PADDING,
            )
                .into(),
        );
        assert!(tile.contains_rect(button));
    }

    #[test]
    fn close_button_draws_a_cross_in_a_circle() {
        let mut canvas = Canvas::new(28, 28);
        draw_close_button(&mut canvas, (0.0, 0.0, 28.0, 28.0));
        let image = canvas.into_image();
        let pixel = |x: i32, y: i32| {
            let i = ((y * image.width + x) * 4) as usize;
            [image.pixels[i], image.pixels[i + 3]]
        };
        // White where the strokes cross, dark between them, and nothing
        // outside the circle.
        assert!(pixel(14, 14)[0] > 200);
        assert!(pixel(14, 8)[0] < 100 && pixel(14, 8)[1] > 200);
        assert_eq!(pixel(0, 0)[1], 0);
    }

    #[test]
    fn grid_uses_the_space_and_centres_rows() {
        let (boxes, columns) = grid(5, area(1600, 900), (1600, 1000));
        assert_eq!(columns, 3);
        assert_eq!(boxes.len(), 5);
        // Screen shaped.
        let first = boxes[0];
        assert!((first.size.w as f64 / first.size.h as f64 - 1.6).abs() < 0.02);
        // The second row has two boxes, centred under the three above.
        let row_left = boxes[3].loc.x;
        let row_right = boxes[4].loc.x + boxes[4].size.w;
        assert_eq!(row_left, 1600 - row_right);
        assert!(boxes[3].loc.y > boxes[0].loc.y + boxes[0].size.h);
        // Nothing leaves the area.
        for b in &boxes {
            assert!(b.loc.x >= 0 && b.loc.x + b.size.w <= 1600);
            assert!(b.loc.y >= 0 && b.loc.y + b.size.h <= 900);
        }
    }

    #[test]
    fn single_window_is_capped_and_centred() {
        let (boxes, columns) = grid(1, area(2000, 1200), (2000, 1250));
        assert_eq!(columns, 1);
        assert_eq!(boxes[0].size.w, MAX_THUMB_WIDTH);
        assert_eq!(boxes[0].loc.x, (2000 - MAX_THUMB_WIDTH) / 2);
        // Three windows that fit at full size side by side make one row.
        let (boxes, columns) = grid(3, area(1952, 1000), (2048, 1280));
        assert_eq!(columns, 3);
        assert!(boxes.iter().all(|b| b.loc.y == boxes[0].loc.y));
        assert_eq!(grid(0, area(2000, 1200), (2000, 1250)).0, Vec::new());
    }

    #[test]
    fn many_windows_still_fit() {
        let (boxes, columns) = grid(24, area(1200, 700), (1920, 1080));
        assert_eq!(boxes.len(), 24);
        assert!(columns >= 4);
        let last = boxes[23];
        assert!(last.loc.y + last.size.h + NAME_HEIGHT <= 700);
    }

    #[test]
    fn file_hits_show_folder_and_kind() {
        let dir = std::env::temp_dir().join(format!("rustwm-overview-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hit = file_hit(Path::new("/home/me/Documents/report.pdf"), "/home/me");
        assert_eq!(hit.name, "report.pdf");
        assert_eq!(hit.folder, "~/Documents");
        assert_eq!(hit.kind, "PDF");
        let hit = file_hit(&dir, "");
        assert_eq!(hit.kind, "DIR");
        assert_eq!(hit.folder, dir.parent().unwrap().display().to_string());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(file_hit(Path::new("/tmp/README"), "/home/me").kind, "FILE");
        assert_eq!(file_hit(Path::new("/tmp/a.tar.gzipped"), "/x").kind, "FILE");
    }

    #[test]
    fn edits_work_on_characters_and_words() {
        let mut text = String::from("héllo wörld  x");
        let mut caret = text.chars().count();
        assert!(!apply_edit(&mut text, &mut caret, Edit::Left));
        assert_eq!(caret, 13);
        assert!(apply_edit(&mut text, &mut caret, Edit::Backspace));
        assert_eq!((text.as_str(), caret), ("héllo wörld x", 12));
        // The space before the caret goes with the word.
        assert!(apply_edit(&mut text, &mut caret, Edit::DeleteWordBack));
        assert_eq!((text.as_str(), caret), ("héllo x", 6));
        assert!(!apply_edit(&mut text, &mut caret, Edit::WordLeft));
        assert_eq!(caret, 0);
        assert!(!apply_edit(&mut text, &mut caret, Edit::Backspace));
        assert!(!apply_edit(&mut text, &mut caret, Edit::WordRight));
        assert_eq!(caret, 5);
        assert!(apply_edit(&mut text, &mut caret, Edit::DeleteWordForward));
        assert_eq!((text.as_str(), caret), ("héllo", 5));
        assert!(!apply_edit(&mut text, &mut caret, Edit::Delete));
        assert!(!apply_edit(&mut text, &mut caret, Edit::Left));
        assert_eq!(caret, 4);
        assert!(apply_edit(&mut text, &mut caret, Edit::Delete));
        assert_eq!((text.as_str(), caret), ("héll", 4));
        assert!(!apply_edit(&mut text, &mut caret, Edit::Home));
        assert!(!apply_edit(&mut text, &mut caret, Edit::Right));
        assert_eq!(caret, 1);
        assert!(!apply_edit(&mut text, &mut caret, Edit::End));
        assert_eq!(caret, 4);
        assert!(apply_edit(&mut text, &mut caret, Edit::Clear));
        assert_eq!((text.as_str(), caret), ("", 0));
        assert!(!apply_edit(&mut text, &mut caret, Edit::Clear));
        assert_eq!(char_to_byte("héllo", 2), 3);
        assert_eq!(char_to_byte("héllo", 9), 6);
    }

    #[test]
    fn system_actions_rank_with_the_applications() {
        use SystemAction::*;
        // Equal scores: the system action first, then apps in their order.
        assert_eq!(
            ranked(vec![(0, PowerOff)], vec![(0, 3), (0, 1)], 6),
            [Ranked::System(PowerOff), Ranked::App(1), Ranked::App(3)]
        );
        // A better app score still comes first.
        assert_eq!(
            ranked(vec![(3, LogOut)], vec![(0, 2)], 6),
            [Ranked::App(2), Ranked::System(LogOut)]
        );
        // The cap is for both together.
        assert_eq!(
            ranked(vec![(1, PowerOff), (3, LogOut)], vec![(0, 0), (2, 1)], 2),
            [Ranked::App(0), Ranked::System(PowerOff)]
        );
    }

    #[test]
    fn a_short_query_and_return_never_suspends() {
        use SystemAction::*;
        // The first result for `query` with one app installed.
        let first = |query: &str, app: &str| {
            let system: Vec<(u8, SystemAction)> = [Suspend, LogOut, Restart, PowerOff]
                .into_iter()
                .filter_map(|action| action.score(query).map(|score| (score, action)))
                .collect();
            let apps: Vec<(u8, usize)> = apps::score(app, "", query)
                .map(|score| (score, 0))
                .into_iter()
                .collect();
            ranked(system, apps, MAX_APP_RESULTS)
                .first()
                .copied()
                .expect("something matches")
        };
        // The first result for `query` with no app matching, if any.
        let first_alone = |query: &str| {
            let system: Vec<(u8, SystemAction)> = [Suspend, LogOut, Restart, PowerOff]
                .into_iter()
                .filter_map(|action| action.score(query).map(|score| (score, action)))
                .collect();
            ranked(system, Vec::new(), MAX_APP_RESULTS).first().copied()
        };
        assert_eq!(first("s", "Settings"), Ranked::App(0));
        assert_eq!(first("su", "Sublime Text"), Ranked::App(0));
        // On a tie, the app still comes before Suspend.
        assert_eq!(first("sus", "Suspicious App"), Ranked::App(0));
        assert_eq!(
            ranked(vec![(0, Suspend)], vec![(0, 4)], 6),
            [Ranked::App(4), Ranked::System(Suspend)]
        );
        // Typed out, Suspend is found.
        assert_eq!(first("sus", "Settings"), Ranked::System(Suspend));
        assert_eq!(first("sleep", "Settings"), Ranked::System(Suspend));
        assert_eq!(first("susp", "Settings"), Ranked::System(Suspend));
        // Parts of Suspend's words find nothing that suspends.
        for query in ["end", "eep", "usp", "pend"] {
            assert_ne!(first_alone(query), Some(Ranked::System(Suspend)), "{query}");
        }
    }

    #[test]
    fn system_action_row_is_drawn_like_an_app() {
        let scene = Scene {
            output: (0, 0).into(),
            area: area(800, 600),
            query: "pow".into(),
            search: Rectangle::new((80, SEARCH_TOP).into(), (640, SEARCH_HEIGHT).into()),
            caret_x: 120,
            content: content_area(area(800, 600)),
            items: vec![Placed {
                tile: Rectangle::new((40, 160).into(), (720, ROW_HEIGHT).into()),
                item: Item::System {
                    action: SystemAction::PowerOff,
                },
            }],
            edges: Vec::new(),
            columns: 1,
            selected: 0,
            empty: None,
        };
        let mut icon = Pixmap::new(ROW_ICON as u32, ROW_ICON as u32).unwrap();
        icon.fill(resvg::tiny_skia::Color::WHITE);
        let (below, _) = draw(None, &scene, &[Some(&icon)], 1.0);
        let i =
            (((160 + ROW_HEIGHT / 2) * below.width + 40 + ROW_PADDING + ROW_ICON / 2) * 4) as usize;
        // The icon is drawn where an app's icon goes.
        assert_eq!(&below.pixels[i..i + 4], [255, 255, 255, 255]);
    }

    #[test]
    fn quoting_survives_apostrophes() {
        assert_eq!(quote("/a b/c'd"), "'/a b/c'\\''d'");
    }

    #[test]
    fn app_placeholder_and_search_field_are_drawn() {
        let scene = Scene {
            output: (0, 0).into(),
            area: area(800, 600),
            query: "fi".into(),
            search: Rectangle::new((80, SEARCH_TOP).into(), (640, SEARCH_HEIGHT).into()),
            caret_x: 120,
            content: content_area(area(800, 600)),
            items: vec![Placed {
                tile: Rectangle::new((40, 160).into(), (720, ROW_HEIGHT).into()),
                item: Item::App {
                    index: 0,
                    name: "Files".into(),
                    detail: String::new(),
                    icon: None,
                },
            }],
            edges: Vec::new(),
            columns: 1,
            selected: 0,
            empty: None,
        };
        let (below, above) = draw(None, &scene, &[None], 1.0);
        let pixel = |image: &Image, x: i32, y: i32| {
            let i = ((y * image.width + x) * 4) as usize;
            <[u8; 4]>::try_from(&image.pixels[i..i + 4]).unwrap()
        };
        // The backdrop is nearly opaque everywhere, nothing is above.
        assert!(pixel(&below, 5, 5)[3] > 240);
        assert_eq!(pixel(&above, 5, 5)[3], 0);
        // The search field and the highlighted row are lighter than the backdrop.
        assert!(pixel(&below, 400, SEARCH_TOP + SEARCH_HEIGHT / 2)[0] > pixel(&below, 5, 5)[0]);
        assert!(pixel(&below, 400, 160 + ROW_HEIGHT / 2)[0] > pixel(&below, 5, 5)[0]);
        // The placeholder icon is grey and opaque.
        let icon = pixel(
            &below,
            40 + ROW_PADDING + ROW_ICON / 2,
            160 + ROW_HEIGHT / 2,
        );
        assert_eq!(icon[3], 255);
        assert!(icon[0] > icon[2]);
    }

    fn window_entry(ids: &[u64], app: Option<&str>, title: &str) -> Entry {
        Entry {
            windows: ids.iter().map(|&id| WindowId(id)).collect(),
            app: app.map(|name| AppInfo {
                name: name.into(),
                icon: None,
            }),
            icon: None,
            name: app.unwrap_or("Ghostty, Firefox").into(),
            title: title.into(),
        }
    }

    fn window_scene(entries: Vec<Entry>) -> Scene {
        let items = entries
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let thumb =
                    Rectangle::new((100 + 400 * index as i32, 200).into(), (320, 200).into());
                Placed {
                    tile: Rectangle::new(
                        thumb.loc - Point::from((TILE_PADDING, TILE_PADDING)),
                        (320 + 2 * TILE_PADDING, 200 + NAME_HEIGHT + TILE_PADDING).into(),
                    ),
                    item: Item::Window { entry, thumb },
                }
            })
            .collect();
        Scene {
            output: (0, 0).into(),
            area: area(1000, 600),
            query: String::new(),
            search: Rectangle::new((180, SEARCH_TOP).into(), (640, SEARCH_HEIGHT).into()),
            caret_x: 200,
            content: content_area(area(1000, 600)),
            items,
            edges: Vec::new(),
            columns: 2,
            selected: 0,
            empty: None,
        }
    }

    #[test]
    fn a_group_tile_has_no_icon_but_a_close_button() {
        let scene = window_scene(vec![
            window_entry(&[1, 2], None, "htop · News"),
            window_entry(&[3], Some("Files"), "Home"),
        ]);
        let (_, above) = draw(None, &scene, &[None, None], 1.0);
        let alpha = |x: i32, y: i32| above.pixels[((y * above.width + x) * 4 + 3) as usize];
        // The icon's place, over each thumbnail's lower right corner.
        let icon_centre = |left: i32| {
            (
                left + 320 + ICON_OVERHANG - ICON_SIZE / 2,
                200 + 200 + ICON_OVERHANG - ICON_SIZE / 2,
            )
        };
        let (x, y) = icon_centre(100);
        assert_eq!(alpha(x, y), 0);
        // The single window gets its placeholder icon.
        let (x, y) = icon_centre(500);
        assert_eq!(alpha(x, y), 255);
        // The highlighted group still has its close button.
        let button = close_button(Rectangle::new((100, 200).into(), (320, 200).into()));
        let centre = button.loc + button.size.downscale(2).to_point();
        assert!(alpha(centre.x, centre.y) > 200);
    }

    fn desktop(number: u8) -> Desktop {
        Desktop::from_number(number).unwrap()
    }

    /// A 1920x1080 screen under a 32 pixel panel.
    fn below_panel() -> Rectangle<i32, Logical> {
        Rectangle::new((0, 32).into(), (1920, 1048).into())
    }

    fn edges_below_panel(previous: Option<Desktop>, next: Option<Desktop>) -> Vec<Edge> {
        let area = below_panel();
        let screen = (1920, 1080).into();
        desktop_edges(area, content_area(area), screen, (previous, next))
    }

    #[test]
    fn edges_peek_in_from_both_sides() {
        let content = content_area(below_panel());
        let edges = edges_below_panel(Some(desktop(1)), Some(desktop(3)));
        let [left, right] = edges.as_slice() else {
            panic!("expected two edges, got {edges:?}");
        };
        assert_eq!((left.desktop, right.desktop), (desktop(1), desktop(3)));

        let width = (content.size.h as f64 * 16.0 / 9.0).round() as i32;
        for edge in [left, right] {
            assert_eq!(edge.picture.size, (width, content.size.h).into());
            assert_eq!(edge.strip.size, (EDGE_WIDTH, content.size.h).into());
            assert_eq!(edge.strip.loc.y, content.loc.y);
        }
        assert_eq!(left.strip.loc.x, 0);
        assert_eq!(left.picture.loc.x + width, EDGE_WIDTH);
        assert_eq!(right.strip.loc.x + right.strip.size.w, 1920);
        assert_eq!(right.picture.loc.x, 1920 - EDGE_WIDTH);
    }

    #[test]
    fn an_edge_stays_clear_of_a_panel_at_its_side() {
        let screen: Size<i32, Logical> = (1920, 1080).into();
        let neighbours = (Some(desktop(1)), Some(desktop(3)));
        for (panel_left, panel_right) in [(60, 0), (0, 60), (0, 0)] {
            let area = Rectangle::new(
                (panel_left, 0).into(),
                (screen.w - panel_left - panel_right, screen.h).into(),
            );
            let edges = desktop_edges(area, content_area(area), screen, neighbours);
            for scale in [1.0, 1.25, 1.5] {
                let crops: Vec<_> = edges
                    .iter()
                    .map(|edge| {
                        let thumbnail = edge.thumbnail(Vec::new(), None);
                        let crop = thumbnail
                            .crop(edge.picture.to_f64(), Point::default(), scale)
                            .unwrap();
                        (crop.loc.x, crop.loc.x + crop.size.w)
                    })
                    .collect();
                let pixels = |x: i32| (x as f64 * scale).round() as i32;
                let (left, right) = (panel_left, screen.w - panel_right);
                assert_eq!(
                    crops,
                    [
                        (pixels(left), pixels(left + EDGE_WIDTH)),
                        (pixels(right - EDGE_WIDTH), pixels(right)),
                    ]
                );
            }
        }
    }

    #[test]
    fn a_side_without_a_neighbour_has_no_edge() {
        let edges = edges_below_panel(None, Some(desktop(2)));
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].desktop, desktop(2));
        assert_eq!(edges[0].strip.loc.x, 1920 - EDGE_WIDTH);
        assert_eq!(edges_below_panel(None, None), Vec::new());
    }

    #[test]
    fn a_screen_without_room_has_no_edges() {
        let neighbours = (Some(desktop(1)), Some(desktop(3)));
        let low = area(1920, 100);
        assert_eq!(
            desktop_edges(low, content_area(low), (1920, 100).into(), neighbours),
            Vec::new()
        );
        let area = below_panel();
        assert_eq!(
            desktop_edges(area, content_area(area), (0, 0).into(), neighbours),
            Vec::new()
        );
    }

    #[test]
    fn the_window_grid_keeps_clear_of_the_edges() {
        let area = below_panel();
        for count in [1, 4, 8, 20] {
            let (boxes, _) = grid(count, window_area(area), (1920, 1080));
            let tiles: Vec<_> = boxes.into_iter().map(tile_around).collect();
            let left = tiles.iter().map(|t| t.loc.x).min().unwrap();
            let right = 1920 - tiles.iter().map(|t| t.loc.x + t.size.w).max().unwrap();
            assert!(
                left >= EDGE_WIDTH + EDGE_GAP - TILE_PADDING,
                "{count}: {left}"
            );
            assert!((left - right).abs() <= 1, "{count}: {left} and {right}");
        }
    }

    #[test]
    fn an_edge_is_found_under_the_pointer() {
        let mut scene = window_scene(Vec::new());
        scene.output = (1920, 0).into();
        scene.area = below_panel();
        scene.edges = edges_below_panel(Some(desktop(1)), Some(desktop(3)));
        let edge_at = |x: f64, y: f64| scene.edge_at((1920.0 + x, y).into());
        assert_eq!(edge_at(5.0, 500.0), Some(desktop(1)));
        assert_eq!(edge_at(1915.0, 500.0), Some(desktop(3)));
        assert_eq!(edge_at(960.0, 500.0), None);
        assert_eq!(edge_at(5.0, 100.0), None);
    }

    #[test]
    fn an_edge_is_drawn_as_a_dark_strip() {
        let area = area(1000, 600);
        let mut scene = window_scene(Vec::new());
        let plain = scene.clone();
        scene.edges = desktop_edges(
            area,
            content_area(area),
            (1000, 600).into(),
            (None, Some(desktop(2))),
        );
        let strip = scene.edges[0].strip;
        let middle = strip.loc.y + strip.size.h / 2;
        for scale in [1.0, 1.5] {
            let pixel = |image: &Image, x: i32, y: i32| {
                let at = |v: i32| ((v as f64 + 0.5) * scale) as i32;
                let i = ((at(y) * image.width + at(x)) * 4) as usize;
                <[u8; 4]>::try_from(&image.pixels[i..i + 4]).unwrap()
            };
            let (below, above) = draw(None, &scene, &[], scale);
            let (without, _) = draw(None, &plain, &[], scale);
            let backdrop = pixel(&below, strip.loc.x - EDGE_GAP / 2, middle);
            let inside = strip.loc.x + strip.size.w / 2;
            assert!(pixel(&below, inside, middle)[0] < backdrop[0]);
            assert_eq!(pixel(&without, inside, middle), backdrop);
            assert_eq!(pixel(&above, inside, middle)[3], 0);
            // Only the inner corners are round.
            assert_eq!(pixel(&below, strip.loc.x, strip.loc.y), backdrop);
            assert!(pixel(&below, 999, strip.loc.y + 1)[0] < backdrop[0]);
        }
    }

    #[test]
    fn a_tile_is_labelled_with_its_title_or_name() {
        assert_eq!(label(&window_entry(&[3], Some("Files"), "Home")), "Home");
        assert_eq!(label(&window_entry(&[3], Some("Files"), "")), "Files");
        assert_eq!(
            label(&window_entry(&[1, 2], None, "htop · News")),
            "htop · News"
        );
        assert_eq!(label(&window_entry(&[1, 2], None, "")), "Ghostty, Firefox");
    }

    fn ids(ids: &[u64]) -> Vec<WindowId> {
        ids.iter().map(|&id| WindowId(id)).collect()
    }

    #[test]
    fn a_group_is_one_tile_at_its_most_recent_member() {
        let mut groups = Groups::default();
        groups.group(&ids(&[1, 3])).unwrap();
        assert_eq!(
            tile_windows(&ids(&[3, 2, 1]), &groups),
            [ids(&[3, 1]), ids(&[2])]
        );
    }

    #[test]
    fn the_highlight_stays_on_what_is_left_of_a_group() {
        // A and B (1 and 3) are a group, X (2) is not: tiles G{A, B}, X.
        let mut groups = Groups::default();
        groups.group(&ids(&[1, 3])).unwrap();
        let tiles = tile_windows(&ids(&[1, 2, 3]), &groups);
        assert_eq!(tiles, [ids(&[1, 3]), ids(&[2])]);
        let remembered = tiles[0].clone();
        // Super+q closes A, the group's front window, which dissolves the
        // group: tiles X, B. The highlight goes to B, not to X in A's place.
        groups.remove(WindowId(1));
        let tiles = tile_windows(&ids(&[2, 3]), &groups);
        assert_eq!(tiles, [ids(&[2]), ids(&[3])]);
        assert_eq!(tile_of(&tiles, &remembered), Some(1));
        // With all of them gone there is nothing to follow.
        assert_eq!(tile_of(&tiles, &ids(&[1, 4])), None);
    }

    #[test]
    fn the_highlight_follows_a_window_into_and_out_of_a_group() {
        let mut groups = Groups::default();
        let order = ids(&[1, 2, 3]);
        // Window 3 highlighted, then grouped with 2 (Super+g).
        let remembered = ids(&[3]);
        groups.group(&ids(&[2, 3])).unwrap();
        let tiles = tile_windows(&order, &groups);
        assert_eq!(tiles, [ids(&[1]), ids(&[2, 3])]);
        assert_eq!(tile_of(&tiles, &remembered), Some(1));
        // The group highlighted, its front window 2 taken out (Super+Shift+g):
        // the highlight stays on 2.
        let remembered = tiles[1].clone();
        groups.group(&ids(&[3, 4])).unwrap();
        groups.remove(WindowId(2));
        let order = ids(&[1, 4, 2, 3]);
        let tiles = tile_windows(&order, &groups);
        assert_eq!(tiles, [ids(&[1]), ids(&[4, 3]), ids(&[2])]);
        assert_eq!(tile_of(&tiles, &remembered), Some(2));
    }
}
