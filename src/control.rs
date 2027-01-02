//! A small control socket, so the panel can show and toggle the night light
//! with `rustwmctl night-light status` and `rustwmctl night-light toggle`,
//! `rustwm-share-chooser` can ask what to share (see `crate::share_picker`),
//! and tests can drive a headless rustwm with `rustwmctl test ...`.
//!
//! Where the socket is and what goes over it is in [`rustwm::ipc`], shared
//! with `rustwmctl`. The compositor reads and writes without blocking, so a
//! slow or stuck client cannot stall it.

use std::{
    cell::Cell,
    env,
    fs::{self, DirBuilder, Permissions},
    io::{ErrorKind, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use anyhow::{Context, anyhow};
use rustwm::ipc::{self, ERROR_PREFIX, Press, Request, TestRequest, USAGE};
use serde::Serialize;
use smithay::{
    backend::input::{ButtonState, KeyState},
    input::keyboard::Keycode,
    reexports::calloop::{
        Interest, Mode, PostAction, RegistrationToken,
        generic::Generic,
        timer::{TimeoutAction, Timer},
    },
    utils::Transform,
};
use tracing::{debug, info, warn};

use crate::{
    headless,
    night_light::{Status, until_text},
    osd::IndicatorState,
    overview::OverviewState,
    screenshot::OverlayState,
    share_picker::SharePickerState,
    state::{BackendKind, State},
    swipe::SwipeInput,
    window::WindowState,
};

/// Longer requests are not ours; the connection is closed.
const MAX_REQUEST: usize = 256;
/// Connections open at once; more are closed straight away.
const MAX_CONNECTIONS: usize = 16;
/// A connection that has not sent its request by then is closed.
const CONNECTION_DEADLINE: Duration = Duration::from_secs(2);
/// How long writing a reply may block the compositor.
const REPLY_DEADLINE: Duration = Duration::from_millis(500);
/// How long the socket stops accepting after an accept error, such as
/// running out of file descriptors. The listener is level-triggered, so
/// without a pause it would spin on the same error.
const ACCEPT_BACKOFF: Duration = Duration::from_secs(1);

/// What the listener and its connections share.
#[derive(Default)]
struct Connections {
    /// The listener's event source, to start it again after a pause.
    listener: Cell<Option<RegistrationToken>>,
    /// Connections open now.
    open: Cell<usize>,
}

/// One connection waiting for its request line. Dropped with the
/// connection's event source, however that ends, which closes it and
/// counts it as gone.
struct Connection {
    request: Vec<u8>,
    connections: Rc<Connections>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        let open = &self.connections.open;
        open.set(open.get() - 1);
    }
}

enum Answer {
    Now(String),
    /// The share picker kept the connection and answers over it.
    Later,
}

/// The listening socket's file, removed when this is dropped.
pub struct ControlSocket {
    path: PathBuf,
}

impl Drop for ControlSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl State {
    /// Listens on the control socket. Keep the result until exit; dropping
    /// it removes the socket file. `None` when the socket cannot be made,
    /// which only costs the panel its night light button.
    pub fn start_control_socket(&mut self) -> Option<ControlSocket> {
        match self.listen_for_control() {
            Ok(socket) => Some(socket),
            Err(err) => {
                warn!(%err, "no control socket; the panel cannot toggle the night light");
                None
            }
        }
    }

    fn listen_for_control(&mut self) -> anyhow::Result<ControlSocket> {
        let name = self.socket_name.to_string_lossy().into_owned();
        let runtime_dir = env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
        let path = ipc::socket_path(&runtime_dir, &name)
            .ok_or_else(|| anyhow!("the Wayland socket {name:?} has no name"))?;
        if let Some(dir) = path.parent() {
            // Only we may connect: the socket toggles our night light. The
            // mode is set again in case the directory already existed.
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .with_context(|| format!("failed to create {}", dir.display()))?;
            fs::set_permissions(dir, Permissions::from_mode(0o700))
                .with_context(|| format!("failed to make {} private", dir.display()))?;
        }
        // The Wayland socket's lock file makes the name ours, so a file
        // here is left over from a rustwm that did not exit cleanly.
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("failed to listen on {}", path.display()))?;
        let socket = ControlSocket { path };
        listener.set_nonblocking(true)?;
        let connections = Rc::new(Connections::default());
        let shared = connections.clone();
        let token = self
            .loop_handle
            .insert_source(
                Generic::new(listener, Interest::READ, Mode::Level),
                move |_, listener, state| Ok(accept_all(listener, &shared, state)),
            )
            .map_err(|err| anyhow!("failed to add the control socket: {}", err.error))?;
        connections.listener.set(Some(token));
        info!(path = %socket.path.display(), "control socket ready");
        Ok(socket)
    }

    /// Serves one request line that came over `stream`.
    fn control_answer(&mut self, line: &str, stream: &UnixStream) -> Answer {
        let request = match Request::parse(line) {
            Ok(request) => request,
            Err(err) => return Answer::Now(format!("{ERROR_PREFIX}{err}; {USAGE}")),
        };
        if let Some(refusal) = refusal(&request, self.backend.kind()) {
            return Answer::Now(refusal);
        }
        let reply = match request {
            Request::NightLightToggle => {
                self.toggle_night_light();
                waybar_json(self.night_light_status())
            }
            Request::NightLightStatus => waybar_json(self.night_light_status()),
            Request::Test(request) => self.test_reply(request),
            Request::SharePick(kinds) => match self.open_share_picker(kinds, stream) {
                Ok(()) => return Answer::Later,
                Err(err) => format!("{ERROR_PREFIX}{err:#}"),
            },
        };
        Answer::Now(reply)
    }

    fn test_reply(&mut self, request: TestRequest) -> String {
        match request {
            TestRequest::Key { code, action } => {
                // xkb numbers keys 8 above evdev.
                let keycode = Keycode::new(code + 8);
                for &state in key_states(action) {
                    self.inject_key(keycode, state);
                }
            }
            TestRequest::Pointer { x, y } => self.inject_pointer_motion((x, y).into()),
            TestRequest::Button { button, action } => {
                for &state in button_states(action) {
                    self.inject_pointer_button(button, state);
                }
            }
            TestRequest::Scroll { dy } => self.inject_scroll(dy),
            TestRequest::Swipe { fingers, dx, dy } => {
                self.inject_swipe(SwipeInput::Begin { fingers });
                self.inject_swipe(SwipeInput::Update { dx, dy });
                self.inject_swipe(SwipeInput::End);
            }
            TestRequest::OutputAdd(spec) => {
                if let Err(err) = headless::add_output(self, spec) {
                    return format!("{ERROR_PREFIX}{err:#}");
                }
            }
            TestRequest::OutputRemove { name } => {
                if !headless::remove_output(self, &name) {
                    return format!("{ERROR_PREFIX}no output {name:?}");
                }
            }
            TestRequest::State => {
                return serde_json::to_string(&self.test_state())
                    .unwrap_or_else(|err| format!("{ERROR_PREFIX}{err}"));
            }
        }
        "ok".to_string()
    }

    fn test_state(&self) -> TestState {
        let outputs = self
            .space
            .outputs()
            .filter_map(|output| {
                let geo = self.space.output_geometry(output)?;
                Some(OutputState {
                    name: output.name(),
                    x: geo.loc.x,
                    y: geo.loc.y,
                    width: geo.size.w,
                    height: geo.size.h,
                    scale: output.current_scale().fractional_scale(),
                    transform: transform_name(output.current_transform()),
                })
            })
            .collect();
        let heads = self.output_heads().into_iter();
        let outputs_off = heads
            .filter(|head| head.active.is_none())
            .map(|head| head.name)
            .collect();
        let pointer = self
            .seat
            .get_pointer()
            .map(|p| p.current_location())
            .unwrap_or_default();
        TestState {
            outputs,
            outputs_off,
            windows: self.windows.iter().map(|w| self.window_state(w)).collect(),
            focus: self.focused_window().map(|id| id.0),
            desktop: self.desktops.current().number(),
            history: self.focus.order().iter().map(|id| id.0).collect(),
            keyboard_focus: self.keyboard_focus_kind(),
            overview: self.overview.state(),
            switching: self.focus.is_switching(),
            locked: self.is_locked(),
            screenshot: self.screenshot_overlay_state(),
            share_picker: self.share_picker_state(),
            indicator: self.osd.state(),
            shortcuts_inhibited: self.can_inhibit_shortcuts() && self.shortcuts_inhibited(),
            pointer: [pointer.x, pointer.y],
        }
    }

    /// What has the keyboard: a window, a layer surface such as the panel,
    /// the lock screen or a popup menu.
    fn keyboard_focus_kind(&self) -> Option<&'static str> {
        let surface = self.seat.get_keyboard()?.current_focus()?;
        if self.is_locked() {
            Some("lock")
        } else if self.layer_focus.as_ref() == Some(&surface) {
            Some("layer")
        } else if self
            .windows
            .iter()
            .any(|w| w.wl_surface() == Some(&surface))
        {
            Some("window")
        } else if self.popups.find_popup(&surface).is_some() {
            Some("popup")
        } else {
            None
        }
    }
}

