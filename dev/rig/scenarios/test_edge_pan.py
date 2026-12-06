import pytest
from conftest import fit_speed

SPEED_MAX = 10.0
# One unit of speed is 180 px/s whatever the refresh; the rig's display runs
# at 75 Hz.
EXPECTED = SPEED_MAX * 180
EDGE_PAN = {"navigation": {"edge_pan": {"cursor_pan": True, "speed_max": SPEED_MAX}}}


def edge_pan_speed(rig):
    """Camera speed (px/s) while the bare cursor rests on the right edge,
    from a guest-side trace; also the 95th percentile of the gaps between
    frames. The probe stamps what it reads, so one late read of its own
    would make the longest gap say nothing about the compositor."""
    rig.inp("goto 960 540")
    trace = rig.trace_start(3)
    rig.sh("sleep 0.3")
    rig.inp("goto 1919 540")
    cameras = trace.result().cameras()
    rig.inp("goto 960 540")
    moving = [c for c, p in zip(cameras[1:], cameras) if c[1:] != p[1:]]
    assert len(moving) > 30, "the edge did not pan"
    # Skip the cursor's approach; the rest is the cursor resting at the edge.
    steady = [c for c in moving if c[0] > moving[0][0] + 0.3]
    gaps = sorted(b[0] - a[0] for a, b in zip(steady, steady[1:]))
    return fit_speed(steady), gaps[int(len(gaps) * 0.95)]


@pytest.mark.config(EDGE_PAN)
def test_the_bare_cursor_on_an_edge_pans_at_speed_max_times_180_px_per_second(rig):
    (vx, vy), gap = edge_pan_speed(rig)

    assert gap < 0.030, f"frames {gap * 1000:.0f} ms apart: the guest is too slow to judge"
    assert vx == pytest.approx(EXPECTED, rel=0.05)
    assert abs(vy) < 1


@pytest.mark.vm_only("no recording on real hardware")
@pytest.mark.config(EDGE_PAN)
def test_a_running_recorder_does_not_change_the_edge_pan_speed(rig):
    rig.run("record", "start", "edge-pan.mp4")
    try:
        (vx, vy), gap = edge_pan_speed(rig)
    finally:
        rig.run("record", "stop", timeout=180)

    assert gap < 0.030, f"frames {gap * 1000:.0f} ms apart: the guest is too slow to judge"
    assert vx == pytest.approx(EXPECTED, rel=0.05)
    assert abs(vy) < 1
