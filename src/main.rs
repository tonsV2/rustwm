mod apps;
mod bell;
mod capture;
mod commands;
mod config;
mod config_edit;
mod control;
mod cursor;
mod desktops;
mod dialog;
mod edid;
mod end_session;
mod fade;
mod focus;
mod gamma;
mod group;
mod handlers;
mod headless;
mod icon;
mod input;
mod keyboard;
mod keymap;
mod layer_popup;
mod layout;
mod logind;
mod minimize;
mod night_light;
mod osd;
mod output_config;
mod output_layout;
mod outputs;
mod overview;
mod panel;
mod reconnect;
mod reload;
mod rfkill;
mod screens;
mod screenshot;
mod security;
mod session;
mod share_picker;
mod state;
mod swipe;
mod switcher;
mod system;
mod udev;
mod window;
mod winit;
mod xwayland;

use std::{io::IsTerminal, process::ExitCode};

use anyhow::Context;
use smithay::reexports::{
    calloop::{
        EventLoop,
        signals::{Signal, Signals},
    },
    wayland_server::Display,
};
use tracing::info;
use tracing_subscriber::EnvFilter;

use crate::state::{Backend, BackendKind, State};

const USAGE: &str = "\
usage: rustwm                           start the compositor
       rustwm config get [--json]       print every setting
       rustwm config set <key> <value>  change a setting, e.g. input.natural_scroll true
       rustwm config unset <key>        put a setting back to its default
       rustwm config path               print where config.toml is";

fn main() -> anyhow::Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        return Ok(run_command(&args));
    }
    run_compositor()?;
    Ok(ExitCode::SUCCESS)
}

/// Runs a `rustwm config` command; anything else prints the usage.
fn run_command(args: &[String]) -> ExitCode {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["-h" | "--help"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["config", "get"] => config_get(false),
        ["config", "get", "--json"] => config_get(true),
        ["config", "set", key, value] => config_edit::config_path().and_then(|path| {
            config_edit::edit_file(&path, |text| config_edit::set(text, key, value))
        }),
        ["config", "unset", key] => config_edit::config_path()
            .and_then(|path| config_edit::edit_file(&path, |text| config_edit::unset(text, key))),
        ["config", "path"] => config_edit::config_path().map(|path| println!("{}", path.display())),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("rustwm config: {err}");
            ExitCode::FAILURE
        }
    }
}

fn config_get(json: bool) -> Result<(), String> {
    let path = config_edit::config_path()?;
    let settings = config_edit::settings(&config_edit::read(&path)?)?;
    if json {
        let text = serde_json::to_string_pretty(&settings).map_err(|err| err.to_string())?;
        println!("{text}");
    } else {
        print!("{}", config_edit::settings_text(&settings)?);
    }
    Ok(())
}

