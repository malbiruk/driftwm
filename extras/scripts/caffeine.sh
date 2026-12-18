#!/bin/sh
# flotsam's caffeine button: "on" keeps a closed lid from suspending the
# machine, "off" lets it again. The screen still locks before sleep either way.
# Each swayidle runs as its own systemd user unit, so a restart of the island
# doesn't take it down.

tag=drift-caffeine

is_on() { pgrep -f "systemd-inhibit.*--who=$tag" >/dev/null; }

on() {
    is_on && return
    pkill -x swayidle
    # inner quotes: see idle.sh
    systemd-run --user --quiet --collect --unit="$tag" \
        systemd-inhibit --what=handle-lid-switch --mode=block \
        --who="$tag" --why=caffeine \
        swayidle -w before-sleep '"$HOME/.config/driftwm/scripts/lock.sh"'
}

off() {
    systemctl --user stop "$tag" 2>/dev/null
    pkill -f "systemd-inhibit.*--who=$tag"
    pgrep -x swayidle >/dev/null && return
    systemd-run --user --quiet --collect --unit=drift-swayidle \
        "$HOME/.config/driftwm/scripts/idle.sh"
}

case "${1:-}" in
    on) on ;;
    off) off ;;
    toggle) if is_on; then off; else on; fi ;;
    status) if is_on; then echo on; else echo off; fi ;;
    *) echo "usage: $0 on|off|toggle|status" >&2; exit 1 ;;
esac
