"""Layer surfaces that come and go: kitty's quick-access terminal takes the
keyboard each time it shows and gives it back when it hides."""

import re
import time

import pytest
from conftest import WaitTimeout

QUICK = "key-down leftmeta , key-down leftshift , key k , key-up leftshift , key-up leftmeta"
QUICK_LOG = "/tmp/rig-quick-access.log"
QUICK_ACCESS = {"keybindings": {
    "mod+shift+k": f"spawn sh -c 'WAYLAND_DEBUG=1 exec kitten quick-access-terminal "
                   f">> {QUICK_LOG} 2>&1'"}}
CONFIGURE = re.compile(r"zwlr_layer_surface_v1#\d+\.configure\(\d+, (\d+), (\d+)\)")
# The keysyms the typing at the terminal would show at wev.
TYPED = {"c", "d", "Return", "t", "o", "u", "h", "space", "r", "i", "g", "minus", "y", "p", "e"}
ON_DEMAND_TYPED = "/tmp/rig-on-demand-typed"
# Asking for the keyboard on demand, the terminal gets it from nothing but
# the compositor as it shows: no click.
ON_DEMAND = {"keybindings": {
    "mod+shift+k": "spawn kitten quick-access-terminal --instance-group rig-on-demand "
                   f"-o focus_policy=on-demand sh -c 'exec cat >> {ON_DEMAND_TYPED}'"}}


@pytest.fixture
def kitty(rig):
    rig.need("kitten")


def focused(rig):
    return [w["id"] for w in rig.windows() if w["is_focused"]]


def hide_and_type_at_wev(rig, wev, since):
    """Hide the terminal, type a plain key and return wev's keys since
    `since` once that key is in: a check that wev missed a key typed at the
    terminal proves nothing unless wev still takes keys."""
    rig.inp(QUICK)
    rig.wait_for(lambda: focused(rig) == [wev.id], "the keyboard back at wev")
    rig.inp("key a")
    return rig.wait_for(lambda: ("a", False) in (k := wev.keys(since=since)) and k,
                        "a plain key at wev", error=WaitTimeout)


@pytest.mark.config(QUICK_ACCESS)
def test_the_quick_access_terminal_takes_the_keyboard_when_shown_and_hands_it_back(rig, kitty):
    rig.sh(f"rm -f {QUICK_LOG} ~/rig-typed")
    wev = rig.wev()
    rig.inp(QUICK)
    rig.wait_for(lambda: rig.state()["layers"] and not focused(rig), "the terminal shown")
    # The first show starts kitty and its shell.
    time.sleep(1.5)
    mark = wev.mark()
    # The shell starts where the compositor runs: cd home first.
    rig.inp("key c , key d , key enter , "
            "key t , key o , key u , key c , key h , key space , key r , key i , key g , "
            "key minus , key t , key y , key p , key e , key d , key enter")
    rig.wait_for(lambda: rig.sh("ls ~/rig-typed 2>/dev/null || true").strip(), "kitty's typing")
    keys = hide_and_type_at_wev(rig, wev, since=mark)
    assert [sym for sym, _ in keys if sym in TYPED] == []

    for _ in range(3):
        mark = wev.mark()
        rig.inp("key x")
        assert rig.wait_for(lambda: wev.keys(since=mark), "a key at wev") == [
            ("x", True), ("x", False)]

        rig.inp(QUICK)
        rig.wait_for(lambda: not focused(rig), "the terminal shown again")
        mark = wev.mark()
        rig.inp("key x")
        keys = hide_and_type_at_wev(rig, wev, since=mark)
        assert [sym for sym, _ in keys if sym == "x"] == []

    configures = CONFIGURE.findall(rig.sh(f"cat {QUICK_LOG}"))
    assert len(configures) >= 4
    # Every show is sized to the whole output's width from its first frame.
    assert {int(w) for w, _ in configures if w != "0"} == {1920}


@pytest.mark.config(ON_DEMAND)
def test_an_on_demand_terminal_takes_the_keyboard_each_time_it_shows_with_no_click(rig, kitty):
    rig.sh(f"rm -f {ON_DEMAND_TYPED}")
    wev = rig.wev()
    for word, lines in (("one", ["one"]), ("two", ["one", "two"])):
        rig.inp(QUICK)
        rig.wait_for(lambda: rig.state()["layers"] and not focused(rig),
                     "the keyboard off wev as the terminal shows")
        mark = wev.mark()
        rig.inp(" , ".join(f"key {c}" for c in word) + " , key enter")
        rig.wait_for(lambda: rig.sh(f"cat {ON_DEMAND_TYPED} 2>/dev/null || true").split() == lines,
                     f"'{word}' at the terminal")
        keys = hide_and_type_at_wev(rig, wev, since=mark)
        assert [sym for sym, _ in keys if sym in {*word, "Return"}] == []


@pytest.mark.config(QUICK_ACCESS)
def test_with_the_terminal_hidden_a_click_focuses_the_window_under_it(rig, kitty):
    wev = rig.wev()
    other = rig.client("rig-other")
    rig.inp(QUICK)
    rig.wait_for(lambda: not focused(rig), "the terminal shown")
    time.sleep(1.5)
    rig.inp(QUICK)
    rig.wait_for(lambda: focused(rig) == [other["id"]], "the keyboard back")

    rig.inp(f"goto-window {wev.id} , click left")

    assert rig.wait_for(lambda: focused(rig) == [wev.id], "the click's focus")
