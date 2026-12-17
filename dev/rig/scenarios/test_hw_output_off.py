"""A second output turned off and on with wlr-randr, on the panel itself: the
kernel says the connector is off, the other output keeps flipping frames and
none go to the one that is off, and it comes back with the view it had and
flips again. A mode no link carries is refused and leaves it off. The second
output is the first one the compositor lists that is not the one the scenarios
shoot."""

import collections
import signal

import pytest
from test_output_off import randr, randr_enabled, turn_off, turn_on

pytestmark = pytest.mark.hw

CAMERA = (1234.0, -567.0)
ZOOM = 0.8
MOVE = (3000, -1000)
TRACE_SECONDS = 3
ON_TRIES = 3
# Wider than virtio-gpu's 8192 px, and a pixel clock of about 13.9 GHz (23232 x
# 2492 total pixels, 240 times a second), several times what HDMI 2.1 or
# DisplayPort 2 carry: a driver's mode check refuses it.
NO_LINK_MODE = "16384x2160@240"


def output_of(rig, name):
    return next(o for o in rig.state()["outputs"] if o["name"] == name)


def kernel_says(rig, name):
    """What the kernel's `enabled` file says for the connector of `name`, one
    word per card that has one."""
    return rig.sh(f"cat /sys/class/drm/card*-{name}/enabled").split()


def assert_kernel(rig, name, word):
    seen = []

    def read():
        seen[:] = kernel_says(rig, name)
        return seen == [word]

    try:
        rig.wait_for(read, f"the kernel saying {name} is {word}", timeout=5)
    except AssertionError:
        raise AssertionError(f"{name}: the kernel's `enabled` reads {seen}, not {word}") from None


def flipped_by_a_move(rig, name, route=None):
    """How many frames each CRTC flipped while a camera move ran on `name`: the
    output's own CRTC flips most, another may flip a few. With a `route` (the
    directions to the pointer's way there and back) the pointer visits `name`
    for the move, which acts on the output it rests on."""
    if not route:
        assert rig.cursor()["output"] == name, f"the pointer is not on {name}"
    here = output_of(rig, name)["camera"]
    move = f"driftwm msg camera -- {here[0] + MOVE[0]:g} {here[1] + MOVE[1]:g}"
    if route:
        there, back = route
        move = (f"driftwm msg action send-cursor-to-output {there} && {move} && "
                f"driftwm msg action send-cursor-to-output {back}")
    trace = rig.trace(TRACE_SECONDS, launch=move, flips=True)
    (launched,) = [r["t"] for r in trace if "launched" in r]
    return collections.Counter(crtc for t, crtc in trace.flips() if t >= launched)


def light_up(rig, name):
    """Turn `name` on until every output is listed again: for a teardown, which
    must leave the display lit however the scenario ended."""
    for _ in range(ON_TRIES):
        try:
            rig.run("sh", f"wlr-randr --output {name} --on", check=False)
            rig.wait_outputs(rig.output_count, timeout=6)
            return
        except Exception:
            pass
    listing = rig.run("sh", "wlr-randr", check=False)
    pytest.fail(f"{name} did not come back on in {ON_TRIES} tries; wlr-randr says:\n"
                f"{listing.stdout}{listing.stderr}")


def put_back(rig, home, views):
    present = {o["name"] for o in rig.state()["outputs"]}
    for name, (camera, zoom) in views.items():
        if name in present:
            rig.cursor_to(name)
            rig.msg("camera", "--", *camera)
            rig.msg("zoom", zoom)
    rig.cursor_to(home)


@pytest.fixture
def second_output(rig):
    """(first, second): the output the scenarios shoot and another one, which
    is lit again, with every view and the pointer where they were, whatever
    the scenario did."""
    rig.need("wlr-randr")
    names = [o["name"] for o in rig.state()["outputs"]]
    if len(names) < 2:
        pytest.skip(f"one output ({names[0]}): plug a second display in before the run starts")
    first = rig.output
    second = next(name for name in names if name != first)
    home = rig.cursor()["output"]
    views = {o["name"]: (o["camera"], o["zoom"]) for o in rig.state()["outputs"]}
    try:
        yield first, second
    finally:
        signal.alarm(0)
        try:
            light_up(rig, second)
        finally:
            put_back(rig, home, views)


def route_between(rig, first, second):
    rig.cursor_to(first)
    there = rig.cursor_to(second)
    return there, rig.cursor_to(first)


def test_the_second_output_goes_dark_keeps_its_view_and_flips_again_when_it_comes_back(
        rig, second_output):
    first, second = second_output
    route = route_between(rig, first, second)
    count = rig.output_count
    flips_first = flipped_by_a_move(rig, first)
    flips_second = flipped_by_a_move(rig, second, route)
    crtc_first, crtc_second = (max(f, key=f.get, default=None) for f in (flips_first, flips_second))
    if None in (crtc_first, crtc_second) or crtc_first == crtc_second:
        pytest.fail(f"setup: {first} flips {dict(flips_first)}, {second} flips {dict(flips_second)}")
    rig.cursor_to(second)
    rig.msg("camera", "--", *CAMERA)
    rig.msg("zoom", ZOOM)
    rig.cursor_to(first)

    assert randr(rig, "--output", second, "--off") == 0, f"wlr-randr --off {second}"
    rig.wait_outputs(count - 1)
    assert_kernel(rig, second, "disabled")
    assert randr_enabled(rig)[second] is False
    while_off = flipped_by_a_move(rig, first)
    assert crtc_first in while_off, f"{first} drew no frame while {second} is off"
    assert crtc_second not in while_off, (
        f"a frame went to {second}'s CRTC {crtc_second} while it is off: {dict(while_off)}")

    assert randr(rig, "--output", second, "--on") == 0, f"wlr-randr --on {second}"
    rig.wait_outputs(count)
    assert_kernel(rig, second, "enabled")
    back = output_of(rig, second)
    assert (back["camera"], back["zoom"]) == (pytest.approx(CAMERA), pytest.approx(ZOOM))
    flipped = flipped_by_a_move(rig, second, route)
    assert max(flipped, key=flipped.get, default=crtc_first) != crtc_first, (
        f"no frame went to {second} after it came back: {dict(flipped)}")


def test_a_mode_no_link_carries_is_refused_and_leaves_the_second_output_off(rig, second_output):
    first, second = second_output
    count = rig.output_count
    size = output_of(rig, second)["size"]
    turn_off(rig, second)
    rig.wait_outputs(count - 1)
    assert_kernel(rig, second, "disabled")
    listed = rig.state()["outputs"]

    status = randr(rig, "--output", second, "--on", "--custom-mode", NO_LINK_MODE)

    assert status != 0, f"wlr-randr turned {second} on in {NO_LINK_MODE}"
    assert_kernel(rig, second, "disabled")
    assert rig.state()["outputs"] == listed
    assert randr_enabled(rig)[second] is False

    turn_on(rig, second)
    rig.wait_outputs(count)
    assert_kernel(rig, second, "enabled")
    assert output_of(rig, second)["size"] == size
