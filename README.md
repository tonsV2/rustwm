# rustwm

A minimal, keyboard-driven Wayland compositor for Fedora, built on [Smithay](https://github.com/Smithay/smithay).

Every app opens full screen. Snap windows to halves and quarters from the keyboard, switch with Alt+Tab, group snapped windows so they come into view together, and tap Super for an overview with window previews and a search for apps and files. It keeps what I use from GNOME and leaves out the rest.

## Install

```sh
sudo dnf install cargo mesa-libEGL-devel libxkbcommon-devel wayland-devel libseat-devel libinput-devel mesa-libgbm-devel libdrm-devel systemd-devel
sudo dnf install waybar network-manager-applet mako swaylock swayidle wlopm grim slurp xdg-desktop-portal-wlr brightnessctl plocate xwayland-satellite upower python3-gobject gtk4 libadwaita
make
sudo make install
```

Log out and pick "rustwm" from the gear menu on the login screen. Run `make && sudo make install` again after pulling, which also updates `rustwmctl`, the panel's night light client; `sudo make uninstall` removes it. To try it first in a window inside your current session, run `scripts/nested.sh`.

## Keys

| Keys | Action |
| --- | --- |
| `Super` (tap) | Overview: window previews and search |
| `Super` (two quick taps) | Overview of the desktops, to pick one |
| `Alt+Tab` | Switch window, most recently used first; click a thumbnail to pick it |
| `Super+arrow` | Snap to a half; two arrows with Super held snap to a quarter; the same arrow again goes back to full screen |
| `Super+g` / `Super+Shift+g` | Group the snapped windows on screen / take the focused window out of its group |
| `Super+Tab` / `Super+Shift+Tab` | Next / previous window in the group |
| `Ctrl+Super+Left` / `Ctrl+Super+Right` | Show the previous / next desktop |
| Three-finger swipe left / right / up / down | Next desktop / previous desktop / open the overview / close it |
| `Super+1` … `Super+9` / `Super+Shift+1` … `Super+Shift+9` | Show desktop 1 to 9 / move the window to that desktop |
| `Super+Shift+Left` / `Super+Shift+Right` | Move the window to the monitor on that side |
| `Super+p` | Pin the window to every desktop, or unpin it |
| `Super+Return` / `Super+f` / `Super+b` | Terminal / file manager / browser |
| `Super+q` or `Alt+F4` | Close the window |
| `Super+h` | Minimize the window; the overview and Alt+Tab bring it back |
| `Super+l` | Lock the screen |
| `Super+n` | Night light off (at night) or on (by day) until morning |
| `Print` / `Super+Shift+s` | Freeze the screen and select an area, a screen or a window to save and copy to the clipboard / start with an area |
| `Shift+Print` / `Alt+Print` | Screenshot of the screen / of the focused window, saved and copied to the clipboard |
| `Super+Escape` | Take the shortcuts back from a virtual machine or remote desktop window, or give them to it again |
| `Ctrl+Alt+Backspace` | Quit rustwm |

The brightness and volume keys work too; the volume keys keep your left/right balance.

## Configuration

Search for "rustwm Settings" in the overview to change the common settings in a window. For everything else, copy [resources/config.toml](resources/config.toml) to `~/.config/rustwm/config.toml`. Saving it applies the change right away; `rustwm config set input.natural_scroll true` changes a setting from the command line. See [docs/configuration.md](docs/configuration.md) for every setting.

## More

- [Using rustwm](docs/usage.md): the overview, night light, locking, notifications, battery warnings, screenshots and screen sharing
- [Configuration](docs/configuration.md): settings, default apps, dark style
- [Development](docs/development.md): building, running nested or from a console, the D-Bus session
- [Code layout](docs/code-layout.md)
- Planned features and bugs are tracked in [GitHub issues](https://github.com/tonsV2/rustwm/issues)

## Known limitations

- Only monitors connected to the primary GPU are used.
- An app whose minimum size is larger than its slot draws past the slot's edge.
- X11 apps need `xwayland-satellite`. rustwm sets `_JAVA_AWT_WM_NONREPARENTING=1` for every app in the session, so Java apps fill their window; JetBrains IDEs can run on Wayland with `-Dawt.toolkit.name=WLToolkit` (Help → Edit Custom VM Options).
