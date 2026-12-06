import pytest


def journal_panics(rig, since):
    lines = rig.run("logs", "--since", since).stdout.splitlines()
    return [line for line in lines if "panicked" in line]


@pytest.mark.heads(2)
def test_a_window_on_an_unplugged_display_stays_reachable_and_a_replug_is_clean(rig):
    started = rig.sh("date '+%F %T'").strip()
    outputs = rig.state()["outputs"]
    assert sorted(o["name"] for o in outputs) == ["Virtual-1", "Virtual-2"]
    assert all(o["size"] == [1920, 1080] for o in outputs)

    # The second display sits right of the first; give it a view of its own
    # and open a window there.
    rig.inp("goto 2880 540")
    assert rig.cursor()["output"] == "Virtual-2"
    rig.msg("camera", 3000, 0)
    rig.settle(lambda: rig.state()["outputs"])
    window = rig.client("rig-second")
    assert abs(window["position"][0] - 3000) < 960, "the window did not open on Virtual-2"
    first_camera = next(o["camera"] for o in rig.state()["outputs"] if o["name"] == "Virtual-1")
    assert abs(window["position"][0] - first_camera[0]) > 960, "Virtual-1 shows the window too"

    rig.head(1, "off")
    (only,) = rig.wait_outputs(1)
    assert only["name"] == "Virtual-1" and only["active"]
    kept = rig.window(window["id"])
    assert (kept["position"], kept["size"]) == (window["position"], window["size"])
    assert rig.cursor()["output"] == "Virtual-1"

    rig.msg("focus", "--id", window["id"])
    camera = rig.settle(rig.camera)
    assert camera[0] == pytest.approx(window["position"][0], abs=window["size"][0] / 2)
    assert camera[1] == pytest.approx(window["position"][1], abs=window["size"][1] / 2)
    rig.inp(f"goto-window {window['id']}")
    assert rig.window(window["id"])["is_focused"]

    rig.head(1, "1920x1080")
    assert sorted(o["name"] for o in rig.wait_outputs(2)) == ["Virtual-1", "Virtual-2"]
    kept = rig.window(window["id"])
    assert (kept["position"], kept["size"]) == (window["position"], window["size"])
    assert journal_panics(rig, started) == []
