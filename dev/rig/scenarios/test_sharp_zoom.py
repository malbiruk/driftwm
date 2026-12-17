"""Sharp zoom-in: once a zoom has held still above 100% for a quarter of a
second, the windows it shows are told a whole-number preferred scale through
wp_fractional_scale_v1, and their plain scale once it rests at or below 100%
again; nothing is told while the zoom flies. A foot window's own protocol log
shows what it was told, and when. The X bridge is told its plain scale only,
so an X11 window keeps its size."""

import re
import shlex
import time

import pytest
from conftest import WaitTimeout
from test_x11_relative_mouse import PROBE, x_display

pytestmark = pytest.mark.config({"zoom": {"max": 4}})

APP_ID = "rig-sharp"
X11_APP_ID = "rig-sharp-x11"
# libwayland stamps each debug line with the UTC time of day.
STAMP = re.compile(r"^\[(\d\d):(\d\d):(\d\d\.\d+)\]")
SCALE = re.compile(r"wp_fractional_scale_v1#\d+\.preferred_scale\((\d+)\)$")
BUFFER = re.compile(r"create_buffer\(new id wl_buffer#\d+, \d+, (\d+), (\d+), ")
# The bridge's own debug lines, for an event the compositor sent it.
BRIDGE_TOLD = re.compile(r"\[rs\] <- wp_fractional_scale_v1@\d+\.preferred_scale, \((\d+)\)")
SPAWNED = "spawned xwayland-satellite"
# The protocol counts scales in 120ths.
PLAIN, SHARP = 120, 240
REST_DELAY = 0.25
# How late a trace may read a snapshot after the compositor sent it.
READ_LAG = 0.05
# The loop's one-second heartbeat would deliver a rest whose timer never
# fired anywhere up to a second late.
LATE = 0.6
# Long enough before a rest that a frame in it would mean the loop was busy.
QUIET = 0.15
# A rest that changes the scale changes the density title bars are drawn at
# too, so it draws a frame in its own turn: on screen just before the window
# hears the rest, and so before it could have drawn anything in answer, which
# takes it milliseconds. The trace reads the screen every millisecond, and up
# to three late on a busy guest.
OWN_FRAME_BEFORE, OWN_FRAME_AFTER = 0.005, 0.004
DAY = 86400


def day_minus_monotonic(rig):
    """The guest's UTC time of day minus its CLOCK_MONOTONIC, which a trace
    is stamped with, read back to back."""
    out = rig.sh("python3 -c 'import time; t, m = time.time(), time.monotonic(); "
                 "d = time.gmtime(t); "
                 "print(d.tm_hour * 3600 + d.tm_min * 60 + d.tm_sec + t % 1 - m)'")
    return float(out.split()[-1])


class Flight:
    """One `msg zoom` under a trace, and what the window was told and drew
    from the moment it was sent until a second after the zoom landed. Times
    are guest CLOCK_MONOTONIC seconds."""

    def __init__(self, zoom, trace, records, src):
        launched = next(r["t"] for r in trace if "launched" in r)
        zooms = [(t, s["zoom"]) for t, s in trace.states(src) if t > launched]
        flying = [t for t, z in zooms if z != zoom]
        if not flying:
            pytest.fail(f"msg zoom {zoom} did not fly: {zooms}")
        # The zoom was still flying when the last of these was read. A
        # subscriber may never see the landing itself: the compositor sends
        # no snapshot for a zoom that moved less than 0.001.
        self.left = flying[-1]
        self.landed = next((t for t, z in zooms if z == zoom and t > self.left), None)
        self.scales = [(t, v) for t, kind, v in records if kind == "scale" and t > launched]
        buffers = [(t, v) for t, kind, v in records if kind == "buffer"]
        self.drawn = [v for t, v in buffers if t <= launched][-1:]
        self.buffers = [(t, v) for t, v in buffers if t > launched]
        self.flips = [t for t, _ in trace.flips()]

    def told(self):
        return [v for _, v in self.scales]

    def told_flying(self):
        """Scales told before the landing, as (s before it, 120ths)."""
        return [(round(self.landed - t, 3), v) for t, v in self.scales if t < self.landed]

    def drawn_after_told(self):
        """The size of the last buffer the window made after it was told."""
        return [v for t, v in self.buffers if t > self.scales[0][0]][-1:]