/// The error for `request` on `backend`, if it may not be served there:
/// scripted input only goes to a headless rustwm, never to the session the
/// user is sitting at.
fn refusal(request: &Request, backend: BackendKind) -> Option<String> {
    let test = matches!(request, Request::Test(_));
    (test && backend != BackendKind::Headless)
        .then(|| format!("{ERROR_PREFIX}only available on the headless backend"))
}

fn key_states(action: Press) -> &'static [KeyState] {
    match action {
        Press::Press => &[KeyState::Pressed],
        Press::Release => &[KeyState::Released],
        Press::Tap => &[KeyState::Pressed, KeyState::Released],
    }
}

fn button_states(action: Press) -> &'static [ButtonState] {
    match action {
        Press::Press => &[ButtonState::Pressed],
        Press::Release => &[ButtonState::Released],
        Press::Tap => &[ButtonState::Pressed, ButtonState::Released],
    }
}

/// `rustwmctl test state`.
#[derive(Serialize)]
struct TestState {
    outputs: Vec<OutputState>,
    /// The monitors that are connected but turned off.
    outputs_off: Vec<String>,
    windows: Vec<WindowState>,
    focus: Option<u64>,
    /// The current desktop's number, from 1.
    desktop: usize,
    /// The current desktop's windows, most recently used first, as Alt+Tab
    /// and the overview list them.
    history: Vec<u64>,
    keyboard_focus: Option<&'static str>,
    overview: OverviewState,
    switching: bool,
    locked: bool,
    /// The screenshot overlay while it is open.
    screenshot: Option<OverlayState>,
    /// The share picker while it is open.
    share_picker: Option<SharePickerState>,
    /// The level or desktop indicator while it shows.
    indicator: Option<IndicatorState>,
    /// Whether rustwm's shortcuts reach the focused window instead.
    shortcuts_inhibited: bool,
    pointer: [f64; 2],
}

