# Using rustwm

## Overview

A Super tap, or pushing the pointer into the screen's top left corner, shows what GNOME's overview shows without the dock and the app grid: the panel stays at the top, under it is a search field, and the open windows are laid out as live previews, most recently used first. The arrow keys, Tab or the pointer move the highlight; Return or a click brings that window to the front. Grouped windows share one preview, drawn as they sit on the screen, as in Alt+Tab; Return or a click brings the group forward, focusing the window in it used most recently. The highlighted preview has a round close button (×) at its top right corner; clicking it, or a middle click on any preview, asks its window to close, as `Super+q` does, or every window of a group, and the overview stays open. `Super+q` on a group's preview closes only its front window, the one used most recently. A window that asks to save first keeps its preview until it is gone, and its dialog shows up in the overview as a window of its own, even when the window is in a group. Typing searches the installed applications, and GNOME Settings' panels such as Sound or Displays, by name, generic name and keywords, and files through an outside command (`plocate` over your home directory by default, see `overview.file_search` in the [configuration](configuration.md)). Return or a click starts the highlighted application with `gio launch`, or opens the file with `xdg-open`. The search also finds Suspend, Log Out, Restart and Power Off (see [Leaving the session](#leaving-the-session)).

The search field edits like any text field, with a blinking caret: Left and Right move it, `Ctrl+Left` and `Ctrl+Right` by a word, Home and End to the ends, Backspace and Delete remove a character, `Ctrl+Backspace`, `Ctrl+w` and `Ctrl+Delete` a word, `Ctrl+u` the whole line. Escape clears the text, or closes the overview when there is none; another Super tap (unless it comes [right after the first](#all-desktops)) or a trip to the top left corner closes it too. On a touchpad, a three-finger swipe up opens the overview and one down closes it, whatever `input.natural_scroll` is. The corner fires once each time the pointer gets there, and again only after the pointer has gone a little way off, so resting or jiggling in it does not keep toggling. It does nothing while a mouse button is held, so dragging a window into it is safe, nor over a full screen window such as a video; `overview.hot_corner = false` in the [configuration](configuration.md) turns it off. Held keys repeat at the keyboard's repeat rate, so holding Down walks the results. While the overview is open, no key reaches a window; the brightness and volume keys, `Ctrl+Alt+Backspace` and the virtual terminal keys still work, and so do the Super shortcuts. The app launchers (`Super+Return`, `Super+f`, `Super+b`, `Super+l`, `Super+Shift+s`) and `Super+1`…`9` close the overview first. The window shortcuts (`Super+arrows`, `Super+q`, `Super+h`, `Super+p`, `Super+g`, `Super+Shift+g`, `Super+Shift+1`…`9`) act on the highlighted window rather than the focused one, on a group's preview its front window, the one used most recently, and leave the overview open; snapping or grouping a window also brings it to the front, and back if it was minimized, as the focused window is on the desktop; with a search result highlighted they do nothing.

The panel works as usual while the overview is open: its tooltips, such as the clock's calendar, and its menus, such as a tray icon's, show in front of the overview. An open menu takes the keys, so the arrow keys, Return and Escape work in it rather than in the overview; only the brightness and volume keys, `Ctrl+Alt+Backspace` and the virtual terminal keys still go to rustwm. A click outside the menu closes it and does nothing else, and a Super tap, other than a quick second one, closes the menu and the overview together.

rustwm uses every connected monitor, side by side with a laptop's own panel on the left; the [configuration](configuration.md) or a [display tool](#display-tools) can place them differently. New windows open on the monitor with the pointer, and the windows of one that is unplugged move to the first one left. If it returns within 10 seconds (`output.reconnect_wait_ms` in the configuration), as after a loose cable or a dock that reconnects, they go back to it, with the snapping and desktops they have by then and the dialogs they opened meanwhile. Windows you group in that time stay, so that the group is whole. If the screens are off, that time starts when they are woken. A monitor with a serial number is recognised on another connector too.

`Super+Shift+Left` and `Super+Shift+Right` move the focused window, or in the overview the highlighted one, to the monitor on that side, where it keeps its half, quarter or full screen and stays pinned if it was. Its dialogs go with it, and a window in a group takes its whole group along. The focus stays on the window and the pointer where it is. Without a monitor on that side, such as one that is only above or below, nothing happens.

With several monitors, the overview opens on the one with the pointer and lists the windows of all of them. The others keep showing their windows, and a click there closes the overview. The Alt+Tab switcher, the brightness and volume indicator and the Log Out, Restart and Power Off dialogs also show on that monitor only. The top left corner that opens the overview is the first monitor's, the leftmost one, which also has the panel.

At the left and right side of the screen the previous and the next [desktop](#desktops) peek in, each drawn as a small screen with its windows where they sit, as they last looked, and with most of it beyond the side. A click on one shows that desktop and closes the overview. A side stays empty when the desktop next door has no windows of its own, unless it is the lowest-numbered empty one. With several monitors they show on the overview's monitor only, with the windows the desktop has on that monitor. They are not shown beside search results.

The windows stay where they are underneath; the overview is only a picture of them, drawn by the compositor from the same textures it shows the windows with, so nothing is copied and no other program is involved.

### All desktops

A second Super tap within 300 milliseconds of the first zooms the overview out to the [desktops](#desktops), each drawn as a small screen with its windows where they sit. The first tap still opens the overview at once, and a later second tap closes it. The desktops with windows are shown, the current one, which starts out highlighted, and the lowest-numbered empty one, if there is one. Pinned windows appear on every desktop but do not make one count as used, and minimized windows are drawn only when every window of a desktop is minimized. The windows of a desktop not shown are pictured as they last looked.

The arrow keys, Tab or the pointer move the highlight, and Return or a click shows that desktop. `1` to `9` show a desktop directly, also an empty one that is not pictured. Typing anything else goes back to the search. Escape, another Super tap or the top left corner closes the overview without changing desktop. The window shortcuts do nothing while the desktops show.

With several monitors, the desktops show on the one with the pointer, and each is drawn across all of them, as they are arranged.

## Display tools

Tools that speak the wlr-output-management protocol, such as `wlr-randr` and `kanshi`, list the monitors and change their mode, scale, position and rotation, and turn them on and off:

```sh
wlr-randr                                       # what is connected
wlr-randr --output DP-1 --scale 1.5
wlr-randr --output DP-1 --pos 0,1080
wlr-randr --output DP-1 --transform 90
wlr-randr --output eDP-1 --off
```

`kanshi` applies a profile whenever the set of connected monitors changes, such as when a laptop is docked. Add `"kanshi"` to `autostart.commands` in the [configuration](configuration.md) to start it with rustwm, and describe the profiles in `~/.config/kanshi/config`:

```
profile docked {
    output eDP-1 disable
    output DP-1 position 0,0 scale 1.5
}
profile {
    output eDP-1 enable scale 1.25
}
```

- A change lasts until the monitor is unplugged or rustwm exits, and is not written to `config.toml`. Changing or removing a monitor's scale there replaces the one a tool set for it. Changing or removing the position of a connected monitor takes the positions of all of them from the file again, since positions only mean something relative to each other. Everything else a tool set stays.
- The windows of a monitor that is turned off move to the first one left. Turning off the last one is refused, and when the only one still on is unplugged, those that were turned off come on again.
- A change of size makes room: the monitors next to it move along. Moving a monitor on top of another, or to where one touches none of the others along an edge, is refused, and the tool says it failed. Only the outcome counts, so to move several, name them all in one `wlr-randr` command or `kanshi` profile. One turned on where another already is goes to the right of the others.
- Monitors go by the maker's full name, model and serial number, as in sway, so `kanshi` profiles that name them like `"Dell Inc. DELL U2720Q 8YB0V83"` work in both. The names come from `/usr/share/hwdata/pnp.ids` (package `hwdata`); without that file the maker is its three-letter code, such as `DEL`.
- A monitor that is off has no scale to list, so a tool that sends one anyway may turn it on at scale 1; give the scale along with it.
- Scales from 1 to 4 work. Modes the monitor does not list and adaptive sync are not supported.

## Night light

The night light tints the screen warm in the evening, which is easier on the eyes than blue-white light. Turn it on with `night_light.enabled = true` in the [configuration](configuration.md), which also sets the temperature and the schedule: fixed times (20:00 to 06:00 by default, warming up over the hour before) or sunset to sunrise where you are. Changes fade in over a second.

`Super+n` overrides the schedule until morning, like GNOME's "Disable until tomorrow": at night it turns the tint off, by day it turns it on. Morning is the end of the current night, or of the next one when pressed by day. Pressing it again goes back to the schedule. While the evening or morning transition has the screen less than halfway warm, it counts as off, so the key turns the tint on. When the schedule has no night at all, as with `from` equal to `to` or in polar summer and winter, there is no morning to wait for and the override lasts until you press it again. It works with `enabled = false` too, for a warm screen just this evening. Saving the night light settings ends the override.

The panel shows "Night Light" while the tint is on and "Night Light Off" while it is turned off until morning, with the time in its tooltip; clicking it does what `Super+n` does. By day with nothing overridden it is hidden. The panel asks with `rustwmctl night-light status` and `rustwmctl night-light toggle`, which talk to the running rustwm over a socket in `$XDG_RUNTIME_DIR/rustwm/`; other bars and scripts can use them too.

Everything on screen is tinted, the pointer and the lock screen included, but screenshots and screen sharing are not, since the tint is set in the display's gamma table rather than drawn. The tint comes off when rustwm exits, whether by `Ctrl+Alt+Backspace`, logging out or being stopped with SIGTERM, SIGINT or SIGHUP, and before `Ctrl+Alt+F1`…`F12` switches to another virtual terminal; it fades back in when you return. A switch started from elsewhere, such as `chvt`, may leave the tint on the other terminal. If rustwm crashes or is killed with SIGKILL, the tint stays until the next program sets the gamma table. Nested, and on a display without a gamma table, the night light does nothing.

## Leaving the session

As in GNOME, typing in the overview's search finds four system actions next to the applications: **Suspend**, **Log Out**, **Restart** and **Power Off**. They match by name and by keywords such as "sleep", "logout", "sign out", "quit", "reboot", "shutdown", "poweroff" and "turn off", ranked like applications, so "pow" or "reboot" puts the right one first. Since Suspend acts without asking, it needs at least three typed characters at the start of its name or a keyword ("sus", "sleep", not "end") and comes after an application that matches as well, so "s" and Return never puts the machine to sleep. An action logind says is not available (`CanSuspend`, `CanReboot`, `CanPowerOff`) is left out; rustwm asks at startup and each time the overview opens.

Suspend acts at once: the overview closes and logind suspends the machine, with no dialog and no window closed. The lock before sleeping is swayidle's `before-sleep` hook (see [Locking the screen](#locking-the-screen)). If logind refuses, a dialog says why.

Log Out, Restart and Power Off show a dialog in the middle of the screen over the dimmed desktop, which counts down from 60 seconds and acts as if confirmed at zero. Power Off also offers Restart. Restart and Power Off list the applications holding a blocking shutdown inhibitor, such as a running update. Return presses the highlighted button, Escape, Cancel or a click outside the dialog cancels, and Tab and the arrow keys move between the buttons, which the pointer also hovers and clicks. While the dialog shows, no key reaches a window and neither Super nor the top left corner opens the overview; `Ctrl+Alt+Backspace`, the virtual terminal keys and the brightness and volume keys still work.

Confirming first asks logind whether Restart or Power Off is allowed, then asks every window to close, as `Super+q` does, so applications can save. Once the last window is gone, the action runs. Windows still open after 3 seconds, such as an editor asking whether to save, are listed by name and icon in a panel at the bottom of the screen with Cancel and "Log Out Anyway" (or "Restart Anyway", "Power Off Anyway"). The panel stays out of the way of the save prompts, keys go to the windows as usual, Super and the corner work, and it carries on by itself once the last window closes. "Anyway" goes ahead with the windows still open.

Log Out stops rustwm, which stops the graphical session as `Ctrl+Alt+Backspace` does. Restart and Power Off exit only after logind has accepted. An action logind would only allow after authentication is left out of the search, since rustwm cannot ask for a password: logind answers `challenge` then, for example under the default polkit policy when another user holds a blocking inhibitor, or when the policy wants an administrator's password. If logind starts asking for authentication after the search showed the action, confirming is refused before any window closes. If logind refuses (no permission, a blocking inhibitor taken meanwhile) or does not answer, a dialog says why and the session carries on; windows already closed stay closed. Without an answer in time the dialog says so, since the machine may still be shutting down. `Ctrl+Alt+Backspace` stays an immediate quit for when something has gone wrong.

Nested, only Log Out is offered, which closes the nested rustwm; the others would act on the host, so rustwm never asks the host's logind anything.

## Switching windows

Alt+Tab walks the windows, most recently used first, and releasing Alt brings the highlighted one to the front; Shift+Tab, Left and Right step back and forth, Up and Down move a row, Escape cancels. A quick Alt+Tab toggles between the two most recent windows without the switcher showing. While it shows, the thumbnail under the pointer is highlighted and clicking it brings that window to the front at once; moving the pointer off the thumbnails puts the highlight back on the window Alt+Tab picked, and releasing Alt still picks that one, which keeps a fainter highlight while another thumbnail is hovered. When more windows are open than fit across the screen, they wrap onto more rows, filled as evenly as possible, reading left to right and then top to bottom; when the rows that fit are not enough, the thumbnails shrink. Only past the smallest size does the grid scroll by whole rows to keep the highlight in view, with an arrow at either end and a count such as "+4" for the windows hidden before and after. With `switcher.wrap = false` in the [configuration](configuration.md) the switcher stays one row of full-size thumbnails that scrolls a window at a time. Clicking an arrow selects the nearest hidden window, and the mouse wheel or a touchpad scroll over the switcher moves the selection one window at a time, stopping at the first and last.

Each preview in Alt+Tab and the overview, except a group's, has an icon in its corner. A window that sets an icon of its own (`xdg-toplevel-icon`), as Qt apps can, shows that one (images over 256 pixels are ignored), and so does the list of windows still open when [leaving the session](#leaving-the-session). Other windows show the icon from their application's desktop file, or the first letter of its name when there is none.

## Desktops

There are nine desktops, numbered 1 to 9, each with its own windows. One is shown at a time, on every monitor at once. `Super+1` to `Super+9` show a desktop, at once and with the focus on the window used last there; `Super+Shift+1` to `Super+Shift+9` move the focused window there without following it, with its dialogs, and a window in a group takes its whole group along. The window moved is the most recently used one on its new desktop, and the focus here goes to the window used before it. New windows open on the desktop shown, and a dialog on its window's desktop. `Ctrl+Super+Left` and `Ctrl+Super+Right` show the previous and the next desktop, also an empty one, as `Super+1` to `Super+9` do, and stop at desktop 1 and desktop 9. A three-finger swipe on a touchpad does the same, left for the next desktop and right for the previous one, whatever `input.natural_scroll` is.

After a switch, the numbers of the desktops with windows of their own and of the one shown appear for a second near the bottom of every monitor, with the one shown highlighted. That goes for every way to switch: `Super+1` to `Super+9`, `Ctrl+Super+Left` and `Ctrl+Super+Right`, a desktop picked in the overview, and an app brought forward on another desktop. Pressing the number of the desktop already shown brings them up too, to see where you are, and so does `Ctrl+Super+Left` on desktop 1 and `Ctrl+Super+Right` on desktop 9, which leave an open overview open. Moving a window with `Super+Shift+1`…`9` does not. `osd.desktops = false` in the [configuration](configuration.md) turns this off.

Alt+Tab, the overview and `Super+Tab` only know the windows of the desktop shown, except that two quick Super taps show [all desktops](#all-desktops), and each desktop remembers its own order of use, which windows are in front and which are minimized. Groups live inside a desktop: a desktop is a whole screenful of work, a group a few snapped windows on it.

Switching desktop closes the overview, cancels an Alt+Tab in progress, and closes open menus. In the overview `Super+Shift+1`…`9` moves the highlighted window and leaves the overview open. An app asking to be brought forward (a click on its notification, or starting a single-instance app again) shows its desktop and focuses it; an app going full screen on another desktop stays there. A window on a desktop not shown does not keep the screen from locking, a share of it pauses until its desktop is shown, and its bell flashes nothing. Logging out, restarting and powering off close the windows of every desktop.

`Super+p` pins the focused window, or in the overview the highlighted one, to every desktop, and `Super+p` again unpins it, which leaves it on the desktop shown. Its dialogs are pinned with it, also ones that open later, and a window in a group takes its whole group along. On the other desktops a newly pinned window is the most recently used one and in front; after that each desktop keeps its own order, so it can be behind the browser on one and in front on another. It is not kept on top. A pinned window that has the focus keeps it when you switch desktop; otherwise the focus goes to the window used last there, as usual. Its layout and full screen are the same everywhere, and so is minimizing: `Super+h` takes it off every desktop, and picking it on any of them brings it back on all. `Super+Shift+1`…`9` unpins the window and moves it to that desktop only. `Super+g` groups only windows that are pinned like the focused one, so a group is never half pinned. The pin lasts as long as the window and is not remembered across restarts.

The panel lists the desktops at its left end: the ones with windows of their own (pinned windows do not count), the one shown, highlighted, and the first empty other one. A click on a number shows that desktop and closes the overview, as its `Super` shortcut does.

## Minimizing windows

`Super+h`, or an app's own minimize button, takes a window off the screen; the focus goes to the most recently used window still shown, or to none. The window stays in the overview and in Alt+Tab, after the shown ones, and picking it there brings it back in the same layout, raised and focused. So do `Super+Tab` in its group, the app asking to be brought forward (a click on its notification, or starting a single-instance app again) and the app asking for full screen. With every window minimized, a quick Alt+Tab brings back the first one in the list.

Dialogs go and come back with their window. `Super+h` on a dialog minimizes the window it belongs to, while a minimize button on the dialog itself does nothing. A minimized window that opens a new dialog comes back with it.

In a group only the minimized window hides, and the group's preview shows the others where they sit. When all of a group's windows are minimized, the preview shows them as they would sit, and picking it brings them all back.

In the overview `Super+h` minimizes the highlighted window and leaves the overview open. Minimize and full screen are the only window buttons rustwm supports, and it says so to apps (`wm_capabilities`), so GTK 4 apps leave out their maximize button. A minimized video does not keep the screen from locking, and a share of a minimized window pauses until it is back.

## Taskbars

A bar with a taskbar, such as Waybar's `wlr/taskbar` module, can list the open windows and focus, close, minimize or maximize them or make them full screen (`wlr-foreign-toplevel-management`). The panel rustwm comes with has none; to add one, put `"wlr/taskbar"` in a module list of your own `~/.config/rustwm/waybar/config.jsonc` and give it actions:

```jsonc
"wlr/taskbar": {
    "on-click": "activate",
    "on-click-middle": "close",
    "on-click-right": "minimize"
}
```

Focusing a window from a taskbar brings it back if it was minimized and closes the overview. A window is marked maximized when it fills the space beside the panel; un-maximizing does nothing, since windows have no floating size to go back to. Taskbars can do nothing while the screen is locked or the Log Out, Restart or Power Off dialog is open, and Flatpak apps cannot use the protocol at all.

The desktops in the panel come from Waybar's `ext/workspaces` module (Waybar 0.14.0 or later). A copy of the Waybar config made before rustwm had it needs `"ext/workspaces"` in a module list and these settings, and the `#workspaces` rules from `resources/waybar/style.css` in its `style.css`:

```jsonc
"ext/workspaces": {
    "on-click": "activate",
    "disable-scroll": true
}
```

Without `on-click` a click does nothing. Without `disable-scroll` scrolling over the numbers goes through the listed desktops, one per scroll event, so a swipe on a touchpad skips several. Other bars and scripts can list the desktops and switch between them through the same protocol, `ext-workspace-v1`, with the same limits as taskbars, and not while the screenshot overlay is open either.

## Dialogs

A dialog opens centred over the window it belongs to and moves with it when that window is snapped. A modal dialog, one its window waits on (marked through `xdg-dialog`, as GTK 4 does), also stays above its window and takes the focus whenever the window would get it: clicking the window, picking it in the overview or with Alt+Tab brings the dialog forward with its window behind it. In Alt+Tab a group's thumbnail shows the modal dialogs its windows wait on too, where they sit on the screen, with their titles among the group's; in the overview a dialog keeps a preview of its own.

## Games and grabbed pointers

Games, Blender and virtual machines can lock the pointer in place and read the mouse's raw motion for mouse-look, or keep it inside their window (`pointer-constraints`, `relative-pointer`). A lock or confinement only starts while that window has the keyboard and the pointer is over it, and Alt+Tab, a Super tap or the lock screen frees the pointer; it is caught again when you come back to the window, if the app still wants it. A confined pointer goes right up to the edge and slides along it, and stays in the window even where the panel or a notification covers it; the auto-hide panel does not come down for it. If its window is snapped or shrinks away from under it, the pointer is free until it is back over the window. Menus and other popups cannot hold the pointer. Nested, rustwm only gets absolute positions from the host, so locks hold the pointer still but raw motion is not sent.

## Virtual machines and remote desktops

A virtual machine (virt-manager, GNOME Boxes), a remote desktop client or Moonlight can ask for rustwm's shortcuts while it has the keyboard (`keyboard-shortcuts-inhibit`), so that Super, Alt+Tab, `Super+arrows` and the rest reach the desktop inside it. rustwm grants this as soon as it is asked, as sway does, and only while that window has the keyboard: clicking another window gives rustwm its shortcuts back. `Super+Escape` takes them back while staying in the window, and pressing it again hands them over again; the window cannot take them back by asking again. Without a window asking, `Super+Escape` reaches the window as any key does. Print goes to the window too, for the desktop inside it. `Super+l` still locks the screen, so a window cannot keep you from locking it, and `Ctrl+Alt+Backspace`, `Ctrl+Alt+F1`…`F12` and the brightness, volume and mic mute keys always stay with rustwm, so a window cannot trap you. X11 viewers grab the keyboard differently, through Xwayland, and do not get rustwm's shortcuts.

## Locking the screen

rustwm draws no lock screen of its own; [swaylock](https://github.com/swaywm/swaylock) does, and [swayidle](https://github.com/swaywm/swayidle) runs it after a while without input. Start swayidle with rustwm through [autostart](configuration.md) in `config.toml` (the sample config has this line):

```toml
[autostart]
commands = [
    "swayidle -w timeout 300 'swaylock -f -c 000000 --indicator-idle-visible' timeout 600 'wlopm --off \"*\"' resume 'wlopm --on \"*\"' before-sleep 'swaylock -f -c 000000 --indicator-idle-visible'",
]
```

This locks after 5 minutes, turns the monitor off after 10, and locks before the laptop suspends (`-w` makes the suspend wait until the lock screen is up). To lock right away, run `swaylock -f -c 000000 --indicator-idle-visible`, or press `Super+l`. Any key or mouse movement turns the monitor back on; a click that does so goes nowhere, since it was aimed at a dark screen, and so does a key that does so while windows are being closed for Log Out, Restart or Power Off. For two seconds after the monitor turns on, while it may still look black, clicks on that dialog press nothing. Use `wlopm` for this rather than `wlr-randr --off`, which takes the monitor out of use and moves its windows away; input does not bring it back.

As in GNOME, the lock does not come as a surprise: over the last 10 seconds before swayidle's timeout the screen fades to black, and any key or pointer movement during the fade brings it back and restarts the timeout. rustwm times this from the idle timeouts swayidle registers (the fade precedes the first one that is longer than the fade itself), so no second number has to match swayidle's. `lock.fade_ms` in the [configuration](configuration.md) sets the length, `0` turns it off. `Super+l` and the lock before suspend fade to black in half a second.

While locked:

- The screen is black until a key is pressed or the pointer moves, which fades the lock screen in; that is why the default swaylock command shows its ring all along (`--indicator-idle-visible`) rather than only while typing. Before the next swayidle timeout (the monitor turning off) the screen fades to black again.
- Only the lock screen is drawn; windows, the overview and the Alt+Tab switcher are hidden, and all keyboard and mouse input goes to the lock screen.
- Locking cancels a Log Out, Restart or Power Off dialog, its countdown and any wait for windows to close, unless logind has already been asked to act, and so does switching to another virtual terminal or user, so nothing closes windows or powers off for someone who is not there. The screen turning off cancels the dialog while it counts down or shows an error, but not the wait for windows after confirming, which only goes ahead when you close the last one.
- The window keys are off, and so is `Ctrl+Alt+Backspace`, which would otherwise quit past the lock. `Ctrl+Alt+F1`…`F12` (VT switching) and the brightness and volume keys still work.
- Every monitor is covered. swaylock is told that the screen is locked, which is what `-f` and `swayidle -w` wait for, only once every monitor that is on shows no windows any more. One plugged in while locked is black until swaylock draws on it.
- If swaylock crashes, the screen stays black and locked. From another console than rustwm's (a free text console, or GNOME's terminal if it runs alongside), run `WAYLAND_DISPLAY=wayland-1 setsid -f swaylock -f` (the `ready` line in `logs/rustwm.log` names the socket) to get a lock screen back, then switch back to rustwm and unlock.
- Screen captures are refused: a screen share pauses on its last frame from before the lock, and screenshots (including Print, with or without Shift or Alt) fail.
- Unlocking returns focus to the window that had it.

A video player or browser playing video can keep the screen from locking and turning off (idle-inhibit) while its window is shown.

## Notifications

GNOME Shell shows notifications in GNOME; in rustwm, [mako](https://github.com/emersion/mako) does. rustwm starts `resources/rustwm-notifications` before the panel and the autostart commands, so mako owns `org.freedesktop.Notifications` before apps send anything. Notifications from apps (Chrome, Signal, `notify-send`) and from the desktop portal all go there.

They show in the bottom-right corner above windows, at most three at a time, for 15 seconds unless the app asks otherwise; critical ones stay until dismissed. Click one to open it (the app's default action, which brings the app forward), right-click to dismiss it. `makoctl restore` brings back the last one that went away, `makoctl dismiss --all` clears them all, and `makoctl mode -t do-not-disturb` turns hiding them on and off.

The look is in [resources/mako/config](../resources/mako/config). Copy it to `~/.config/rustwm/mako/config` to change it (see `man 5 mako`) and run `makoctl reload`. To use another daemon, set `notifications.command` to it, or to `""` and start it yourself.

## Battery

The panel's battery module turns yellow at 20% and red at 10%, which is easy to miss with the panel hidden, so rustwm also warns before the battery runs out. `resources/rustwm-battery`, started right after the notification daemon, follows UPower's display device (the laptop's batteries as a whole) over D-Bus and, while the battery is discharging, sends a notification the first time the charge falls to 20%, 10% and 5%, with the time left as UPower estimates it. Each one replaces the one before; the last is critical, so it stays until dismissed. Plugging the charger in closes the notification and starts over. The percentages are the arguments of `battery.command` in the [configuration](configuration.md).

Below that, UPower acts on its own: at 2% (`PercentageAction` in `/etc/UPower/UPower.conf`) it puts the machine into hybrid sleep, or hibernates or powers off when the system cannot (`CriticalPowerAction`). Without a battery, as on a desktop, the watcher exits at once.

## Bell

Applications that ring the bell through the system bell protocol (`xdg-system-bell`), such as foot with `bell.system = yes`, get a visual bell instead of a sound: the window that rang flashes white for a quarter of a second, only where it can be seen, or the whole screen when no window did. A menu rings for its window. Rings closer together than 0.4 seconds are let go, so a program ringing nonstop cannot make the screen strobe. Nothing flashes while the screen is locked or the overview is open.

## Clipboard

Clipboard managers such as [cliphist](https://github.com/sentriz/cliphist) and clipman, `wl-copy`, `wl-paste --watch` and KDE Connect's clipboard sync read and set the clipboard and the primary selection without a window of their own (`ext-data-control` and `wlr-data-control`). For example, to keep a clipboard history, add `"wl-paste --watch cliphist store"` to the autostart commands in the [configuration](configuration.md). Flatpak apps do not get these protocols (see below): an app with them can read whatever you copy.

## Typing and clicking from scripts

Automation tools can type and move the pointer: [wtype](https://github.com/atx/wtype) through a virtual keyboard (`virtual-keyboard`) and [wlrctl](https://git.sr.ht/~brocellous/wlrctl) through a virtual pointer (`wlr-virtual-pointer`):

```sh
wtype 'hello'               # types into the focused window
wlrctl pointer move 50 -20  # right 50, up 20
wlrctl pointer click left
```

A virtual keyboard types straight into the focused window, with a keymap of its own. Its keys never reach rustwm's shortcuts, so `wtype` cannot open the overview, switch windows or type in the overview's search; with no window focused they go nowhere. While the screen is locked they are dropped, so no program can type into the lock screen. To script the shortcuts themselves, use `rustwmctl test key` on a [headless rustwm](development.md#testing-headless).

A virtual pointer is a mouse like any other: it moves the one pointer, focuses the window it clicks, works in the overview, the Alt+Tab switcher and the dialogs, and is held by a game that locks the pointer. Both count as you being there, so they keep the screen from locking and turn it back on; keys dropped by the lock do not. Keys and buttons a tool leaves pressed are released when it exits.

Any app connected to rustwm can do this, except Flatpak apps (see below).

## Screenshots and screen sharing

`Print` freezes the screen and opens an overlay to choose what to save, open menus included. The bar at the bottom picks what:

- **Area**: drag to select, drag inside the area to move it and its handles to resize it. A press of an arrow key moves it a pixel, with Shift ten. Holding one glides it, slowly at first and then faster, and with Shift four times as fast up to the same top speed; two arrows held together go diagonally, and at an edge of the screen the area slides along it. The glide starts once the arrows have been held unchanged for the key repeat delay (`keyboard.repeat_delay`, but at least 150 ms). `Enter`, `Space` or the Capture button saves it.
- **Screen**: click a screen to save it whole. With more than one, the others are dimmed.
- **Window**: click a window to save it as `Alt+Print` does. The one under the pointer is not dimmed and has a border. It is drawn as it is when you click, not as it was when the screen froze.

`Enter`, `Space` and Capture also take the screen or window under the pointer, and `Escape` or a right-click cancels. The Pointer switch includes the pointer, where it was when the screen froze or, for a window, where you clicked. `Print` opens the overlay in the mode you last picked or saved a picture in and `Super+Shift+s` always in Area; the mode, the area and the switch are kept until rustwm exits. Locking the screen, switching to another console and changing the monitor or its scale cancel too.

`Shift+Print` saves the screen the pointer is on and `Alt+Print` the focused window, or the highlighted one in the overview, at its own size and without the windows covering it. Both do it at once and without the pointer.

Every screenshot is at the monitor's full resolution. It is saved as `Screenshot From <date> <time>.png` in `Screenshots` in your pictures directory, or in `screenshot.directory` from the [configuration](configuration.md), and copied to the clipboard as an image, where it stays until you copy something else. A notification shows the picture; clicking it within ten minutes opens the file. A screenshot that cannot be taken, such as `Alt+Print` on a minimized window highlighted in the overview, says why in a notification.

rustwm also lets outside tools read the screen through the wlr-screencopy and ext-image-copy-capture protocols, and a single window through ext-image-copy-capture, with the windows listed through ext-foreign-toplevel-list. Any app connected to rustwm can use these protocols, as on other wlroots-style desktops: it can read window titles, and capture a window's contents even while other windows cover it. Flatpak apps cannot: Flatpak (1.15.6 and later) connects them through a socket of its own (`security-context`), and rustwm hides screen capture, the window lists and window control, the list of desktops and switching between them, the screen lock, monitor power and configuration, idle notification, layer-shell, virtual keyboards and pointers, and clipboard access without a window (data control) from every app that comes in that way. They share the screen through the desktop portal, which asks first. A Flatpak app allowed X11 (`--socket=x11`) runs through xwayland-satellite instead, where, as on any X server, it can watch the other X11 apps, though not the Wayland ones.

[grim](https://gitlab.freedesktop.org/emersion/grim) takes screenshots this way, with [slurp](https://github.com/emersion/slurp) to select an area:

```sh
grim screen.png               # the whole screen
grim -g "$(slurp)" area.png   # drag to select an area
```

Earlier versions ran these tools for Print and `Super+Shift+s`. The settings for that, `commands.screenshot` and `commands.screenshot_area`, are gone: a config file that still has them loads, with a warning in the log.

Screen sharing in browsers, Meet, Slack, Zoom and OBS goes through the desktop portal (`xdg-desktop-portal`), which hands the ScreenCast and Screenshot requests to `xdg-desktop-portal-wlr` and streams the screen through PipeWire:

1. Install `xdg-desktop-portal-wlr` (see [Fedora dependencies](../README.md#install)).
2. Tell the portal to use it when `XDG_CURRENT_DESKTOP=rustwm`, with [resources/rustwm-portals.conf](../resources/rustwm-portals.conf): system-wide in `/usr/share/xdg-desktop-portal/` (see [As a login session](../README.md#install)), or for yourself in `~/.config/xdg-desktop-portal/`. The other portals (file chooser and so on) stay with GTK's.
3. Choose what to share. When an app asks, rustwm shows a picker that looks like the Alt+Tab switcher, with the desktop dimmed behind it: a preview of each screen, then one of every window, those on other desktops and minimized ones included. An app that asks for only screens or only windows gets only those. Nothing is highlighted at first. Tab and the arrow keys move the highlight, and so do the pointer and the mouse wheel; Return shares the highlighted one, whose title is shown under the grid, and a click the one under the pointer. With the pointer on a preview, Return shares that one. For the first half second after the picker shows, or after a window or screen in it goes away, Return and left clicks do nothing, and a click on a preview never does until the pointer has moved: what was meant for the app or for another preview shares nothing. If the highlighted window closes, nothing is highlighted. Escape, a right-click or a click outside the picker shares nothing, and so does locking the screen. While the picker is open no key you press reaches a window, not even one that has the shortcuts, such as a virtual machine; a virtual keyboard, such as an on-screen one, still types into the focused window.

   The portal reaches the picker through `rustwm-share-chooser`. `sudo make install` sets this up with [resources/xdg-desktop-portal-wlr/rustwm](../resources/xdg-desktop-portal-wlr/rustwm) in `/etc/xdg/xdg-desktop-portal-wlr/`. The picker is in rustwm itself, so after installing the version that brings it, log out and in once; until then every share is declined. Fuzzel is no longer needed. A copy of that installed file in `~/.config/xdg-desktop-portal-wlr/rustwm` replaces it for you (the copy in the repository names the program without its path, which the portal only finds after `make install`); to always share the whole screen without asking, set `chooser_type=none` there. Without either, `xdg-desktop-portal-wlr` asks with slurp when an app wants a monitor, else with the first dmenu-style menu it finds.

A shared window is captured on its own at its own size, also while other windows cover it. The stream pauses while the window is hidden, and stops when it closes. When the window changes size, such as when it is snapped or the auto-hide panel pushes it aside, the stream switches to the new size, which some apps show as a brief flicker.

rustwm puts `WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP=rustwm` and its X11 variables in the D-Bus activation environment at startup (see [D-Bus bus and keyring](development.md#d-bus-bus-and-keyring)), so the portals it starts connect to rustwm. On the shared user bus, a portal that was already running for another desktop keeps that desktop's settings until it restarts: `systemctl --user restart xdg-desktop-portal`.

`xdg-desktop-portal-wlr` 0.8.4 (Fedora 44) only streams over ext-image-copy-capture; over wlr-screencopy it stops after the first frame (fixed upstream after 0.8.4). rustwm offers both. Nested, the shared stream pauses while the host hides the rustwm window, and a shared screen arrives upside down in apps that ignore the stream's transform, because the nested output is flipped. A shared window arrives upright.

