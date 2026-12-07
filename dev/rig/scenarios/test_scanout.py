"""Direct scan-out: a fullscreen window drawn into GPU buffers goes on the
display plane as it is, without compositing, and `debug-counters` counts the
outputs showing one. Windows go fullscreen through `msg`, never input, so
the hardware cases need none; the software-rendered guest scans nothing out.
REFUSED in a scenario's log is a finding: the kernel took a client buffer
and then turned it away."""

import json
import time
from collections import Counter

import pytest
from conftest import RIG, WaitTimeout, alacritty, foot
from pixels import rgb, share

COUNT = "direct_scanout_outputs"
REFUSED = "the kernel refused a client buffer on the primary plane"
GL = ("rig-scanout-gl", "3060c0")
SHM = ("rig-scanout-shm", "20a040")
# A new line every 20 ms: the client commits a frame of its own all along.
REDRAW = ("sh", "-c", "while :; do date +%N; sleep 0.02; done")
# The first frame after a mode set is composited, and a client moves to
# buffers the plane takes only once the compositor's feedback reaches it.
WAIT_SECONDS = 10
HOLD_SECONDS = 2
SAMPLE_SECONDS = 3
# A count of 0 says something only while frames reach the screen.
FLIP_SECONDS = 2
FLIPS = 10
# The share is test_hw_share's recorder and bounds, held against a shot of
# the fullscreen client outside its text, which prints down the left edge.
RECORD_SECONDS = 5
POOL = 3
FRAMES = 20
MISMATCH = 0.001
TEXT_SHARE = 0.25
SHOTS = "/tmp/rig-scanout"


def scanned_out(rig):
    """The outputs showing a client's buffer directly; None from a
    compositor that does not count them."""
    return rig.msg("debug-counters")["DebugCounters"].get(COUNT)


def need_count(rig):
    if scanned_out(rig) is None:
        pytest.skip(f"the compositor under test has no direct scan-out count ({COUNT})")


def reaches(rig, count):
    """Whether the count comes to `count` within WAIT_SECONDS."""
    try:
        rig.wait_for(lambda: scanned_out(rig) == count, f"{COUNT} {count}", WAIT_SECONDS,
                     error=WaitTimeout)
    except WaitTimeout:
        return False
    return True


def sample(rig, seconds):
    """The count, read for `seconds` as fast as `msg` answers."""
    end = time.monotonic() + seconds
    reads = []
    while time.monotonic() < end:
        reads.append(scanned_out(rig))
    return reads


def flips(rig):
    """Frames the busiest screen got in FLIP_SECONDS: the redrawing
    client's, on the plane or composited."""
    trace = rig.trace(FLIP_SECONDS, flips=True)
    return max(Counter(crtc for _, crtc in trace.flips()).values(), default=0)


def fullscreen(rig, argv, app_id):
    """Start a client and put its window in fullscreen; the window's id."""
    rig.spawn(argv)
    window = rig.wait_window(app_id=app_id)
    rig.msg("focus", "--id", window["id"])
    rig.msg("action", "toggle-fullscreen")
    rig.wait_for(lambda: [f["id"] for f in rig.state()["fullscreen"]] == [window["id"]],
                 "the window in fullscreen", error=WaitTimeout)
    return window["id"]


def refusals(rig):
    return [line for line in rig.log_since(rig.log_start) if REFUSED in line]


def record(rig, rect):
    """A screen share of the scenarios' output: its frames, and the bad ones
    among them (failed, stalled, never painted, or off the reference outside
    `rect`)."""
    printed = rig.sh(
        f"python3 - {rig.output} {SHOTS}/reference.ppm {' '.join(map(str, rect))} "
        f"--seconds {RECORD_SECONDS} --recordings 1 --pool {POOL}",
        stdin=(RIG.parent / "screencopy.py").read_text(), timeout=RECORD_SECONDS + 60)
    frames = [json.loads(line) for line in printed.splitlines() if line.startswith("{")]
    bad = [f for f in frames if f.get("failed") or f.get("stalled") or f["marker"] > 0
           or f["mismatch"] > MISMATCH * f["samples"]]
    return frames, bad