#[derive(Serialize)]
struct OutputState {
    name: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    scale: f64,
    transform: String,
}

/// `normal`, `90`, `flipped`, `flipped90` and so on.
fn transform_name(transform: Transform) -> String {
    format!("{transform:?}")
        .trim_start_matches('_')
        .to_lowercase()
}

/// Takes every waiting connection and watches each for its request.
fn accept_all(
    listener: &UnixListener,
    connections: &Rc<Connections>,
    state: &mut State,
) -> PostAction {
    loop {
        match listener.accept() {
            Ok((stream, _)) if connections.open.get() >= MAX_CONNECTIONS => {
                debug!("too many control connections; closing one");
                drop(stream);
            }
            Ok((stream, _)) => watch_connection(stream, connections, state),
            Err(err) if err.kind() == ErrorKind::WouldBlock => return PostAction::Continue,
            Err(err) => {
                warn!(%err, "control socket accept failed; pausing it");
                resume_accepting_later(connections, state);
                return PostAction::Disable;
            }
        }
    }
}

/// Starts accepting again after [`ACCEPT_BACKOFF`].
fn resume_accepting_later(connections: &Rc<Connections>, state: &mut State) {
    let connections = connections.clone();
    let timer = state.loop_handle.insert_source(
        Timer::from_duration(ACCEPT_BACKOFF),
        move |_, _, state| {
            if let Some(token) = connections.listener.get()
                && let Err(err) = state.loop_handle.enable(&token)
            {
                warn!(%err, "failed to resume the control socket");
            }
            TimeoutAction::Drop
        },
    );
    if let Err(err) = timer {
        warn!(err = %err.error, "failed to schedule resuming the control socket");
    }
}

