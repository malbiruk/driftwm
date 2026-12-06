import pytest


def test_a_key_reaches_the_focused_client(rig):
    wev = rig.wev()
    assert rig.window(wev.id)["is_focused"]
    mark = wev.mark()

    rig.inp("key a")

    assert rig.wait_for(lambda: len(keys := wev.keys(since=mark)) >= 2 and keys,
                        "the key at wev") == [("a", True), ("a", False)]


def test_a_bound_key_runs_its_action_and_is_not_forwarded(rig):
    wev = rig.wev()
    assert rig.window(wev.id)["is_focused"]
    rig.msg("zoom", 0.5)
    assert rig.settle(rig.zoom) == pytest.approx(0.5)
    mark = wev.mark()

    # mod+0 is zoom-reset by default, and mod is super.
    rig.inp("key-down leftmeta , key 0 , key-up leftmeta")
    # A plain key after the chord shows wev was still taking keys.
    rig.inp("key a")

    assert rig.settle(rig.zoom) == pytest.approx(1.0)
    keys = rig.wait_for(lambda: ("a", False) in (k := wev.keys(since=mark)) and k, "the plain key")
    assert [sym for sym, _ in keys if sym == "0"] == []
