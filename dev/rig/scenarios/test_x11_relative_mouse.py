"""X11 clients reading the mouse while a camera move slides their window under
a resting cursor: the window gets pointer motion though the hand never
moved, and Xwayland reports that motion as raw motion from one of its two
pointers, absolute or relative."""

import contextlib
import json
import shlex
import time

import pytest
from apps import x_display
from conftest import APPS_DISK, WaitTimeout

pytestmark = [
    pytest.mark.vm_only("no injected input reaches real hardware"),
    pytest.mark.config({"xwayland": {"enabled": True}}),
]

PROBE = "/mnt/rig/lockprobe.py"
# Xwayland's pointer for relative motion, known by name: the X server's own
# XTEST pointer reads as relative too.
RELATIVE_POINTER = "xwayland-relative-pointer"
# Off the middle of the output, where a first window maps.
PARK = (200, 200)
# Uneven speeds, the way a hand turns: (counts, steps, ms) per piece.
STROKE = ((10, 5, 50), (30, 5, 50), (60, 6, 60), (40, 5, 50), (15, 5, 50), (5, 5, 50))
STROKE_COUNTS = sum(counts for counts, _, _ in STROKE)
# The first SDL3 that reads the device mode per raw event, not once.
SDL_PER_EVENT_MODE = (3, 4, 18)
SDL_PER_EVENT_MODE_NAME = ".".join(map(str, SDL_PER_EVENT_MODE))


class Probe:
    """dev/rig/lockprobe.py running in the guest."""

    def __init__(self, rig, kind):
        stamp = time.monotonic_ns()
        self.rig = rig
        self.kind = kind
        self.log = f"/tmp/rig-lockprobe-{stamp}.log"
        self.err = f"{self.log}.err"
        self.arm = f"/tmp/rig-lockprobe-{stamp}.arm"
        self.app_id = f"rig-lockprobe-{kind}"
        self.mark = None

    def launch(self, display, *env):
        command = shlex.join(["env", f"DISPLAY={display}", *env, "python3", PROBE, self.kind,
                              "--log", self.log, "--app-id", self.app_id, "--arm-file", self.arm,
                              "--seconds", "180"])
        self.rig.spawn(["sh", "-c", f"exec {command} 2>{shlex.quote(self.err)}"])

    def records(self, ev=None):
        # A line still being written is left for the next read.
        lines = self.rig.sh(f"cat {self.log}").split("\n")[:-1]
        return [r for r in map(json.loads, lines) if ev is None or r["ev"] == ev]

    def motions(self):
        """How many motions the probe logged so far, raw or SDL's."""
        return sum(r["ev"] in ("raw", "motion") for r in self.records())

    def stderr(self):
        return self.rig.sh(f"tail -n 20 {self.err}", check=False)


@contextlib.contextmanager
def slid_under_resting_cursor(rig, kind, *env):
    """A probe mapped away from the resting cursor, then a camera move that
    brings its window's centre under it. `mark` is the record count just
    before the move."""
    rig.need("xwayland-satellite")
    probe = Probe(rig, kind)
    try:
        # A setup that breaks fails with the probe's stderr.
        try:
            display = x_display(rig)
            rig.inp(f"goto {PARK[0]} {PARK[1]}")
            probe.launch(display, *env)
            window = rig.wait_window(app_id=probe.app_id, timeout=20)
            camera = rig.settle(rig.camera, error=WaitTimeout)
            cursor = rig.cursor()["canvas"]
            (x, y), (w, h) = window["position"], window["size"]
            assert abs(x - cursor["x"]) > w / 2 or abs(y - cursor["y"]) > h / 2, \
                f"the window mapped under the cursor: {window}, {cursor}"
            records = probe.records()
            assert not any(r["ev"] == "stop" for r in records), "the probe stopped before the move"
            probe.mark = len(records)

            rig.msg("camera", "--", camera[0] + x - cursor["x"], camera[1] + y - cursor["y"])

            rig.settle(rig.camera, error=WaitTimeout)
            # The last frames of the move are still on their way to the client.
            rig.settle(probe.motions, error=WaitTimeout)
            cursor = rig.cursor()["canvas"]
            assert (cursor["x"], cursor["y"]) == pytest.approx((x, y), abs=1), \
                "the camera move did not bring the window's centre under the cursor"
        except (AssertionError, RuntimeError) as error:
            pytest.fail(f"setup: {error}\nthe probe's stderr:\n{probe.stderr()}")
        yield probe
    finally:
        rig.sh("pkill -f '[l]ockprobe.py'", check=False)


