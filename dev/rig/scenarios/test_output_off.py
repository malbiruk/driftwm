"""Outputs turned off and on with wlr-randr: an output that is off is dark and
keeps its view for when it is back, whatever happens meanwhile (a VT switch,
an unplug, a reload, a lock, a refused mode)."""

import re
import shlex
import time

import pytest
from conftest import merge
from pixels import mismatch, near, read_ppm, rgb, samples, share

pytestmark = pytest.mark.vm_only("virtual heads, and wlr-randr and the VT drive the guest's displays")

SECOND = "Virtual-2"
LOCK_COLOUR = "336699"
# What QEMU's screendump shows for a head whose CRTC is off: the picture stays
# 1920x1080 and black, with this line of text at its centre.
INACTIVE_TEXT_HALF = (150, 30)
SAME_PICTURE = 0.02


def randr(rig, *args):
    """wlr-randr's exit status."""
    return rig.run("sh", f"wlr-randr {shlex.join(args)}", check=False).returncode


def turn_off(rig, name=SECOND):
    assert randr(rig, "--output", name, "--off") == 0


def turn_on(rig, name=SECOND):
    assert randr(rig, "--output", name, "--on") == 0


def randr_enabled(rig):
    """{output: Enabled} as wlr-randr lists them."""
    found, head = {}, None
    for line in rig.sh("wlr-randr").splitlines():
        if line and not line[0].isspace():
            head = line.split()[0]
        elif head and (m := re.match(r"\s+Enabled: (yes|no)", line)):
            found[head] = m[1] == "yes"
    return found


def outputs(rig):
    return {o["name"]: o for o in rig.state()["outputs"]}


def screen(rig, head):
    name = f"output-off-{time.monotonic_ns()}-head{head}.ppm"
    path = rig.shot(name, head)
    data = path.read_bytes()
    path.unlink()
    rig.recent_shots.append((name, data))
    return read_ppm(data)


def lit_rows(image):
    """Rows with a non-black pixel outside the box where QEMU writes its note
    on an inactive head."""
    cx, cy = image.width // 2, image.height // 2
    half_x, half_y = INACTIVE_TEXT_HALF
    count = 0
    for y in range(image.height):
        row = image.row(y)
        if abs(y - cy) < half_y:
            row = image.row(y, 0, cx - half_x) + image.row(y, cx + half_x)
        count += bool(row.strip(b"\0"))
    return count


def is_lit(image):
    return lit_rows(image) >= 5


def is_dark(image):
    return lit_rows(image) == 0


def wait_lit(rig, head, timeout=8):
    return rig.wait_for(lambda: (i := screen(rig, head)) and is_lit(i) and i,
                        f"head {head} lit", timeout)


def wait_dark(rig, head, timeout=8):
    rig.wait_for(lambda: is_dark(screen(rig, head)), f"head {head} dark", timeout)


def wait_same_picture(rig, head, before, timeout=8):
    rig.wait_for(lambda: mismatch(before, screen(rig, head)) < SAME_PICTURE,
                 f"head {head} showing the picture it had before", timeout)


def stays_dark(rig, head, seconds=3):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        assert is_dark(screen(rig, head)), f"head {head} lit again"


def window_on_second_head(rig):
    """A window with a view of its own on the second display, at zoom 0.8."""
    rig.inp("goto 2880 540")
    assert rig.cursor()["output"] == SECOND
    rig.msg("camera", 3000, 0)
    rig.msg("zoom", 0.8)
    rig.settle(lambda: rig.state()["outputs"])
    return rig.client("rig-second")


def vt(rig):
    return rig.run("sh", "--root", "fgconsole").stdout.strip()


def switch_vt(rig, number):
    rig.run("sh", "--root", f"chvt {number}")
    rig.wait_for(lambda: vt(rig) == str(number), f"VT {number} in front", timeout=10,
                 interval=0.3)
    time.sleep(1.5)


def round_trip_through_another_vt(rig, while_away=None):
    home = vt(rig)
    switch_vt(rig, "2" if home != "2" else "3")
    try:
        if while_away:
            while_away()
    finally:
        switch_vt(rig, home)


def lock(rig):
    rig.need("swaylock")
    mark = rig.log_mark()
    rig.spawn(["swaylock", "-c", LOCK_COLOUR])
    rig.wait_for(lambda: any("Session lock confirmed" in l for l in rig.log_since(mark)),
                 "the lock", timeout=15)
    return mark


def unlock(rig, mark):
    rig.sh("pkill -USR1 -x swaylock")
    rig.wait_for(lambda: any("Session unlocked" in l for l in rig.log_since(mark)),
                 "the unlock", timeout=15)


def shows_lock_or_black(image):
    """Every sampled pixel is the lock colour or black: the desktop's dots, a
    sliver of the screen, fail it."""
    return all(near(p, rgb(LOCK_COLOUR)) or near(p, (0, 0, 0)) for p in samples(image))


