//! xdg-toplevel-icon: the icon a window sets for itself, shown in place of
//! its application's.
//!
//! Smithay 0.7 has a helper for this protocol, but it disconnects a client
//! that destroys an icon's buffer after the icon, which the protocol allows
//! and any app that changes its icon does sooner or later. So the two
//! interfaces are implemented here.

use std::{
    collections::HashMap,
    ptr,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use resvg::tiny_skia::Pixmap;
use smithay::{
    reexports::{
        wayland_protocols::xdg::{
            shell::server::xdg_toplevel::XdgToplevel,
            toplevel_icon::v1::server::{
                xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
                xdg_toplevel_icon_v1::{self, XdgToplevelIconV1},
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::ClientId,
            delegate_dispatch, delegate_global_dispatch,
            protocol::{wl_buffer::WlBuffer, wl_shm, wl_surface::WlSurface},
        },
    },
    wayland::shm::{self, BufferData},
};
use tracing::debug;

use crate::{
    icon::{MAX_IMAGES, MAX_SIDE, WindowIcon, image_from_shm},
    state::State,
};

/// The icon sizes asked of windows: the end-session dialog's, and the
/// switcher's and overview's, at scales 1 and 2.
const ICON_SIZES: [i32; 3] = [24, 48, 96];

/// How many bytes of icon images one client may have copied per
/// `BUDGET_PERIOD`: 8 icons of the most and biggest images a second, far
/// more than any app changes its icon, while a flood of `set_icon` requests
/// cannot keep the event loop copying.
const BUDGET_BYTES: usize = 8 * MAX_IMAGES * (MAX_SIDE as usize).pow(2) * 4;
const BUDGET_PERIOD: Duration = Duration::from_secs(1);

/// Handles the protocol's requests for a compositor state `D`.
pub struct ToplevelIconManager;

/// Each client's icon budget, shared by every manager object, since a
/// client can bind many.
#[derive(Debug, Default, Clone)]
pub struct IconBudgets(Arc<Mutex<Budgets<ClientId>>>);

/// The bytes of icon images each client had copied in its current period,
/// and when that began.
#[derive(Debug)]
struct Budgets<K>(HashMap<K, (Instant, usize)>);

impl<K> Default for Budgets<K> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<K: std::hash::Hash + Eq> Budgets<K> {
    /// Takes `bytes` from `client`'s budget at `now`; `false`, taking
    /// nothing, when they do not fit what is left of it.
    fn take(&mut self, client: K, bytes: usize, now: Instant) -> bool {
        self.0
            .retain(|_, (start, _)| now.duration_since(*start) < BUDGET_PERIOD);
        let (_, spent) = self.0.entry(client).or_insert((now, 0));
        if *spent + bytes > BUDGET_BYTES {
            return false;
        }
        *spent += bytes;
        true
    }
}

pub trait ToplevelIconHandler {
    /// The client set `icon` on `toplevel`, or unset it with `None`, from
    /// its surface's next commit on.
    fn toplevel_icon_set(&mut self, toplevel: &XdgToplevel, icon: Option<WindowIcon>);
}

/// An icon the client is putting together, the data of its protocol object.
#[derive(Debug, Default)]
pub struct IconRequest {
    name: Option<String>,
    buffers: Vec<IconBuffer>,
    /// Set on a window, after which the client may not change it.
    immutable: bool,
}

#[derive(Debug)]
struct IconBuffer {
    buffer: WlBuffer,
    side: i32,
    scale: i32,
}

impl ToplevelIconManager {
    pub fn create_global<D>(dh: &DisplayHandle)
    where
        D: GlobalDispatch<XdgToplevelIconManagerV1, IconBudgets>
            + Dispatch<XdgToplevelIconManagerV1, IconBudgets>
            + 'static,
    {
        dh.create_global::<D, XdgToplevelIconManagerV1, _>(1, IconBudgets::default());
    }
}

impl<D> GlobalDispatch<XdgToplevelIconManagerV1, IconBudgets, D> for ToplevelIconManager
where
    D: GlobalDispatch<XdgToplevelIconManagerV1, IconBudgets>
        + Dispatch<XdgToplevelIconManagerV1, IconBudgets>
        + 'static,
{
    fn bind(
        _state: &mut D,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelIconManagerV1>,
        budgets: &IconBudgets,
        data_init: &mut DataInit<'_, D>,
    ) {
        let manager = data_init.init(resource, budgets.clone());
        for size in ICON_SIZES {
            manager.icon_size(size);
        }
        manager.done();
    }
}

impl<D> Dispatch<XdgToplevelIconManagerV1, IconBudgets, D> for ToplevelIconManager
where
    D: Dispatch<XdgToplevelIconManagerV1, IconBudgets>
        + Dispatch<XdgToplevelIconV1, Mutex<IconRequest>>
        + ToplevelIconHandler
        + 'static,
{
    fn request(
        state: &mut D,
        client: &Client,
        _manager: &XdgToplevelIconManagerV1,
        request: xdg_toplevel_icon_manager_v1::Request,
        budgets: &IconBudgets,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            xdg_toplevel_icon_manager_v1::Request::CreateIcon { id } => {
                data_init.init(id, Mutex::default());
            }
            xdg_toplevel_icon_manager_v1::Request::SetIcon { toplevel, icon } => {
                let request = icon
                    .as_ref()
                    .and_then(|icon| icon.data::<Mutex<IconRequest>>());
                let icon = match request {
                    Some(request) => {
                        let mut request = request.lock().unwrap_or_else(PoisonError::into_inner);
                        request.immutable = true;
                        let mut budgets = budgets.0.lock().unwrap_or_else(PoisonError::into_inner);
                        if !budgets.take(client.id(), request.bytes(), Instant::now()) {
                            debug!("window icon ignored: its client sets icons too fast");
                            return;
                        }
                        request.window_icon()
                    }
                    None => None,
                };
                state.toplevel_icon_set(&toplevel, icon);
            }
            _ => {}
        }
    }
}

impl<D> Dispatch<XdgToplevelIconV1, Mutex<IconRequest>, D> for ToplevelIconManager
where
    D: Dispatch<XdgToplevelIconV1, Mutex<IconRequest>>,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        icon: &XdgToplevelIconV1,
        request: xdg_toplevel_icon_v1::Request,
        data: &Mutex<IconRequest>,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        if let xdg_toplevel_icon_v1::Request::Destroy = request {
            return;
        }
        let mut data = data.lock().unwrap_or_else(PoisonError::into_inner);
        if data.immutable {
            icon.post_error(
                xdg_toplevel_icon_v1::Error::Immutable,
                "the icon is already set on a window",
            );
            return;
        }
        match request {
            xdg_toplevel_icon_v1::Request::SetName { icon_name } => data.name = Some(icon_name),
            xdg_toplevel_icon_v1::Request::AddBuffer { buffer, scale } => {
                match square_side(&buffer) {
                    Some(side) => data.add_buffer(IconBuffer {
                        buffer,
                        side,
                        scale,
                    }),
                    None => icon.post_error(
                        xdg_toplevel_icon_v1::Error::InvalidBuffer,
                        "an icon buffer must be square and in shared memory",
                    ),
                }
            }
            _ => {}
        }
    }
}

