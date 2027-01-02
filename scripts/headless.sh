#!/usr/bin/env bash
# Runs rustwm headless for scripted tests: no window, no monitor, no input
# devices, on a private D-Bus bus and with a scratch config. Drive it with
# `rustwmctl test ...` and look at it with grim, both with WAYLAND_DISPLAY set
# to the socket named in the "ready" log line.
#
# RUSTWM_TEST_CONFIG names a config file to use instead of the default below.
# RUSTWM_HEADLESS_OUTPUTS sets the outputs, such as 2560x1440@1.5.
# Extra arguments are passed to `cargo run`, e.g. `scripts/headless.sh --release`.
set -euo pipefail

root="$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)"
tmp="$(mktemp -d -t rustwm-headless.XXXXXX)"
child=""

cleanup() {
    if [[ -n "$child" ]]; then
        # The whole process group: the session script, the bus, cargo and
        # rustwm with what it started.
        kill -TERM -- "-$child" 2>/dev/null || true
        wait "$child" 2>/dev/null || true
    fi
    rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
trap 'exit 129' HUP

mkdir -p "$tmp/rustwm"
if [[ -n "${RUSTWM_TEST_CONFIG:-}" ]]; then
    cp "$RUSTWM_TEST_CONFIG" "$tmp/rustwm/config.toml"
else
    cat >"$tmp/rustwm/config.toml" <<'TOML'
[keyboard]
layout = "us"

[panel]
command = ""

[notifications]
command = ""

[battery]
command = ""

[autostart]
commands = []

[overview]
hot_corner = false
file_search = ""

[lock]
fade_ms = 0

[night_light]
enabled = false
TOML
    printf '\n[screenshot]\ndirectory = "%s"\n' "$tmp/Pictures/Screenshots" >>"$tmp/rustwm/config.toml"
fi

# Shares ask through this checkout's chooser rather than an installed one.
mkdir -p "$tmp/xdg-desktop-portal-wlr"
printf '[screencast]\nchooser_type=dmenu\nchooser_cmd="%s"\n' "$root/target/debug/rustwm-share-chooser" \
    >"$tmp/xdg-desktop-portal-wlr/rustwm"

export XDG_CONFIG_HOME="$tmp"
# Screenshots go here unless the config sets screenshot.directory, never to the
# user's own pictures. Fedora's xdg-user-dir ignores XDG_PICTURES_DIR and falls
# back to HOME, so the scratch config gets a user-dirs.dirs and rustwm reads the
# variable before asking xdg-user-dir.
export XDG_PICTURES_DIR="$tmp/Pictures"
printf 'XDG_PICTURES_DIR="%s"\n' "$XDG_PICTURES_DIR" >"$tmp/user-dirs.dirs"
export RUSTWM_BACKEND=headless

cd "$root"
# A process group of its own, so cleanup can stop all of it.
set -m
"$root/resources/rustwm-session" cargo run --bin rustwm "$@" &
child=$!
set +m
wait "$child"
