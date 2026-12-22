//! xdg-toplevel-icon: the icon a window sets for itself, shown in place of
//! its application's.
//!
//! Smithay 0.7 has a helper for this protocol, but it disconnects a client
//! that destroys an icon's buffer after the icon, which the protocol allows
//! and any app that changes its icon does sooner or later. So the two
//! interfaces are implemented here.

use std::{
    ptr,
    sync::{Mutex, PoisonError},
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

/// Handles the protocol's requests for a compositor state `D`.
pub struct ToplevelIconManager;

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
        D: GlobalDispatch<XdgToplevelIconManagerV1, ()>
            + Dispatch<XdgToplevelIconManagerV1, ()>
            + 'static,
    {
        dh.create_global::<D, XdgToplevelIconManagerV1, ()>(1, ());
    }
}

impl<D> GlobalDispatch<XdgToplevelIconManagerV1, (), D> for ToplevelIconManager
where
    D: GlobalDispatch<XdgToplevelIconManagerV1, ()>
        + Dispatch<XdgToplevelIconManagerV1, ()>
        + 'static,
{
    fn bind(
        _state: &mut D,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelIconManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, D>,
    ) {
        let manager = data_init.init(resource, ());
        for size in ICON_SIZES {
            manager.icon_size(size);
        }
        manager.done();
    }
}

impl<D> Dispatch<XdgToplevelIconManagerV1, (), D> for ToplevelIconManager
where
    D: Dispatch<XdgToplevelIconManagerV1, ()>
        + Dispatch<XdgToplevelIconV1, Mutex<IconRequest>>
        + ToplevelIconHandler
        + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        _manager: &XdgToplevelIconManagerV1,
        request: xdg_toplevel_icon_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            xdg_toplevel_icon_manager_v1::Request::CreateIcon { id } => {
                data_init.init(id, Mutex::default());
            }
            xdg_toplevel_icon_manager_v1::Request::SetIcon { toplevel, icon } => {
                let icon = icon
                    .as_ref()
                    .and_then(|icon| icon.data::<Mutex<IconRequest>>())
                    .and_then(|request| {
                        let mut request = request.lock().unwrap_or_else(PoisonError::into_inner);
                        request.immutable = true;
                        request.window_icon()
                    });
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
    /// Adds an image, replacing one of the same size and scale.
    fn add_buffer(&mut self, new: IconBuffer) {
        self.buffers
            .retain(|old| (old.side, old.scale) != (new.side, new.scale));
        self.buffers.push(new);
    }

    /// Copies the icon. The pixels are copied when the icon is set rather
    /// than at the commit that applies it, since the client may destroy the
    /// icon and then its buffers in between.
    fn window_icon(&self) -> Option<WindowIcon> {
        let images = self
            .buffers
            .iter()
            .take(MAX_IMAGES)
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
delegate_global_dispatch!(State: [XdgToplevelIconManagerV1: ()] => ToplevelIconManager);
delegate_dispatch!(State: [XdgToplevelIconManagerV1: ()] => ToplevelIconManager);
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
    delegate_global_dispatch!(Server: [XdgToplevelIconManagerV1: ()] => ToplevelIconManager);
    delegate_dispatch!(Server: [XdgToplevelIconManagerV1: ()] => ToplevelIconManager);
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

    #[test]
    fn icons_arrive_as_pixels_by_name_and_unset() {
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
        let client = thread::spawn(move || set_icons(client_end));
        while !client.is_finished() {
            display.dispatch_clients(&mut server).unwrap();
            display.flush_clients().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        client.join().unwrap();

        let [Some(pixels), Some(named), None] = server.icons.as_slice() else {
            panic!("unexpected icons: {:?}", server.icons);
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