def stroke_motions(rig, probe, sign):
    """The motion events the probe read for one stroke along x."""

    def count():
        return len(probe.records("motion"))

    before = rig.settle(count)
    rig.inp(" , ".join(f"move {sign * counts} 0 --steps {steps} --ms {ms}"
                       for counts, steps, ms in STROKE))
    rig.wait_for(lambda: count() > before, "the stroke at the probe")
    rig.settle(count)
    return probe.records("motion")[before:]


@pytest.mark.parametrize("sdl", ["per-event", "first-event"])
def test_x11_relative_mode_through_xwayland_reads_exact_strokes_after_a_camera_move(
        rig, request, sdl):
    """The same camera move as in the raw-motion test below, then strokes in
    SDL's relative mouse mode through Xwayland. The guest's SDL reads the
    device mode per raw event, so the move cannot mislead it; the older one on
    the disk of real apps, which a game can still ship, can be."""
    env = ["SDL_VIDEO_DRIVER=x11"]
    if sdl == "first-event":
        request.getfixturevalue("apps_disk")
        env.append(f"LD_LIBRARY_PATH={APPS_DISK}/opt/sdl3-old")
    with slid_under_resting_cursor(rig, "sdl", *env) as probe:
        start = probe.records("start")[0]
        if start["driver"] != "x11":
            pytest.fail(f"the probe runs on SDL's {start['driver']} driver, not x11")
        per_event = tuple(map(int, start["sdl_version"].split("."))) >= SDL_PER_EVENT_MODE
        if per_event != (sdl == "per-event"):
            pytest.fail(f"the probe runs on SDL {start['sdl_version']}: {SDL_PER_EVENT_MODE_NAME} "
                        f"is the first to read the device mode per event, and this is {sdl}")
        rig.sh(f"touch {probe.arm}")
        armed = rig.wait_for(lambda: probe.records("armed"), "the probe's arming",
                              error=WaitTimeout)[0]
        assert armed["relative"], f"relative mouse mode refused: {armed['error']}"

        def relative_with_focus():
            flags = probe.records("flags")
            return flags and "relative" in flags[-1]["flags"] and flags[-1]["keyboard_focus"]

        rig.wait_for(relative_with_focus, "relative mouse mode live, with the keyboard focus",
                     error=WaitTimeout)

        for sign in (1, -1):
            motions = stroke_motions(rig, probe, sign)

            # SDL names the device on motion it reads from a raw event, in
            # relative mode; its other motion carries device 0.
            assert all(m["which"] for m in motions), f"motion outside relative mode: {motions}"
            dxs, dys = [m["dx"] for m in motions], [m["dy"] for m in motions]
            assert sum(dxs) == sign * STROKE_COUNTS, f"dx per event: {dxs}"
            assert all(dx * sign >= 0 for dx in dxs), f"the stroke turned back: {dxs}"
            assert sum(dys) == 0, f"dy per event: {dys}"


def test_a_camera_move_under_the_cursor_reaches_x11_as_relative_raw_motion(rig):
    """An SDL3 X11 client older than SDL_PER_EVENT_MODE takes the device mode
    from its first raw event for good: raw motion from Xwayland's absolute
    pointer then makes it misread relative mouse mode."""
    with slid_under_resting_cursor(rig, "raw") as probe:
        records = probe.records()

    if errors := [r for r in records if r["ev"] == "error"]:
        pytest.fail(f"the probe failed: {errors}")
    devices = next((r["devices"] for r in records if r["ev"] == "devices"), None)
    if not any(r["ev"] == "start" for r in records) or devices is None:
        pytest.fail("the probe logged no start or no device list")
    absolute_slaves = [d for d in devices if d["use"] == "slave pointer" and d["absolute"]]
    relative_ids = {d["id"] for d in devices if d["name"].startswith(RELATIVE_POINTER)
                    and d["absolute"] is False}
    if not absolute_slaves or not relative_ids:
        pytest.fail(f"Xwayland has not both an absolute and a relative pointer: {devices}")
    if any(r["ev"] == "raw" for r in records[:probe.mark]):
        pytest.fail("raw motion reached the probe before the camera moved")
    raws = [r for r in records[probe.mark:] if r["ev"] == "raw"]
    if not raws:
        pytest.fail("no raw motion while the window slid under the cursor")

    stray = [r for r in raws if r["source"] not in relative_ids]
    absolute = sorted({r["source"] for r in stray if r["absolute"]})
    assert stray == [], f"{len(stray)} of {len(raws)} raw motions came from a pointer other " \
        f"than Xwayland's relative one {sorted(relative_ids)}; absolute sources: {absolute}"
