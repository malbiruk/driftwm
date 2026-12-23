"""The last picture of a recording is what the screen holds still on. A recorder
gets a picture only when something changed, so the end of a change that is drawn
while it is busy with the one before has to reach it with its next request:
nothing else on the screen moves to bring it. dev/rig/recorder.py is busy for as
long as the scenario says."""

import pytest
from conftest import WaitTimeout
from pixels import near, read_ppm, rgb, strays
from test_nested import NESTED, nest_up

COLOUR = "c02060"
# How far inside the screen's edges the window's colour is looked for, in px: past
# the rounding of its corners.
INSET = 12
GO, LAST, LOG = (f"/tmp/rig-recording{name}" for name in (".go", ".ppm", ".log"))


def recorder_says(rig, word, timeout=15):
    """The recorder's line that starts with `word`, once it is there."""

    def line():
        return next((x for x in rig.sh(f"cat {LOG}").splitlines() if x.startswith(word)), None)

    try:
        return rig.wait_for(line, f"the recorder's {word!r}", timeout, error=WaitTimeout)
    except WaitTimeout:
        pytest.fail(f"the recorder did not get to {word!r}:\n{rig.sh(f'cat {LOG}')}")


def last_picture(rig, maximize, display=""):
    """Record while `maximize()` runs, the recorder asking for its second picture
    only once the screen holds still. Returns the recording's last picture and a
    screenshot taken after it."""
    rig.sh(f"rm -f {GO} {LAST}; {display} setsid -f python3 /mnt/rig/recorder.py {GO} {LAST} "
           f"> {LOG} 2>&1")
    recorder_says(rig, "recording")
    before = rig.grab("before").data
    maximize()
    rig.settle(lambda: rig.grab("maximizing").data, interval=0.5, error=WaitTimeout)
    if rig.grab("maximized").data == before:
        pytest.fail("setup: the screen did not change")
    rig.sh(f"touch {GO}")
    recorder_says(rig, "pictures")
    return (read_ppm(rig.sh_bytes(f"cat {LAST}")),
            read_ppm(rig.sh_bytes(f"{display} grim -t ppm -")))


def assert_shows_the_window_at_the_edges(last, screen):
    middle = last.width // 2, last.height // 2
    edges = {"left": (INSET, middle[1]), "right": (last.width - INSET, middle[1]),
             "bottom": (middle[0], last.height - INSET)}
    for name, image in ("screenshot", screen), ("recording", last):
        missing = [edge for edge, at in edges.items() if not near(image.pixel(*at), rgb(COLOUR))]
        assert missing == [], f"no window at these edges of the {name}: {missing}"
    differing = strays(last, screen, [], tolerance=2)
    assert differing == 0, f"{differing} pixels of the last picture are not the screen's"


@pytest.mark.vm_only("presses the shortcut with injected input")
def test_the_last_picture_of_a_recording_shows_the_window_maximized(rig):
    window = rig.client("rig-recorded", "-o", rig.foot_background(COLOUR), "sleep", "600")

    def maximize():
        rig.inp("key-down leftmeta , key m , key-up leftmeta")
        rig.wait_for(lambda: rig.window(window["id"])["mode"] == "Fit", "the window maximized",
                     error=WaitTimeout)

    pictures = last_picture(rig, maximize)
    count = recorder_says(rig, "pictures")
    assert count == "pictures 2", (f"{count}: with 1 the last change never came, with more than 2 "
                                   "the screen kept changing and the test proved nothing")
    assert_shows_the_window_at_the_edges(*pictures)


@pytest.mark.vm_only("the nested script is the guest's copy of dev/scripts")
@pytest.mark.config({"window_placement": "cursor"})
def test_the_last_picture_of_a_nested_sessions_recording_shows_the_window_maximized(rig):
    nest_up(rig)
    try:
        display = "WAYLAND_DISPLAY=$(cat $XDG_RUNTIME_DIR/driftwm-nested/display)"
        rig.sh(f"{NESTED} setview 0 0 1", timeout=90)
        rig.sh(f"{display} setsid -f foot --app-id rig-recorded -o {rig.foot_background(COLOUR)} "
               "sleep 600 >/dev/null 2>&1")
        rig.wait_for(lambda: rig.sh(f"{NESTED} id rig-recorded").strip(), "the window in the nest",
                     error=WaitTimeout)
        rig.sh(f"{NESTED} settle", timeout=60)

        assert_shows_the_window_at_the_edges(*last_picture(
            rig, lambda: rig.sh(f"{NESTED} act maximize-window", timeout=60), display))
    finally:
        rig.sh(f"{NESTED} down", timeout=60)