impl IconRequest {
    /// Adds an image, replacing one of the same size and scale. Images
    /// bigger than `MAX_SIDE` and those past `MAX_IMAGES` are ignored, which
    /// the protocol allows.
    fn add_buffer(&mut self, new: IconBuffer) {
        if u32::try_from(new.side).is_ok_and(|side| side > MAX_SIDE) {
            debug!(side = new.side, "too big a window icon image ignored");
            return;
        }
        self.buffers
            .retain(|old| (old.side, old.scale) != (new.side, new.scale));
        if self.buffers.len() >= MAX_IMAGES {
            debug!("window icon image past the most kept ignored");
            return;
        }
        self.buffers.push(new);
    }

    /// The most bytes setting the icon copies.
    fn bytes(&self) -> usize {
        self.buffers
            .iter()
            .map(|image| usize::try_from(image.side).unwrap_or(0).pow(2) * 4)
            .sum()
    }

    /// Copies the icon. The pixels are copied when the icon is set rather
    /// than at the commit that applies it, since the client may destroy the
    /// icon and then its buffers in between.
    fn window_icon(&self) -> Option<WindowIcon> {
        let images = self
            .buffers
            .iter()
            .filter_map(|image| copy_image(&image.buffer))
            .collect();
        WindowIcon::new(self.name.clone(), images)
    }
}

/// The width and height of a square shared memory buffer.
fn square_side(buffer: &WlBuffer) -> Option<i32> {
    let (width, height) =
        shm::with_buffer_contents(buffer, |_, _, data| (data.width, data.height)).ok()?;
    (width == height).then_some(width)
}

