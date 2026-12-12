"""The state file in $XDG_RUNTIME_DIR/driftwm across a real logout and
login: the new session writes it, and its temp, named for the process that
writes it, is renamed into place, never left beside it."""

import pytest

STATE_DIR = "$XDG_RUNTIME_DIR/driftwm"


@pytest.mark.session_mode("login")
def test_after_a_relogin_the_state_file_follows_the_session_and_leaves_no_temp(rig):
    rig.client("rig-before")
    rig.wait_for(lambda: "rig-before" in rig.sh(f"cat {STATE_DIR}/state 2>/dev/null || true"),
                 "the first session's window in the state file")

    rig.relogin()
    rig.client("rig-after")
    text = rig.wait_for(
        lambda: (t := rig.sh(f"cat {STATE_DIR}/state 2>/dev/null || true")) and "rig-after" in t
        and t, "the new session's window in the state file")
    listing = rig.sh(f"ls -A {STATE_DIR}").split()

    windows = next(line for line in text.splitlines() if line.startswith("windows="))
    assert "rig-before" not in windows
    assert [name for name in listing if name.startswith("state")] == ["state"]
