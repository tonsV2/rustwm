//! A test client for xdg-toplevel-icon: a grey window that sets a magenta
//! icon as pixels, then an icon from the icon theme by name, then none.
//!
//! `window_icon [--keep-open] [THEME_ICON] [SECONDS]`: the name of the theme
//! icon (`foot` by default) and how long each icon stays (5 by default).
//! With `--keep-open` the window ignores requests to close, as an
//! application asking whether to save does.

use std::{
    env,
    error::Error,
    fs::File,
    io::Write,
    os::fd::AsFd,
    thread,
    time::{Duration, Instant},
};

use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_registry::WlRegistry, wl_shm,
        wl_shm_pool::WlShmPool, wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::{
    shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    },
    toplevel_icon::v1::client::{
        xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
        xdg_toplevel_icon_v1::XdgToplevelIconV1,
    },
};

const WINDOW_SIZE: (i32, i32) = (640, 400);
const GREY: [u8; 4] = [0x60, 0x60, 0x60, 0xff];
/// In memory order B, G, R, A.
const MAGENTA: [u8; 4] = [0xff, 0x00, 0xff, 0xff];

struct Client {
    size: (i32, i32),
    configured: bool,
    keep_open: bool,
    closed: bool,
}

fn main() -> Result<(), Box<dyn Error>> {
    let (flags, args): (Vec<String>, Vec<String>) =
        env::args().skip(1).partition(|arg| arg.starts_with("--"));
    let theme_icon = args.first().map_or("foot", String::as_str);
    let seconds = args.get(1).map_or(Ok(5), |arg| arg.parse())?;
    let step = Duration::from_secs(seconds);

    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Client>(&connection)?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 1..=4, ())?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let wm_base: XdgWmBase = globals.bind(&qh, 1..=1, ())?;
    let icons: XdgToplevelIconManagerV1 = globals.bind(&qh, 1..=1, ())?;

    let mut client = Client {
        size: WINDOW_SIZE,
        configured: false,
        keep_open: flags.iter().any(|flag| flag == "--keep-open"),
        closed: false,
    };
    let surface = compositor.create_surface(&qh, ());
    let toplevel = wm_base
        .get_xdg_surface(&surface, &qh, ())
        .get_toplevel(&qh, ());
    toplevel.set_app_id("rustwm-window-icon".into());
    toplevel.set_title("Window icon".into());

    let icon = icons.create_icon(&qh, ());
    let pixels = solid_buffer(&shm, &qh, (64, 64), MAGENTA)?;
    icon.add_buffer(&pixels, 1);
    icons.set_icon(&toplevel, Some(&icon));
    // Both may go once the icon is set, even before the commit.
    icon.destroy();
    pixels.destroy();
    surface.commit();
    println!("icon: pixels");

    let started = Instant::now();
    let mut changes = [Some(theme_icon), None].into_iter().enumerate().peekable();
    while !client.closed {
        queue.roundtrip(&mut client)?;
        if client.configured {
            client.configured = false;
            let window = solid_buffer(&shm, &qh, client.size, GREY)?;
            surface.attach(Some(&window), 0, 0);
            surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
            surface.commit();
        }
        let due =
            |&(index, _): &(usize, Option<&str>)| started.elapsed() >= step * (index as u32 + 1);
        if let Some((_, name)) = changes.next_if(due) {
            set_named_icon(&icons, &toplevel, name, &qh);
            surface.commit();
            println!("icon: {}", name.unwrap_or("none"));
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn set_named_icon(
    icons: &XdgToplevelIconManagerV1,
    toplevel: &XdgToplevel,
    name: Option<&str>,
    qh: &QueueHandle<Client>,
) {
    let Some(name) = name else {
        icons.set_icon(toplevel, None);
        return;
    };
    let icon = icons.create_icon(qh, ());
    icon.set_name(name.into());
    icons.set_icon(toplevel, Some(&icon));
    icon.destroy();
}

/// A buffer of one colour.
fn solid_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<Client>,
    (width, height): (i32, i32),
    color: [u8; 4],
) -> Result<WlBuffer, Box<dyn Error>> {
    let bytes = color.repeat((width * height) as usize);
    let mut file: File = tempfile::tempfile()?;
    file.write_all(&bytes)?;
    let pool = shm.create_pool(file.as_fd(), bytes.len() as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    pool.destroy();
    Ok(buffer)
}

impl Dispatch<XdgWmBase, ()> for Client {
    fn event(
        _: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for Client {
    fn event(
        client: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            client.configured = true;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for Client {
    fn event(
        client: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } if width > 0 && height > 0 => {
                client.size = (width, height);
            }
            xdg_toplevel::Event::Close => client.closed = !client.keep_open,
            _ => {}
        }
    }
}

impl Dispatch<XdgToplevelIconManagerV1, ()> for Client {
    fn event(
        _: &mut Self,
        _: &XdgToplevelIconManagerV1,
        event: xdg_toplevel_icon_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel_icon_manager_v1::Event::IconSize { size } = event {
            println!("preferred icon size: {size}");
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Client {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Client: WlCompositor);
delegate_noop!(Client: WlShmPool);
delegate_noop!(Client: XdgToplevelIconV1);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore WlSurface);
delegate_noop!(Client: ignore WlBuffer);