class ScaleLog:
    """A foot window that writes its Wayland protocol log in the guest."""

    def __init__(self, rig):
        rig.need("foot")
        self.rig = rig
        self.log = f"/tmp/rig-sharp-{time.monotonic_ns()}.log"
        command = shlex.join(["foot", "--app-id", APP_ID, "sleep", "600"])
        rig.spawn(["sh", "-c", f"WAYLAND_DEBUG=1 exec {command} 2>{self.log}"])
        self.window = rig.wait_window(app_id=APP_ID)

    def records(self, offset, near):
        """(t, "scale", 120ths) per scale event and (t, "buffer", (w, h)) per
        shm buffer the window made, t on the guest's CLOCK_MONOTONIC."""
        out = []
        lines = self.rig.sh(f"grep -E 'preferred_scale|create_buffer' {self.log} || true")
        for line in lines.splitlines():
            stamp = STAMP.match(line)
            if not stamp:
                continue
            t = int(stamp[1]) * 3600 + int(stamp[2]) * 60 + float(stamp[3]) - offset
            t += round((near - t) / DAY) * DAY
            if m := SCALE.search(line):
                out.append((t, "scale", int(m[1])))
            elif m := BUFFER.search(line):
                out.append((t, "buffer", (int(m[1]), int(m[2]))))
        return out

    def zoom(self, zoom, poll=False, flips=False):
        """`msg zoom ZOOM`, traced until a second after its last snapshot.
        With `poll` the trace sees the landing to a few milliseconds, and its
        requests keep the loop awake; without, nothing reaches the compositor
        meanwhile."""
        before = day_minus_monotonic(self.rig)
        trace = self.rig.trace(10, launch=f"driftwm msg zoom {zoom}", poll=poll, after=1,
                               flips=flips)
        offset = day_minus_monotonic(self.rig)
        if abs(offset - before) > 0.001:
            raise RuntimeError(f"the guest's clock stepped by {offset - before:.6f} s")
        if self.rig.zoom() != zoom:
            pytest.fail(f"msg zoom {zoom} landed at {self.rig.zoom()}")
        return Flight(zoom, trace, self.records(offset, trace[0]["t"]),
                      "poll" if poll else "sub")


def test_a_rest_tells_a_window_its_sharp_scale_once_and_the_return_its_plain_scale_once(rig):
    client = ScaleLog(rig)

    zoomed = client.zoom(2, poll=True)
    if zoomed.landed is None:
        pytest.fail("no poll saw the zoom land")
    assert zoomed.told_flying() == [], "told while the zoom flew in"
    assert zoomed.told() == [SHARP]
    if not zoomed.drawn:
        pytest.fail("the window made no buffer before the zoom")
    (w, h), = zoomed.drawn
    assert zoomed.drawn_after_told() == [(2 * w, 2 * h)], "no denser buffer after the sharp scale"

    back = client.zoom(1, poll=True)
    if back.landed is None:
        pytest.fail("no poll saw the zoom land")
    assert back.told_flying() == [], "told while the zoom flew out"
    assert back.told() == [PLAIN]
    assert back.drawn_after_told() == [(w, h)], "no plain buffer after the plain scale"


