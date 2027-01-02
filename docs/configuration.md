# Configuration

Settings live in `~/.config/rustwm/config.toml`. Copy [resources/config.toml](../resources/config.toml) there as a starting point. Everything is optional. Saving the file applies it right away: pointer and touchpad settings, the keyboard layout and repeat, the outputs' scale and position, commands, the level and desktop indicators and the night light. Changing a monitor's scale also replaces the one set for it by a [display tool](usage.md#display-tools) such as `kanshi`, and changing the position of a connected monitor replaces the positions a tool set for all of them. A file with a mistake is reported in the log and the current settings stay. The panel's `command`, `position` and `mode`, `notifications.command`, `battery.command` and `[autostart]` apply the next time rustwm starts.

| Setting | Default | Meaning |
| --- | --- | --- |
| `output.scale` | guessed from pixel density | Output scale, e.g. `1.25` |
| `output.monitor.<name>.scale` | `output.scale` | The scale of the monitor on one connector, e.g. `[output.monitor.DP-1]`. The log names each connector when it is used (`output added output="DP-1"`), and `ls /sys/class/drm` lists them all, as `card1-DP-1` |
| `output.monitor.<name>.x`, `y` | in a row, a built-in panel first, then by name | Where that monitor's top left corner is relative to the others', in logical pixels (pixels divided by the scale). Set both; from the command line with `rustwm config set output.monitor.DP-1 '{ x = 0, y = 0 }'`. Monitors without a position go to the right, and if two overlap, or one touches none of the others along an edge, all go in the row |
| `output.reconnect_wait_ms` | `10000` | How long after a monitor is disconnected its windows still go back to it when it returns, in milliseconds. `0`: they stay on the monitor they moved to |
| `input.pointer_speed` | `0.0` | Pointer acceleration, `-1.0` to `1.0` |
| `input.natural_scroll` | `false` | Touchpad content follows the fingers |
| `input.tap_to_click` | `true` | Tap the touchpad to click |
| `input.click_method` | `"fingers"` | `"fingers"`: pressing the touchpad with two fingers right-clicks, three middle-clicks. `"areas"`: the bottom-right corner right-clicks |
| `keyboard.layout`, `variant`, `model`, `options` | the system keyboard (`localectl`) | XKB keymap, e.g. `layout = "us,dk"`, `options = "grp:alt_shift_toggle"` |
| `keyboard.repeat_delay`, `repeat_rate` | `500`, `25` | Milliseconds before a held key repeats, and repeats per second |
| `commands.brightness_up`, `brightness_down` | `brightnessctl -e -n1 set +5%`, `… 5%-` | Brightness keys |
| `commands.volume_up`, `volume_down`, `volume_mute` | `rustwm-volume up 5`, `rustwm-volume down 5`, `wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle` | Volume keys |
| `commands.mic_mute` | `wpctl set-mute @DEFAULT_AUDIO_SOURCE@ toggle` | Microphone mute key |
| `commands.terminal` | `rustwm-terminal` | Terminal for `Super+Return` |
| `commands.file_manager` | `xdg-open "$HOME"` | File manager for `Super+f` |
| `commands.browser` | `gtk-launch "$(xdg-settings get default-web-browser)"` | Browser for `Super+b` |
| `commands.lock` | `swaylock -f -c 000000 --indicator-idle-visible` | Screen locker for `Super+l` |
| `screenshot.directory` | `Screenshots` in the pictures directory (`$XDG_PICTURES_DIR`, else `xdg-user-dir PICTURES`), or else `~/Pictures/Screenshots` | Where screenshots are saved. `~` or `$HOME` at the start is your home directory. Created if missing |
| `lock.fade_ms` | `10000` | How long the screen takes to fade to black before an idle timeout longer than that, such as swayidle's lock, fires, in milliseconds. `0` leaves the screen as it is until the lock |
| `osd.enabled` | `true` | Show the brightness and volume level after a key press; turn off if you run your own indicator (swayosd, wob) |
| `osd.desktops` | `true` | Show the desktops in use and which one is shown for a second after switching desktop, on every monitor. Separate from `osd.enabled` |
| `autostart.commands` | none | Commands started once rustwm is ready, such as swayidle; they stop when rustwm exits |
| `panel.position` | `"top"` | `"top"` or `"bottom"` |
| `panel.mode` | `"auto-hide"` | `"auto-hide"`: slides in when the pointer touches the panel's screen edge and out again after it leaves, pushing the windows aside while it shows. `"always"`: always shown, windows laid out beside it |
| `panel.command` | `rustwm-panel` | The bar to start; `""` for no panel. `rustwm-panel` runs Waybar with the config in `resources/waybar/`, or `~/.config/rustwm/waybar/` if you copy it there. The command gets the name of the first monitor in `RUSTWM_PANEL_OUTPUT` and is started again when another one becomes the first; a copied Waybar config needs the line `"output": "@OUTPUT@"`, or its bar shows on every monitor |
| `panel.hide_delay_ms` | `1000` | In auto-hide mode, how long the panel stays after the pointer leaves it, in milliseconds |
| `panel.slide_in_ms`, `slide_out_ms` | `200`, `200` | In auto-hide mode, how long the panel takes to slide in and out, in milliseconds. `0` moves it at once |
| `panel.namespace` | `"waybar"` | The layer-shell namespace of the bar's surface, for auto-hide with another bar |
| `notifications.command` | `rustwm-notifications` | The notification daemon to start; `""` for none. `rustwm-notifications` runs mako with the config in `resources/mako/`, or `~/.config/rustwm/mako/` if you copy it there |
| `battery.command` | `rustwm-battery 20 10 5` | The battery watcher to start; `""` for none. `rustwm-battery` sends a notification each time the battery, while discharging, falls to one of the given percentages, the lowest as a critical one that stays until dismissed. The panel's battery module turns yellow at 20% and red at 10% (`states` in `resources/waybar/config.jsonc`); keep the two in step |
| `switcher.wrap` | `true` | Whether the Alt+Tab switcher wraps windows onto more rows, shrinking the thumbnails when even those are not enough, so every window shows at once. `false` keeps one row of full-size thumbnails that scrolls |
| `overview.file_search` | `plocate -i -- "$HOME/" "$1" \| grep -v '/\.' \| head -20` | What the overview's search runs to find files, with `sh -c` and the typed text as `$1`, one path per line. The default searches the plocate database (updated daily by `plocate-updatedb.timer`) under your home directory, leaving out hidden directories. `""` searches applications only |
| `overview.hot_corner` | `true` | Open or close the overview when the pointer reaches the screen's top left corner, as in GNOME, except over a full screen window |
| `night_light.enabled` | `false` | Tint the screen warm at night, on the schedule below |
| `night_light.temperature` | `2700` | The colour temperature at night in Kelvin, from `1000` (warmest) to `6500` (no tint) |
| `night_light.schedule` | `"fixed"` | `"fixed"`: night from `from` to `to`. `"sunset"`: night follows the sun at `latitude` and `longitude` |
| `night_light.from`, `to` | `"20:00"`, `"06:00"` | When the fixed schedule's night starts and ends, local time `"HH:MM"`. Equal times mean never night |
| `night_light.transition_minutes` | `60` | How long the fixed schedule takes to warm up before `from` and to cool down before `to`; `0` switches at once |
| `night_light.latitude`, `longitude` | none | Where you are, for the sunset schedule: degrees north and east, negative for south and west. Set both or neither |

The sunset schedule needs no network or location service: the sun's position is worked out from the clock and `latitude` and `longitude`. The screen starts warming when the sun is 3° above the horizon and is fully warm once it is 6° below, and the same in reverse in the morning. Without a location it falls back to `from` and `to`, with a warning in the log. Near the poles in summer or winter the night light stays off or on all day.

## Settings window

"rustwm Settings" in the overview (`rustwm-settings`) changes the output scale, night light, mouse and touchpad, keyboard, panel, brightness and volume level, desktop indicator and a few more settings as you move the controls. Settings that apply after a restart say so. A value rustwm does not accept is not written: the control goes back to the value in the file and the reason shows beside it. Changes made to `config.toml` elsewhere show up in the window, and everything it does not manage, comments included, stays as it is.

The scale is that of the monitor the window is on: its own (`output.monitor.<name>.scale`) if the file sets one or several monitors are connected, and `output.scale` otherwise. "Automatic scale" removes both. The window asks whether to keep a new scale and goes back to the old one after 15 seconds without an answer. Monitor positions, commands, `[autostart]` and the night light's schedule and location are only in the file.

The window needs `python3-gobject`, `gtk4` and `libadwaita`.

## From the command line

`rustwm` with arguments changes `config.toml` instead of starting the compositor, for scripts and settings programs:

| Command | What it does |
| --- | --- |
| `rustwm config get` | Prints every setting as `section.key = value`, marked `# set` when the file sets it and `# default` otherwise |
| `rustwm config get --json` | The same as JSON: `{"settings": {...}, "in_file": ["input.natural_scroll", ...], "warnings": {...}}`. `settings` has every key with its effective value (`null` for an unset `output.scale` or keyboard field); `in_file` lists the keys the file sets, so a program can tell "automatic" from a value that happens to equal the default. `warnings` says what is odd about a value rustwm accepts, by key: a keyboard layout that does not exist or types no Latin letters |
| `rustwm config set <key> <value>` | Sets `<key>`, written as in the table above (`input.natural_scroll`, `keyboard.layout`), to `<value>`, a TOML value: `true`, `1.25`, `"us"` (strings need the quotes, so in a shell `'"us"'`) |
| `rustwm config unset <key>` | Removes the key, so it goes back to its default |
| `rustwm config path` | Prints where `config.toml` is |

`set` and `unset` change only the value they are given: comments, blank lines, the order of keys and settings the command knows nothing about stay as they were, whether the file uses `[input]` tables, dotted keys (`input.natural_scroll = true`) or inline tables (`input = { natural_scroll = true }`). A missing section, file or directory is created. In `[section]` tables the comment lines above a removed key stay; a table left empty goes too, unless it holds a comment or comment lines follow its header. A file with `\r\n` line endings keeps them. The result is checked as rustwm checks the file when it loads it, so a typo in a key, a wrong type or an out of range value (such as `night_light.temperature = 500`) is printed and the file is not touched. The new file replaces the old one in one step (it is written next to it and renamed over it), so rustwm applies it at once and never reads half a file; a read-only `config.toml` is refused. A symlinked `config.toml` has its target replaced.

Commands run with `sh -c`, so quoting, `&&` and `$HOME` work as in a terminal. An empty command (`""`) passes the key on to the focused application.

`resources/rustwm-volume` scales every channel of the default speaker by the same factor, so a left/right balance set in the sound settings survives the volume keys (`wpctl set-volume` would set all channels to one level). It stops one step above silence and mutes there instead, since at 0% the balance is lost. `rustwm-session` puts the directory holding it on `PATH`.

Each keyboard field without a setting comes from its `XKB_DEFAULT_*` variable, or else from the system keyboard (`localectl set-x11-keymap dk`, also chosen during installation). A layout that does not exist is refused by `rustwm config set`; written in the file by hand, it is logged and replaced by `us` at startup, or by the layout in use when the file is saved while rustwm runs.

## Default apps

Apps started by rustwm get `XDG_CURRENT_DESKTOP=rustwm`. GNOME's default apps (Loupe for images, Papers for PDFs, Text Editor, ...) live in `gnome-mimeapps.list`, which GIO only reads under GNOME, so without it Files opens images in whichever app claims them first. Point rustwm at GNOME's list:

```sh
mkdir -p ~/.local/share/applications
ln -s /usr/share/applications/gnome-mimeapps.list ~/.local/share/applications/rustwm-mimeapps.list
```

Choices you made yourself in `~/.config/mimeapps.list` (Open With → Set as default) still come first.

GNOME Settings starts from the overview, and its Sound, Bluetooth, Wi-Fi and similar panels work. The Bluetooth panel and the airplane mode switches need `gsd-rfkill` from gnome-settings-daemon, which GNOME only starts in its own session, so rustwm starts it and stops it on exit; without gnome-settings-daemon installed, Settings shows no Bluetooth panel. Its display, mouse and keyboard panels configure GNOME's compositor, not rustwm; use rustwm Settings or `config.toml` for those. Settings that apps read themselves (dark style, fonts, text size) are stored in dconf and apply from either.

## Dark style

Apps follow the dark style in `org.gnome.desktop.interface color-scheme`, set from GNOME or with:

```sh
gsettings set org.gnome.desktop.interface color-scheme prefer-dark
```

GTK4, libadwaita, Firefox, Chromium and Electron apps and Qt 6 read it through the desktop portal, which only runs in a graphical session (see [D-Bus bus and keyring](development.md#d-bus-bus-and-keyring)). GTK3 apps ignore it, in GNOME too, and only change with their theme: `gsettings set org.gnome.desktop.interface gtk-theme Adwaita-dark`, or `adw-gtk3-dark` from the `adw-gtk3-theme` package for the libadwaita look.

Flatpak apps do not see the themes installed on the host, so a GTK3 or Electron app from Flathub (Signal, for example) falls back to the light Adwaita until the theme is installed as a Flatpak extension too:

```sh
flatpak install flathub org.gtk.Gtk3theme.adw-gtk3 org.gtk.Gtk3theme.adw-gtk3-dark
```

## Environment variables

| Variable | Purpose |
| --- | --- |
| `RUST_LOG` | Log filter, default `info,smithay=warn`. `RUST_LOG=rustwm=debug` shows window placement |
| `XKB_DEFAULT_LAYOUT`, `XKB_DEFAULT_VARIANT`, `XKB_DEFAULT_MODEL`, `XKB_DEFAULT_OPTIONS` | Keyboard layout when `config.toml` sets none, e.g. `XKB_DEFAULT_LAYOUT=dk` |
| `XCURSOR_THEME`, `XCURSOR_SIZE` | Cursor theme and size on the hardware backend |