impl ToplevelIconHandler for State {
    fn toplevel_icon_set(&mut self, toplevel: &XdgToplevel, icon: Option<WindowIcon>) {
        let window = self.windows.iter_mut().find(|w| {
            w.window
                .toplevel()
                .is_some_and(|t| t.xdg_toplevel() == toplevel)
        });
        if let Some(window) = window {
            window.pending_icon = Some(icon);
        }
    }
}
delegate_global_dispatch!(State: [XdgToplevelIconManagerV1: IconBudgets] => ToplevelIconManager);
delegate_dispatch!(State: [XdgToplevelIconManagerV1: IconBudgets] => ToplevelIconManager);
delegate_dispatch!(State: [XdgToplevelIconV1: Mutex<IconRequest>] => ToplevelIconManager);

impl State {
    /// Applies the icon set since the last commit of a window's `surface`.
    pub fn commit_window_icon(&mut self, surface: &WlSurface) {
        let window = self
            .windows
            .iter_mut()
            .find(|w| w.wl_surface() == Some(surface));
        if let Some(window) = window
            && let Some(icon) = window.pending_icon.take()
        {
            window.icon = icon;
        }
    }
}

/// Copies one of an icon's images out of the client's buffer; `None` for
/// one rustwm does not take.
fn copy_image(buffer: &WlBuffer) -> Option<Pixmap> {
    let copied = shm::with_buffer_contents(buffer, |pool, pool_len, data| {
        let opaque = match data.format {
            wl_shm::Format::Argb8888 => false,
            wl_shm::Format::Xrgb8888 => true,
            format => {
                debug!(?format, "window icon in an unsupported format ignored");
                return None;
            }
        };
        let (width, height) = (
            u32::try_from(data.width).ok()?,
            u32::try_from(data.height).ok()?,
        );
        if width > MAX_SIDE || height > MAX_SIDE {
            debug!(width, height, "too big a window icon ignored");
            return None;
        }
        image_from_shm(copy_rows(pool, pool_len, &data)?, width, height, opaque)
    });
    match copied {
        Ok(image) => image,
        Err(err) => {
            debug!(?err, "unreadable window icon ignored");
            None
        }
    }
}

/// The buffer's pixels, 4 bytes each, without the padding after each row.
/// `None` when the buffer does not fit its pool.
fn copy_rows(pool: *const u8, pool_len: usize, data: &BufferData) -> Option<Vec<u8>> {
    let offset = usize::try_from(data.offset).ok()?;
    let stride = usize::try_from(data.stride).ok()?;
    let rows = usize::try_from(data.height).ok()?;
    let row = usize::try_from(data.width).ok()? * 4;
    if stride < row || offset + stride * rows > pool_len {
        return None;
    }
    let mut pixels = vec![0; row * rows];
    for (y, line) in pixels.chunks_exact_mut(row.max(1)).enumerate() {
        // Safety: every row lies inside the pool, checked above, and the
        // pool stays mapped while `with_buffer_contents` runs its closure.
        // The client can write to the pool at any time, so it is copied
        // through the pointer rather than borrowed as a slice.
        unsafe {
            ptr::copy_nonoverlapping(pool.add(offset + y * stride), line.as_mut_ptr(), row);
        }
    }
    Some(pixels)
}

#[cfg(test)]
mod tests {
    //! A client and a server in one process, over a socket pair, to check
    //! what of an icon arrives.

    use std::{
        io::Write, os::fd::AsFd, os::unix::net::UnixStream, sync::Arc, thread, time::Duration,
    };

    use smithay::{
        delegate_compositor, delegate_shm, delegate_xdg_shell,
        input::{SeatHandler, SeatState},
        reexports::wayland_server::{Display, protocol::wl_seat::WlSeat},
        utils::Serial,
        wayland::{
            buffer::BufferHandler,
            compositor::{CompositorClientState, CompositorHandler, CompositorState},
            shell::xdg::{
                PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            },
            shm::{ShmHandler, ShmState},
        },
    };
    use wayland_client::{
        Connection, QueueHandle, delegate_noop,
        globals::{GlobalListContents, registry_queue_init},
        protocol as client,
    };
    use wayland_protocols::xdg::{
        shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
        toplevel_icon::v1::client::{xdg_toplevel_icon_manager_v1, xdg_toplevel_icon_v1},
    };

    use super::*;
    use crate::{icon::IconCache, state::ClientState};

    struct Server {
        compositor: CompositorState,
        shm: ShmState,
        xdg_shell: XdgShellState,
        seat: SeatState<Server>,
        /// Every icon set, in order.
        icons: Vec<Option<WindowIcon>>,
    }

