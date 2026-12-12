"""The splash hand-off with real clients: a short-lived foot (the splash, which
closes itself) and then a long-lived one of the same app. Beside a focused
window the main window docks where the splash docked; relaunched from a
stand-in it ends in the stand-in's slot; and under suspend_on_close a window
that goes away untouched leaves no stand-in."""

import pytest

pytestmark = pytest.mark.vm_only("the control case clicks in the guest")

APP = "rig-app"
GAP = 12


def frame(window):
    """left, right, bottom, top of a window frame on the canvas (Y up)."""
    (x, y), (w, h) = window["position"], window["size"]
    return x - w / 2, x + w / 2, y - h / 2, y + h / 2


def overlaps(a, b):
    al, ar, ab, at = frame(a)
    bl, br, bb, bt = frame(b)
    return al < br and bl < ar and ab < bt and bb < at


def adjacent(a, b, slack=2):
    """`a` docks on some side of `b`, the snap gap apart."""
    al, ar, ab, at = frame(a)
    bl, br, bb, bt = frame(b)
    beside = ab < bt and bb < at and (abs(bl - ar - GAP) <= slack or abs(al - br - GAP) <= slack)
    above_below = al < br and bl < ar and (abs(bb - at - GAP) <= slack or abs(ab - bt - GAP) <= slack)
    return beside or above_below


def live(rig, app_id, *, besides=()):
    return next((w for w in rig.windows() if w["app_id"] == app_id and not w["suspended"]
                 and w["id"] not in besides and w["size"][0] > 20), None)


def stand_ins(rig):
    return [w["id"] for w in rig.windows() if w["suspended"]]


def test_beside_a_focused_window_the_main_window_docks_where_its_splash_docked(rig):
    w = rig.client("rig-w", "--window-size-pixels=400x300")
    rig.msg("move", "--id", w["id"], "--", 0, 0)
    rig.msg("focus", "--id", w["id"])
    rig.msg("camera", "--", 0, 0)
    w = rig.settle(lambda: rig.window(w["id"]))

    rig.spawn(["foot", "--app-id", APP, "--window-size-pixels=800x600", "sh", "-c", "sleep 2.5"])
    splash = rig.wait_for(lambda: live(rig, APP), "the splash", timeout=15)
    rig.spawn(["foot", "--app-id", APP, "--window-size-pixels=400x300", "sleep", "600"])
    main = rig.wait_for(lambda: live(rig, APP, besides={splash["id"]}), "the main window",
                        timeout=15)
    splash = rig.window(splash["id"])
    if splash is None:
        pytest.fail("the splash closed before the main window mapped")
    rig.wait_for(lambda: rig.window(splash["id"]) is None, "the splash gone", timeout=10)
    main = rig.settle(lambda: rig.window(main["id"]))

    assert adjacent(main, w), (frame(main), frame(w))
    assert not overlaps(main, splash), (frame(main), frame(splash))
    assert not overlaps(main, w)


def test_a_relaunch_whose_splash_goes_away_untouched_puts_its_main_window_in_the_slot(rig):
    # foot's own app_id, so it resolves to foot.desktop: a stand-in needs one.
    rig.spawn(["foot"])
    window = rig.wait_window(app_id="foot")
    wid = window["id"]
    rig.msg("move", "--id", wid, "--", 600, 200)
    slot = rig.settle(lambda: rig.window(wid))
    rig.msg("relaunch-command", "--id", wid, "--", "sh", "-c",
            "foot sh -c 'sleep 1'; exec foot sleep 600")
    rig.msg("suspend", "--id", wid)
    rig.wait_for(lambda: rig.window(wid)["suspended"], "the stand-in")

    rig.msg("relaunch", "--id", wid)
    splash = rig.wait_for(lambda: live(rig, "foot"), "the splash", timeout=15)
    main = rig.wait_for(lambda: (m := live(rig, "foot")) and m.get("pid") != splash.get("pid")
                        and m, "the main window", timeout=20)
    main = rig.settle(lambda: rig.window(main["id"]))

    assert main["id"] == wid, "the main window is not in the stand-in's place"
    assert (main["position"], main["size"]) == (slot["position"], slot["size"])
    assert stand_ins(rig) == []
    assert [w["id"] for w in rig.windows() if w["app_id"] == "foot"] == [wid]


@pytest.mark.config({"session": {"suspend_on_close": True}})
def test_under_suspend_on_close_a_window_gone_untouched_leaves_no_stand_in(rig):
    rig.spawn(["foot", "sh", "-c", "sleep 1.5"])
    splash = rig.wait_for(lambda: live(rig, "foot"), "the short-lived window", timeout=15)
    rig.wait_for(lambda: live(rig, "foot") is None, "the short-lived window gone", timeout=10)
    untouched = rig.settle(lambda: stand_ins(rig))

    # Control: the same window clicked before it goes leaves its stand-in.
    rig.spawn(["foot", "sh", "-c", "sleep 4"])
    touched = rig.wait_window(app_id="foot")
    rig.inp(f"goto-window {touched['id']} , click left")
    rig.wait_for(lambda: live(rig, "foot") is None, "the clicked window gone", timeout=10)
    clicked = rig.settle(lambda: stand_ins(rig))

    assert untouched == [], f"window {splash['id']} left a stand-in"
    assert len(clicked) == 1
