"""driftwm.service refuses a manual stop, so neither the restart a package
update marks nor a typed one closes the session."""

import pytest


def compositor_pid(rig):
    return int(rig.sh("systemctl --user show -P MainPID driftwm.service").strip())


@pytest.mark.session_mode("login")
def test_the_restart_a_package_update_marks_leaves_the_session_running(rig):
    client = rig.client("rig-restart-probe")
    pid = compositor_pid(rig)
    rig.sh("systemctl --user set-property --runtime driftwm.service Markers=+needs-restart")
    if "needs-restart" not in rig.sh("systemctl --user show -P Markers driftwm.service"):
        pytest.fail("systemd did not mark driftwm.service for a restart")

    rig.sh("systemctl --user reload-or-restart --marked", check=False)

    assert compositor_pid(rig) == pid
    assert rig.window(client["id"])


@pytest.mark.session_mode("login")
def test_a_typed_restart_is_refused_and_leaves_the_session_running(rig):
    client = rig.client("rig-restart-probe")
    pid = compositor_pid(rig)

    answer = rig.sh("systemctl --user restart driftwm.service 2>&1; echo exit=$?")

    assert "Operation refused" in answer and answer.split()[-1] != "exit=0", answer
    assert compositor_pid(rig) == pid
    assert rig.window(client["id"])
