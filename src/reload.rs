//! Applies the config file whenever it is saved, so settings can be tried without restarting rustwm. The file's directory is watched rather than the file, because many editors save by writing a new file and renaming it over the old one.

use std::{ffi::OsString, fs, io, os::fd::AsFd, path::Path};

use inotify::{Inotify, WatchMask};
use smithay::{
    desktop::layer_map_for_output,
    output::Output,
    reexports::calloop::{Interest, Mode, PostAction, generic::Generic},
    wayland::compositor::with_states,
};
use tracing::{info, warn};

use crate::{
    config::{self, Config},
    config_edit,
    handlers::set_preferred_scale,
    keymap, output_config,
    state::{State, xkb_config},
    udev,
};

/// A save in place ends with `CLOSE_WRITE`, and a save by renaming a new
/// file over the old one (as editors and `rustwm config set` do) with
/// `MOVED_TO`.
const WATCH_MASK: WatchMask = WatchMask::CLOSE_WRITE.union(WatchMask::MOVED_TO);

/// Watches the directory of `path` and, when `path` is a symlink, that of the
/// file it leads to, which is the one that is written. Returns the names of
/// the two files. Watching a directory again changes nothing.
fn watch_file(inotify: &Inotify, path: &Path) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for path in [path, &config_edit::real_path(path)] {
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
            inotify.watches().add(dir, WATCH_MASK)?;
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

impl State {
    pub fn watch_config(&mut self) {
        if let Err(err) = self.try_watch_config() {
            warn!(%err, "cannot watch the config file; changes apply after a restart");
        }
    }

    fn try_watch_config(&mut self) -> io::Result<()> {
        let Some(path) = config::path() else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut inotify = Inotify::init()?;
        let mut names = watch_file(&inotify, &path)?;
        let fd = inotify.as_fd().try_clone_to_owned()?;
        let mut buffer = [0; 4096];
        self.loop_handle
            .insert_source(
                Generic::new(fd, Interest::READ, Mode::Level),
                move |_, _, state| {
                    let mut changed = false;
                    loop {
                        match inotify.read_events(&mut buffer) {
                            Ok(events) => {
                                changed |= events
                                    .into_iter()
                                    .any(|e| names.iter().any(|name| e.name == Some(name)))
                            }
                            Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                            Err(err) => return Err(err),
                        }
                    }
                    if changed {
                        // The link may lead to another file now.
                        if let Ok(new) = watch_file(&inotify, &path) {
                            names = new;
                        }
                        state.reload_config();
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|err| io::Error::other(err.error))?;
        Ok(())
    }

    fn reload_config(&mut self) {
        let Some(config) = Config::read() else {
            warn!("keeping the current settings");
            return;
        };
        if config == self.config {
            return;
        }
        let old = std::mem::replace(&mut self.config, config);
        if old.input != self.config.input {
            udev::reconfigure_input(self);
        }
        if old.keyboard != self.config.keyboard {
            self.reconfigure_keyboard();
        }
        if old.output != self.config.output {
            let heads = self.output_heads();
            let connected: Vec<String> = heads.into_iter().map(|head| head.name).collect();
            output_config::follow_config(
                &mut self.output_overrides,
                &connected,
                &old.output,
                &self.config.output,
            );
            self.apply_output_layout(&[]);
            if self.config.output.reconnect_wait_ms == 0 {
                self.reconnects.clear();
            }
        }
        if old.panel.command != self.config.panel.command
            || old.panel.position != self.config.panel.position
            || old.panel.mode != self.config.panel.mode
        {
            info!("panel command, position and mode apply after a restart");
        }
        if old.notifications != self.config.notifications {
            info!("the notifications command applies after a restart");
        }
        if old.battery != self.config.battery {
            info!("the battery command applies after a restart");
        }
        if old.lock != self.config.lock {
            self.schedule_idle_fade();
        }
        if old.night_light != self.config.night_light {
            self.night_light_config_changed();
        }
    }

    fn reconfigure_keyboard(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let config = &self.config.keyboard;
        keyboard.change_repeat_info(config.repeat_rate, config.repeat_delay);
        let names = keymap::resolve(config);
        match keyboard.set_xkb_config(self, xkb_config(&names)) {
            Ok(()) => info!(?names, "keyboard layout set"),
            Err(err) => warn!(
                ?names,
                ?err,
                "invalid keyboard layout; keeping the current one"
            ),
        }
    }

    /// Tells every surface on `output` its new scale and lays windows and layer surfaces out again for the new logical size.
    pub fn output_rescaled(&mut self, output: &Output) {
        self.cancel_screenshot_overlay();
        let scale = output.current_scale().fractional_scale();
        for window in self.windows.iter().filter(|w| &w.output == output) {
            window.follow_output_scale();
        }
        let layers = layer_map_for_output(output)
            .layers()
            .cloned()
            .collect::<Vec<_>>();
        for layer in layers {
            layer.with_surfaces(|_, states| set_preferred_scale(states, scale));
        }
        if let Some(lock) = self.lock_surface(output) {
            with_states(lock.wl_surface(), |states| {
                set_preferred_scale(states, scale)
            });
        }
        layer_map_for_output(output).arrange();
        self.relayout_output(output);
        // A smaller mode or a rotation could leave them outside the output.
        self.centre_floating(output);
    }
}

#[cfg(test)]
mod tests {
    use inotify::EventMask;

    use super::*;
    /// A symlinked `config.toml` has its target replaced, in another
    /// directory and under another name.
    #[test]
    fn config_set_through_a_symlink_is_seen_by_the_watcher() {
        let dir = std::env::temp_dir().join(format!("rustwm-watch-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("dotfiles")).unwrap();
        fs::create_dir_all(dir.join("config")).unwrap();
        fs::write(dir.join("dotfiles/rustwm.toml"), "").unwrap();
        let link = dir.join("config/config.toml");
        std::os::unix::fs::symlink("../dotfiles/rustwm.toml", &link).unwrap();

        let mut inotify = Inotify::init().unwrap();
        let names = watch_file(&inotify, &link).unwrap();
        assert_eq!(names, ["config.toml", "rustwm.toml"]);
        config_edit::edit_file(&link, |text| config_edit::set(text, "osd.enabled", "false"))
            .unwrap();

        let mut buffer = [0; 4096];
        let seen = inotify
            .read_events(&mut buffer)
            .unwrap()
            .any(|event| names.iter().any(|name| event.name == Some(name)));
        assert!(seen);
        fs::remove_dir_all(dir).unwrap();
    }

    /// `rustwm config set` replaces the file by renaming; the watcher must
    /// see that as a change to `config.toml`.
    #[test]
    fn config_set_is_seen_by_the_watcher() {
        let dir = std::env::temp_dir().join(format!("rustwm-watch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, "[osd]\nenabled = true\n").unwrap();

        let mut inotify = Inotify::init().unwrap();
        inotify.watches().add(&dir, WATCH_MASK).unwrap();
        config_edit::edit_file(&path, |text| config_edit::set(text, "osd.enabled", "false"))
            .unwrap();

        let mut buffer = [0; 4096];
        let events: Vec<(String, EventMask)> = inotify
            .read_events(&mut buffer)
            .unwrap()
            .map(|event| {
                let name = event.name.map(|name| name.to_string_lossy().into_owned());
                (name.unwrap_or_default(), event.mask)
            })
            .collect();
        let config: Vec<&EventMask> = events
            .iter()
            .filter(|(name, _)| name == "config.toml")
            .map(|(_, mask)| mask)
            .collect();
        assert_eq!(config, [&EventMask::MOVED_TO], "{events:?}");
        fs::remove_dir_all(dir).unwrap();
    }
}
