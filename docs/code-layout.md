# Code layout

| File | Contents |
| --- | --- |
| `src/layout.rs` | Layout geometry and snap rules (no Smithay, unit tested) |
| `src/focus.rs` | Most-recently-used focus history and Alt+Tab (no Smithay, unit tested) |
| `src/group.rs` | Window groups: which windows belong together (no Smithay, unit tested), grouping, raising and cycling |
| `src/desktops.rs` | The nine desktops: which desktop each window is on, and the focus history and stacking order of those not shown (no Smithay, unit tested); switching desktop, and moving and pinning windows |
| `src/minimize.rs` | Minimizing windows with their dialogs, and restoring them when they are focused or picked |
| `src/keyboard.rs` | Keybinding state machine, including the Super tap (no Smithay, unit tested) |
| `src/keymap.rs` | Picks the keyboard layout: config, `XKB_DEFAULT_*`, then the system keyboard; checks that it exists |
| `src/outputs.rs` | Where the monitors go next to each other, and keeping the pointer on them (no Smithay, unit tested) |
| `src/output_config.rs` | Checks what display tools ask of the monitors and turns it into overrides of the config file (no GPU calls, unit tested) |
| `src/output_layout.rs` | Applies the config file and those overrides to the monitors, on every backend |
| `src/edid.rs` | The monitor's make, model and serial number from its EDID (unit tested) |
| `src/reconnect.rs` | Which windows go back to a monitor that was disconnected for a moment, and recognising it (no Smithay, unit tested) |
| `src/state.rs` | Compositor state and focus/layout plumbing |
| `src/window.rs` | Managed window and its configure logic |
| `src/input.rs` | Routes input events to bindings and clients |
| `src/swipe.rs` | Three-finger touchpad swipes: recognising one and what it does (no Smithay, unit tested) |
| `src/handlers/` | Smithay protocol handlers (compositor, xdg-shell, layer-shell, seat, clipboard, session lock, idle, output power, virtual keyboard and pointer, ...); `wlr_foreign_toplevel.rs` lists the windows for taskbars and carries out what they ask, `ext_workspace.rs` does the same with the desktops for panels, and `output_management.rs` speaks to display tools such as kanshi |
| `src/fade.rs` | The screen fading to black before the lock and back on input |
| `src/switcher.rs` | Alt+Tab switcher: thumbnails, icons and text (fontdue, font from fontconfig) |
| `src/overview.rs` | The Super tap overview: window previews, date, and the application and file search |
| `src/system.rs` | The overview's system actions: Suspend, Log Out, Restart and Power Off, their keywords and which are offered (no Smithay, unit tested) |
| `src/logind.rs` | Asks logind through `busctl` on a thread whether it can suspend, restart and power off, which programs block a shutdown, and to do it |
| `src/end_session/` | The Log Out, Restart and Power Off dialog: state machine (`machine.rs`, no Smithay, unit tested), drawing (`draw.rs`) and its timers, input and rendering (`mod.rs`) |
| `src/apps.rs` | Application names and icons from desktop files and icon themes, and the list of installed applications |
| `src/icon.rs` | The icon a window sets for itself, and picking between it and its application's (no Smithay, unit tested); `src/handlers/toplevel_icon.rs` copies it from the client |
| `src/session.rs` | The environment of started apps, the D-Bus session bus and the systemd graphical session |
| `src/xwayland.rs` | Starts xwayland-satellite for X11 apps |
| `src/commands.rs` | Runs the brightness and volume key commands |
| `src/capture/` | Screen capture protocols (wlr-screencopy, ext-image-copy-capture) for screenshots and sharing the screen or a window; drawn in `src/handlers/capture.rs`, with the window list in `src/handlers/foreign_toplevel.rs` |
| `src/screenshot/` | The screenshots rustwm takes itself: encoding them and the notification (`mod.rs`), the directory and file names (`file.rs`), pasting them from the clipboard (`clipboard.rs`), and the overlay to select an area, a screen or a window: selecting (`machine.rs`, no Smithay, unit tested), how far held arrow keys move the area (`glide.rs`, no Smithay, unit tested), drawing and geometry (`draw.rs`, no Smithay, unit tested) and its input and rendering (`overlay.rs`); drawn in `src/handlers/capture.rs` |
| `src/share_picker.rs` | The picker of what to share, drawn with the switcher's grid: its choices (unit tested), input, and answering the program that asked |
| `src/osd.rs` | On-screen indicator: the level after a brightness or volume key, and the desktops after a switch |
| `src/reload.rs` | Applies the config file again when it is saved |
| `src/config_edit.rs` | `rustwm config get\|set\|unset\|path`: reads and edits `config.toml` keeping its formatting (`toml_edit`), checks it with `Config::parse` and replaces it atomically (no Smithay, unit tested); the arguments are parsed in `src/main.rs` |
| `resources/rustwm-settings` | The settings window (Python, GTK 4 and libadwaita), which reads and writes through `rustwm config`; its logic is tested in `tests/test_rustwm_settings.py` |
| `src/panel.rs` | Starts the panel, slides it in and out in auto-hide mode and lays windows out beside it while it shows |
| `src/layer_popup.rs` | Tooltips and menus of the panel and other layer surfaces in front of the overview: drawing them, and a menu's hold on the input |
| `src/winit.rs` | Nested backend, and drawing a frame of an output, shared with the headless backend |
| `src/headless.rs` | Headless backend for tests: offscreen rendering on the render node, outputs from `RUSTWM_HEADLESS_OUTPUTS` |
| `src/udev.rs` | Hardware backend: session, GPU, monitors, libinput, rendering |
| `src/screens.rs` | What the hardware backend decides about its monitors: which display controller each gets, and when each is drawn (no GPU calls, unit tested) |
| `src/cursor.rs` | Cursor images from the theme for the hardware backend |
| `src/night_light/` | The night light: colour temperature to gamma ramps, the sun's position and the schedule (no Smithay, unit tested), and the timer that applies it |
| `src/control.rs` | The control socket the panel uses to show and toggle the night light and `rustwm-share-chooser` to ask what to share, and the headless backend's scripted input and `test state` |
| `src/ipc.rs`, `src/lib.rs` | What the control socket, `rustwmctl` and `rustwm-share-chooser` share: the socket's path, the requests and answers and their parsing, matching a pick to the portal's list, and the test key names (unit tested) |
| `src/bin/rustwmctl.rs` | `rustwmctl night-light toggle\|status` and `rustwmctl test ...`, the control socket's client |
| `src/bin/rustwm-share-chooser.rs` | The chooser `xdg-desktop-portal-wlr` runs: passes its question to the share picker and prints the chosen line |
| `src/gamma.rs` | Writes the night light into the display controller's gamma table (hardware backend only) |
| `examples/window_icon.rs` | A test client whose window sets its icon as pixels, then by name, then none |
| `examples/workspaces.rs` | A test client that prints the desktops rustwm lists for panels, or switches to one |
