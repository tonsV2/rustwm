# Testing monitors

A checklist for trying the hardware backend with several monitors from a free text console, while your own session waits on its console. Save your work first: both use the same graphics driver.

## Start

1. In your session, note its console number with `echo $XDG_VTNR`; below it is 2. In a checkout of the branch to test, not the one your session runs from, run `cargo build --release` and `mkdir -p logs/config`.
2. Press `Ctrl+Alt+F3`, log in and `cd` to that checkout.
3. Run this. It stops by itself after 5 minutes, and uses default settings, so nothing from your own `[autostart]` runs twice:

   ```sh
   XDG_CONFIG_HOME=$PWD/logs/config timeout -k 10 5m ./start.sh
   ```

## Leave

- `Ctrl+Alt+Backspace` quits, and `Ctrl+Alt+F2` goes back to your session.
- If the screen stays black, press `Ctrl+Alt+Backspace`, wait a few seconds, then `Ctrl+Alt+F2`.
- If the keys do nothing, wait for the 5 minutes to pass, then press `Ctrl+Alt+F2`. Do not use `pkill rustwm`: it would end your session too.

## Look at

With one monitor first, then with all of them:

- [ ] Every monitor lights up, at its own resolution and a readable scale.
- [ ] The pointer crosses between them and looks right on each. `Super+Return` opens a terminal on the one with the pointer.
- [ ] Unplug a monitor: the other goes on without a pause and gets its windows. Plug it in again after more than 10 seconds: it lights up, empty.
- [ ] Unplug a monitor with windows on it and plug it in again within 10 seconds: they go back to it. The same with a dock, also when its monitors come back under other connector names in the log (`output added`), and across a suspend.
- [ ] With `wlopm --off '*'`, leave the screens off for some minutes, then move the mouse: every window is on the monitor it was on. `monitor returned` in the log says whether one had disconnected in its sleep.
- [ ] `Super+n` tints and untints all of them.
- [ ] `wlopm --off '*'` in a terminal turns all off, and moving the mouse turns them on again.
- [ ] `Super+l`: no window is visible on any of them, and your password unlocks.
- [ ] `Ctrl+Alt+F2` and back with `Ctrl+Alt+F3`: all show the picture again. Once more, plugging or unplugging one while you are away.
- [ ] Close and open the lid, if that turns the laptop's panel off.
- [ ] With more monitors than the GPU can drive, or one at a very high resolution, the others keep working.

With `wlr-randr` and `kanshi` installed, in a terminal:

- [ ] `wlr-randr` names each monitor's make and model, and lists its modes.
- [ ] `wlr-randr --output DP-1 --mode 1920x1080`, with a listed mode and your own connector's name: the picture fills the monitor, and the other one keeps its picture. Then back to the preferred mode.
- [ ] `--scale 1.5` stays sharp, and `--transform 90` turns the picture, with the pointer moving the right way.
- [ ] `--off` turns one off and moves its windows to the other; `--on` brings it back. Turning off the last one is refused.
- [ ] With one turned off, unplug the other: the first comes on again.
- [ ] `kanshi` with a docked and an undocked profile: each is applied when you plug in or unplug the monitor.
- [ ] After a mode change, `Super+l`, `wlopm --off '*'` and switching consoles still work.

If a monitor stops showing new frames, everything can stand still once, for about 10 seconds, when the session locks, that monitor is turned off or on, or it is unplugged. That is expected with a monitor that is already broken; wait it out.

## Send

`logs/rustwm.log` from that checkout, copied before the next start (which keeps only one older log, `logs/rustwm.log.old`), with which step went wrong and at what time. If a monitor froze or stayed black, add the kernel's messages: `journalctl -k -b > logs/kernel.log`. Useful lines are `output added`, `failed to set up monitor`, `no free display controller`, `monitor shows no frames` and `stuck monitor turned off`.
