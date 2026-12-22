//! Runs the outside commands bound to the brightness, volume and Print
//! keys.
//!
//! The compositor has no audio or power logic of its own. It starts the
//! configured command (`brightnessctl`, `wpctl`, `grim`, ...) and lets it do
//! the work.

use std::{
    collections::HashSet,
    io,
    os::unix::process::CommandExt,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, PoisonError},
    thread,
};

use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use tracing::{debug, warn};

use crate::session::ChildEnv;

/// Exit status of `sh -c` when the command is not on `PATH`.
const NOT_FOUND: i32 = 127;

/// Runs `command` through `sh -c`, without waiting for it to finish.
/// `then` runs on the waiting thread once the command has succeeded.
pub fn run(command: &str, child_env: &ChildEnv, then: impl FnOnce() + Send + 'static) {
    run_with(command, child_env, &[], then);
}

/// Like [`run`], with extra environment variables.
pub fn run_with(
    command: &str,
    child_env: &ChildEnv,
    envs: &[(&str, &str)],
    then: impl FnOnce() + Send + 'static,
) {
    let Some(mut child) = spawn(command, child_env, envs, false) else {
        return;
    };
    let command = command.to_owned();
    wait_on_thread(move || report(&command, child.wait(), then));
}

fn spawn(
    command: &str,
    child_env: &ChildEnv,
    envs: &[(&str, &str)],
    own_group: bool,
) -> Option<Child> {
    debug!(command, "running command");
    let mut sh = Command::new("sh");
    sh.arg("-c").arg(command).stdin(Stdio::null());
    child_env.apply(&mut sh);
    sh.envs(envs.iter().copied());
    if own_group {
        sh.process_group(0);
    }
    sh.spawn()
        .inspect_err(|err| warn!(command, %err, "failed to run command"))
        .ok()
}

/// Waiting on a thread of its own reaps the process, so it does not linger
/// as a zombie, and reports failures without blocking the event loop.
fn wait_on_thread(wait: impl FnOnce() + Send + 'static) {
    let waiter = thread::Builder::new().name("command".into()).spawn(wait);
    if let Err(err) = waiter {
        warn!(%err, "failed to start thread waiting for command");
    }
}

fn report(command: &str, result: io::Result<ExitStatus>, then: impl FnOnce()) {
    match result {
        Ok(status) if status.success() => then(),
        Ok(status) if status.code() == Some(NOT_FOUND) => warn!(
            command,
            "command not found; install it or change it in config.toml"
        ),
        Ok(status) => warn!(command, %status, "command failed"),
        Err(err) => warn!(command, %err, "failed to wait for command"),
    }
}

/// Commands that must not outlive the compositor, such as `notify-send`
/// waiting for a click on its notification. Each runs in a process group of
/// its own, and the groups still running are sent SIGTERM on drop.
#[derive(Default)]
pub struct Helpers {
    running: Arc<Mutex<HashSet<Pid>>>,
}

impl Helpers {
    /// Like [`run_with`], for a command whose processes all stay in the
    /// process group of the `sh` that runs it.
    pub fn run_with(&self, command: &str, child_env: &ChildEnv, envs: &[(&str, &str)]) {
        let Some(mut child) = spawn(command, child_env, envs, true) else {
            return;
        };
        let pid = Pid::from_child(&child);
        let running = Arc::clone(&self.running);
        running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pid);
        let command = command.to_owned();
        wait_on_thread(move || {
            // Waits for the exit without reaping first. Until `sh` is
            // reaped its pid, which is also the group's id, cannot be
            // reused, so dropping `Helpers` never signals a stranger's
            // group.
            let exited = waitid(
                WaitId::Pid(pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
            );
            running
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&pid);
            if let Err(err) = exited {
                warn!(command, %err, "failed to wait for command");
            }
            report(&command, child.wait(), || {});
        });
    }
}

impl Drop for Helpers {
    fn drop(&mut self) {
        let running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        for &pid in running.iter() {
            if let Err(err) = kill_process_group(pid, Signal::TERM) {
                debug!(%err, ?pid, "failed to stop helper");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::Path,
        time::{Duration, Instant},
    };

    use super::*;

    fn child_env() -> ChildEnv {
        ChildEnv {
            wayland_display: "rustwm-test-no-display".into(),
            x_display: None,
        }
    }

    fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting until {what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn is_gone(pid: &str) -> bool {
        fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|stat| {
                stat.rsplit(") ")
                    .next()
                    .is_some_and(|rest| rest.starts_with('Z'))
            })
            .unwrap_or(true)
    }

    #[test]
    fn dropping_helpers_stops_their_whole_group() {
        let dir = std::env::temp_dir().join(format!("rustwm-helpers-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");
        let helpers = Helpers::default();
        helpers.run_with(
            r#"sleep 60 & echo $! >"$PID_FILE.tmp"; mv "$PID_FILE.tmp" "$PID_FILE"; wait"#,
            &child_env(),
            &[("PID_FILE", pid_file.to_str().unwrap())],
        );
        eventually("the helper started", || Path::new(&pid_file).exists());
        let sleep = fs::read_to_string(&pid_file).unwrap().trim().to_owned();
        assert!(!is_gone(&sleep));
        drop(helpers);
        eventually("the grandchild is stopped", || is_gone(&sleep));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finished_helpers_are_forgotten() {
        let helpers = Helpers::default();
        helpers.run_with("true", &child_env(), &[]);
        eventually("the helper is forgotten", || {
            helpers.running.lock().unwrap().is_empty()
        });
    }
}