@pytest.mark.hw
def test_a_gl_client_in_fullscreen_is_scanned_out_until_it_leaves(rig):
    need_count(rig)
    wid = fullscreen(rig, alacritty(*GL, *REDRAW), GL[0])
    entered = reaches(rig, 1)
    held = sample(rig, HOLD_SECONDS)
    rig.msg("action", "toggle-fullscreen")
    rig.wait_for(lambda: not rig.state()["fullscreen"] and rig.window(wid),
                 "the window back on the canvas", error=WaitTimeout)
    left = reaches(rig, 0)

    refused = refusals(rig)
    rig.assert_log_clean(rig.log_start)
    assert refused == [], "\n".join(refused)
    assert entered, f"the fullscreen window was not scanned out within {WAIT_SECONDS} s"
    assert set(held) == {1}, f"the count left 1 while the window stayed in fullscreen: {held}"
    assert left, f"the count did not return to 0 within {WAIT_SECONDS} s of leaving fullscreen"


@pytest.mark.hw
@pytest.mark.config({"backend": {"disable_direct_scanout": True}})
def test_with_direct_scan_out_disabled_a_gl_client_in_fullscreen_is_composited(rig):
    need_count(rig)
    fullscreen(rig, alacritty(*GL, *REDRAW), GL[0])
    reads = sample(rig, SAMPLE_SECONDS)
    frames = flips(rig)

    rig.assert_log_clean(rig.log_start)
    assert set(reads) == {0}, f"scanned out with direct scan-out disabled: {reads}"
    assert frames >= FLIPS, f"{frames} frames reached the screen in {FLIP_SECONDS} s"


@pytest.mark.hw
def test_a_shared_memory_client_in_fullscreen_is_composited(rig):
    need_count(rig)
    fullscreen(rig, foot(*SHM, *REDRAW), SHM[0])
    reads = sample(rig, SAMPLE_SECONDS)
    frames = flips(rig)

    rig.assert_log_clean(rig.log_start)
    assert set(reads) == {0}, f"a shared-memory buffer was scanned out: {reads}"
    assert frames >= FLIPS, f"{frames} frames reached the screen in {FLIP_SECONDS} s"


@pytest.mark.hw
def test_a_screen_share_of_a_scanned_out_output_gets_whole_frames(rig):
    need_count(rig)
    fullscreen(rig, alacritty(*GL, *REDRAW), GL[0])
    entered = reaches(rig, 1)
    shown = rig.grab("scanout-share")
    rig.sh(f"rm -rf {SHOTS} && mkdir -p {SHOTS} && grim -o {rig.output} -t ppm {SHOTS}/reference.ppm")
    frames, bad = record(rig, [0, 0, round(shown.width * TEXT_SHARE), shown.height])
    rig.sh(f"rm -rf {SHOTS}")
    again = reaches(rig, 1)

    refused = refusals(rig)
    rig.assert_log_clean(rig.log_start)
    assert refused == [], "\n".join(refused)
    assert entered, f"the fullscreen window was not scanned out within {WAIT_SECONDS} s"
    assert share(shown, rgb(GL[1])) > 0.6, "the shot does not show the fullscreen client"
    assert len(frames) >= FRAMES, f"the share has {len(frames)} frames"
    assert bad == [], f"{len(bad)} of {len(frames)} frames are not whole: {bad[:6]}"
    assert again, f"after the share the window was not scanned out within {WAIT_SECONDS} s"


# The guest's Mesa has no GPU to draw on either: its software EGL hands the
# compositor shared-memory buffers, so this holds the count to 0 for a GL
# client, not for a GPU buffer.
@pytest.mark.vm_only("the software-rendered guest is the case: real hardware renders on its GPU")
def test_a_software_rendered_session_composites_a_gl_client_in_fullscreen(rig):
    need_count(rig)
    fullscreen(rig, alacritty(*GL, *REDRAW), GL[0])
    reads = sample(rig, SAMPLE_SECONDS)
    frames = flips(rig)

    assert set(reads) == {0}, f"scanned out in a software-rendered session: {reads}"
    assert frames >= FLIPS, f"{frames} frames reached the screen in {FLIP_SECONDS} s"
