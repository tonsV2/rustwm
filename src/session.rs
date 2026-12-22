//! The session around the compositor: the environment every process it
//! starts gets, and the D-Bus session bus and systemd graphical session
//! that make apps open here rather than in another desktop.

use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    mem::MaybeUninit,
    os::unix::process::CommandExt,
    path::Path,
    process::Command,
    ptr,
};

use tracing::{info, warn};

/// Set to 1 together with DISPLAY, this tells Java's X11 toolkit (AWT) that
/// the window manager does not reparent windows. xwayland-satellite never
/// puts an X window inside a frame, but AWT assumes one unless told
/// otherwise: it then misses resizes and keeps drawing at the window's first
/// size, in a corner of a tiled or full screen window, or shows a blank
/// window.
const JAVA_NONREPARENTING: &str = "_JAVA_AWT_WM_NONREPARENTING";

/// The environment of every process rustwm starts: its own Wayland socket, xwayland-satellite's X display if it runs (never the host's) with the hint Java apps need for it, and the session type and desktop name apps use to pick Wayland and the portal config.
#[derive(Debug, Clone)]
pub struct ChildEnv {
    pub wayland_display: OsString,
    pub x_display: Option<String>,
}

impl ChildEnv {
    pub fn apply(&self, command: &mut Command) {
        command
            .env("WAYLAND_DISPLAY", &self.wayland_display)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "rustwm");
        // Without an X display of ours the Java variable is left as the user
        // set it: it does nothing without an X server, and the user may run
        // one of their own.
        match &self.x_display {
            Some(display) => command
                .env("DISPLAY", display)
                .env(JAVA_NONREPARENTING, "1"),
            None => command.env_remove("DISPLAY"),
        };
        unblock_signals(command);
    }
}

/// rustwm blocks SIGTERM, SIGINT and SIGHUP to read them from a file
/// descriptor (`stop_on_signals` in main.rs), and a child inherits that
/// mask: Rust's `Command` resets only SIGPIPE. Without this every program
/// rustwm starts would ignore SIGTERM, from a logout or from `kill`.
fn unblock_signals(command: &mut Command) {
    // SAFETY: the closure runs in the child between fork and exec and only
    // calls sigemptyset and pthread_sigmask, which are async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            let mut empty = MaybeUninit::<libc::sigset_t>::uninit();
            libc::sigemptyset(empty.as_mut_ptr());
            match libc::pthread_sigmask(libc::SIG_SETMASK, empty.as_ptr(), ptr::null_mut()) {
                0 => Ok(()),
                err => Err(io::Error::from_raw_os_error(err)),
            }
        });
    }
}

pub fn is_on_path(command: &str) -> bool {
    if command.contains('/') {
        return Path::new(command).is_file();
    }
    env::var_os("PATH")
        .map(|paths| env::split_paths(&paths).any(|dir| dir.join(command).is_file()))
        .unwrap_or(false)
}

/// Makes apps that D-Bus starts on our behalf connect to this compositor.
///
/// Single-instance apps (GTK apps, Ghostty, ...) first look for a running
/// copy on the D-Bus session bus and hand the request to it. On the bus
/// shared with a GNOME session, that copy lives in GNOME, so the window
/// opens there. `rustwm-session` therefore gives rustwm a bus of its own
/// when another graphical session runs; this then points that bus's
/// activation environment at our Wayland socket.
///
/// As the only graphical session, `rustwm-session` keeps the shared user bus
/// (where PAM unlocked the keyring) and sets `RUSTWM_SHARED_BUS=1`. Then the
/// shared bus and the systemd user manager get our environment too. Without
/// that marker the shared bus is left alone: changing its activation
/// environment would send GNOME's apps here instead. A hosted (nested or
/// headless) compositor never touches it.
///
/// `x_display` is xwayland-satellite's display, exported as `DISPLAY` when
/// it runs, together with [`JAVA_NONREPARENTING`].
///
/// On the shared bus this also starts the systemd graphical session (see
/// [`start_session_target`]). Dropping the returned [`SessionExport`] when
/// rustwm exits undoes what it records.
pub fn export_to_dbus(
    wayland_display: &OsStr,
    x_display: Option<&str>,
    hosted: bool,
) -> SessionExport {
    let mut export = SessionExport::default();
    let on_shared_bus = on_shared_bus();
    if !bus_is_ours(hosted) {
        warn!(
            "running on the shared D-Bus session bus; single-instance apps that are \
             already running in another session will open their windows there. \
             Start rustwm with `rustwm-session` to avoid this"
        );
        return export;
    }

    let mut command = Command::new("dbus-update-activation-environment");
    if on_shared_bus {
        command.arg("--systemd");
    }
    command.args(activation_env(wayland_display, x_display));
    match command.status() {
        Ok(status) if status.success() => info!("D-Bus activation environment updated"),
        Ok(status) => {
            warn!(%status, "failed to update D-Bus activation environment");
            return export;
        }
        Err(err) => {
            warn!(%err, "failed to run dbus-update-activation-environment");
            return export;
        }
    }
    // Recorded before the target starts: the variable is in the systemd user
    // manager now, even if starting the target fails.
    export.java_hint_in_systemd = on_shared_bus && x_display.is_some();
    export.graphical_session = on_shared_bus && start_session_target();
    export
}