def shows_lock(image):
    return share(image, rgb(LOCK_COLOUR)) > 0.9


@pytest.fixture
def started(rig):
    rig.need("wlr-randr")
    mark = rig.log_mark()
    yield rig
    rig.sh("pkill -x swaylock; true", check=False)
    assert [line for line in rig.log_since(mark) if "panicked" in line] == []


@pytest.mark.heads(2)
def test_a_display_turned_off_goes_dark_keeps_its_view_and_comes_back_as_it_was(started):
    rig = started
    window = window_on_second_head(rig)
    before = wait_lit(rig, 1)
    second_before = outputs(rig)[SECOND]
    assert second_before["zoom"] == pytest.approx(0.8)

    turn_off(rig)
    rig.wait_outputs(1)
    kept = rig.window(window["id"])
    assert (kept["position"], kept["size"]) == (window["position"], window["size"])
    assert rig.cursor()["output"] == "Virtual-1"
    wait_dark(rig, 1)
    assert is_lit(screen(rig, 0))
    assert randr_enabled(rig)[SECOND] is False

    turn_on(rig)
    rig.wait_outputs(2)
    second = outputs(rig)[SECOND]
    assert second["camera"] == pytest.approx(second_before["camera"])
    assert second["zoom"] == pytest.approx(second_before["zoom"])
    wait_same_picture(rig, 1, before)
    kept = rig.window(window["id"])
    assert (kept["position"], kept["size"]) == (window["position"], window["size"])


def test_the_last_display_turned_off_goes_dark_and_comes_back_as_it_was(started):
    rig = started
    window = rig.client("rig-only")
    rig.msg("camera", 200, 100)
    camera = rig.settle(rig.camera)
    before = wait_lit(rig, 0)

    turn_off(rig, "Virtual-1")
    wait_dark(rig, 0)
    assert rig.state()["windows"], "msg does not answer, or lost the window"

    turn_on(rig, "Virtual-1")
    rig.wait_outputs(1)
    wait_same_picture(rig, 0, before)
    assert rig.camera() == pytest.approx(camera)
    assert rig.window(window["id"])["size"] == window["size"]


@pytest.mark.heads(2)
@pytest.mark.seconds(240)
def test_a_display_that_is_off_stays_dark_after_a_trip_to_another_vt(started):
    rig = started
    before = wait_lit(rig, 1)
    turn_off(rig)
    rig.wait_outputs(1)
    wait_dark(rig, 1)

    def console_lights_it():
        wait_lit(rig, 1)

    round_trip_through_another_vt(rig, console_lights_it)

    wait_dark(rig, 1, timeout=6)
    stays_dark(rig, 1)
    assert is_lit(screen(rig, 0))
    assert [o for o in outputs(rig)] == ["Virtual-1"]

    turn_on(rig)
    rig.wait_outputs(2)
    wait_same_picture(rig, 1, before)


@pytest.mark.heads(2)
@pytest.mark.seconds(240)
def test_both_displays_come_back_from_another_vt(started):
    rig = started
    wait_lit(rig, 0)
    wait_lit(rig, 1)

    round_trip_through_another_vt(rig)

    wait_lit(rig, 0, timeout=6)
    wait_lit(rig, 1, timeout=6)
    assert len(rig.state()["outputs"]) == 2


@pytest.mark.heads(2)
def test_a_mode_the_kernel_refuses_leaves_the_display_off(started):
    rig = started
    turn_off(rig)
    rig.wait_outputs(1)

    # Past virtio-gpu's 8192 px limit, inside what the compositor accepts.
    status = randr(rig, "--output", SECOND, "--on", "--custom-mode", "9000x1080@30")

    assert status != 0
    assert [o["name"] for o in rig.state()["outputs"]] == ["Virtual-1"]
    assert randr_enabled(rig)[SECOND] is False

    turn_on(rig)
    rig.wait_outputs(2)
    wait_lit(rig, 1)


@pytest.mark.heads(2)
def test_one_refused_display_keeps_the_others_of_its_request_off_in_the_mode_they_had(started):
    rig = started
    size = outputs(rig)["Virtual-1"]["size"]
    turn_off(rig)
    turn_off(rig, "Virtual-1")
    wait_dark(rig, 0)

    status = randr(rig, "--output", "Virtual-1", "--on", "--custom-mode", "1280x720@60",
                   "--output", SECOND, "--on", "--custom-mode", "9000x1080@30")

    assert status != 0
    assert randr_enabled(rig) == {"Virtual-1": False, SECOND: False}
    stays_dark(rig, 0)

    turn_on(rig, "Virtual-1")
    wait_lit(rig, 0)
    assert outputs(rig)["Virtual-1"]["size"] == size


