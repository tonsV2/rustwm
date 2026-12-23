# Testing monitors

One sitting to try rustwm on your real monitors, in a text console next to your normal desktop. The rustwm you have installed is not touched. Save your work first: both use the same graphics driver.

## Prepare, on your normal desktop

1. Run `echo $XDG_VTNR` and remember the number. Below it is 2; if yours differs, use it wherever this page says `Ctrl+Alt+F2`.
2. Install the two display tools: `sudo dnf install wlr-randr kanshi`.
3. In your rustwm checkout, make a separate folder with this version and build it. Put your own keyboard layout in place of `dk`; you need it to type your password at the lock screen.

   ```sh
   git fetch origin
   git worktree add ../rustwm-try origin/try/monitors
   cd ../rustwm-try
   cargo build --release
   mkdir -p logs/config/rustwm
   printf '[keyboard]\nlayout = "dk"\n' > logs/config/rustwm/config.toml
   ```

## Start

Press `Ctrl+Alt+F3`, log in, `cd` to the `rustwm-try` folder and run:

```sh
PATH=$PWD/target/release:$PWD/resources:$PATH XDG_CONFIG_HOME=$PWD/logs/config timeout -k 10 5m ./start.sh
```

It ends by itself after 5 minutes. Run the same line again to go on with the next step. Once the first steps work, you can write `30m` instead of `5m`.

## Get back

- `Ctrl+Alt+Backspace` ends it, and `Ctrl+Alt+F2` shows your normal desktop.
- If the screen stays black, press `Ctrl+Alt+Backspace`, wait a few seconds, then press `Ctrl+Alt+F2`.
- If the keys do nothing, wait until the 5 minutes are over, then press `Ctrl+Alt+F2`. Do not use `pkill rustwm`: it would end your normal desktop too.
- If everything stands still, wait 10 seconds. That can happen once when a monitor has stopped working.

## Steps

`Super+Return` opens a terminal for the commands. Replace `DP-1` with the name `wlr-randr` shows for your monitor.

1. **Start with one monitor, then again with all of them.** Each one lights up, sharp and with text of a readable size.
2. **Move the pointer across all monitors and press `Super+Return` on each.** The pointer passes from one to the next, and the terminal opens where the pointer is.
3. **Unplug a monitor with a window on it, then plug it in again.** The other monitor keeps working and gets the window. The one you plug in lights up again, empty.
4. **Press `Super+l`, then type your password.** No monitor shows any window while locked, and the password brings everything back.
5. **Press `Ctrl+Alt+F2`, then `Ctrl+Alt+F3`. Do it again and unplug or plug in a monitor while you are away.** All connected monitors show the picture again.
6. **Press `Super+Shift+Right` and `Super+Shift+Left` with a window in use.** It moves to the monitor on that side and still fills the same part of the screen. At the last monitor nothing happens.
7. **Tap `Super` twice quickly, on each monitor.** The desktops show as small pictures on the monitor with the pointer. Return or a click goes to one, `Escape` closes.
8. **Run `wlr-randr`.** It lists every monitor with its maker, model and resolutions.
9. **Run `wlr-randr --output DP-1 --mode 1920x1080`, with a resolution from the list, then `wlr-randr --output DP-1 --preferred`.** The picture changes and fills the monitor, and the other monitor keeps its picture.
10. **Run `wlr-randr --output DP-1 --scale 1.5`, then the same with `--transform 90`, then `--transform normal`.** Everything gets bigger and stays sharp, then turns on its side and back. The pointer follows your hand.
11. **Run `rustwm-settings`, turn off "Automatic scale", change "Scale" and wait 15 seconds.** Only the monitor with that window changes size, and the old size comes back by itself. The other monitor keeps its size.
12. **Run `wlr-randr --output DP-1 --off`, then the same with `--on`.** The monitor goes dark and its windows move to the other one, then it lights up again. Turn it off once more and unplug the other monitor: it comes on by itself.
13. **On a laptop, try `kanshi`.** Put this in `logs/config/kanshi/config`, with your own names, run `kanshi`, and unplug and plug in the monitor. Plugged in, only the big monitor is on; unplugged, the laptop's own screen comes back.

    ```
    profile docked {
        output eDP-1 disable
        output DP-1 enable
    }
    profile laptop {
        output eDP-1 enable
    }
    ```

14. **Run `wlopm --off '*'`, wait a few seconds and move the mouse.** All monitors go dark, then come on again.
15. **Press `Super+n` twice.** All monitors change colour, warmer or back to normal, and then change back.

## If something goes wrong

Note the step and the time, and copy `logs/rustwm.log` before you start again, because only one older log is kept. If a monitor froze or stayed black, also run `journalctl -k -b > logs/kernel.log`.

When you are done, remove the folder from your rustwm checkout with `git worktree remove --force ../rustwm-try`.
