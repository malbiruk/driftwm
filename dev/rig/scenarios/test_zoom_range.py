import pytest

MAGNIFY = {"zoom": {"max": 4}}
# Longer than a wheel run's 250 ms gap; the clicks of one `scroll` are 30 ms apart.
PAUSE = 0.6


def start_at(rig, zoom):
    rig.inp("goto 960 540")
    rig.msg("zoom", zoom)
    assert rig.settle(rig.zoom) == pytest.approx(zoom)


@pytest.mark.config(MAGNIFY)
def test_a_pinch_from_below_stops_at_100_percent_and_the_next_one_goes_past(rig):
    rig.inp("goto 960 540")
    rig.inp("pad-pinch 2 0.5")
    if rig.settle(rig.zoom) >= 0.8:
        pytest.fail("the pinch in did not zoom out")

    # 4 is the widest spread the pad holds: it would take the zoom well past 1.
    rig.inp("pad-pinch 2 4")
    assert rig.settle(rig.zoom) == 1.0

    rig.inp("pad-pinch 2 1.5")
    assert 1.2 < rig.settle(rig.zoom) <= 4.0


@pytest.mark.config(MAGNIFY)
def test_a_pinch_in_from_above_stops_at_100_percent_and_the_next_one_goes_below(rig):
    start_at(rig, 2)

    rig.inp("pad-pinch 2 0.2")
    assert rig.settle(rig.zoom) == 1.0

    rig.inp("pad-pinch 2 0.7")
    assert rig.settle(rig.zoom) < 0.9


@pytest.mark.config(MAGNIFY)
def test_a_wheel_run_stops_at_100_percent_and_a_long_one_ends_at_the_max(rig):
    start_at(rig, 0.6)

    # A click is about 5%: twenty of them take 0.6 well past 1.
    rig.inp("scroll -20")
    assert rig.settle(rig.zoom) == 1.0

    rig.inp(f"sleep {PAUSE} , scroll -3")
    assert 1.05 < rig.settle(rig.zoom) < 1.5

    rig.inp(f"sleep {PAUSE} , scroll -60")
    assert rig.settle(rig.zoom) == 4.0


@pytest.mark.config(MAGNIFY)
def test_a_wheel_run_out_from_above_stops_at_100_percent_and_the_next_goes_below(rig):
    start_at(rig, 2)

    rig.inp("scroll 30")
    assert rig.settle(rig.zoom) == 1.0

    rig.inp(f"sleep {PAUSE} , scroll 3")
    assert rig.settle(rig.zoom) < 0.95


def test_with_the_default_max_a_wheel_run_in_from_100_percent_leaves_zooming_out_working(rig):
    rig.inp("goto 960 540")
    assert rig.zoom() == 1.0

    rig.inp("scroll -3")
    assert rig.settle(rig.zoom) == 1.0

    # No pause: the same run.
    rig.inp("scroll -3 , scroll 6")
    assert rig.settle(rig.zoom) < 0.9
