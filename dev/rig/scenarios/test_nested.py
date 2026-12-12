"""A nested instance (dev/scripts/nested) started inside the rig's session."""

import time

import pytest
from conftest import WaitTimeout

pytestmark = pytest.mark.vm_only("the nested script is the guest's copy of dev/scripts")

NESTED = "NESTED_BIN=/usr/local/bin/driftwm /mnt/scripts/nested"
STATE = '"$XDG_RUNTIME_DIR/driftwm/state"'
# The view the nest parks at, which no step gives the session.
NEST_VIEW = (300, -200, 0.5)


def session_state(rig):
    return rig.sh_bytes(f"cat {STATE} 2>/dev/null || printf '<no state file>'")


def without_window_list(state):
    """A state file's content without its `windows=` line, where the session
    lists the nest's own window as it lists any other."""
    return b"".join(line for line in state.splitlines(keepends=True)
                    if not line.startswith(b"windows="))


def file_view(state):
    """(x, y, zoom) of a state file's content, or None."""
    keys = dict(line.split("=", 1) for line in state.decode().splitlines() if "=" in line)
    if not {"x", "y", "zoom"} <= keys.keys():
        return None
    return float(keys["x"]), float(keys["y"]), float(keys["zoom"])


def look_at(rig, x, y):
    """Pan the session's view to (x, y); returns its state file once the file
    shows that view and holds still. A session idle since its first frames
    may not have written the file at all yet: the pan makes it."""
    rig.msg("camera", x, y)
    rig.settle(rig.camera, error=WaitTimeout)
    # The file is written at most every 100 ms, on a frame, so it can miss a
    # flight's last frame until the session draws another: a nudge of the
    # pointer draws one.
    rig.inp("sleep 0.15 , move 1 0 , move -1 0")

    def there():
        view = file_view(session_state(rig))
        return view and abs(view[0] - x) <= 2 and abs(view[1] - y) <= 2

    rig.wait_for(there, f"the session's state file at {x}, {y}", error=WaitTimeout)
    return rig.settle(lambda: session_state(rig), error=WaitTimeout)


def nest_up(rig):
    rig.need("jq")
    rig.sh(f"{NESTED} up", timeout=90)
    rig.sh(f"{NESTED} setview {' '.join(map(str, NEST_VIEW))}", timeout=90)


# The nest's window opens where the session's camera already looks: under
# "center" the session pans to it and rewrites its own file.
@pytest.mark.config({"window_placement": "cursor"})
def test_a_nested_instance_leaves_the_sessions_state_file_alone(rig):
    before = look_at(rig, 40, 30)
    nest_up(rig)
    try:
        nest_view = rig.sh(f"{NESTED} view")
        # Outlasts the file's 100 ms write throttle.
        time.sleep(1)
        during = session_state(rig)
    finally:
        rig.sh(f"{NESTED} down", timeout=60)
    after = rig.wait_for(lambda: (state := session_state(rig)) and b"windows=" not in state
                         and state, "the nest's window gone from the session's file",
                         error=WaitTimeout)

    assert tuple(map(float, nest_view.split())) == NEST_VIEW, \
        f"the nest's own msg state: {nest_view!r}"
    # A write by the nest would carry its own view and outputs.
    assert (without_window_list(during), after) == (before, before), (
        f"the session's state file before the nest:\n{before.decode()}\n"
        f"while it ran:\n{during.decode()}\nafter it stopped:\n{after.decode()}")


@pytest.mark.config({"window_placement": "cursor"})
def test_while_a_nest_runs_the_sessions_file_follows_the_sessions_own_view(rig):
    look_at(rig, 40, 30)
    zoom = rig.zoom()
    nest_up(rig)
    try:
        moved = look_at(rig, -150, 80)
    finally:
        rig.sh(f"{NESTED} down", timeout=60)

    assert file_view(moved)[2] == pytest.approx(zoom), moved.decode()