@pytest.mark.heads(2)
def test_a_display_unplugged_while_off_is_lit_when_plugged_again(started):
    rig = started
    turn_off(rig)
    rig.wait_outputs(1)

    rig.head(1, "off")
    rig.wait_for(lambda: SECOND not in randr_enabled(rig), "wlr-randr without Virtual-2")
    assert [o["name"] for o in rig.state()["outputs"]] == ["Virtual-1"]

    rig.head(1, "1920x1080")
    rig.wait_outputs(2)
    assert randr_enabled(rig)[SECOND] is True
    wait_lit(rig, 1)


@pytest.mark.heads(2)
@pytest.mark.seconds(240)
def test_a_display_that_is_off_and_unplugged_while_away_is_gone_on_return_and_lit_when_plugged_again(
        started):
    rig = started
    turn_off(rig)
    rig.wait_outputs(1)

    round_trip_through_another_vt(rig, lambda: rig.head(1, "off"))

    rig.wait_for(lambda: SECOND not in randr_enabled(rig), "wlr-randr without Virtual-2")
    assert [o["name"] for o in rig.state()["outputs"]] == ["Virtual-1"]
    rig.head(1, "1920x1080")
    rig.wait_outputs(2)
    assert randr_enabled(rig)[SECOND] is True
    wait_lit(rig, 1)


@pytest.mark.heads(2)
def test_a_display_comes_on_at_the_scale_a_reload_gave_it_while_off(started):
    rig = started
    turn_off(rig)
    rig.wait_outputs(1)

    rig.reload(merge(rig.config, {"outputs": [{"name": SECOND, "scale": 1.5}]}))
    turn_on(rig)

    rig.wait_outputs(2)
    assert outputs(rig)[SECOND]["size"] == [1280, 720]


@pytest.mark.heads(2)
def test_a_display_comes_on_in_the_mode_a_reload_gave_it_while_off(started):
    rig = started
    turn_off(rig)
    rig.wait_outputs(1)

    rig.reload(merge(rig.config, {"outputs": [{"name": SECOND, "mode": "1280x768@60"}]}))
    turn_on(rig)

    rig.wait_outputs(2)
    assert outputs(rig)[SECOND]["size"] == [1280, 768]


@pytest.mark.heads(2)
def test_the_mode_a_display_is_turned_on_in_wins_over_the_one_a_reload_left_waiting(started):
    rig = started
    turn_off(rig)
    rig.wait_outputs(1)

    rig.reload(merge(rig.config, {"outputs": [{"name": SECOND, "mode": "1280x768@60"}]}))
    assert randr(rig, "--output", SECOND, "--on", "--custom-mode", "1280x720@60") == 0

    rig.wait_outputs(2)
    wait_lit(rig, 1)
    assert rig.settle(lambda: outputs(rig)[SECOND]["size"]) == [1280, 720]


@pytest.mark.heads(2)
def test_a_display_turned_on_under_the_lock_never_shows_the_desktop(started):
    rig = started
    turn_off(rig)
    rig.wait_outputs(1)
    mark = lock(rig)
    rig.wait_for(lambda: shows_lock(screen(rig, 0)), "the lock colour on head 0")

    turn_on(rig)
    seen = []
    end = time.monotonic() + 4
    while time.monotonic() < end:
        seen.append(shows_lock_or_black(screen(rig, 1)))
    assert all(seen), f"head 1 showed something else in {seen.count(False)} of {len(seen)} shots"
    assert len(rig.state()["outputs"]) == 2

    unlock(rig, mark)
    wait_lit(rig, 0)
    wait_lit(rig, 1)
    assert share(screen(rig, 1), rgb(LOCK_COLOUR)) == 0


@pytest.mark.heads(2)
def test_a_display_turned_off_under_the_lock_leaves_it_locked_and_it_unlocks(started):
    rig = started
    mark = lock(rig)
    rig.wait_for(lambda: shows_lock(screen(rig, 1)), "the lock colour on head 1")

    turn_off(rig)
    rig.wait_outputs(1)
    time.sleep(1)
    assert not any("Session unlocked" in l for l in rig.log_since(mark))
    assert shows_lock(screen(rig, 0))

    unlock(rig, mark)
    wait_lit(rig, 0)
    assert share(screen(rig, 0), rgb(LOCK_COLOUR)) == 0


@pytest.mark.heads(2)
def test_one_request_can_swap_which_display_is_on_and_swap_back(started):
    rig = started
    turn_off(rig)
    rig.wait_outputs(1)

    assert randr(rig, "--output", "Virtual-1", "--off", "--output", SECOND, "--on") == 0
    assert [o["name"] for o in rig.wait_outputs(1)] == [SECOND]
    wait_lit(rig, 1)
    wait_dark(rig, 0)

    assert randr(rig, "--output", "Virtual-1", "--on", "--output", SECOND, "--off") == 0
    assert [o["name"] for o in rig.wait_outputs(1)] == ["Virtual-1"]
    wait_lit(rig, 0)
    wait_dark(rig, 1)
