"""Real clients for the scenarios that need more than wev: a terminal that
records what is pasted into it, and helpers for reading a screenshot: the PPM
reader, crops, the title bar and a window's screen rectangle."""

import math
import re
import time
from pathlib import Path

from conftest import WaitTimeout

PASTE_APP_ID = "rig-paste"
PASTE_TEXT = "RIG-PASTE"
SPAWNED = re.compile(r"spawned xwayland-satellite pid=\d+ on (:\d+)")
# Every run logs this before it spawns the X helper.
RUN_START = "Listening on WAYLAND_DISPLAY="


def paste_log(app_id):
    return f"/tmp/rig-paste-{app_id}.log"


def paste_target(rig, app_id=PASTE_APP_ID):
    """A foot window whose shell writes everything pasted into it to a log,
    with a known line as the primary selection, which a middle click pastes."""
    rig.need("wl-copy", "wl-paste")
    log = paste_log(app_id)
    rig.sh(f"rm -f {log}; setsid -f foot --app-id {app_id} "
           f"sh -c 'stty -echo; exec cat >> {log}' >/dev/null 2>&1")
    window = rig.wait_window(app_id=app_id)
    set_primary(rig)
    return window


def set_primary(rig):
    rig.need("wl-copy", "wl-paste")
    # wl-copy serves the selection for as long as it runs, so it must not
    # hold the rig's ssh session open.
    rig.sh(f"setsid -f wl-copy --primary --foreground '{PASTE_TEXT}\n' "
           ">/dev/null 2>&1 </dev/null")
    rig.wait_for(lambda: PASTE_TEXT in rig.sh("timeout 2 wl-paste --primary || true"),
                 "the primary selection", error=WaitTimeout)


def pastes(rig, app_id=PASTE_APP_ID, settle=0.5):
    """How many pastes reached the terminal so far. A paste travels through
    foot and its pty, so a check for none waits a moment first."""
    time.sleep(settle)
    return rig.sh(f"cat {paste_log(app_id)} 2>/dev/null || true").count(PASTE_TEXT)


def wait_pastes(rig, count, app_id=PASTE_APP_ID, *, error=AssertionError):
    return rig.wait_for(lambda: pastes(rig, app_id, settle=0) >= count, f"{count} pastes",
                        error=error)


def paste_once_more(rig, window):
    """A still middle click on a paste target, once its paste is in; returns
    the pastes so far. A check that no paste came proves nothing unless the
    target was still taking them."""
    app_id = window["app_id"]
    before = pastes(rig, app_id, settle=0)
    rig.inp(f"goto-window {window['id']} , click middle")
    wait_pastes(rig, before + 1, app_id, error=WaitTimeout)
    return pastes(rig, app_id)


def ppm(path):
    """(width, height, rows) of a binary PPM, rows as bytes per line."""
    data = Path(path).read_bytes()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    width, height = int(m[1]), int(m[2])
    pixels = data[m.end():]
    return width, height, [pixels[y * width * 3:(y + 1) * width * 3] for y in range(height)]


def crop(image, left, top, right, bottom):
    _, _, rows = image
    return [row[left * 3:right * 3] for row in rows[top:bottom]]


def title_bar(rig, window):
    """A point on a server-decorated window's title bar, clear of its
    buttons, on the first display."""
    left, top, right, _ = screen_rect(rig, window)
    return (left + right) // 2 - 100, top + 12


def screen_rect(rig, window, inset=0, state=None):
    """A window frame's (left, top, right, bottom) on the first display, in
    whole pixels, shrunk by `inset`, now or at a trace's `state`. The camera
    is the canvas point at the display's centre, and canvas Y points up."""
    output = (state or rig.state())["outputs"][0]
    (cx, cy), zoom = output["camera"], output["zoom"]
    (w, h) = output["size"]
    (x, y), (fw, fh) = window["position"], window["size"]
    left = w / 2 + (x - fw / 2 - cx) * zoom
    top = h / 2 - (y + fh / 2 - cy) * zoom
    return (math.ceil(left) + inset, math.ceil(top) + inset,
            math.floor(left + fw * zoom) - inset, math.floor(top + fh * zoom) - inset)


def x_display(rig):
    """The X display driftwm spawned for this run."""

    def spawned():
        # The journal holds the whole boot: a spawn line before this run's
        # start is an earlier run's.
        for line in reversed(rig.logs()):
            if m := SPAWNED.search(line):
                return m[1]
            if RUN_START in line:
                return None
        return None

    return rig.wait_for(spawned, "the X display driftwm spawned", error=WaitTimeout)