fn run_compositor() -> anyhow::Result<()> {
    // Logs go to stderr so they can be captured apart from anything a
    // backend prints on stdout.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,smithay=warn")),
        )
        .init();

    info!("starting rustwm");

    let mut event_loop: EventLoop<'static, State> =
        EventLoop::try_new().context("failed to create event loop")?;
    stop_on_signals(&event_loop)?;
    let display: Display<State> = Display::new().context("failed to create Wayland display")?;

    let config = config::Config::load();
    let kind = backend_kind()?;
    let hosted = kind.hosted();
    // On the hardware, the DRM device's event source; see the end of main.
    let mut drm_events = None;
    let mut state = match kind {
        BackendKind::Nested => {
            info!("running nested inside the current session");
            let (winit, winit_loop, dmabuf_state) = winit::init_backend(&display.handle())?;
            let mut state = State::new(
                &mut event_loop,
                display,
                Backend::Winit(winit),
                dmabuf_state,
                config,
            )?;
            winit::run(&mut event_loop, &mut state, winit_loop)?;
            state
        }
        BackendKind::Headless => {
            info!("running headless");
            let (headless, dmabuf_state) = headless::init_backend(&display.handle())?;
            let mut state = State::new(
                &mut event_loop,
                display,
                Backend::Headless(headless),
                dmabuf_state,
                config,
            )?;
            headless::run(&mut state)?;
            state
        }
        BackendKind::Hardware => {
            info!("running on the hardware (DRM/KMS)");
            let (udev, dmabuf_state, events) =
                udev::init_backend(&mut event_loop, &display.handle())?;
            drm_events = Some(events);
            let shm_formats = udev.shm_formats();
            let mut state = State::new(
                &mut event_loop,
                display,
                Backend::Udev(udev),
                dmabuf_state,
                config,
            )?;
            state.shm_state.update_formats(shm_formats);
            udev::scan_connectors(&mut state);
            state
        }
    };

    info!(
        socket = ?state.socket_name,
        "ready; run clients with WAYLAND_DISPLAY={}",
        state.socket_name.to_string_lossy()
    );

    // The socket is listening, so the satellite can connect; it is served
    // once the event loop runs.
    state.xwayland = xwayland::Satellite::start(&state.socket_name);
    let x_display = state.xwayland.as_ref().map(|s| s.display.clone());
    // Dropped explicitly at the end of main, or while unwinding a panic, to
    // stop the graphical session and take rustwm's variables out of systemd.
    let session_export = session::export_to_dbus(&state.socket_name, x_display.as_deref(), hosted);
    // Kept until the end of main, so it stops when rustwm exits. On another
    // desktop's bus that desktop runs its own.
    let _rfkill = session::bus_is_ours(hosted)
        .then(rfkill::Daemon::start)
        .flatten();
    // Kept until the end of main; dropping it removes the socket file.
    // Bound before anything is started, so a panel or autostart command
    // asking for the night light's status finds it.
    let _control = state.start_control_socket();
    let notifications = &state.config.notifications.command;
    if !notifications.is_empty() {
        info!(command = notifications, "starting notifications");
        commands::run(notifications, &state.child_env(), || {});
    }
    let battery = &state.config.battery.command;
    if !battery.is_empty() {
        info!(command = battery, "starting battery watcher");
        commands::run(battery, &state.child_env(), || {});
    }
    for command in &state.config.autostart.commands {
        info!(command, "autostart");
        commands::run(command, &state.child_env(), || {});
    }
    state.start_panel();
    state.refresh_system_actions();
    state.watch_config();
    state.start_night_light();

    let result = event_loop
        .run(None, &mut state, State::after_dispatch)
        .context("event loop failed");

    // Give the display back now rather than at the end of main, before
    // stopping the session target below waits on systemd, during which on
    // logout the display may be taken away or SIGKILL arrive. Dropping the
    // state untints the screen. Smithay restores the display state it found
    // (the console) only when the last reference to its DRM device goes:
    // the backend's, then the DRM event source's, which removing it drops at
    // once. The session's event source stays until the end; it holds the
    // seat, and with it the right to use the display, which the restore
    // needs.
    //
    // The Wayland display lives in its own event source too, so clients stay
    // connected, but nothing answers them while the target stops.
    //
    // The signals stay blocked until the event loop drops at the very end,
    // so one arriving now cannot kill rustwm part way through the shutdown.
    // A shutdown that hangs still ends with logind's SIGKILL.
    drop(state);
    if let Some(token) = drm_events {
        event_loop.handle().remove(token);
    }

    drop(session_export);
    info!("rustwm exiting");
    result
}

/// Stops the event loop on SIGTERM (logout, `systemctl stop`), SIGINT
/// (Ctrl+C in the terminal that started it) and SIGHUP, so `main` returns
/// and everything is dropped properly: the night light's tint comes off and
/// the console comes back. Without this the signals would kill rustwm on
/// the spot.
///
/// This blocks the signals for the thread and reads them from a file
/// descriptor instead, so it must run before any other thread starts;
/// threads started later inherit the block and leave the signals to this
/// one. Programs rustwm starts with `ChildEnv::apply` get an empty mask
/// again.
fn stop_on_signals(event_loop: &EventLoop<'static, State>) -> anyhow::Result<()> {
    let signals = Signals::new(&[Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP])
        .context("failed to watch for signals")?;
    event_loop
        .handle()
        .insert_source(signals, |event, _, state| {
            info!(signal = ?event.signal(), "stopping on signal");
            state.loop_signal.stop();
        })
        .map_err(|err| anyhow::anyhow!("failed to add signals to the event loop: {}", err.error))?;
    Ok(())
}

/// `RUSTWM_BACKEND` (`nested`, `headless` or `hardware`) when set.
/// Otherwise, inside an existing desktop session the compositor runs as a
/// window; from a text console it takes over the hardware.
///
/// This reads the environment rustwm was started with. xwayland-satellite's
/// `DISPLAY` is only given to children, never set in our own environment.
fn backend_kind() -> anyhow::Result<BackendKind> {
    if let Some(name) = std::env::var_os("RUSTWM_BACKEND") {
        let name = name.to_string_lossy();
        return BackendKind::from_name(&name).with_context(|| {
            format!("RUSTWM_BACKEND is {name:?}; use nested, headless or hardware")
        });
    }
    let nested =
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some();
    Ok(if nested {
        BackendKind::Nested
    } else {
        BackendKind::Hardware
    })
}