    impl CompositorHandler for Server {
        fn compositor_state(&mut self) -> &mut CompositorState {
            &mut self.compositor
        }
        fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
            &client.get_data::<ClientState>().unwrap().compositor_state
        }
        fn commit(&mut self, _surface: &WlSurface) {}
    }
    impl BufferHandler for Server {
        fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
    }
    impl ShmHandler for Server {
        fn shm_state(&self) -> &ShmState {
            &self.shm
        }
    }
    // xdg-shell needs a seat type for popup grabs; the test has no seat.
    impl SeatHandler for Server {
        type KeyboardFocus = WlSurface;
        type PointerFocus = WlSurface;
        type TouchFocus = WlSurface;
        fn seat_state(&mut self) -> &mut SeatState<Self> {
            &mut self.seat
        }
    }
    impl XdgShellHandler for Server {
        fn xdg_shell_state(&mut self) -> &mut XdgShellState {
            &mut self.xdg_shell
        }
        fn new_toplevel(&mut self, _surface: ToplevelSurface) {}
        fn new_popup(&mut self, _surface: PopupSurface, _positioner: PositionerState) {}
        fn grab(&mut self, _surface: PopupSurface, _seat: WlSeat, _serial: Serial) {}
        fn reposition_request(&mut self, _: PopupSurface, _: PositionerState, _: u32) {}
    }
    impl ToplevelIconHandler for Server {
        fn toplevel_icon_set(&mut self, _toplevel: &XdgToplevel, icon: Option<WindowIcon>) {
            self.icons.push(icon);
        }
    }
    delegate_compositor!(Server);
    delegate_shm!(Server);
    delegate_xdg_shell!(Server);
    delegate_global_dispatch!(Server: [XdgToplevelIconManagerV1: IconBudgets] => ToplevelIconManager);
    delegate_dispatch!(Server: [XdgToplevelIconManagerV1: IconBudgets] => ToplevelIconManager);
    delegate_dispatch!(Server: [XdgToplevelIconV1: Mutex<IconRequest>] => ToplevelIconManager);

    struct TestClient;

    impl wayland_client::Dispatch<client::wl_registry::WlRegistry, GlobalListContents> for TestClient {
        fn event(
            _: &mut Self,
            _: &client::wl_registry::WlRegistry,
            _: client::wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    delegate_noop!(TestClient: client::wl_compositor::WlCompositor);
    delegate_noop!(TestClient: client::wl_shm_pool::WlShmPool);
    delegate_noop!(TestClient: xdg_toplevel_icon_v1::XdgToplevelIconV1);
    delegate_noop!(TestClient: ignore client::wl_shm::WlShm);
    delegate_noop!(TestClient: ignore client::wl_surface::WlSurface);
    delegate_noop!(TestClient: ignore client::wl_buffer::WlBuffer);
    delegate_noop!(TestClient: ignore xdg_wm_base::XdgWmBase);
    delegate_noop!(TestClient: ignore xdg_surface::XdgSurface);
    delegate_noop!(TestClient: ignore xdg_toplevel::XdgToplevel);
    delegate_noop!(TestClient: ignore xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1);

    /// Sets a 2x2 pixel icon, then a named one, then none, destroying each
    /// icon and its buffer right after setting it.
    fn set_icons(stream: UnixStream) {
        let connection = Connection::from_socket(stream).unwrap();
        let (globals, mut queue) = registry_queue_init::<TestClient>(&connection).unwrap();
        let qh = queue.handle();
        let compositor: client::wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let shm: client::wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let wm_base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ()).unwrap();
        let icons: xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        let toplevel = wm_base
            .get_xdg_surface(&surface, &qh, ())
            .get_toplevel(&qh, ());

        // 4 bytes in, with 4 bytes of padding after each row.
        let green = [0, 255, 0, 255];
        let padding = [9, 9, 9, 9];
        let row = [green, green, padding].concat();
        let bytes = [padding.to_vec(), row.clone(), row].concat();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bytes).unwrap();
        let pool = shm.create_pool(file.as_fd(), bytes.len() as i32, &qh, ());
        let buffer = pool.create_buffer(4, 2, 2, 12, client::wl_shm::Format::Argb8888, &qh, ());
        let pixels = icons.create_icon(&qh, ());
        pixels.add_buffer(&buffer, 1);
        icons.set_icon(&toplevel, Some(&pixels));
        pixels.destroy();
        buffer.destroy();
        pool.destroy();

        let named = icons.create_icon(&qh, ());
        named.set_name("foot".into());
        icons.set_icon(&toplevel, Some(&named));
        named.destroy();

        icons.set_icon(&toplevel, None);
        queue.roundtrip(&mut TestClient).unwrap();
    }

    /// Sets an icon with a too big image and more images than are kept,
    /// then floods the biggest icons, then unsets the icon.
    fn flood_icons(stream: UnixStream) {
        let connection = Connection::from_socket(stream).unwrap();
        let (globals, mut queue) = registry_queue_init::<TestClient>(&connection).unwrap();
        let qh = queue.handle();
        let compositor: client::wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let shm: client::wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let wm_base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ()).unwrap();
        let icons: xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        let toplevel = wm_base
            .get_xdg_surface(&surface, &qh, ())
            .get_toplevel(&qh, ());

        let big = MAX_SIDE as i32 + 1;
        let len = big * big * 4;
        let file = tempfile::tempfile().unwrap();
        file.set_len(len as u64).unwrap();
        let pool = shm.create_pool(file.as_fd(), len, &qh, ());
        let format = client::wl_shm::Format::Argb8888;
        let too_big = pool.create_buffer(0, big, big, big * 4, format, &qh, ());
        let side = MAX_SIDE as i32;
        let biggest = pool.create_buffer(0, side, side, side * 4, format, &qh, ());

        let first = icons.create_icon(&qh, ());
        first.add_buffer(&too_big, 1);
        for scale in 1..=MAX_IMAGES as i32 + 2 {
            first.add_buffer(&biggest, scale);
        }
        icons.set_icon(&toplevel, Some(&first));
        for _ in 0..30 {
            let icon = icons.create_icon(&qh, ());
            for scale in 1..=MAX_IMAGES as i32 {
                icon.add_buffer(&biggest, scale);
            }
            icons.set_icon(&toplevel, Some(&icon));
            icon.destroy();
            queue.flush().unwrap();
        }
        icons.set_icon(&toplevel, None);
        queue.roundtrip(&mut TestClient).unwrap();
    }

    fn run(set: fn(UnixStream)) -> Vec<Option<WindowIcon>> {
        let mut display = Display::<Server>::new().unwrap();
        let mut dh = display.handle();
        let mut server = Server {
            compositor: CompositorState::new::<Server>(&dh),
            shm: ShmState::new::<Server>(&dh, vec![]),
            xdg_shell: XdgShellState::new::<Server>(&dh),
            seat: SeatState::new(),
            icons: Vec::new(),
        };
        ToplevelIconManager::create_global::<Server>(&dh);
        let (server_end, client_end) = UnixStream::pair().unwrap();
        dh.insert_client(server_end, Arc::new(ClientState::default()))
            .unwrap();
        let client = thread::spawn(move || set(client_end));
        while !client.is_finished() {
            display.dispatch_clients(&mut server).unwrap();
            display.flush_clients().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        client.join().unwrap();
        server.icons
    }

    #[test]
    fn big_and_extra_images_are_ignored_and_floods_dropped() {
        let icons = run(flood_icons);
        let Some(Some(first)) = icons.first() else {
            panic!("no first icon: {icons:?}");
        };
        let expected = serde_json::json!({"name": null, "sizes": vec![MAX_SIDE; MAX_IMAGES]});
        assert_eq!(serde_json::to_value(first.state()).unwrap(), expected);
        // 8 of the biggest icons fit a period's budget; a slow test run
        // may span a second period.
        let set = icons.iter().filter(|icon| icon.is_some()).count();
        assert!((8..=16).contains(&set), "{set} icons set");
        assert!(icons.last().unwrap().is_none());
    }

    #[test]
    fn budget_refills_after_its_period() {
        let mut budgets = Budgets::default();
        let start = Instant::now();
        assert!(budgets.take(1, BUDGET_BYTES, start));
        assert!(!budgets.take(1, 1, start + BUDGET_PERIOD / 2));
        assert!(budgets.take(2, 1, start), "another client has its own");
        assert!(budgets.take(1, 1, start + BUDGET_PERIOD));
        assert!(!budgets.take(1, BUDGET_BYTES, start + BUDGET_PERIOD));
    }

    #[test]
    fn icons_arrive_as_pixels_by_name_and_unset() {
        let icons = run(set_icons);
        let [Some(pixels), Some(named), None] = icons.as_slice() else {
            panic!("unexpected icons: {icons:?}");
        };
        let drawn = IconCache::default()
            .window_icon(Some(pixels), None, 2)
            .unwrap();
        for pixel in drawn.pixels() {
            assert_eq!((pixel.red(), pixel.green(), pixel.blue()), (0, 255, 0));
        }
        let named = serde_json::to_string(&named.state()).unwrap();
        assert_eq!(named, r#"{"name":"foot","sizes":[]}"#);
    }
}