/// What [`export_to_dbus`] changed outside rustwm. Dropping it undoes that,
/// so it also happens when rustwm panics.
#[derive(Debug, Default)]
pub struct SessionExport {
    /// The systemd graphical session was started.
    pub graphical_session: bool,
    /// [`JAVA_NONREPARENTING`] was set in the systemd user manager.
    pub java_hint_in_systemd: bool,
}

/// The systemd user manager can outlive rustwm (a text console login, or
/// GNOME logged in next to it), so the Java variable rustwm set is taken out
/// of its environment. The other variables are left: every desktop sets its
/// own at login, and one that started after rustwm may already have, but
/// none sets this one, so it would otherwise reach Java apps under a window
/// manager that does reparent. It goes first because stopping the target
/// waits for the session's services, and logind may kill rustwm meanwhile.
/// A value the user set in the manager by hand before rustwm overwrote it is
/// not restored.
impl Drop for SessionExport {
    fn drop(&mut self) {
        if self.java_hint_in_systemd {
            systemctl(&["unset-environment", JAVA_NONREPARENTING]);
        }
        if self.graphical_session {
            stop_session_target();
        }
    }
}

/// The `NAME=value` assignments [`export_to_dbus`] hands to
/// `dbus-update-activation-environment`.
fn activation_env(wayland_display: &OsStr, x_display: Option<&str>) -> Vec<OsString> {
    let mut wayland = OsString::from("WAYLAND_DISPLAY=");
    wayland.push(wayland_display);
    let mut env = vec![
        wayland,
        "XDG_CURRENT_DESKTOP=rustwm".into(),
        "XDG_SESSION_TYPE=wayland".into(),
    ];
    if let Some(display) = x_display {
        env.push(format!("DISPLAY={display}").into());
        env.push(format!("{JAVA_NONREPARENTING}=1").into());
    }
    env
}

/// Whether rustwm runs on the user's shared session bus rather than a
/// private one from `rustwm-session`.
fn on_shared_bus() -> bool {
    let bus = env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
    let shared_bus = env::var("XDG_RUNTIME_DIR")
        .map(|dir| format!("unix:path={dir}/bus"))
        .unwrap_or_default();
    bus.is_empty() || bus == shared_bus
}

/// Whether rustwm may put session services on its D-Bus session bus: a
/// private bus is always ours, the shared one only when `rustwm-session`
/// found no other graphical session on it.
pub fn bus_is_ours(hosted: bool) -> bool {
    let shared_bus_ok = !hosted && env::var_os("RUSTWM_SHARED_BUS").is_some_and(|v| v == "1");
    !on_shared_bus() || shared_bus_ok
}

/// Our session target, which pulls in `graphical-session.target`.
const SESSION_TARGET: &str = "rustwm-session.target";
const SESSION_TARGET_UNIT: &str = include_str!("../resources/rustwm-session.target");

