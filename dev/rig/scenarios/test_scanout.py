"""Direct scan-out: a fullscreen window drawn into GPU buffers goes on the
display plane as it is, without compositing, and `debug-counters` counts the
outputs showing one. Windows go fullscreen through `msg`, never input, so
the hardware cases need none; the software-rendered guest scans nothing out.
The hardware cases' GL client is kitty, which hides the pointer resting over
it: a pointer drawn into the frame, as where the display controller has no
cursor plane, keeps the window off the primary plane. The pointer case holds
kitty against alacritty, which never hides it, and the software-session case
runs alacritty. REFUSED in a scenario's log is a finding: the kernel took a
client buffer and then turned it away."""

import json
import time
from collections import Counter

import pytest
from conftest import RIG, WaitTimeout, alacritty, foot, kitty
from pixels import near, read_ppm, rgb, share

COUNT = "direct_scanout_outputs"
REFUSED = "the kernel refused a client buffer on the primary plane"
GL = ("rig-scanout-gl", "3060c0")
SHM = ("rig-scanout-shm", "20a040")
SHOWN = ("rig-scanout-shown", "3060c0")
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
# Wide enough for a theme's arrow, whose hotspot is its tip, and its I-beam,
# whose hotspot is its middle; either covers well under half of it.
POINTER_BOX = 64
# Well above kitty's half second, which starts again at every enter and
# motion the fullscreen entry brings.
POINTER_SECONDS = 5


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
    # kitty on the guest's software GL can take this long to map.
    window = rig.wait_window(app_id=app_id, timeout=30)
    rig.msg("focus", "--id", window["id"])
    rig.msg("action", "toggle-fullscreen")
    rig.wait_for(lambda: [f["id"] for f in rig.state()["fullscreen"]] == [window["id"]],
                 "the window in fullscreen", error=WaitTimeout)
    return window["id"]


def pointer_pixels(rig, cursor, background):
    """One capture of the box around `cursor`, as `msg cursor` gives it,
    that paints the pointer (grim -c), and its pixels off `background`.
    Anything off the window's colour counts: the pointer, or the window not
    yet covering the box."""
    x = round(cursor["x"]) - POINTER_BOX // 2
    y = round(cursor["y"]) - POINTER_BOX // 2
    image = read_ppm(rig.sh_bytes(f"grim -c -g '{x},{y} {POINTER_BOX}x{POINTER_BOX}' -t ppm -"))
    colour = rgb(background)
    return image, sum(not near(image.pixel(i, j), colour)
                      for j in range(image.height) for i in range(image.width))


def pointer_over(rig, wid, client):
    """pointer_pixels over the fullscreen window `wid` of `client`, per capture,
    for POINTER_SECONDS or up to the first capture with none; and the box's
    size in pixels. A capture mostly off the window's colour fails the
    scenario: no pointer covers that much. The captures, stacked, join the
    shots a failure's dump writes."""
    app_id, background = client
    output = next((f["output"] for f in rig.state()["fullscreen"] if f["id"] == wid), None)
    if output is None:
        pytest.fail(f"the {app_id} window left fullscreen before the pointer over it was looked at")
    cursor = rig.cursor()
    if cursor["output"] != output:
        pytest.fail(f"the pointer rests on {cursor['output']}, not over the fullscreen window "
                    f"on {output}")
    images, counts = [], []
    end = time.monotonic() + POINTER_SECONDS
    while time.monotonic() < end:
        image, count = pointer_pixels(rig, cursor, background)
        images.append(image)
        counts.append(count)
        box = image.width * image.height
        if count == 0 or count > box / 2:
            break
    rig.recent_shots.append((f"pointer-over-{app_id}.ppm",
                             b"P6\n%d %d\n255\n" % (image.width, image.height * len(images))
                             + b"".join(shot.data for shot in images)))
    if counts[-1] > box / 2:
        pytest.fail(f"the {app_id} window's colour is not around the pointer: the client did "
                    f"not draw, draws something else there (an error pane), or its background is "
                    f"not #{background}; px off that colour per capture: {counts}, in a box of "
                    f"{box} px")
    return counts, box


def kitty_fullscreen(rig):
    """kitty in fullscreen once it has hidden the pointer: its window's id."""
    rig.need("kitty")
    wid = fullscreen(rig, kitty(*GL, *REDRAW), GL[0])
    counts, box = pointer_over(rig, wid, GL)
    if counts[-1]:
        pytest.fail(f"the pointer still shows over the fullscreen kitty after {POINTER_SECONDS} s; "
                    f"px off the window's colour per capture: {counts}, in a box of {box} px")
    return wid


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


# No input on either target: the pointer rests where the compositor put it,
# and in the VM every scenario starts a fresh compositor.
def test_a_client_under_a_resting_pointer_can_hide_it(rig):
    rig.need("kitty", "alacritty")
    wid = fullscreen(rig, kitty(*GL, *REDRAW), GL[0])
    under_kitty, box = pointer_over(rig, wid, GL)
    rig.msg("close", "--id", wid)
    rig.wait_for(lambda: not rig.state()["fullscreen"] and rig.window(wid) is None,
                 "kitty closed", error=WaitTimeout)
    wid = fullscreen(rig, alacritty(*SHOWN, *REDRAW), SHOWN[0])
    under_alacritty, _ = pointer_over(rig, wid, SHOWN)

    assert under_kitty[-1] == 0, ("the pointer still shows over the fullscreen kitty after "
                                  f"{POINTER_SECONDS} s; px off its colour per capture: "
                                  f"{under_kitty}, in a box of {box} px")
    assert 0 not in under_alacritty, ("a capture shows no pointer over alacritty, which never "
                                      "hides it, so the check sees none at all; px per capture: "
                                      f"{under_alacritty}, in a box of {box} px")


@pytest.mark.hw
def test_a_gl_client_in_fullscreen_is_scanned_out_until_it_leaves(rig):
    need_count(rig)
    wid = kitty_fullscreen(rig)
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
    kitty_fullscreen(rig)
    reads = sample(rig, SAMPLE_SECONDS)
    frames = flips(rig)

    rig.assert_log_clean(rig.log_start)
    assert set(reads) == {0}, f"scanned out with direct scan-out disabled: {reads}"
    assert frames >= FLIPS, f"{frames} frames reached the screen in {FLIP_SECONDS} s"


# A real check only where the pointer has its own plane: a drawn pointer alone keeps the count 0.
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
    kitty_fullscreen(rig)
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