def test_a_rest_reaches_an_idle_window_a_quarter_second_after_the_zoom_lands(rig):
    """Nothing wakes the loop between the landing and the rest: no input, no
    drawing client, no request. A rest left to the heartbeat would come up to
    a second late, at a phase of its own, so the flight runs four times. The
    rest draws its own frame without waiting for anything else to wake the
    loop."""
    client = ScaleLog(rig)
    delays = []
    for zoom, scale in ((2, SHARP), (1, PLAIN), (2, SHARP), (1, PLAIN)):
        flight = client.zoom(zoom, flips=True)
        if not flight.scales:
            pytest.fail(f"zoom {zoom}: no scale told within a second of the landing")
        told, value = flight.scales[0]
        if value != scale:
            pytest.fail(f"zoom {zoom}: told {value}, not {scale}")
        assert any(-OWN_FRAME_BEFORE <= t - told <= OWN_FRAME_AFTER for t in flight.flips), \
            f"zoom {zoom}: the rest drew no frame in its own turn"
        drawn = [round(told - t, 3) for t in flight.flips
                 if told - QUIET < t < told - OWN_FRAME_BEFORE]
        if drawn:
            pytest.fail(f"zoom {zoom}: frames just before the rest, so the loop was not idle "
                        f"(s before the rest): {drawn}")
        # The wait since the settle saw the landing is at most this, and more
        # than the wait since the landing snapshot, when there is one.
        landed = flight.landed and round(told - flight.landed, 3)
        delays.append((zoom, round(told - flight.left, 3), landed))
    print("(zoom, s after the last snapshot in flight, s after the landing snapshot): "
          f"{delays}")
    assert all(REST_DELAY - READ_LAG <= bound for _, bound, _ in delays), \
        f"a rest came before {REST_DELAY} s of stillness: {delays}"
    assert all(bound < LATE for _, bound, _ in delays), \
        f"a rest came {LATE} s late or more: {delays}"


def bridge_told(rig):
    """The scales the X bridge heard since this run spawned it, from its
    protocol log in the compositor's journal."""
    lines = rig.run("logs", "--grep", f"preferred_scale|{SPAWNED}", check=False).stdout.splitlines()
    spawned = max((i for i, line in enumerate(lines) if SPAWNED in line), default=None)
    if spawned is None:
        raise RuntimeError("no spawn line for the X bridge in the journal")
    return [int(m[1]) for line in lines[spawned:] if (m := BRIDGE_TOLD.search(line))]


@pytest.mark.vm_only("the X client, dev/rig/lockprobe.py, is shared into the VM guest only")
# WAYLAND_DEBUG reaches the bridge, whose output goes to the compositor's journal.
@pytest.mark.config({"xwayland": {"enabled": True}, "env": {"WAYLAND_DEBUG": "1"}})
def test_an_x11_window_keeps_its_size_through_a_rest_at_200_percent_and_back(rig):
    rig.need("xwayland-satellite")
    log = f"/tmp/rig-sharp-x11-{time.monotonic_ns()}.log"
    # It draws every few milliseconds, so whatever the bridge sets for its
    # surface is committed at once.
    command = shlex.join(["env", f"DISPLAY={x_display(rig)}", "python3", PROBE, "raw",
                          "--log", log, "--app-id", X11_APP_ID, "--size", "401x301",
                          "--seconds", "120"])
    rig.spawn(["sh", "-c", f"exec {command} 2>{shlex.quote(log + '.err')}"])
    try:
        before = rig.wait_window(app_id=X11_APP_ID, timeout=20)

        def rested_size(zoom):
            rig.msg("zoom", zoom)
            rig.wait_for(lambda: rig.zoom() == zoom, f"zoom {zoom}", error=WaitTimeout)
            time.sleep(4 * REST_DELAY)
            return rig.settle(lambda: rig.window(before["id"])["size"], error=WaitTimeout)

        sizes = [rested_size(2), rested_size(1)]
    finally:
        rig.sh("pkill -f '[l]ockprobe.py'", check=False)
    told = bridge_told(rig)
    if not told:
        pytest.fail("the X bridge logged no scale it was told")
    assert told == [PLAIN] * len(told), "the X bridge was told a scale other than its plain one"
    assert sizes == [before["size"]] * 2, \
        f"the window's size at the 200% rest and back at 100%, from {before['size']}"