/// Starts `graphical-session.target` in the systemd user manager, through
/// our own target since it refuses a manual start. Services that need a
/// graphical session wait for it: without it `xdg-desktop-portal` does not
/// start, and apps miss the dark style, file chooser and screen sharing.
///
/// The unit goes to the runtime unit directory, so rustwm needs nothing
/// installed and the unit is gone after logout. A target left over from a
/// rustwm that crashed is restarted, so the portals it kept alive stop and
/// come back pointing at this compositor.
fn start_session_target() -> bool {
    let Some(runtime_dir) = env::var_os("XDG_RUNTIME_DIR") else {
        warn!("XDG_RUNTIME_DIR is not set; not starting the graphical session");
        return false;
    };
    let dir = Path::new(&runtime_dir).join("systemd/user");
    if let Err(err) = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join(SESSION_TARGET), SESSION_TARGET_UNIT))
    {
        warn!(%err, "failed to write {SESSION_TARGET}");
        return false;
    }
    let started = systemctl(&["daemon-reload"]) && systemctl(&["restart", SESSION_TARGET]);
    if started {
        info!("graphical session started");
    }
    started
}

/// Stops the target [`start_session_target`] started, and with it
/// `graphical-session.target` and the services that are part of it.
fn stop_session_target() {
    if systemctl(&["stop", SESSION_TARGET]) {
        info!("graphical session stopped");
    }
}

fn systemctl(args: &[&str]) -> bool {
    match Command::new("systemctl").arg("--user").args(args).status() {
        Ok(status) if status.success() => true,
        Ok(status) => {
            warn!(%status, ?args, "systemctl --user failed");
            false
        }
        Err(err) => {
            warn!(%err, "failed to run systemctl");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envs(command: &Command) -> Vec<(String, Option<String>)> {
        let mut envs: Vec<_> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        envs.sort();
        envs
    }

    #[test]
    fn child_env_points_apps_at_rustwm() {
        let mut env = ChildEnv {
            wayland_display: "wayland-1".into(),
            x_display: Some(":2".into()),
        };
        let mut command = Command::new("true");
        env.apply(&mut command);
        let pair = |k: &str, v: &str| (k.to_string(), Some(v.to_string()));
        assert_eq!(
            envs(&command),
            [
                pair("DISPLAY", ":2"),
                pair("WAYLAND_DISPLAY", "wayland-1"),
                pair("XDG_CURRENT_DESKTOP", "rustwm"),
                pair("XDG_SESSION_TYPE", "wayland"),
                pair("_JAVA_AWT_WM_NONREPARENTING", "1"),
            ]
        );

        env.x_display = None;
        let mut command = Command::new("true");
        env.apply(&mut command);
        let envs = envs(&command);
        assert!(envs.contains(&("DISPLAY".to_string(), None)));
        assert!(!envs.iter().any(|(k, _)| k == "_JAVA_AWT_WM_NONREPARENTING"));
    }

    #[test]
    fn children_get_the_signals_rustwm_blocks() {
        let blocked_in_child = std::thread::spawn(|| {
            // SAFETY: changes only this test thread's mask.
            unsafe {
                let mut term = MaybeUninit::<libc::sigset_t>::uninit();
                libc::sigemptyset(term.as_mut_ptr());
                libc::sigaddset(term.as_mut_ptr(), libc::SIGTERM);
                libc::pthread_sigmask(libc::SIG_BLOCK, term.as_ptr(), ptr::null_mut());
            }
            let env = ChildEnv {
                wayland_display: "wayland-test".into(),
                x_display: None,
            };
            let mut command = Command::new("grep");
            command.args(["SigBlk", "/proc/self/status"]);
            env.apply(&mut command);
            let output = command.output().unwrap();
            String::from_utf8(output.stdout).unwrap()
        })
        .join()
        .unwrap();
        assert_eq!(blocked_in_child.trim(), "SigBlk:\t0000000000000000");
    }

    #[test]
    fn activation_env_pairs_java_hint_with_x_display() {
        let strings = |env: Vec<OsString>| -> Vec<String> {
            env.into_iter()
                .map(|v| v.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(
            strings(activation_env(OsStr::new("wayland-1"), Some(":2"))),
            [
                "WAYLAND_DISPLAY=wayland-1",
                "XDG_CURRENT_DESKTOP=rustwm",
                "XDG_SESSION_TYPE=wayland",
                "DISPLAY=:2",
                "_JAVA_AWT_WM_NONREPARENTING=1",
            ]
        );
        assert_eq!(
            strings(activation_env(OsStr::new("wayland-1"), None)),
            [
                "WAYLAND_DISPLAY=wayland-1",
                "XDG_CURRENT_DESKTOP=rustwm",
                "XDG_SESSION_TYPE=wayland",
            ]
        );
    }
}
