# Development

See [code-layout.md](code-layout.md) for where things live in `src/`.

## Dependencies

Fedora, for building and running nested:

```sh
sudo dnf install cargo rust rustfmt clippy mesa-libEGL-devel libxkbcommon-devel wayland-devel foot
```

The hardware backend also needs:

```sh
sudo dnf install libseat-devel libinput-devel mesa-libgbm-devel libdrm-devel systemd-devel
```

The programs rustwm starts for the panel, locking, notifications and so on are listed in the [README](../README.md#install).

## Build and test

```sh
cargo build
cargo test        # layout, focus history and keybinding logic
cargo clippy --all-targets
python3 tests/test_rustwm_settings.py  # the settings window's logic
```

## Running nested

`scripts/nested.sh` opens rustwm in a window inside your normal session. The log prints the socket name; start clients on it with `WAYLAND_DISPLAY=wayland-1 foot`. Closing the window stops the compositor.

GNOME uses Super, Alt+Tab and Super+arrows for itself, so on GNOME the script clears those shortcuts while rustwm runs and restores them on exit. If the script is killed hard (`kill -9`), restore them by hand:

```sh
gsettings reset org.gnome.mutter overlay-key
gsettings reset org.gnome.desktop.wm.keybindings switch-windows
gsettings reset org.gnome.desktop.wm.keybindings switch-applications
gsettings reset org.gnome.desktop.wm.keybindings maximize
gsettings reset org.gnome.desktop.wm.keybindings unmaximize
gsettings reset org.gnome.mutter.keybindings toggle-tiled-left
gsettings reset org.gnome.mutter.keybindings toggle-tiled-right
```

## Testing headless

`scripts/headless.sh` runs rustwm with no window, monitor or input device: it draws offscreen on the GPU's render node and takes input only from its control socket. Nothing of it shows in the session you run it from, so scripts and agents can drive it while you keep working, even when that session is rustwm itself. It runs on a private D-Bus bus, with `XDG_CONFIG_HOME` pointing at a temporary directory that it removes on exit. Screenshots go to `Pictures/Screenshots` in there: the default config sets `screenshot.directory` to it, and `XDG_PICTURES_DIR` and a scratch `user-dirs.dirs` point there for a `RUSTWM_TEST_CONFIG` without one. Arguments go to `cargo run`.

- `RUSTWM_TEST_CONFIG=<file>` uses that config instead of the default, which has a US keyboard and no panel, notifications, battery watcher, autostart, hot corner, file search, lock fade or night light.
- `RUSTWM_HEADLESS_OUTPUTS` lists the outputs as `WIDTHxHEIGHT[@SCALE]`, comma-separated; the default is `1920x1080@1`. They are named `HEADLESS-1`, `HEADLESS-2` and so on, and arranged as monitors are. Each also has a 1280x720 mode for display tools to switch to.
- `RUSTWM_BACKEND=headless|nested|hardware` picks the backend for any run; the script sets `headless`.

The log names the socket (`ready; run clients with WAYLAND_DISPLAY=wayland-2`). Every client and `rustwmctl` call needs `WAYLAND_DISPLAY` set to it: with the inherited value they act on the session you are sitting in. The test requests are refused there anyway; rustwm only accepts them on the headless backend.

| Request | Effect |
| --- | --- |
| `rustwmctl test key <key> [press\|release\|tap]` | A key, through the same bindings as a keyboard; `tap` (the default) presses and releases it. `<key>` is `super alt ctrl shift tab esc enter space backspace delete left right up down home end print`, `f1` to `f12`, `a` to `z`, `0` to `9`, or an evdev key code |
| `rustwmctl test pointer <x> <y>` | Moves the pointer to a logical position |
| `rustwmctl test button left\|right\|middle [press\|release\|click]` | A mouse button; `click` is the default |
| `rustwmctl test scroll <dy>` | Scrolls the wheel vertically, 15 to a notch |
| `rustwmctl test swipe <fingers> <dx> <dy>` | A whole touchpad swipe, right and down being positive; one with three fingers counts from a distance of 100 |
| `rustwmctl test output add <width>x<height>[@<scale>]` | Plugs in a monitor, under the first free name |
| `rustwmctl test output remove <name>` | Unplugs a monitor, on or off |
| `rustwmctl test state` | One line of JSON: `outputs`, `outputs_off` (the names of those a display tool turned off), `windows` (id, app id, title, minimized, desktop, pinned, layout, geometry, output, group, the name and image sizes of the icon it set for itself, and its `toplevel` identifier in ext-foreign-toplevel-list), `focus`, `desktop` (the current one), `history` (its windows, most recently used first), `keyboard_focus`, `overview` (with the desktops shown and the highlighted one while it is zoomed out to them), `switching`, `locked`, `screenshot` (the overlay's mode, selected area and pointer toggle while it is open), `share_picker` (its output, heading, choices, the selected and the highlighted one, and whether it has `settled`, that is been on screen for the half second before anything can be shared, while it is open), `indicator` (`null` while hidden, `{"desktops": [1, 2, 5], "current": 2}` after a desktop switch, `{"level": 0.45}` after a brightness or volume key), `shortcuts_inhibited` and `pointer` |

Input requests answer `ok`. In `test state`, `edges` under `overview` has the neighbouring desktops shown at its sides, left first. For example:

```sh
scripts/headless.sh 2>headless.log &
export WAYLAND_DISPLAY=wayland-2      # from the "ready" line in headless.log
foot &
target/debug/rustwmctl test key super  # opens the overview
target/debug/rustwmctl test state      # ..."overview":{"open":true,"query":"",...}...
grim overview.png
kill %1
```

To open the share picker, give the chooser the lines the portal would, with the output names and `toplevel` identifiers from `test state`; it prints the picked line. The script also points `xdg-desktop-portal-wlr` at the checkout's chooser, for shares through the portal; run `cargo build` first, as the script builds only rustwm.

```sh
printf 'Monitor: HEADLESS-1 x\nWindow: foot (IDENTIFIER)\n' | target/debug/rustwm-share-chooser &
target/debug/rustwmctl test key tab
sleep 1    # until "settled" in test state
target/debug/rustwmctl test key enter
```

`cargo run --example window_icon` is a client whose window sets an icon as pixels, then one from the icon theme by name, then none, 5 seconds each.

`cargo run --example workspaces` is a client that prints the listed desktops, the current one in brackets, and the number of outputs every time they change. `--activate <n>` switches to a listed desktop instead and exits, `--no-commit` leaves out the commit that makes the switch happen, and `--late-outputs` binds the outputs only after the desktops.

To test the panel, give `RUSTWM_TEST_CONFIG` a config with `panel.command = "rustwm-panel"`. `rustwm-panel` writes the config it starts Waybar with to `$XDG_RUNTIME_DIR/rustwm/waybar.jsonc`, so set `XDG_RUNTIME_DIR` to a scratch directory of your own (mode 700) to leave the file of a session you are sitting in alone.

Use the checkout's `target/debug/rustwmctl`, which knows the test requests, rather than an older installed one. xwayland-satellite starts as usual on a free X display, so X11 apps can be tested too; it stops with rustwm.

## Running on the hardware

rustwm picks its backend automatically: inside a desktop session (`WAYLAND_DISPLAY` or `DISPLAY` set) it runs nested, otherwise it takes over the screen. `RUSTWM_BACKEND` overrides the choice.

1. Switch to a free text console with `Ctrl+Alt+F3` and log in.
2. Run `./start.sh`. It builds a release binary and starts it through `resources/rustwm-session`, logging to `logs/rustwm.log` (the previous run's log is kept as `logs/rustwm.log.old`).
3. `Ctrl+Alt+Backspace` quits. `Ctrl+Alt+F2` (or whichever VT GNOME is on) switches back to your desktop while rustwm keeps running.

[Testing monitors](testing-monitors.md) is a checklist for trying changes to the hardware backend next to a running session.

The panel's night light module runs `rustwmctl` from `PATH`, the installed one, not the one `start.sh` built. Without it installed the module stays hidden; `sudo make install` installs it with rustwm.

Installed as a login session, rustwm logs to the journal instead: `journalctl -b _UID=$(id -u)`.

## D-Bus bus and keyring

`resources/rustwm-session` decides which D-Bus session bus rustwm runs on. `start.sh`, `scripts/nested.sh`, `scripts/headless.sh` and the login session all go through it.

- **Next to another graphical session** (GNOME on another VT, or nested inside it), **or headless**: rustwm gets a private bus from `dbus-run-session`. Single-instance apps (GTK apps, Ghostty) look for a running copy on the session bus, so on GNOME's bus their windows would open in GNOME. The keyring GNOME unlocked at login only answers on GNOME's bus, and the document portal must not get a second copy: it mounts at `$XDG_RUNTIME_DIR/doc`, the path Flatpak sandboxes and the file paths it hands to apps are built on, and a second portal there unmounts the shared one's mount when it exits, after which no Flatpak app starts (`bwrap: Can't find source path /run/user/1000/doc/by-app/...`) until `systemctl --user restart xdg-document-portal`. So the private bus runs with `resources/dbus/session.conf` (installed under `share/rustwm/dbus`), whose service files have D-Bus start `resources/rustwm-bus-relay` for `org.freedesktop.secrets` and `org.freedesktop.portal.Documents`. The relay owns the name on the private bus and passes calls through to the service on GNOME's bus. It needs `python3-gobject-base`, installed with GNOME. Without these files `rustwm-session` refuses to start a private bus. The document portal sees every relayed call as coming from the unsandboxed relay, so the relay passes on only harmless calls, such as asking where the portal is mounted, from sandboxed apps. On the private bus, Flatpak apps get files from the file chooser, but dragging or pasting files into or out of them does not work.
- **As the only graphical session** (from GDM, or a console while nobody is logged in to GNOME): rustwm uses the shared user bus, where PAM unlocked the keyring at a GDM login, and points the D-Bus and systemd activation environment (`WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP`, `XDG_SESSION_TYPE`, and with xwayland-satellite `DISPLAY` and `_JAVA_AWT_WM_NONREPARENTING=1`) at itself. It then starts `graphical-session.target` through its own `rustwm-session.target` (written to `$XDG_RUNTIME_DIR/systemd/user/`), which `xdg-desktop-portal` needs, and stops it on exit. On exit it also removes `_JAVA_AWT_WM_NONREPARENTING` from the systemd user manager, since no other desktop resets it and Java apps misbehave with it under a window manager that reparents. After a console login the keyring is still locked, and the first app that needs it asks to unlock it.

A second `gnome-keyring-daemon` on the private bus does not help: `--start` finds the running daemon through its control socket in `$XDG_RUNTIME_DIR/keyring/`, initialises that one and exits, and `--replace` would take the keyring away from GNOME.

## Protocols

xdg-shell (offering full screen and minimize in `wm_capabilities`), wlr-layer-shell, clipboard and primary selection, ext and wlr data control, linux-dmabuf, viewporter, fractional scale, single-pixel buffers, alpha modifier, content type, cursor shape, xdg-decoration (the compositor draws no decorations), xdg-activation, xdg-system-bell, xdg-dialog, xdg-toplevel-icon, ext-session-lock, ext-idle-notify, idle-inhibit, keyboard-shortcuts-inhibit, relative pointer, pointer constraints, security-context, wlr-output-power-management, wlr-output-management, virtual-keyboard, wlr-virtual-pointer, ext-foreign-toplevel-list, wlr-foreign-toplevel-management, ext-workspace, wlr-screencopy and ext-image-copy-capture. X11 apps run through [xwayland-satellite](https://github.com/Supreeeme/xwayland-satellite), which rustwm starts on a free display when it is installed.