/// Reads the connection's request as it arrives, without blocking, then
/// replies and closes it. Closes it unanswered after [`CONNECTION_DEADLINE`].
fn watch_connection(stream: UnixStream, connections: &Rc<Connections>, state: &mut State) {
    if let Err(err) = stream.set_nonblocking(true) {
        debug!(%err, "control connection dropped");
        return;
    }
    connections.open.set(connections.open.get() + 1);
    // Owned by the source's callback, so it is dropped with the source.
    let mut connection = Connection {
        request: Vec::new(),
        connections: connections.clone(),
    };
    let result = state.loop_handle.insert_source(
        Generic::new(stream, Interest::READ, Mode::Level),
        move |_, stream, state| {
            // Reading through `&UnixStream` needs no mutable access to the
            // source's stream.
            let stream: &UnixStream = stream;
            Ok(connection.read(stream, state))
        },
    );
    let token = match result {
        Ok(token) => token,
        Err(err) => {
            warn!(err = %err.error, "failed to watch a control connection");
            return;
        }
    };
    let deadline = state.loop_handle.insert_source(
        Timer::from_duration(CONNECTION_DEADLINE),
        move |_, _, state| {
            // Does nothing if the connection was already answered: calloop
            // tokens carry a version, so a stale one matches no other source.
            state.loop_handle.remove(token);
            TimeoutAction::Drop
        },
    );
    if let Err(err) = deadline {
        warn!(err = %err.error, "failed to time a control connection");
        state.loop_handle.remove(token);
    }
}

impl Connection {
    /// Reads what has arrived. Once the line is complete, replies and asks
    /// for the connection to be removed, which closes it unless the share
    /// picker kept a descriptor of its own to answer on.
    fn read(&mut self, mut stream: &UnixStream, state: &mut State) -> PostAction {
        let mut chunk = [0; MAX_REQUEST];
        let ended = match stream.read(&mut chunk) {
            Ok(0) => true,
            Ok(n) => {
                self.request.extend_from_slice(&chunk[..n]);
                false
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => return PostAction::Continue,
            Err(err) => {
                debug!(%err, "control connection failed");
                return PostAction::Remove;
            }
        };
        let line_end = self.request.iter().position(|&b| b == b'\n');
        if line_end.is_none() && !ended {
            if self.request.len() > MAX_REQUEST {
                debug!("control request too long");
                return PostAction::Remove;
            }
            return PostAction::Continue;
        }
        let line = &self.request[..line_end.unwrap_or(self.request.len())];
        let answer = match std::str::from_utf8(line) {
            Ok(line) => state.control_answer(line.trim(), stream),
            Err(_) => Answer::Now(format!("{ERROR_PREFIX}{USAGE}")),
        };
        if let Answer::Now(reply) = answer
            && let Err(err) = write_reply(stream, &reply)
        {
            debug!(%err, "failed to answer a control request");
        }
        PostAction::Remove
    }
}

/// Writes `reply` and its newline whole. The night light's replies fit in
/// the socket's buffer, so they go out at once. `test state` can be larger
/// than the buffer, so the stream blocks for the rest, at most
/// [`REPLY_DEADLINE`]: only a headless test compositor sends such replies,
/// and a test client reads them straight away.
pub(crate) fn write_reply(mut stream: &UnixStream, reply: &str) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(REPLY_DEADLINE))?;
    stream.write_all(format!("{reply}\n").as_bytes())
}

/// What Waybar's custom module shows, as its JSON. Empty text hides the
/// module, so it shows only while the night light is on or paused.
fn waybar_json(status: Status) -> String {
    match status {
        Status::Off => r#"{"text":""}"#.to_string(),
        Status::On { until } => format!(
            r#"{{"text":"Night Light","class":"on","tooltip":"On{}"}}"#,
            until_text(until)
        ),
        Status::Paused { until } => format!(
            r#"{{"text":"Night Light Off","class":"paused","tooltip":"Off{}"}}"#,
            until_text(until)
        ),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Local};

    use super::*;

    #[test]
    fn test_requests_only_on_the_headless_backend() {
        let test = Request::Test(TestRequest::State);
        let refused = Some(format!(
            "{ERROR_PREFIX}only available on the headless backend"
        ));
        assert_eq!(refusal(&test, BackendKind::Hardware), refused);
        assert_eq!(refusal(&test, BackendKind::Nested), refused);
        assert_eq!(refusal(&test, BackendKind::Headless), None);
        for backend in [
            BackendKind::Hardware,
            BackendKind::Nested,
            BackendKind::Headless,
        ] {
            assert_eq!(refusal(&Request::NightLightStatus, backend), None);
        }
    }

    #[test]
    fn status_as_waybar_json() {
        assert_eq!(waybar_json(Status::Off), r#"{"text":""}"#);
        assert_eq!(
            waybar_json(Status::On { until: None }),
            r#"{"text":"Night Light","class":"on","tooltip":"On"}"#
        );
        let until = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let time = until.with_timezone(&Local).format("%H:%M").to_string();
        assert_eq!(
            waybar_json(Status::Paused { until: Some(until) }),
            format!(
                r#"{{"text":"Night Light Off","class":"paused","tooltip":"Off until {time}"}}"#
            )
        );
    }
}
